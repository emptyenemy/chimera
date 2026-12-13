import json
import sys
from types import SimpleNamespace
from unittest.mock import Mock

import pytest

import main
from modules import appconfig, elevation, paths
from modules.cli import entry
from ui import app, startup, webview_runtime


@pytest.mark.parametrize("interface", ["service", "tui", "ui"])
def test_double_click_opens_gui_even_with_legacy_background_mode(monkeypatch, interface):
    monkeypatch.setattr(sys, "argv", ["Chimera.exe"])
    monkeypatch.setattr(paths, "IS_FROZEN", True)
    monkeypatch.setattr(entry, "has_console", lambda: False)
    monkeypatch.setattr(main, "load_config", lambda: {"interface": interface, "auto_elevate": False})
    from modules import instance
    monkeypatch.setattr(instance, "is_running", lambda: False)
    monkeypatch.setattr(main.threading, "Timer", lambda *args, **kwargs: SimpleNamespace(start=lambda: None))
    run = Mock()
    monkeypatch.setattr(app, "run", run)
    assert main.main() == 0
    run.assert_called_once_with(None)


def test_clean_defaults_open_ui_without_uac(tmp_path, monkeypatch):
    monkeypatch.setattr(appconfig, "CONFIG_PATH", tmp_path / "config.json")
    assert appconfig.load()["interface"] == "ui"
    assert appconfig.load()["auto_elevate"] is False


@pytest.mark.parametrize("stored", [[], 42, "broken", None])
def test_invalid_config_shape_does_not_break_startup(tmp_path, monkeypatch, stored):
    file = tmp_path / "config.json"
    file.write_text(json.dumps(stored), encoding="utf-8")
    monkeypatch.setattr(appconfig, "CONFIG_PATH", file)
    assert appconfig.load()["interface"] == "ui"
    assert json.loads(file.read_text(encoding="utf-8")) == stored


@pytest.mark.parametrize("result", [42, 5, 0])
def test_uac_relaunch_uses_gui_flag_and_preserves_quoted_arguments(monkeypatch, result):
    shell = Mock(return_value=result)
    monkeypatch.setattr(sys, "argv", [r"C:\Программа с пробелами\Chimera.exe"])
    monkeypatch.setattr(paths, "IS_FROZEN", True)
    monkeypatch.setattr(elevation, "sys", SimpleNamespace(platform="win32", argv=sys.argv, executable=sys.executable))
    monkeypatch.setattr(elevation.ctypes, "windll", SimpleNamespace(shell32=SimpleNamespace(ShellExecuteW=shell)), raising=False)
    assert elevation.relaunch() is (result > 32)
    assert shell.call_args.args[3] == "--window"
    elevation.relaunch(["--browser", "--wait-ui-exit", "123"])
    assert shell.call_args.args[3] == "--browser --wait-ui-exit 123"


def test_native_engine_failure_falls_back_to_browser(monkeypatch):
    monkeypatch.setattr(appconfig, "load", lambda: {"ui_backend": "pywebview"})
    monkeypatch.setattr(paths, "IS_FROZEN", False)
    monkeypatch.setattr(webview_runtime, "installed", lambda: True)
    monkeypatch.setattr(startup, "log_failure", Mock())
    native = Mock(side_effect=RuntimeError("native failed"))
    browser = Mock()
    monkeypatch.setattr(app, "_load", lambda name: SimpleNamespace(run=native if name == "pywebview" else browser))
    app.run()
    native.assert_called_once()
    browser.assert_called_once()


def test_fatal_gui_exception_opens_native_error_window(monkeypatch):
    monkeypatch.setattr(sys, "argv", ["Chimera.exe"])
    monkeypatch.setattr(paths, "IS_FROZEN", True)
    monkeypatch.setattr(entry, "has_console", lambda: False)
    monkeypatch.setattr(main, "main", Mock(side_effect=OSError("broken engine")))
    show = Mock()
    monkeypatch.setattr(startup, "show_failure", show)
    assert main.launch() == 1
    show.assert_called_once()


def test_startup_log_contains_stack_but_not_secret(monkeypatch, tmp_path):
    monkeypatch.setenv("LOCALAPPDATA", str(tmp_path))
    try:
        raise RuntimeError("private://secret-token")
    except RuntimeError as error:
        logfile = startup.log_failure("engine", error)
    text = logfile.read_text(encoding="utf-8")
    assert "RuntimeError" in text and "test_gui_startup.py" in text
    assert "secret-token" not in text


def test_cancelling_elevation_keeps_the_current_window(monkeypatch):
    from ui.api import Api
    api = Api.__new__(Api)
    api.request_quit = Mock()
    monkeypatch.setattr(elevation, "relaunch", Mock(return_value=False))
    assert api.app_elevate() == {"ok": True, "data": {"started": False}}
    api.request_quit.assert_not_called()


def test_web_without_system_webview2_opens_a_browser_tab(monkeypatch):
    from modules import version
    monkeypatch.setattr(paths, "IS_FROZEN", True)
    monkeypatch.setattr(version, "FLAVOR", "web")
    monkeypatch.setattr(appconfig, "load", lambda: {})
    monkeypatch.setattr(webview_runtime, "installed", lambda: False)
    monkeypatch.setattr(startup, "log_failure", Mock())
    calls = []
    monkeypatch.setattr(app, "_load", lambda name: SimpleNamespace(run=lambda: calls.append(name)))
    app.run()
    assert calls == ["browser"]


@pytest.mark.parametrize("asked", [None, "pyside6", "browser", "pywebview"])
def test_cli_flavor_always_runs_the_background_host(monkeypatch, asked):
    # в варианте cli движков окна нет: любой запрос окна (--tray, --window, старый ui_backend) — фон
    from modules import version
    monkeypatch.setattr(paths, "IS_FROZEN", True)
    monkeypatch.setattr(version, "FLAVOR", "cli")
    monkeypatch.setattr(appconfig, "load", lambda: {"ui_backend": asked} if asked else {})
    calls = []
    monkeypatch.setattr(app, "_load", lambda name: SimpleNamespace(run=lambda: calls.append(name)))
    app.run()
    assert calls == ["headless"]


@pytest.mark.parametrize("argv,frozen,flavor,console,expected", [
    ([], True, "cli", False, True),       # двойной клик по exe варианта cli
    ([], True, "cli", True, False),       # из терминала без аргументов — справка
    (["status"], True, "cli", False, False),
    (["--tray"], True, "cli", False, False),  # автозапуск поднимает фон, не TUI
    ([], True, "qt", False, False),
    ([], False, "cli", False, False),
])
def test_double_click_on_cli_flavor_opens_tui(monkeypatch, argv, frozen, flavor, console, expected):
    from modules import version
    monkeypatch.setattr(sys, "argv", ["Chimera.exe", *argv])
    monkeypatch.setattr(paths, "IS_FROZEN", frozen)
    monkeypatch.setattr(version, "FLAVOR", flavor)
    monkeypatch.setattr(entry, "has_console", lambda: console)
    opened = Mock(return_value=0)
    monkeypatch.setattr(entry, "open_tui_console", opened)
    monkeypatch.setattr("modules.cli.app.main", Mock(return_value=0))
    monkeypatch.setattr(main, "load_config", lambda: {"interface": "ui", "auto_elevate": False})
    from modules import instance
    monkeypatch.setattr(instance, "is_running", lambda: True)
    monkeypatch.setattr(instance, "signal_existing", Mock())
    assert main.main() == 0
    assert opened.called is expected


def test_tui_console_starts_the_same_exe_with_its_own_console(monkeypatch):
    import subprocess
    popen = Mock()
    monkeypatch.setattr(subprocess, "Popen", popen)
    assert entry.open_tui_console() == 0
    args, kwargs = popen.call_args
    assert args[0] == [sys.executable, "tui"]
    assert kwargs["creationflags"] == getattr(subprocess, "CREATE_NEW_CONSOLE", 0)


def test_browser_bind_failure_cleans_api_before_engine_fallback(monkeypatch):
    from modules import control
    from ui import backend_browser
    api = SimpleNamespace(push=None, shutdown=Mock())
    monkeypatch.setattr(backend_browser, "Api", lambda: api)
    monkeypatch.setattr(control, "start_for", Mock())
    monkeypatch.setattr(backend_browser, "ThreadingHTTPServer", Mock(side_effect=OSError("port busy")))
    with pytest.raises(OSError, match="port busy"):
        backend_browser.run()
    api.shutdown.assert_called_once()
