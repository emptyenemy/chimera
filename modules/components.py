"""Внешние компоненты, которые программа докачивает сама: в сборку они не входят.

  winws    — winws2, WinDivert и lua-движок из релиза bol-van/zapret2 (в zip релиза
             лежат готовые бинарники под Windows);
  winws1   — winws (первый zapret) и WinDivert из релиза bol-van/zapret: на нём
             стратегии Flowseal идут как есть, без перевода на winws2;
  singbox  — sing-box.exe и libcronet.dll из релиза SagerNet/sing-box;
  tgproxy  — ядро tg-ws-proxy (пакет proxy/*.py) из тега Flowseal/tg-ws-proxy.

У каждого есть закреплённая версия (PINS): с ней выходит релиз Chimera, и её ставит
ensure(), когда компонента нет — первый запуск, удалённая вручную папка, обновление
программы, после которого файлы старой версии убраны. Закреп новее установленного
тоже ставится сам: так обновление Chimera приносит проверенную с ней версию.
install(name, "latest") ставит свежий релиз апстрима — по кнопке или из CLI.

Целостность: zip-релизы сверяются с SHA256 закрепа, а свежие версии — с полем digest
ассета в GitHub API (без него не ставим). У архива исходников GitHub хеша не
публикует, поэтому файлы ядра tg-ws-proxy сверяются с git-хешами из дерева коммита:
дерево адресовано содержимым, подменить файл незаметно нельзя.

Файлы кладутся по одному через .new; занятый работающим процессом (winws2.exe,
sing-box.exe) отодвигается в .old — Windows не даёт перезаписать запущенный exe, но
переименовать даёт. Новая версия заработает после перезапуска модуля, а .old
подчищаются при следующей установке.
"""

from modules.i18n import t as _tr

from modules.errors import ChimeraRuntimeError, ChimeraValueError

import ast
import hashlib
import importlib
import io
import json
import os
import platform
import re
import subprocess
import sys
import tarfile
import threading
import time
import urllib.request
import zipfile
from contextlib import contextmanager
from pathlib import Path

from modules import paths
from modules.fileutil import atomic_write_text

if sys.platform == "win32":
    import msvcrt
else:
    import fcntl

WINDOWS_ASSETS = sys.platform == "win32"

BIN = paths.APP_DIR / "bin"
STATE_PATH = paths.data_path("components.json")
META = "component.json"  # что и откуда поставлено — лежит в папке компонента
# В исходниках ядро tg-ws-proxy берётся из сабмодуля, пока его не скачали в bin/:
# так тесты и разработка работают на той версии, что закоммичена указателем.
TG_SUBMODULE = paths.APP_DIR / "upstream" / "tg-ws-proxy"

_UA = {"User-Agent": "chimera", "Accept": "application/vnd.github+json"}
_HTTP_TIMEOUT = 20
_CHUNK = 256 * 1024
_CHECK_TTL = 24 * 3600  # фоновая сверка с апстримом не чаще раза в сутки

# name: repo — owner/name на GitHub; dir — папка в bin/; pin — закреплённый тег;
# sha256 — хеш zip закрепа (для релизов с ассетом); commit — коммит тега (для исходников);
# required — без этих файлов компонент считается отсутствующим.
PINS = {
    "winws": {
        "title": "winws2 (zapret2)", "repo": "bol-van/zapret2", "dir": "zapret2",
        "pin": "v1.0.9",
        "sha256": "e0c9bcc6044e285717bab15a2d32f9cb2ea1c266f51bcea03277d6509e47789f",
        "required": ("winws2.exe", "WinDivert.dll", "WinDivert64.sys", "cygwin1.dll",
                     "lua/zapret-lib.lua", "lua/zapret-antidpi.lua"),
        "linux_required": ("nfqws2", "lua/zapret-lib.lua", "lua/zapret-antidpi.lua"),
    },
    "winws1": {
        # Старые стратегии Flowseal используют первое поколение zapret.
        "title": "winws (zapret1)", "repo": "bol-van/zapret", "dir": "zapret1",
        "pin": "v72.13",
        "sha256": "c493e33a0dc4eba23a8686efdaba55f59755ad6ade3564aebd9d13f4c65e2e0c",
        "required": ("winws.exe", "WinDivert.dll", "WinDivert64.sys", "cygwin1.dll"),
        "linux_required": ("nfqws",),
    },
    "singbox": {
        "title": "sing-box", "repo": "SagerNet/sing-box", "dir": "sing-box",
        "pin": "v1.14.9",
        "sha256": "51fe912f6b357aca1863a747e9e521603c922fdc1557eecbef5f1271186c76f1",
        "linux_sha256": "24cadd90f6907ea0c5786a7dd61a3bfc1aa6b6fd0c4455fcf8737b57f6018f33",
        # libcronet.dll ядру нужна только для naive, без неё naive не стартует
        "required": ("sing-box.exe", "libcronet.dll"),
        "linux_required": ("sing-box", "libcronet.so"),
    },
    "tgproxy": {
        "title": "tg-ws-proxy", "repo": "Flowseal/tg-ws-proxy", "dir": "tg-ws-proxy",
        "pin": "v1.12.0",
        "commit": "3fc8b9ee984fc36f52d59b2323735dc8d681864d",
        "required": ("proxy/__init__.py", "proxy/tg_ws_proxy.py"),
    },
}
NAMES = tuple(PINS)

_locks = {name: threading.Lock() for name in NAMES}
_progress: dict[str, dict] = {}   # name -> {"done": байт, "total": байт|None}
_errors: dict[str, str] = {}      # последняя ошибка установки — показать в UI
_on_change = None                 # хаб: перечитать состояние сразу, а не по тику


def set_on_change(callback) -> None:
    global _on_change
    _on_change = callback


def _changed() -> None:
    if _on_change:
        try:
            _on_change()
        except Exception:
            pass  # доставка в UI не должна ронять установку


def _spec(name: str) -> dict:
    spec = PINS.get(name)
    if spec is None:
        raise ChimeraValueError("err.components.unknown", p0=name)
    return spec


def _required(name: str) -> tuple[str, ...]:
    spec = _spec(name)
    return spec["required"] if WINDOWS_ASSETS else spec.get("linux_required", spec["required"])


def path(name: str) -> Path:
    """Папка компонента в bin/."""
    return BIN / _spec(name)["dir"]


def _key(tag: str) -> list:
    """Ключ сравнения версий: числа как числа, '1.0.10' > '1.0.9'."""
    return [int(p) for p in re.findall(r"\d+", tag or "")]


# --- что установлено (локально, без сети) ----------------------------------------

def _read_meta(name: str) -> dict:
    try:
        return json.loads((path(name) / META).read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return {}


def _files_present(name: str, root: Path) -> bool:
    return all((root / rel).is_file() for rel in _required(name))


def tg_core_dir() -> Path | None:
    """Откуда импортировать ядро tg-ws-proxy: скачанная копия, а в исходниках —
    сабмодуль, пока копии нет. None — ядра нет нигде."""
    if _files_present("tgproxy", path("tgproxy")):
        return path("tgproxy")
    if not paths.IS_FROZEN and _files_present("tgproxy", TG_SUBMODULE):
        return TG_SUBMODULE
    return None


def installed(name: str) -> dict | None:
    """{version, source} установленной версии или None, если компонента нет.

    version None — файлы есть, но откуда они, неизвестно (положили руками или
    остались от сборки, где компонент шёл в комплекте)."""
    if name == "tgproxy" and tg_core_dir() == TG_SUBMODULE:
        return {"version": _submodule_tag(), "source": "submodule"}
    if not _files_present(name, path(name)):
        return None
    meta = _read_meta(name)
    return {"version": meta.get("version"), "source": meta.get("source") or "manual"}


def _submodule_tag() -> str | None:
    m = re.search(r'__version__\s*=\s*"([^"]+)"',
                  _safe_read(TG_SUBMODULE / "proxy" / "__init__.py"))
    return f"v{m.group(1)}" if m else None


def _safe_read(p: Path) -> str:
    try:
        return p.read_text(encoding="utf-8")
    except OSError:
        return ""


def _load_state() -> dict:
    try:
        data = json.loads(STATE_PATH.read_text(encoding="utf-8"))
        return data if isinstance(data, dict) else {}
    except (OSError, ValueError):
        return {}


def _save_state(data: dict) -> None:
    atomic_write_text(STATE_PATH, json.dumps(data, ensure_ascii=False, indent=2))


def _entry(name: str, state: dict) -> dict:
    spec = PINS[name]
    inst = installed(name)
    current = inst and inst["version"]
    latest = (state.get("latest") or {}).get(name)
    return {
        "name": name,
        "title": spec["title"],
        "repo": f"https://github.com/{spec['repo']}",
        "present": inst is not None,
        "version": current,
        "source": inst and inst["source"],
        "pinned": spec["pin"],
        "latest": latest,
        "update": bool(latest and current and _key(latest) > _key(current)),
        "busy": _locks[name].locked(),
        "progress": _progress.get(name),
        "error": _errors.get(name),
    }


def status() -> dict:
    """Все компоненты и время последней сверки — для UI и CLI, без сети."""
    state = _load_state()
    return {"items": [_entry(n, state) for n in NAMES], "checked_at": state.get("checked_at")}


# --- сверка с апстримом (сеть) ----------------------------------------------------

def _gh_json(url: str):
    req = urllib.request.Request(url, headers=_UA)
    with urllib.request.urlopen(req, timeout=_HTTP_TIMEOUT) as resp:
        return json.loads(resp.read().decode("utf-8"))


def _latest_release(name: str) -> dict:
    """Свежий стабильный релиз апстрима: releases/latest пре-релизы не отдаёт."""
    return _gh_json(f"https://api.github.com/repos/{PINS[name]['repo']}/releases/latest")


def check(names=None) -> dict:
    """Сверить установленные версии со свежими релизами апстримов.

    Результат запоминается в data/components.json: статус показывает «доступно
    обновление», не ходя в сеть на каждый опрос."""
    names = list(names) if names else list(NAMES)
    for n in names:
        _spec(n)
    state = _load_state()
    latest = dict(state.get("latest") or {})
    errors = {}
    for n in names:
        try:
            latest[n] = _latest_release(n).get("tag_name") or None
        except Exception as e:  # нет сети, лимит API — строка покажет «не удалось проверить»
            errors[n] = str(e)
    _save_state({**state, "latest": latest, "checked_at": int(time.time())})
    result = status()
    for item in result["items"]:
        if item["name"] in errors:
            item["check_error"] = errors[item["name"]]
    return result


def check_due() -> bool:
    """Пора ли фоновой сверке: раз в сутки, как и проверка обновлений программы."""
    return time.time() - (_load_state().get("checked_at") or 0) >= _CHECK_TTL


# --- скачивание и установка -------------------------------------------------------

@contextmanager
def _process_lock(name: str):
    """Окно и фоновая служба могут взяться за один компонент одновременно —
    второй ждёт первого на файловой блокировке, а потом видит готовый результат."""
    BIN.mkdir(parents=True, exist_ok=True)
    fh = open(BIN / f".{name}.lock", "a+b")
    deadline = time.monotonic() + 600
    acquired = False
    try:
        while True:
            try:
                fh.seek(0)
                if sys.platform == "win32":
                    msvcrt.locking(fh.fileno(), msvcrt.LK_NBLCK, 1)
                else:
                    fcntl.flock(fh.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
                acquired = True
                break
            except OSError:
                if time.monotonic() > deadline:
                    raise ChimeraRuntimeError("err.components.busy", p0=name) from None
                time.sleep(0.5)
        yield
    finally:
        if acquired:
            try:
                fh.seek(0)
                if sys.platform == "win32":
                    msvcrt.locking(fh.fileno(), msvcrt.LK_UNLCK, 1)
                else:
                    fcntl.flock(fh.fileno(), fcntl.LOCK_UN)
            except OSError:
                pass
        fh.close()


def _download(name: str, url: str) -> bytes:
    req = urllib.request.Request(url, headers={"User-Agent": "chimera"})
    buf = io.BytesIO()
    with urllib.request.urlopen(req, timeout=_HTTP_TIMEOUT) as resp:
        total = int(resp.headers.get("Content-Length") or 0) or None
        _progress[name] = {"done": 0, "total": total}
        last = 0.0
        while chunk := resp.read(_CHUNK):
            buf.write(chunk)
            _progress[name] = {"done": buf.tell(), "total": total}
            if time.monotonic() - last > 0.5:
                last = time.monotonic()
                _changed()
    return buf.getvalue()


def _resolve(name: str, version: str) -> dict:
    """Какой тег ставить и чем его сверять: {tag, sha256 | commit}."""
    spec = PINS[name]
    if version in ("pinned", spec["pin"]):
        digest = spec.get("linux_sha256", spec.get("sha256")) if not WINDOWS_ASSETS else spec.get("sha256")
        return {"tag": spec["pin"], "sha256": digest, "commit": spec.get("commit")}
    if version == "latest":
        release = _latest_release(name)
    else:
        release = _gh_json(f"https://api.github.com/repos/{spec['repo']}/releases/tags/{version}")
    tag = release.get("tag_name")
    if not tag:
        raise ChimeraRuntimeError("err.components.no_release", p0=name)
    if name == "tgproxy":
        commit = _gh_json(f"https://api.github.com/repos/{spec['repo']}/commits/{tag}").get("sha")
        return {"tag": tag, "commit": commit}
    asset_name = _asset_name(name, tag)
    asset = next((a for a in release.get("assets") or [] if a.get("name") == asset_name), None)
    digest = (asset or {}).get("digest") or ""
    if not digest.startswith("sha256:"):
        # без опубликованного хеша нечем проверить архив — такой не ставим
        raise ChimeraRuntimeError("err.components.no_digest", p0=name, p1=tag)
    return {"tag": tag, "sha256": digest.split(":", 1)[1]}


def _asset_name(name: str, tag: str) -> str:
    if name == "winws":
        return f"zapret2-{tag}.zip"
    if name == "winws1":
        return f"zapret-{tag}.zip"
    if WINDOWS_ASSETS:
        return f"sing-box-{tag.lstrip('v')}-windows-amd64.zip"
    return f"sing-box-{tag.lstrip('v')}-linux-amd64.tar.gz"


def _fetch_release_zip(name: str, target: dict) -> dict[str, bytes]:
    """Файлы компонента из zip релиза: {путь в папке компонента: содержимое}."""
    tag = target["tag"]
    url = f"https://github.com/{PINS[name]['repo']}/releases/download/{tag}/{_asset_name(name, tag)}"
    blob = _download(name, url)
    if hashlib.sha256(blob).hexdigest() != target["sha256"]:
        raise ChimeraRuntimeError("err.components.sha_mismatch", p0=name, p1=tag)
    files = {}
    with zipfile.ZipFile(io.BytesIO(blob)) as z:
        for member in z.namelist():
            if member.endswith("/"):
                continue
            rel = _pick(name, member)
            if rel:
                files[rel] = z.read(member)
    return files


def _fetch_release_tar(name: str, target: dict) -> dict[str, bytes]:
    tag = target["tag"]
    url = f"https://github.com/{PINS[name]['repo']}/releases/download/{tag}/{_asset_name(name, tag)}"
    blob = _download(name, url)
    if hashlib.sha256(blob).hexdigest() != target["sha256"]:
        raise ChimeraRuntimeError("err.components.sha_mismatch", p0=name, p1=tag)
    files = {}
    with tarfile.open(fileobj=io.BytesIO(blob), mode="r:gz") as archive:
        for member in archive:
            leaf = member.name.rsplit("/", 1)[-1]
            if member.isfile() and leaf in _required("singbox"):
                extracted = archive.extractfile(member)
                if extracted is not None:
                    files[leaf] = extracted.read()
    return files


def _pick(name: str, member: str) -> str | None:
    """Путь файла архива в папке компонента или None — файл не нужен."""
    parts = member.split("/")
    if name == "winws":
        # zapret2-vX/binaries/windows-x86_64/*, zapret2-vX/lua/*.lua и готовые части
        # фильтра WinDivert для стратегий с --wf-raw-part; остальное —
        # исходники и бинарники под другие системы
        platform_dir = "windows-x86_64" if WINDOWS_ASSETS else "linux-x86_64"
        if len(parts) == 4 and parts[1:3] == ["binaries", platform_dir]:
            return parts[3]
        if len(parts) == 3 and parts[1] == "lua" and parts[2].endswith(".lua"):
            return "lua/" + parts[2]
        if WINDOWS_ASSETS and len(parts) == 4 and parts[1:3] == ["init.d", "windivert.filter.examples"] and parts[3].endswith(".txt"):
            return "windivert.filter/" + parts[3]
        return None
    if name == "winws1":
        # zapret-vX/binaries/windows-x86_64/*; lua в первом zapret нет
        platform_dir = "windows-x86_64" if WINDOWS_ASSETS else "linux-x86_64"
        if len(parts) == 4 and parts[1:3] == ["binaries", platform_dir]:
            return parts[3]
        return None
    leaf = parts[-1]
    return leaf if leaf in _required("singbox") else None


def _git_blob_sha(data: bytes) -> str:
    return hashlib.sha1(b"blob %d\0" % len(data) + data).hexdigest()


def _fetch_tg_core(target: dict) -> dict[str, bytes]:
    """proxy/*.py из архива коммита, каждый файл сверен с git-хешем из дерева."""
    repo, commit = PINS["tgproxy"]["repo"], target["commit"]
    if not commit or not re.fullmatch(r"[0-9a-f]{40}", commit):
        raise ChimeraRuntimeError("err.components.no_release", p0="tgproxy")
    tree = _gh_json(f"https://api.github.com/repos/{repo}/git/trees/{commit}?recursive=1")
    expected = {item["path"]: item["sha"] for item in tree.get("tree") or []
                if item.get("type") == "blob" and re.fullmatch(r"proxy/[^/]+\.py", item.get("path", ""))}
    if not expected:
        raise ChimeraRuntimeError("err.components.no_release", p0="tgproxy")
    blob = _download("tgproxy", f"https://codeload.github.com/{repo}/zip/{commit}")
    files = {}
    with zipfile.ZipFile(io.BytesIO(blob)) as z:
        for member in z.namelist():
            rel = member.split("/", 1)[1] if "/" in member else ""
            if rel in expected:
                data = z.read(member)
                if _git_blob_sha(data) != expected[rel]:
                    raise ChimeraRuntimeError("err.components.sha_mismatch", p0="tgproxy", p1=target["tag"])
                files[rel] = data
    if set(files) != set(expected):
        raise ChimeraRuntimeError("err.components.sha_mismatch", p0="tgproxy", p1=target["tag"])
    missing = _missing_imports(files)
    if missing:
        raise ChimeraRuntimeError("err.components.missing_modules", p0=target["tag"], p1=", ".join(missing))
    return files


def _missing_imports(files: dict[str, bytes]) -> list[str]:
    """Модули, которые ядро импортирует, а в программе их нет.

    Ядро грузится исходниками во время работы, и сборка Nuitka кладёт в exe только
    те модули, что перечислены в build.bat. Свежий релиз апстрима может потянуть
    новый — тогда прокси упал бы при старте; лучше не ставить такую версию вовсе.
    utils.* — только CLI-запуск ядра (main()), нами не используется."""
    names = set()
    for data in files.values():
        for node in ast.walk(ast.parse(data)):
            if isinstance(node, ast.Import):
                names.update(a.name for a in node.names)
            elif isinstance(node, ast.ImportFrom) and not node.level and node.module:
                names.add(node.module)
    missing = []
    for name in sorted(names):
        if name == "__future__" or name.split(".")[0] in ("utils", "proxy"):
            continue
        # настоящий импорт, а не find_spec: у модулей, вкомпилированных Nuitka, спеки
        # ведут себя иначе, чем в исходниках; импорт стандартных модулей безвреден
        try:
            importlib.import_module(name)
        except ImportError:
            missing.append(name)
    return missing


def _cleanup_old(root: Path) -> None:
    """Подчистить .old от прошлой установки; занятые процессом — в другой раз."""
    if not root.exists():
        return
    for p in root.rglob("*.old"):
        try:
            p.unlink()
        except OSError:
            pass


def _place(root: Path, rel: str, data: bytes) -> bool:
    """Кладёт файл через .new; занятый отодвигает в .old. -> True, если был занят."""
    target = root / rel
    target.parent.mkdir(parents=True, exist_ok=True)
    fresh, stale = target.with_name(target.name + ".new"), target.with_name(target.name + ".old")
    fresh.write_bytes(data)
    try:
        os.replace(fresh, target)
        return False
    except PermissionError:
        try:
            os.replace(target, stale)
            os.replace(fresh, target)
        except OSError as e:
            fresh.unlink(missing_ok=True)
            raise ChimeraRuntimeError("err.components.file_busy", p0=str(target), p1=e) from e
        return True


def install(name: str, version: str = "pinned") -> dict:
    """Скачать и поставить компонент. version: pinned | latest | тег.

    -> запись статуса компонента + restart_required, если работающий процесс
    держал старые файлы и новая версия заработает после перезапуска модуля."""
    spec = _spec(name)
    if not WINDOWS_ASSETS and name != "tgproxy" and (sys.platform != "linux" or platform.machine() != "x86_64"):
        raise RuntimeError("Native components are available for Windows x64 and Linux x86-64")
    with _locks[name], _process_lock(name):
        _errors.pop(name, None)
        _changed()
        try:
            target = _resolve(name, version)
            files = (_fetch_tg_core(target) if name == "tgproxy" else
                     _fetch_release_tar(name, target) if name == "singbox" and not WINDOWS_ASSETS else
                     _fetch_release_zip(name, target))
            if not all(rel in files for rel in _required(name)):
                raise ChimeraRuntimeError("err.components.incomplete", p0=name, p1=target["tag"])
            root = path(name)
            _cleanup_old(root)
            old_files = set(_read_meta(name).get("files") or [])
            restart_required = False
            for rel, data in sorted(files.items()):
                restart_required |= _place(root, rel, data)
                if not WINDOWS_ASSETS and rel in ("nfqws2", "nfqws", "sing-box"):
                    (root / rel).chmod((root / rel).stat().st_mode | 0o111)
            # файлы прошлой версии, которых в новой нет (переименованный lua и т.п.)
            for rel in old_files - set(files):
                try:
                    (root / rel).unlink()
                except OSError:
                    pass
            meta = {"version": target["tag"], "source": "pinned" if target["tag"] == spec["pin"] else "upstream",
                    "files": sorted(files), "installed_at": int(time.time())}
            atomic_write_text(root / META, json.dumps(meta, ensure_ascii=False, indent=2))
        except Exception as e:
            _errors[name] = str(e)
            raise
        finally:
            _progress.pop(name, None)
            _changed()
    result = _entry(name, _load_state())
    if restart_required:
        result["restart_required"] = True
    return result


def _legacy_version(name: str) -> str | None:
    """Версия sing-box без component.json — остался от сборки, где шёл в комплекте."""
    if name != "singbox":
        return None
    try:
        executable = "sing-box.exe" if WINDOWS_ASSETS else "sing-box"
        out = subprocess.run([str(path(name) / executable), "version"], capture_output=True,
                             text=True, timeout=10,
                             creationflags=0x08000000 if WINDOWS_ASSETS else 0).stdout
    except (OSError, subprocess.SubprocessError):
        return None
    m = re.search(r"version\s+(\d+\.\d+\.\d+)", out)
    return f"v{m.group(1)}" if m else None


def ensure(name: str) -> bool:
    """Поставить закреплённую версию, если компонента нет или он старше закрепа.

    -> True, если что-то ставили. Файлы неизвестного происхождения (без
    component.json и с неопознанной версией) не трогаем: рабочий компонент — не
    повод для загрузки."""
    inst = installed(name)
    if inst is not None:
        if inst["source"] == "submodule":
            return False
        current = inst["version"] or _legacy_version(name)
        if not current or _key(current) >= _key(PINS[name]["pin"]):
            return False
    install(name, "pinned")
    return True


def ensure_all(names=None, log=lambda msg: None) -> list[str]:
    """Докачать недостающее при запуске. Ошибка одного компонента не мешает
    остальным: модуль, который без него не стартует, сам скажет об этом."""
    done = []
    for n in names or NAMES:
        try:
            if ensure(n):
                done.append(n)
                log(_tr("msg.components.installed", p0=PINS[n]["title"], p1=PINS[n]["pin"]))
        except Exception as e:
            log(_tr("msg.components.install_failed", p0=PINS[n]["title"], p1=e))
    return done
