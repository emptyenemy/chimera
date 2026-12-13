"""Общий conftest: корень репозитория в sys.path, чтобы `import modules...`
работал при запуске `python -m pytest -q` из корня без установки пакета.

Плюс изоляция рантайм-данных (modules/paths.py): DATA_DIR по умолчанию — папка
data/ рядом с репозиторием, а на первом импорте modules/{proxy,winws,hosts,
tgproxy}/manager.py и dns_providers.py вызывается paths.migrate() — одноразовый
перенос СУЩЕСТВУЮЩЕГО modules/*/state.json на новое место. Если это отработает
при обычном импорте в тестах, реальные рабочие файлы уедут из-под приложения.
CHIMERA_DATA уводит DATA_DIR во временную папку, а migrate() на время тестов
глушится совсем — так импорт этих модулей не трогает ничего настоящего."""

import os
import sys
import tempfile
from pathlib import Path
from types import SimpleNamespace

import pytest

ROOT = Path(__file__).resolve().parent.parent
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

os.environ.setdefault("CHIMERA_DATA", tempfile.mkdtemp(prefix="chimera-tests-data-"))
# тесты сверяют русские тексты, а язык системы у того, кто их запускает, может быть любым
os.environ["CHIMERA_LANG"] = "ru"

import modules.paths as _paths  # noqa: E402 - после правки sys.path/CHIMERA_DATA

_paths.migrate = lambda *a, **kw: None


@pytest.fixture(autouse=True)
def isolate_app_config(tmp_path, monkeypatch):
    """Настройки теста не зависят от работающего приложения и не меняют его конфиг."""
    from modules import appconfig
    from modules.cli import pathenv
    from modules.dns_jumper import networkmanager

    monkeypatch.setattr(appconfig, "CONFIG_PATH", tmp_path / "config.json")
    monkeypatch.setenv("XDG_CONFIG_HOME", str(tmp_path / "xdg"))
    monkeypatch.setenv("GSETTINGS_BACKEND", "memory")
    monkeypatch.setattr(pathenv, "_linux_link", lambda: tmp_path / ".local/bin/chimera")

    def refuse_live_networkmanager(*args):
        raise AssertionError(f"Stub NetworkManager in unit tests: {args}")

    monkeypatch.setattr(networkmanager, "nmcli", refuse_live_networkmanager)


@pytest.fixture
def windows_zapret(monkeypatch):
    """Run the mocked WinDivert tests through the Windows backend on either OS."""
    from modules.winws import manager

    monkeypatch.setattr(manager, "sys", SimpleNamespace(platform="win32"))
    monkeypatch.setattr(manager, "ENGINES", {
        "zapret2": ("winws", "winws2.exe"), "zapret1": ("winws1", "winws.exe"),
    })
