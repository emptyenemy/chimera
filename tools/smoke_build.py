"""Дымовой тест собранной программы — «как у пользователя, начисто».

    python tools/smoke_build.py [папка сборки] [--full] [--flavor qt|web|cli]
                                          (по умолчанию build\\Chimera, Qt)

--full — ещё и то, что требует прав администратора и меняет систему (запуск winws2,
запись hosts, прокси в PAC и TUN, смена DNS, задача автозапуска). Каждый шаг
возвращает как было, но запускать только в CI или на одноразовой машине.

Копирует сборку во временную папку без data/ и config.json, запускает Chimera.exe
без окна (Qt offscreen) и без запроса прав, подключается к встроенному Chromium по
CDP и прогоняет tools/smoke_checks.js — те же вызовы api(), что делает интерфейс:
стратегии и fake-блобы, ядро sing-box и разбор ссылки, запуск Telegram-прокси,
hosts и Flowseal, DNS, списки, версии, самообновление. Тесты исходников сборку не
видят; отсюда ловится то, что Nuitka не положила в exe.

Ничего не меняет в системе и не мешает открытой программе: своя копия, своя папка
данных (CHIMERA_DATA), своё имя защиты от второго экземпляра (CHIMERA_INSTANCE_EVENT),
свой порт Telegram-прокси. Проверки с пометкой «сеть» при отсутствии интернета не
валят тест. Код выхода 0 — нет ошибок в выполненных несетевых проверках;
пропуски и сетевые ошибки перечисляются отдельно.
"""

import json
import os
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.parse
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CHECKS = ROOT / "tools" / "smoke_checks.js"
CDP = ROOT / "tools" / "smoke_build.mjs"


def _free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def _wait_cdp(port: int, proc: subprocess.Popen, timeout: float = 60) -> None:
    deadline = time.time() + timeout
    last_pages = []
    while time.time() < deadline:
        if proc.poll() is not None:
            raise RuntimeError(f"Chimera.exe завершилась сама, код {proc.returncode}")
        try:
            pages = json.loads(urllib.request.urlopen(f"http://127.0.0.1:{port}/json", timeout=1).read())
            last_pages = [{"type": p.get("type"), "url": p.get("url", "").split("?", 1)[0].split("#", 1)[0]} for p in pages]
            if any(p["type"] == "page" and _app_page(p["url"]) for p in last_pages):
                return
        except OSError:
            pass
        time.sleep(0.5)
    raise RuntimeError(f"страница программы не поднялась за минуту; CDP: {last_pages}")


def _app_page(url: str) -> bool:
    parsed = urllib.parse.urlsplit(url)
    return (parsed.scheme == "file" and parsed.path.endswith("/index.html")) or (
        parsed.scheme == "http" and parsed.hostname == "127.0.0.1"
        and parsed.path in ("/", "/index.html")
    )


def _cli_step(app: Path, env: dict, name: str, args: list[str], check=None) -> dict:
    """Один вызов командной строки собранного exe. Вывод читаем через трубу: так проверяется,
    что режим консоли attach отдаёт текст, когда терминала нет, а stdout перенаправлен."""
    label = f"командная строка: {name}"
    try:
        r = subprocess.run([str(app / "Chimera.exe"), *args], cwd=app, env=env,
                           capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=60)
    except (OSError, subprocess.SubprocessError) as e:
        return {"name": label, "ok": False, "detail": str(e)}
    out = (r.stdout or r.stderr).strip()
    ok = r.returncode == 0 and bool(out) and (check is None or check(out))
    return {"name": label, "ok": ok, "detail": out.splitlines()[0][:120] if out else f"код {r.returncode}, вывода нет"}


def _json_ok(text: str) -> bool:
    try:
        return json.loads(text).get("ok") is True
    except ValueError:
        return False


def _json_flavor(text: str, flavor: str) -> bool:
    try:
        value = json.loads(text)
        return value.get("ok") is True and value["data"]["app"]["flavor"] == flavor
    except (ValueError, KeyError, TypeError, AttributeError):
        return False


def _cli_checks_while_running(app: Path, env: dict, flavor: str = "qt") -> list[dict]:
    """Пока окно работает: команды идут в него по каналу управления — сквозная проверка."""
    return [
        _cli_step(app, env, "--version", ["--version"], lambda t: "Chimera" in t),
        _cli_step(app, env, "agent-info --json", ["agent-info", "--json"], _json_ok),
        _cli_step(app, env, "status --json (через канал, вариант сборки)", ["status", "--json"], lambda text: _json_flavor(text, flavor)),
        _cli_step(app, env, "winws state --json (через канал)", ["winws", "state", "--json"], _json_ok),
        _cli_step(app, env, "lists show --json", ["lists", "show", "--json"], _json_ok),
        _cli_step(app, env, "config verified --json", ["config", "verified", "--json"], _json_ok),
        _cli_step(app, {**env, "CHIMERA_TUI_PROBE": "1"}, "Textual: клавиатурное меню без окна", ["tui"], _json_ok),
    ]


def _cli_check(app: Path, env: dict) -> dict:
    """`Chimera.exe service status` — тот путь main.py, которым ставится и управляется фоновая служба."""
    return _cli_step(app, env, "service status", ["service", "status"])


def run(build: Path, full: bool = False, front: str = "next", flavor: str = "qt", native_webview: bool = False, screenshot: Path | None = None) -> int:
    if not (build / "Chimera.exe").exists():
        print(f"нет {build / 'Chimera.exe'} — сначала build.bat")
        return 2
    tmp = Path(tempfile.mkdtemp(prefix="chimera-smoke-"))
    app, data = tmp / "Chimera", tmp / "data"
    shutil.copytree(build, app, ignore=shutil.ignore_patterns("data", "config.json"))
    # единственное отличие от чистой установки: без UAC — иначе запрос прав на экране
    # (у exe манифеста администратора нет, но окно повышается само; auto_elevate=false это отключает)
    # Изолированные настройки: автоматические системные действия отключены.
    port = _free_port()
    config = {"auto_elevate": False, "frontend": front, "ui_port": port, "update_check": False}
    if native_webview:
        config.update(ui_backend="pywebview", close_to_tray=False)
    (app / "config.json").write_text(json.dumps(config), encoding="utf-8")
    env = dict(os.environ)
    env.update({
        "QT_QPA_PLATFORM": "offscreen",             # никакого окна на экране
        "QTWEBENGINE_REMOTE_DEBUGGING": str(port),
        "CHIMERA_DATA": str(data),
        "CHIMERA_SMOKE": "1",
        "PYTHONUNBUFFERED": "1",
        "CHIMERA_INSTANCE_EVENT": rf"Local\Chimera_Smoke_{os.getpid()}",
    })
    token = secrets.token_urlsafe(24)
    if native_webview:
        env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = f"--remote-debugging-port={port}"
        env["WEBVIEW2_USER_DATA_FOLDER"] = str(tmp / "webview-profile")
    elif flavor != "qt":
        env.update({"CHIMERA_NO_BROWSER": "1", "CHIMERA_HTTP_TOKEN": token})
    log = open(tmp / "engine.log", "wb")
    if flavor == "cli":
        return _finish(_run_headless(app, env, log, tmp), tmp, token)
    # --window: exe без аргументов из консоли печатает справку, а окно нужно именно оно
    flags = ["--window" if flavor == "qt" or native_webview else "--browser"]
    proc = subprocess.Popen([str(app / "Chimera.exe"), *flags], cwd=app, env=env, stdout=log,
                            stderr=subprocess.STDOUT)
    try:
        if flavor == "qt" or native_webview:
            _wait_cdp(port, proc)
            command = ["node", str(CDP), str(port), str(CHECKS)]
        else:
            browser = next((str(p) for p in (
                Path(os.environ.get("ProgramFiles(x86)", "C:/Program Files (x86)")) / "Microsoft/Edge/Application/msedge.exe",
                Path(os.environ.get("ProgramFiles", "C:/Program Files")) / "Google/Chrome/Application/chrome.exe",
            ) if p.is_file()), None)
            if not browser:
                raise RuntimeError("Headless Edge/Chrome is required")
            deadline = time.monotonic() + 60
            while True:
                try:
                    request = urllib.request.Request(f"http://127.0.0.1:{port}/", headers={"X-Chimera-Token": token})
                    with urllib.request.urlopen(request, timeout=2):
                        break
                except OSError:
                    if proc.poll() is not None or time.monotonic() > deadline:
                        raise RuntimeError("HTTP bridge did not start") from None
                    time.sleep(0.2)
            command = ["node", str(ROOT / "tools" / "smoke_http.mjs"), browser,
                       f"http://127.0.0.1:{port}/?t={token}", str(CHECKS)]
        options = ["full" if full else "check"]
        if screenshot is not None:
            screenshot = screenshot.resolve()
            screenshot.parent.mkdir(parents=True, exist_ok=True)
            options.append(str(screenshot))
        r = subprocess.run([*command, *options],
                           capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=420,
                           env={**os.environ, "CHIMERA_SMOKE_TG_PORT": str(_free_port())})
        if r.returncode != 0:
            print(r.stdout.replace(token, "<token>"), r.stderr.replace(token, "<token>"))
            return 1
        result = json.loads(r.stdout.strip().splitlines()[-1])
        result["steps"] += _cli_checks_while_running(app, env, flavor)
    except Exception:
        tail = (tmp / "engine.log").read_bytes()[-8000:].decode("utf-8", "replace")
        print("---- лог ошибки запуска ----\n" + tail.replace(token, "<token>"), flush=True)
        if native_webview:
            diagnostic = subprocess.run([
                "powershell", "-NoProfile", "-Command",
                "Get-Process | Where-Object { $_.ProcessName -match 'Chimera|msedge|WebView' } | "
                "Select-Object Id,ProcessName,MainWindowTitle | ConvertTo-Json -Compress",
            ], capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=15)
            print("---- процессы окна ----\n" + diagnostic.stdout, flush=True)
            print(json.dumps(_cli_step(app, env, "status", ["status", "--json"]), ensure_ascii=False), flush=True)
            for path in sorted(data.glob("logs/*.log")):
                print(f"---- {path.name} ----\n" + path.read_bytes()[-4000:].decode("utf-8", "replace").replace(token, "<token>"), flush=True)
        raise
    finally:
        subprocess.run(["taskkill", "/PID", str(proc.pid), "/T", "/F"], capture_output=True)
        log.close()
    result["steps"].append(_cli_check(app, env))
    return _finish(result, tmp, token)


def _run_headless(app: Path, env: dict, log, tmp: Path) -> dict:
    """Вариант cli: окна нет. `--tray` (так же стартует `chimera start` и автозапуск) поднимает
    фон без интерфейса; команды идут в него по каналу управления, `stop` его гасит."""
    proc = subprocess.Popen([str(app / "Chimera.exe"), "--tray"], cwd=app, env=env, stdout=log,
                            stderr=subprocess.STDOUT)
    try:
        deadline = time.monotonic() + 60
        while not _cli_step(app, env, "status", ["status", "--json"], _json_ok)["ok"]:
            if proc.poll() is not None or time.monotonic() > deadline:
                raise RuntimeError("Background host did not start")
            time.sleep(0.5)
        steps = _cli_checks_while_running(app, env, "cli")
        steps.append(_cli_step(app, env, "components state --json", ["components", "state", "--json"], _json_ok))
        steps.append(_cli_step(app, env, "winws strategies --json", ["winws", "strategies", "--json"], _json_ok))
        steps.append(_cli_step(app, env, "stop: фон закрывается", ["stop"]))
        try:
            proc.wait(timeout=30)
            steps.append({"name": "фон завершился после stop", "ok": True, "detail": ""})
        except subprocess.TimeoutExpired:
            steps.append({"name": "фон завершился после stop", "ok": False, "detail": "процесс жив"})
    except Exception:
        log.flush()
        tail = (tmp / "engine.log").read_bytes()[-8000:].decode("utf-8", "replace")
        print("---- лог фона ----\n" + tail, flush=True)
        raise
    finally:
        subprocess.run(["taskkill", "/PID", str(proc.pid), "/T", "/F"], capture_output=True)
        log.close()
    steps.append(_cli_check(app, env))
    return {"steps": steps, "pageErrors": []}


def _finish(result: dict, tmp: Path, token: str) -> int:
    failed = skipped = 0
    for s in result["steps"]:
        is_skip = str(s.get("detail", "")).startswith("пропуск:")
        skipped += is_skip
        mark = "SKIP" if is_skip else "OK  " if s["ok"] else ("СЕТЬ" if s.get("network") else "FAIL")
        print(f"{mark}  {s['name']}{' — ' + s['detail'] if s['detail'] else ''}")
        failed += not s["ok"] and not s.get("network")
    for e in result["pageErrors"]:
        print(f"FAIL  ошибка на странице — {e}")
        failed += 1
    if failed:
        tail = (tmp / "engine.log").read_bytes()[-3000:].decode("utf-8", "replace")
        print("---- хвост лога движка ----\n" + tail.replace(token, "<token>"))
    else:
        shutil.rmtree(tmp, ignore_errors=True)
    print(f"\nОшибок: {failed}; пропущено: {skipped}.")
    return 1 if failed else 0


if __name__ == "__main__":
    args = sys.argv[1:]
    flavor = "qt"
    if "--flavor" in args:
        i = args.index("--flavor")
        flavor = args[i + 1] if i + 1 < len(args) else ""
        del args[i:i + 2]
    if flavor not in ("qt", "web", "cli"):
        sys.exit("--flavor: qt, web или cli")
    screenshot = None
    if "--screenshot" in args:
        i = args.index("--screenshot")
        if i + 1 >= len(args):
            sys.exit("--screenshot: specify a PNG path")
        screenshot = Path(args[i + 1])
        del args[i:i + 2]
    front = "next"
    if "--frontend" in args:
        i = args.index("--frontend")
        front = args[i + 1] if i + 1 < len(args) else ""
        del args[i:i + 2]
    if front not in ("next",):
        sys.exit("--frontend: next")
    native_webview = "--native-webview" in args
    if native_webview and flavor != "web":
        sys.exit("--native-webview requires --flavor web")
    args = [a for a in args if a not in ("--full", "--native-webview")]
    sys.exit(run(Path(args[0]) if args else ROOT / "build" / "Chimera",
                 full="--full" in sys.argv, front=front, flavor=flavor, native_webview=native_webview, screenshot=screenshot))
