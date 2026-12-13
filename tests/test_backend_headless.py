"""Фон варианта cli: канал управления поднимается, `chimera stop` (request_quit) его гасит."""

import threading
from types import SimpleNamespace
from unittest.mock import Mock

from modules import control, instance
from ui import backend_headless


def test_background_host_serves_commands_until_quit(monkeypatch):
    api = SimpleNamespace(shutdown=Mock())
    monkeypatch.setattr(backend_headless, "Api", lambda: api)
    started = threading.Event()
    monkeypatch.setattr(control, "start_for", lambda a: started.set())
    stopped = Mock()
    monkeypatch.setattr(control, "stop_current", stopped)
    listener = Mock()
    monkeypatch.setattr(instance, "listen", lambda on_signal: listener)

    host = threading.Thread(target=backend_headless._run, daemon=True)
    host.start()
    assert started.wait(5)
    assert host.is_alive()
    api.request_quit()  # так его зовёт канал управления по `chimera stop`
    host.join(5)
    assert not host.is_alive()
    api.shutdown.assert_called_once()
    listener.close.assert_called_once()
    stopped.assert_called_once()


def test_failed_channel_still_shuts_modules_down(monkeypatch):
    api = SimpleNamespace(shutdown=Mock())
    monkeypatch.setattr(backend_headless, "Api", lambda: api)
    monkeypatch.setattr(control, "start_for", Mock(side_effect=OSError("port busy")))
    monkeypatch.setattr(control, "stop_current", Mock())
    try:
        backend_headless.run()
    except OSError:
        pass
    api.shutdown.assert_called_once()
