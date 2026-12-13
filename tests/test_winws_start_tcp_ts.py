"""WinwsManager.start — системная настройка TCP timestamps включается только для стратегий
с fooling tcp_ts. Систему не трогаем: subprocess.run/Popen, components.ensure и пути подменены."""

import subprocess

import pytest

from modules.winws import manager

pytestmark = pytest.mark.usefixtures("windows_zapret")

NETSH = ["netsh", "interface", "tcp", "set", "global", "timestamps=enabled"]


class FakeProc:
    returncode = None

    def __init__(self, cmd, **kw):
        self.cmd, self.kw = cmd, kw

    def poll(self):
        return None


@pytest.fixture
def env(tmp_path, monkeypatch):
    strategies = tmp_path / "strategies"
    strategies.mkdir()
    exe = tmp_path / "winws2.exe"
    exe.write_bytes(b"MZ")
    monkeypatch.setattr(manager, "STRATEGIES_DIR", strategies)
    monkeypatch.setattr(manager, "HOSTLISTS_DIR", tmp_path / "hostlists")
    monkeypatch.setattr(manager, "WINWS_EXE", exe)
    monkeypatch.setattr(manager, "WINWS_DIR", tmp_path)
    monkeypatch.setattr(manager, "LOG_PATH", tmp_path / "winws.log")
    monkeypatch.setattr(manager, "STATE_PATH", tmp_path / "winws.json")
    monkeypatch.setattr(manager, "_system_pids", lambda: [])
    monkeypatch.setattr(manager.time, "sleep", lambda s: None)
    ensured = []
    monkeypatch.setattr(manager.components, "ensure", lambda name: ensured.append(name) or False)
    runs, started = [], []
    monkeypatch.setattr(subprocess, "run", lambda cmd, *a, **k: runs.append(cmd) or subprocess.CompletedProcess(cmd, 0))

    def popen(cmd, **kw):
        started.append(FakeProc(cmd, **kw))
        return started[-1]

    monkeypatch.setattr(subprocess, "Popen", popen)
    m = manager.WinwsManager.__new__(manager.WinwsManager)
    import threading
    m._lock = threading.RLock()
    m._proc = m._log = m._current = m._error = None
    m.config = dict(manager.DEFAULTS)
    monkeypatch.setattr(manager.WinwsManager, "state", lambda self: {"current": self._current})
    m.runs, m.started, m.ensured, m.strategies = runs, started, ensured, strategies
    yield m
    m._close_log()


def _strategy(m, name, *lines):
    (m.strategies / f"{name}.txt").write_text("\n".join(lines) + "\n", encoding="utf-8")


def test_tcp_ts_strategy_enables_timestamps_before_start(env):
    _strategy(env, "ts", "--filter-tcp=443", "--lua-desync=fake:blob=tls_google:tcp_ts=-1000")

    state = env.start("ts")

    assert env.runs == [NETSH]
    assert state == {"current": "ts"}
    assert env.ensured == ["winws"]
    assert len(env.started) == 1
    cmd = env.started[0].cmd
    assert cmd[0] == str(manager.WINWS_EXE)
    assert "--lua-desync=fake:blob=tls_google:tcp_ts=-1000" in cmd


def test_strategy_without_tcp_ts_does_not_touch_timestamps(env):
    _strategy(env, "plain", "--filter-tcp=443", "--lua-desync=fake:blob=tls_google:tcp_md5")

    env.start("plain")

    assert env.runs == []
    assert len(env.started) == 1


def test_tcp_ts_must_follow_a_colon(env):
    # подстрока «tcp_ts» без двоеточия перед ней (не параметр десинка) не считается
    _strategy(env, "word", "--filter-tcp=443", "--comment=tcp_ts_is_not_a_param")
    env.start("word")
    assert env.runs == []


def test_failed_netsh_does_not_prevent_start(env, monkeypatch):
    _strategy(env, "ts", "--lua-desync=fake:tcp_ts=-1000")

    def broken(cmd, *a, **k):
        env.runs.append(cmd)
        raise OSError("netsh не найден")

    monkeypatch.setattr(subprocess, "run", broken)

    env.start("ts")

    assert env.runs == [NETSH]
    assert len(env.started) == 1


def test_timestamps_are_enabled_before_winws_is_launched(env, monkeypatch):
    _strategy(env, "ts", "--lua-desync=fake:tcp_ts=-1000")
    order = []
    monkeypatch.setattr(subprocess, "run", lambda cmd, *a, **k: order.append("netsh"))
    monkeypatch.setattr(subprocess, "Popen", lambda cmd, **kw: order.append("winws") or FakeProc(cmd, **kw))
    env.start("ts")
    assert order == ["netsh", "winws"]
