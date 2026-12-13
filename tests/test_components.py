"""modules/components.py — внешние компоненты, которые программа докачивает сама.

Сеть (_gh_json, _download) и подпроцессы подменяются на границе, папки bin/ и
data/components.json уводятся во временную папку. Архивы — настоящие zip в памяти.
"""

import hashlib
import io
import json
import os
import subprocess
import time
import zipfile
from pathlib import Path
from types import SimpleNamespace

import pytest

from modules import components, paths
from modules.errors import ChimeraRuntimeError, ChimeraValueError

WINWS_TAG = components.PINS["winws"]["pin"]
WINWS_REQUIRED = ("winws2.exe", "WinDivert.dll", "WinDivert64.sys", "cygwin1.dll",
                  "lua/zapret-lib.lua", "lua/zapret-antidpi.lua")


# --- помощники --------------------------------------------------------------------

def make_zip(entries: dict) -> bytes:
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as z:
        for name, data in entries.items():
            z.writestr(name, data)
    return buf.getvalue()


def sha(blob: bytes) -> str:
    return hashlib.sha256(blob).hexdigest()


def winws_zip(marker: str = "v1", extra: dict | None = None, skip: tuple = ()) -> bytes:
    p = f"zapret2-{WINWS_TAG}/"
    entries = {
        p: b"",
        p + "binaries/": b"",
        p + "binaries/windows-x86_64/winws2.exe": f"winws2-{marker}",
        p + "binaries/windows-x86_64/WinDivert.dll": f"dll-{marker}",
        p + "binaries/windows-x86_64/WinDivert64.sys": f"sys-{marker}",
        p + "binaries/windows-x86_64/cygwin1.dll": f"cyg-{marker}",
        p + "lua/zapret-lib.lua": f"lib-{marker}",
        p + "lua/zapret-antidpi.lua": f"antidpi-{marker}",
        # лишнее: другая архитектура, исходники, документация, вложенные папки
        p + "binaries/windows-x86/winws2.exe": "32-bit",
        p + "binaries/windows-x86_64/sub/deep.exe": "deep",
        p + "nfq2/nfqws2.c": "int main(){}",
        p + "lua/README.md": "не lua",
        p + "docs/readme.txt": "docs",
        p + "winws2.exe": "в корне архива",
    }
    for rel in skip:
        entries = {k: v for k, v in entries.items() if not k.endswith(rel)}
    entries.update(extra or {})
    return make_zip(entries)


def singbox_zip(tag: str = "1.2.3") -> bytes:
    p = f"sing-box-{tag}-windows-amd64/"
    return make_zip({p + "sing-box.exe": "sb", p + "libcronet.dll": "cr", p + "LICENSE": "lic",
                     p + "README.md": "readme"})


def files_in(root: Path) -> set:
    return {p.relative_to(root).as_posix() for p in root.rglob("*") if p.is_file()}


class Net:
    """Поддельная сеть: GitHub API по таблице url-подстрока -> ответ, и скачивание."""

    def __init__(self):
        self.api: dict = {}
        self.blob: bytes | None = None
        self.api_calls: list = []
        self.downloads: list = []

    def gh_json(self, url):
        self.api_calls.append(url)
        for part, answer in self.api.items():
            if part in url:
                if isinstance(answer, Exception):
                    raise answer
                return answer
        raise AssertionError(f"неожиданный запрос к API: {url}")

    def download(self, name, url):
        self.downloads.append((name, url))
        components._progress[name] = {"done": 10, "total": 20}
        if self.blob is None:
            raise AssertionError("скачивать было нечего")
        return self.blob


@pytest.fixture(autouse=True)
def windows_archives(monkeypatch):
    monkeypatch.setattr(components, "WINDOWS_ASSETS", True)


@pytest.fixture
def env(tmp_path, monkeypatch):
    """Папки компонентов и состояние — во временной папке, сеть — заглушка."""
    monkeypatch.setattr(components, "BIN", tmp_path / "bin")
    monkeypatch.setattr(components, "STATE_PATH", tmp_path / "components.json")
    monkeypatch.setattr(components, "TG_SUBMODULE", tmp_path / "no-submodule")
    monkeypatch.setattr(components, "_errors", {})
    monkeypatch.setattr(components, "_progress", {})
    monkeypatch.setattr(components, "_on_change", None)
    net = Net()
    monkeypatch.setattr(components, "_gh_json", net.gh_json)
    monkeypatch.setattr(components, "_download", net.download)
    return SimpleNamespace(net=net, tmp=tmp_path, bin=tmp_path / "bin", mp=monkeypatch)


def pin_winws(env, blob: bytes):
    env.mp.setitem(components.PINS["winws"], "sha256", sha(blob))
    env.net.blob = blob


def put_component(name: str, version: str | None = None, source: str = "pinned", files=None, meta=True):
    """Положить в папку компонента нужные файлы (и component.json) — как после установки."""
    root = components.path(name)
    rels = list(files or components.PINS[name]["required"])
    for rel in rels:
        f = root / rel
        f.parent.mkdir(parents=True, exist_ok=True)
        f.write_text("x", encoding="utf-8")
    if meta:
        (root / components.META).write_text(
            json.dumps({"version": version, "source": source, "files": sorted(rels)}), encoding="utf-8")
    return root


# --- 1. установка закреплённой версии winws ------------------------------------------

def test_install_pinned_winws_takes_only_needed_files(env):
    blob = winws_zip()
    pin_winws(env, blob)

    result = components.install("winws", "pinned")

    root = components.path("winws")
    assert files_in(root) == set(WINWS_REQUIRED) | {components.META}
    assert (root / "winws2.exe").read_text(encoding="utf-8") == "winws2-v1"
    assert (root / "lua" / "zapret-lib.lua").read_text(encoding="utf-8") == "lib-v1"
    meta = json.loads((root / components.META).read_text(encoding="utf-8"))
    assert meta["version"] == WINWS_TAG and meta["source"] == "pinned"
    assert meta["files"] == sorted(WINWS_REQUIRED)
    assert isinstance(meta["installed_at"], int)
    # ответ — запись статуса, без restart_required, ничего не «занято»
    assert result["name"] == "winws" and result["present"] is True
    assert result["version"] == WINWS_TAG and result["source"] == "pinned"
    assert result["busy"] is False and result["progress"] is None and result["error"] is None
    assert "restart_required" not in result
    assert env.net.downloads == [
        ("winws", f"https://github.com/bol-van/zapret2/releases/download/{WINWS_TAG}/zapret2-{WINWS_TAG}.zip")]
    # закреп не ходит в API
    assert env.net.api_calls == []


def test_install_notifies_ui_and_survives_broken_callback(env):
    pin_winws(env, winws_zip())
    calls = []
    components.set_on_change(lambda: calls.append(1))
    components.install("winws")
    assert len(calls) >= 2  # в начале и в конце

    def boom():
        raise RuntimeError("хаб упал")

    components.set_on_change(boom)
    components.install("winws")  # доставка в UI не роняет установку
    assert components.installed("winws")["version"] == WINWS_TAG


def test_install_unknown_component_is_value_error(env):
    with pytest.raises(ChimeraValueError) as e:
        components.install("nope")
    assert e.value.code == "err.components.unknown"


# --- 2. хеш не сошёлся ----------------------------------------------------------------

def test_sha_mismatch_installs_nothing_and_resets_state(env):
    blob = winws_zip()
    env.mp.setitem(components.PINS["winws"], "sha256", "0" * 64)
    env.net.blob = blob

    with pytest.raises(ChimeraRuntimeError) as e:
        components.install("winws")

    assert e.value.code == "err.components.sha_mismatch"
    assert not components.path("winws").exists() or not files_in(components.path("winws"))
    assert components._errors["winws"] == str(e.value) and str(e.value)
    assert components._locks["winws"].locked() is False
    assert "winws" not in components._progress
    entry = components.status()["items"][0]
    assert entry["name"] == "winws"
    assert entry["busy"] is False and entry["progress"] is None
    assert entry["error"] == str(e.value) and entry["present"] is False


def test_next_successful_install_clears_the_error(env):
    env.mp.setitem(components.PINS["winws"], "sha256", "0" * 64)
    env.net.blob = winws_zip()
    with pytest.raises(ChimeraRuntimeError):
        components.install("winws")
    assert "winws" in components._errors

    pin_winws(env, winws_zip())
    result = components.install("winws")
    assert result["error"] is None and "winws" not in components._errors


def test_sha_mismatch_keeps_previous_version_untouched(env):
    pin_winws(env, winws_zip("v1"))
    components.install("winws")
    env.mp.setitem(components.PINS["winws"], "sha256", "f" * 64)
    env.net.blob = winws_zip("v2")

    with pytest.raises(ChimeraRuntimeError):
        components.install("winws")

    root = components.path("winws")
    assert (root / "winws2.exe").read_text(encoding="utf-8") == "winws2-v1"
    assert not any(p.suffix in (".new", ".old") for p in root.rglob("*"))


# --- 3. в архиве нет нужного файла ----------------------------------------------------

def test_missing_required_file_is_incomplete(env):
    blob = winws_zip(skip=("WinDivert64.sys",))
    pin_winws(env, blob)

    with pytest.raises(ChimeraRuntimeError) as e:
        components.install("winws")

    assert e.value.code == "err.components.incomplete"
    assert e.value.params["p0"] == "winws" and e.value.params["p1"] == WINWS_TAG
    assert not components.path("winws").exists() or not files_in(components.path("winws"))
    assert components._errors["winws"]


def test_lua_in_wrong_place_does_not_count(env):
    # lua не в zapret2-X/lua/, а глубже — это не тот файл
    blob = winws_zip(skip=("lua/zapret-antidpi.lua",),
                     extra={f"zapret2-{WINWS_TAG}/extra/lua/zapret-antidpi.lua": "не там"})
    pin_winws(env, blob)
    with pytest.raises(ChimeraRuntimeError) as e:
        components.install("winws")
    assert e.value.code == "err.components.incomplete"


# --- 4. свежий релиз sing-box ---------------------------------------------------------

def test_install_latest_singbox_takes_tag_and_digest_from_release(env):
    blob = singbox_zip("1.2.3")
    env.net.blob = blob
    env.net.api["releases/latest"] = {
        "tag_name": "v1.2.3",
        "assets": [
            {"name": "sing-box-1.2.3-linux-amd64.tar.gz", "digest": "sha256:" + "a" * 64},
            {"name": "sing-box-1.2.3-windows-amd64.zip", "digest": "sha256:" + sha(blob)},
        ],
    }

    result = components.install("singbox", "latest")

    root = components.path("singbox")
    assert files_in(root) == {"sing-box.exe", "libcronet.dll", components.META}
    assert (root / "sing-box.exe").read_text(encoding="utf-8") == "sb"
    assert result["version"] == "v1.2.3" and result["source"] == "upstream"
    assert env.net.api_calls == ["https://api.github.com/repos/SagerNet/sing-box/releases/latest"]
    assert env.net.downloads == [
        ("singbox", "https://github.com/SagerNet/sing-box/releases/download/v1.2.3/"
                    "sing-box-1.2.3-windows-amd64.zip")]


def test_install_latest_singbox_wrong_digest_is_rejected(env):
    env.net.blob = singbox_zip("1.2.3")
    env.net.api["releases/latest"] = {
        "tag_name": "v1.2.3",
        "assets": [{"name": "sing-box-1.2.3-windows-amd64.zip", "digest": "sha256:" + "a" * 64}]}
    with pytest.raises(ChimeraRuntimeError) as e:
        components.install("singbox", "latest")
    assert e.value.code == "err.components.sha_mismatch"
    assert not components.path("singbox").exists() or not files_in(components.path("singbox"))


@pytest.mark.parametrize("asset", [
    {"name": "sing-box-1.2.3-windows-amd64.zip"},                      # поля digest нет
    {"name": "sing-box-1.2.3-windows-amd64.zip", "digest": None},
    {"name": "sing-box-1.2.3-windows-amd64.zip", "digest": "md5:abc"},  # не sha256
    {"name": "sing-box-1.2.3-windows-arm64.zip", "digest": "sha256:" + "a" * 64},  # нужного ассета нет
])
def test_install_latest_without_digest_is_refused(env, asset):
    env.net.api["releases/latest"] = {"tag_name": "v1.2.3", "assets": [asset]}
    with pytest.raises(ChimeraRuntimeError) as e:
        components.install("singbox", "latest")
    assert e.value.code == "err.components.no_digest"
    assert env.net.downloads == []  # архив, который нечем проверить, даже не скачиваем
    assert components._errors["singbox"]


def test_install_latest_without_tag_is_no_release(env):
    env.net.api["releases/latest"] = {"assets": []}
    with pytest.raises(ChimeraRuntimeError) as e:
        components.install("singbox", "latest")
    assert e.value.code == "err.components.no_release"


def test_install_explicit_tag_asks_for_that_release(env):
    blob = singbox_zip("1.9.0")
    env.net.blob = blob
    env.net.api["releases/tags/v1.9.0"] = {
        "tag_name": "v1.9.0",
        "assets": [{"name": "sing-box-1.9.0-windows-amd64.zip", "digest": "sha256:" + sha(blob)}]}
    result = components.install("singbox", "v1.9.0")
    assert result["version"] == "v1.9.0" and result["source"] == "upstream"
    assert env.net.api_calls == ["https://api.github.com/repos/SagerNet/sing-box/releases/tags/v1.9.0"]


def test_latest_equal_to_pin_is_recorded_as_pinned(env):
    pin = components.PINS["singbox"]["pin"]
    blob = singbox_zip(pin.lstrip("v"))
    env.net.blob = blob
    env.net.api["releases/latest"] = {
        "tag_name": pin,
        "assets": [{"name": f"sing-box-{pin.lstrip('v')}-windows-amd64.zip", "digest": "sha256:" + sha(blob)}]}
    assert components.install("singbox", "latest")["source"] == "pinned"


# --- 5. ядро tg-ws-proxy --------------------------------------------------------------

COMMIT = "3fc8b9ee984fc36f52d59b2323735dc8d681864d"
TG_INIT = b'__version__ = "1.12.0"\n'
TG_MAIN = (b"from __future__ import annotations\n"
           b"import os\nimport json\nimport xml.etree.ElementTree\n"
           b"from os import path\n"
           b"from . import helper\nfrom .helper import X\n"
           b"from proxy.helper import X as Y\n"
           b"import utils.cli\nfrom utils.cli import main\n")
TG_HELPER = b"X = 1\n"


def git_sha(data: bytes) -> str:
    return components._git_blob_sha(data)


def tg_archive(files: dict, prefix: str = "Flowseal-tg-ws-proxy-307a384/", extra: dict | None = None) -> bytes:
    entries = {prefix + rel: data for rel, data in files.items()}
    entries.update({prefix + "README.md": "r", prefix + "proxy/sub/deep.py": "x = 1\n",
                    prefix + "tests/test_x.py": "pass\n"})
    entries.update(extra or {})
    return make_zip(entries)


def tg_tree(files: dict, extra_items=()):
    items = [{"path": rel, "type": "blob", "sha": git_sha(data)} for rel, data in files.items()]
    items += [{"path": "proxy", "type": "tree", "sha": "t" * 40},
              {"path": "proxy/sub/deep.py", "type": "blob", "sha": "d" * 40},
              {"path": "README.md", "type": "blob", "sha": "e" * 40}]
    items += list(extra_items)
    return {"tree": items}


def tg_files():
    return {"proxy/__init__.py": TG_INIT, "proxy/tg_ws_proxy.py": TG_MAIN, "proxy/helper.py": TG_HELPER}


def test_git_blob_sha_matches_git():
    # git hash-object для пустого файла и для «hello\n»
    assert components._git_blob_sha(b"") == "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391"
    assert components._git_blob_sha(b"hello\n") == "ce013625030ba8dba906f756967f9e9ca394464a"


def test_install_tgproxy_checks_every_file_against_the_tree(env):
    files = tg_files()
    env.net.api["git/trees/" + COMMIT] = tg_tree(files)
    env.net.blob = tg_archive(files)

    result = components.install("tgproxy", "pinned")

    root = components.path("tgproxy")
    # только proxy/*.py: подпапки, README и тесты не берём
    assert files_in(root) == {"proxy/__init__.py", "proxy/tg_ws_proxy.py", "proxy/helper.py", components.META}
    assert (root / "proxy" / "helper.py").read_bytes() == TG_HELPER
    assert result["version"] == "v1.12.0" and result["source"] == "pinned"
    assert env.net.downloads == [("tgproxy", f"https://codeload.github.com/Flowseal/tg-ws-proxy/zip/{COMMIT}")]
    assert env.net.api_calls == [
        f"https://api.github.com/repos/Flowseal/tg-ws-proxy/git/trees/{COMMIT}?recursive=1"]


def test_tgproxy_swapped_file_content_is_sha_mismatch(env):
    files = tg_files()
    env.net.api["git/trees/"] = tg_tree(files)  # дерево — настоящее
    env.net.blob = tg_archive({**files, "proxy/helper.py": b"X = 'swapped'\n"})  # архив — подменён

    with pytest.raises(ChimeraRuntimeError) as e:
        components.install("tgproxy")

    assert e.value.code == "err.components.sha_mismatch"
    assert not components.path("tgproxy").exists() or not files_in(components.path("tgproxy"))
    assert components._errors["tgproxy"]


def test_tgproxy_file_from_tree_missing_in_archive_is_an_error(env):
    files = tg_files()
    env.net.api["git/trees/"] = tg_tree(files, extra_items=[
        {"path": "proxy/extra.py", "type": "blob", "sha": git_sha(b"y = 2\n")}])
    env.net.blob = tg_archive(files)  # extra.py в архиве нет

    with pytest.raises(ChimeraRuntimeError) as e:
        components.install("tgproxy")

    assert e.value.code == "err.components.sha_mismatch"
    assert not components.path("tgproxy").exists() or not files_in(components.path("tgproxy"))


def test_tgproxy_file_absent_from_tree_is_ignored(env):
    # лишний .py в архиве, которого нет в дереве, в расчёт не идёт
    files = tg_files()
    env.net.api["git/trees/"] = tg_tree(files)
    env.net.blob = tg_archive(files, extra={"Flowseal-tg-ws-proxy-307a384/proxy/stray.py": "boom = 1\n"})
    components.install("tgproxy")
    assert "proxy/stray.py" not in files_in(components.path("tgproxy"))


def test_tgproxy_unavailable_module_is_missing_modules(env):
    files = {**tg_files(), "proxy/tg_ws_proxy.py": TG_MAIN + b"import definitely_missing_mod_xyz\n"}
    env.net.api["git/trees/"] = tg_tree(files)
    env.net.blob = tg_archive(files)

    with pytest.raises(ChimeraRuntimeError) as e:
        components.install("tgproxy")

    assert e.value.code == "err.components.missing_modules"
    assert "definitely_missing_mod_xyz" in e.value.params["p1"]
    assert e.value.params["p0"] == components.PINS["tgproxy"]["pin"]
    assert not components.path("tgproxy").exists() or not files_in(components.path("tgproxy"))


def test_missing_imports_finds_only_really_missing_modules():
    src = b"import definitely_missing_mod_xyz\nimport another_missing_pkg.sub\nimport os\n"
    files = {"proxy/a.py": src}
    assert components._missing_imports(files) == ["another_missing_pkg.sub", "definitely_missing_mod_xyz"]


def test_missing_imports_ignores_stdlib_relative_and_utils():
    src = (b"from __future__ import annotations\n"
           b"import os, json, hashlib\n"
           b"import xml.etree.ElementTree as ET\n"
           b"from os import path\n"
           b"from . import helper\n"
           b"from .helper import X\n"
           b"from .. import up\n"
           b"import utils\n"
           b"import utils.cli\n"
           b"from utils.cli import main\n"
           b"import proxy.helper\n"
           b"from proxy import helper as h\n")
    assert components._missing_imports({"proxy/a.py": src}) == []


def test_missing_imports_looks_at_every_file_and_nested_imports():
    files = {"proxy/a.py": b"import os\n",
             "proxy/b.py": b"def f():\n    import lazily_missing_mod_xyz\n"}
    assert components._missing_imports(files) == ["lazily_missing_mod_xyz"]


@pytest.mark.parametrize("target", [{"tag": "v9", "commit": None}, {"tag": "v9", "commit": "abc"},
                                    {"tag": "v9", "commit": "Z" * 40}])
def test_tgproxy_bad_commit_is_no_release(env, target):
    with pytest.raises(ChimeraRuntimeError) as e:
        components._fetch_tg_core(target)
    assert e.value.code == "err.components.no_release"
    assert env.net.api_calls == [] and env.net.downloads == []


def test_tgproxy_empty_tree_is_no_release(env):
    env.net.api["git/trees/"] = {"tree": [{"path": "README.md", "type": "blob", "sha": "a" * 40}]}
    with pytest.raises(ChimeraRuntimeError) as e:
        components._fetch_tg_core({"tag": "v9", "commit": "a" * 40})
    assert e.value.code == "err.components.no_release"
    assert env.net.downloads == []


def test_tgproxy_latest_resolves_commit_of_the_tag(env):
    files = tg_files()
    new_commit = "b" * 40
    env.net.api["releases/latest"] = {"tag_name": "v1.13.0"}
    env.net.api["commits/v1.13.0"] = {"sha": new_commit}
    env.net.api["git/trees/" + new_commit] = tg_tree(files)
    env.net.blob = tg_archive(files)

    result = components.install("tgproxy", "latest")

    assert result["version"] == "v1.13.0" and result["source"] == "upstream"
    assert env.net.downloads == [("tgproxy", f"https://codeload.github.com/Flowseal/tg-ws-proxy/zip/{new_commit}")]


# --- 6. повторная установка убирает файлы прошлой версии --------------------------------

def test_reinstall_removes_files_of_old_version_but_not_foreign_ones(env):
    old_lua = f"zapret2-{WINWS_TAG}/lua/zapret-old-helper.lua"
    pin_winws(env, winws_zip("v1", extra={old_lua: "старый lua"}))
    components.install("winws")
    root = components.path("winws")
    assert (root / "lua" / "zapret-old-helper.lua").exists()
    meta = json.loads((root / components.META).read_text(encoding="utf-8"))
    assert "lua/zapret-old-helper.lua" in meta["files"]
    # чужие файлы в папке компонента — не наши, их обновление трогать не должно
    (root / "my-notes.txt").write_text("мои заметки", encoding="utf-8")
    (root / "lua" / "mine.lua").write_text("моё", encoding="utf-8")

    pin_winws(env, winws_zip("v2"))  # в новом архиве старого lua нет
    components.install("winws")

    assert not (root / "lua" / "zapret-old-helper.lua").exists()
    assert (root / "winws2.exe").read_text(encoding="utf-8") == "winws2-v2"
    assert (root / "my-notes.txt").read_text(encoding="utf-8") == "мои заметки"
    assert (root / "lua" / "mine.lua").read_text(encoding="utf-8") == "моё"
    meta = json.loads((root / components.META).read_text(encoding="utf-8"))
    assert meta["files"] == sorted(WINWS_REQUIRED)


def test_reinstall_with_missing_old_file_does_not_fail(env):
    pin_winws(env, winws_zip("v1"))
    components.install("winws")
    root = components.path("winws")
    meta_path = root / components.META
    meta = json.loads(meta_path.read_text(encoding="utf-8"))
    meta["files"] += ["lua/ghost.lua"]  # в meta записан файл, которого на диске уже нет
    meta_path.write_text(json.dumps(meta), encoding="utf-8")
    components.install("winws")  # unlink несуществующего — не ошибка
    assert "lua/ghost.lua" not in json.loads(meta_path.read_text(encoding="utf-8"))["files"]


# --- 7. занятый файл: .old и restart_required ------------------------------------------

def fail_first_replace_onto(target: Path, mp):
    real = os.replace
    state = {"failed": 0, "armed": True}

    def fake(src, dst, *a, **k):
        if state["armed"] and not state["failed"] and Path(dst) == target and Path(src).name.endswith(".new"):
            state["failed"] += 1
            raise PermissionError(13, "файл занят процессом")
        return real(src, dst, *a, **k)

    mp.setattr(os, "replace", fake)
    return state


def test_busy_file_goes_to_old_and_new_one_is_placed(env):
    pin_winws(env, winws_zip("v1"))
    components.install("winws")
    root = components.path("winws")
    exe = root / "winws2.exe"
    state = fail_first_replace_onto(exe, env.mp)
    pin_winws(env, winws_zip("v2"))

    result = components.install("winws")

    assert state["failed"] == 1
    assert result["restart_required"] is True
    assert exe.read_text(encoding="utf-8") == "winws2-v2"
    assert (root / "winws2.exe.old").read_text(encoding="utf-8") == "winws2-v1"
    assert not (root / "winws2.exe.new").exists()
    # остальные файлы заменены обычным путём, без .old
    assert (root / "WinDivert.dll").read_text(encoding="utf-8") == "dll-v2"
    assert files_in(root) - set(WINWS_REQUIRED) == {components.META, "winws2.exe.old"}


def test_next_install_cleans_old_files(env):
    pin_winws(env, winws_zip("v1"))
    components.install("winws")
    root = components.path("winws")
    state = fail_first_replace_onto(root / "winws2.exe", env.mp)
    pin_winws(env, winws_zip("v2"))
    components.install("winws")
    assert (root / "winws2.exe.old").exists()
    state["armed"] = False  # процесс «закрылся» — файл больше не занят
    pin_winws(env, winws_zip("v3"))

    result = components.install("winws")

    assert "restart_required" not in result
    assert not list(root.rglob("*.old"))
    assert (root / "winws2.exe").read_text(encoding="utf-8") == "winws2-v3"


def test_place_without_conflict_returns_false(tmp_path):
    assert components._place(tmp_path, "lua/a.lua", b"1") is False
    assert components._place(tmp_path, "lua/a.lua", b"2") is False
    assert (tmp_path / "lua" / "a.lua").read_bytes() == b"2"
    assert files_in(tmp_path) == {"lua/a.lua"}


def test_place_that_cannot_move_busy_file_raises_and_keeps_old(tmp_path, monkeypatch):
    target = tmp_path / "winws2.exe"
    target.write_bytes(b"old")
    real = os.replace

    def fake(src, dst, *a, **k):
        if Path(dst) == target or Path(src) == target:
            raise PermissionError(13, "нельзя")
        return real(src, dst, *a, **k)

    monkeypatch.setattr(os, "replace", fake)
    with pytest.raises(ChimeraRuntimeError) as e:
        components._place(tmp_path, "winws2.exe", b"new")
    assert e.value.code == "err.components.file_busy"
    assert target.read_bytes() == b"old"
    assert files_in(tmp_path) == {"winws2.exe"}  # .new убран


def test_cleanup_old_ignores_busy_old_files(tmp_path, monkeypatch):
    (tmp_path / "a.exe.old").write_bytes(b"1")
    (tmp_path / "sub").mkdir()
    (tmp_path / "sub" / "b.dll.old").write_bytes(b"2")
    (tmp_path / "keep.txt").write_bytes(b"3")
    real_unlink = Path.unlink

    def fake_unlink(self, *a, **k):
        if self.name == "a.exe.old":
            raise PermissionError(13, "занят")
        return real_unlink(self, *a, **k)

    monkeypatch.setattr(Path, "unlink", fake_unlink)
    components._cleanup_old(tmp_path)
    assert files_in(tmp_path) == {"a.exe.old", "keep.txt"}
    components._cleanup_old(tmp_path / "нет-такой-папки")  # не падает


# --- 8. ensure() ------------------------------------------------------------------------

@pytest.fixture
def installs(env):
    calls = []
    env.mp.setattr(components, "install", lambda name, version="pinned": calls.append((name, version)))
    return calls


def test_ensure_installs_pinned_when_component_missing(env, installs):
    assert components.ensure("winws") is True
    assert installs == [("winws", "pinned")]


def test_ensure_installs_when_required_file_missing(env, installs):
    root = put_component("winws", WINWS_TAG)
    (root / "cygwin1.dll").unlink()
    assert components.ensure("winws") is True
    assert installs == [("winws", "pinned")]


@pytest.mark.parametrize("version", ["v1.0.5.1", "v1.0.4", "v0.9.9.9", "v1.0.5"])
def test_ensure_installs_when_older_than_pin(env, installs, version):
    put_component("winws", version, source="upstream")
    assert components.ensure("winws") is True
    assert installs == [("winws", "pinned")]


@pytest.mark.parametrize("version", [WINWS_TAG, "v1.0.9.1", "v1.0.11", "v2.0", "v1.0.10"])
def test_ensure_leaves_equal_or_newer(env, installs, version):
    put_component("winws", version, source="upstream")
    assert components.ensure("winws") is False
    assert installs == []


def test_ensure_compares_versions_as_numbers(env, installs):
    # 1.0.10 новее 1.0.9, а не старее, как при сравнении строк
    put_component("singbox", "v1.14.10")
    assert components.ensure("singbox") is False
    put_component("singbox", "v1.14.2")
    assert components.ensure("singbox") is True


def test_ensure_skips_submodule_source(env, installs):
    sub = env.tmp / "sub"
    (sub / "proxy").mkdir(parents=True)
    (sub / "proxy" / "__init__.py").write_text('__version__ = "0.0.1"\n', encoding="utf-8")
    (sub / "proxy" / "tg_ws_proxy.py").write_text("", encoding="utf-8")
    env.mp.setattr(components, "TG_SUBMODULE", sub)
    env.mp.setattr(paths, "IS_FROZEN", False)
    assert components.installed("tgproxy")["source"] == "submodule"
    assert components.ensure("tgproxy") is False
    assert installs == []


def test_ensure_leaves_manual_files_without_metadata(env, installs):
    put_component("winws", meta=False)
    assert components.installed("winws") == {"version": None, "source": "manual"}
    assert components.ensure("winws") is False  # у winws _legacy_version нет
    assert installs == []


def _fake_run(stdout="", exc=None, calls=None):
    def run(cmd, *a, **k):
        if calls is not None:
            calls.append(cmd)
        if exc:
            raise exc
        return SimpleNamespace(stdout=stdout, returncode=0)
    return run


def test_ensure_singbox_without_meta_asks_binary_and_updates_old_one(env, installs):
    put_component("singbox", meta=False)
    calls = []
    env.mp.setattr(subprocess, "run", _fake_run("sing-box version 1.10.0\n\nEnvironment: go1.22\n", calls=calls))

    assert components.ensure("singbox") is True

    assert installs == [("singbox", "pinned")]
    assert calls == [[str(components.path("singbox") / "sing-box.exe"), "version"]]


def test_ensure_singbox_without_meta_keeps_current_or_newer_binary(env, installs):
    put_component("singbox", meta=False)
    env.mp.setattr(subprocess, "run", _fake_run("sing-box version 1.99.0\n"))
    assert components.ensure("singbox") is False
    env.mp.setattr(subprocess, "run", _fake_run("sing-box version %s\n" % components.PINS["singbox"]["pin"].lstrip("v")))
    assert components.ensure("singbox") is False
    assert installs == []


@pytest.mark.parametrize("kw", [{"exc": FileNotFoundError("нет exe")},
                                {"exc": subprocess.TimeoutExpired("sing-box.exe", 10)},
                                {"stdout": "что-то непонятное"}])
def test_ensure_singbox_with_unknown_version_is_left_alone(env, installs, kw):
    put_component("singbox", meta=False)
    env.mp.setattr(subprocess, "run", _fake_run(**kw))
    assert components.ensure("singbox") is False
    assert installs == []


def test_legacy_version_only_for_singbox(env):
    env.mp.setattr(subprocess, "run", lambda *a, **k: pytest.fail("winws2 не запускаем"))
    assert components._legacy_version("winws") is None
    assert components._legacy_version("tgproxy") is None


def test_ensure_with_meta_does_not_run_binary(env, installs):
    put_component("singbox", components.PINS["singbox"]["pin"])
    env.mp.setattr(subprocess, "run", lambda *a, **k: pytest.fail("версия известна из component.json"))
    assert components.ensure("singbox") is False


# --- 9. installed() / tg_core_dir() ------------------------------------------------------

@pytest.fixture
def submodule(env):
    sub = env.tmp / "submodule"
    (sub / "proxy").mkdir(parents=True)
    (sub / "proxy" / "__init__.py").write_text('"""ядро"""\n__version__ = "1.2.3"\n', encoding="utf-8")
    (sub / "proxy" / "tg_ws_proxy.py").write_text("", encoding="utf-8")
    env.mp.setattr(components, "TG_SUBMODULE", sub)
    return sub


def test_sources_use_submodule_when_no_downloaded_copy(env, submodule):
    env.mp.setattr(paths, "IS_FROZEN", False)
    assert components.tg_core_dir() == submodule
    assert components.installed("tgproxy") == {"version": "v1.2.3", "source": "submodule"}
    entry = next(i for i in components.status()["items"] if i["name"] == "tgproxy")
    assert entry["present"] is True and entry["version"] == "v1.2.3" and entry["source"] == "submodule"


def test_frozen_build_never_uses_submodule(env, submodule):
    env.mp.setattr(paths, "IS_FROZEN", True)
    assert components.tg_core_dir() is None
    assert components.installed("tgproxy") is None


def test_downloaded_copy_wins_over_submodule(env, submodule):
    env.mp.setattr(paths, "IS_FROZEN", False)
    put_component("tgproxy", "v1.12.0")
    assert components.tg_core_dir() == components.path("tgproxy")
    assert components.installed("tgproxy") == {"version": "v1.12.0", "source": "pinned"}


def test_submodule_without_version_has_none_version(env, submodule):
    (submodule / "proxy" / "__init__.py").write_text("# без версии\n", encoding="utf-8")
    env.mp.setattr(paths, "IS_FROZEN", False)
    assert components.installed("tgproxy") == {"version": None, "source": "submodule"}


def test_incomplete_submodule_is_not_a_core(env, submodule):
    (submodule / "proxy" / "tg_ws_proxy.py").unlink()
    env.mp.setattr(paths, "IS_FROZEN", False)
    assert components.tg_core_dir() is None
    assert components.installed("tgproxy") is None


def test_installed_reads_meta_and_defaults_source_to_manual(env):
    put_component("singbox", "v1.14.3", source="upstream")
    assert components.installed("singbox") == {"version": "v1.14.3", "source": "upstream"}
    root = components.path("singbox")
    (root / components.META).write_text("{не json", encoding="utf-8")
    assert components.installed("singbox") == {"version": None, "source": "manual"}
    (root / "libcronet.dll").unlink()
    assert components.installed("singbox") is None


# --- 10. check() / status() / check_due() -----------------------------------------------

def releases(env, **tags):
    """releases/latest для каждого компонента из PINS: tags[имя] или закреплённая версия."""
    for name, spec in components.PINS.items():
        env.net.api[f"{spec['repo']}/releases/latest"] = {"tag_name": tags.get(name, spec["pin"])}


def test_check_stores_latest_and_status_reports_update_without_network(env):
    put_component("singbox", "v1.10.0")
    put_component("winws", WINWS_TAG)
    releases(env, singbox="v1.12.0")
    before = int(time.time())

    result = components.check()

    after = int(time.time())
    items = {i["name"]: i for i in result["items"]}
    assert items["singbox"]["latest"] == "v1.12.0" and items["singbox"]["update"] is True
    assert items["winws"]["latest"] == WINWS_TAG and items["winws"]["update"] is False
    assert items["tgproxy"]["present"] is False and items["tgproxy"]["update"] is False
    assert len(env.net.api_calls) == len(components.NAMES)
    assert not any("check_error" in i for i in items.values())
    assert before <= result["checked_at"] <= after
    saved = json.loads(components.STATE_PATH.read_text(encoding="utf-8"))
    assert saved["latest"]["singbox"] == "v1.12.0" and saved["checked_at"] == result["checked_at"]

    # статус после сверки берёт результат из файла и в сеть не ходит
    calls_before = len(env.net.api_calls)
    again = components.status()
    assert len(env.net.api_calls) == calls_before
    assert {i["name"]: i["update"] for i in again["items"]}["singbox"] is True
    assert again["checked_at"] == result["checked_at"]


def test_check_network_error_of_one_component_does_not_stop_others(env):
    put_component("singbox", "v1.10.0")
    releases(env, singbox="v1.12.0", tgproxy="v1.12.0")
    env.net.api["bol-van/zapret2/releases/latest"] = OSError("нет сети")

    result = components.check()

    items = {i["name"]: i for i in result["items"]}
    assert items["winws"]["check_error"] == "нет сети"
    assert items["winws"]["latest"] is None and items["winws"]["update"] is False
    assert items["singbox"]["latest"] == "v1.12.0" and "check_error" not in items["singbox"]
    assert items["tgproxy"]["latest"] == "v1.12.0"
    # ошибка не записывается в состояние как ошибка: следующий status() её не повторяет
    assert "check_error" not in {k for i in components.status()["items"] for k in i}


def test_failed_check_keeps_previously_found_latest(env):
    put_component("singbox", "v1.10.0")
    releases(env, singbox="v1.12.0")
    components.check()

    env.net.api["SagerNet/sing-box/releases/latest"] = OSError("лимит API")
    result = components.check(["singbox"])

    item = next(i for i in result["items"] if i["name"] == "singbox")
    assert item["check_error"] == "лимит API"
    assert item["latest"] == "v1.12.0" and item["update"] is True
    assert len(env.net.api_calls) == len(components.NAMES) + 1  # второй раз — только singbox


def test_check_of_one_name_leaves_the_rest_alone_and_rejects_unknown(env):
    env.net.api["SagerNet/sing-box/releases/latest"] = {"tag_name": "v1.12.0"}
    result = components.check(["singbox"])
    assert env.net.api_calls == ["https://api.github.com/repos/SagerNet/sing-box/releases/latest"]
    assert {i["name"]: i["latest"] for i in result["items"]} == {
        n: ("v1.12.0" if n == "singbox" else None) for n in components.NAMES}
    with pytest.raises(ChimeraValueError):
        components.check(["nope"])


def test_update_flag_compares_versions_as_numbers(env):
    put_component("singbox", "v1.9.0")
    components._save_state({"latest": {"singbox": "v1.10.0"}})
    assert next(i for i in components.status()["items"] if i["name"] == "singbox")["update"] is True
    put_component("singbox", "v1.10.0")
    assert next(i for i in components.status()["items"] if i["name"] == "singbox")["update"] is False
    # версия установленного неизвестна — «обновления» нет, сравнивать не с чем
    put_component("singbox", None)
    assert next(i for i in components.status()["items"] if i["name"] == "singbox")["update"] is False


def test_check_due_follows_checked_at_and_ttl(env):
    assert components.check_due() is True  # сверки не было
    components._save_state({"checked_at": int(time.time())})
    assert components.check_due() is False
    components._save_state({"checked_at": int(time.time()) - components._CHECK_TTL + 600})
    assert components.check_due() is False
    components._save_state({"checked_at": int(time.time()) - components._CHECK_TTL - 5})
    assert components.check_due() is True
    components.STATE_PATH.write_text("[не словарь]", encoding="utf-8")
    assert components.check_due() is True
    components.STATE_PATH.write_text("{битый json", encoding="utf-8")
    assert components.check_due() is True


def test_status_shows_busy_and_progress_while_installing(env):
    seen = {}

    def slow_download(name, url):
        components._progress[name] = {"done": 5, "total": 10}
        entry = next(i for i in components.status()["items"] if i["name"] == name)
        seen.update(busy=entry["busy"], progress=entry["progress"])
        return winws_zip()

    blob = winws_zip()
    env.mp.setitem(components.PINS["winws"], "sha256", sha(blob))
    env.mp.setattr(components, "_download", slow_download)
    components.install("winws")
    assert seen == {"busy": True, "progress": {"done": 5, "total": 10}}
    entry = next(i for i in components.status()["items"] if i["name"] == "winws")
    assert entry["busy"] is False and entry["progress"] is None


# --- 11. ensure_all ---------------------------------------------------------------------

def test_ensure_all_error_of_one_does_not_stop_others_and_is_logged(env):
    def fake_ensure(name):
        if name == "winws":
            raise RuntimeError("сеть упала")
        return name == "singbox"

    env.mp.setattr(components, "ensure", fake_ensure)
    log = []

    done = components.ensure_all(log=log.append)

    assert done == ["singbox"]
    assert len(log) == 2
    failure = next(m for m in log if "сеть упала" in m)
    assert components.PINS["winws"]["title"] in failure
    success = next(m for m in log if "сеть упала" not in m)
    assert components.PINS["singbox"]["title"] in success and components.PINS["singbox"]["pin"] in success


def test_ensure_all_with_names_touches_only_them(env):
    seen = []
    env.mp.setattr(components, "ensure", lambda name: seen.append(name) or False)
    assert components.ensure_all(["tgproxy", "winws"]) == []
    assert seen == ["tgproxy", "winws"]


def test_ensure_all_really_installs_missing_and_survives_failure(env):
    # настоящий ensure(): winws ставится, у singbox хеш не сошёлся
    blob = winws_zip()
    env.mp.setitem(components.PINS["winws"], "sha256", sha(blob))
    env.mp.setitem(components.PINS["singbox"], "sha256", "0" * 64)
    blobs = {"winws": blob, "singbox": singbox_zip(components.PINS["singbox"]["pin"].lstrip("v"))}
    env.mp.setattr(components, "_download", lambda name, url: blobs[name])
    log = []

    done = components.ensure_all(["singbox", "winws"], log=log.append)

    assert done == ["winws"]
    assert components.installed("winws")["version"] == WINWS_TAG
    assert components.installed("singbox") is None
    assert len(log) == 2 and "singbox" in components._errors
