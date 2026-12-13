"""Движки winws: zapret2 (winws2.exe) и zapret1 (winws.exe) в WinwsManager.

Выбор движка, список стратегий, сборка аргументов с переводом winws1 -> winws2, переключение
движка при работающей стратегии, запуск на zapret1, поиск и добивание процессов обоих движков,
restore_config / select_strategy / autostart со стратегией только первого движка, проверка
движка в снимках настроек и признаки чтения/записи методов Api.

Систему не трогаем: пути — во временной папке, subprocess.run/Popen, winproc.pids_by_name и
components.* подменены на границе. Перевод (modules/winws/port.py) настоящий."""

import contextlib
import json
import subprocess
import threading
from types import SimpleNamespace

import pytest

from modules import configbackups as cb
from modules.errors import ChimeraError, ChimeraFileNotFoundError, ChimeraValueError
from modules.winws import filters, manager
from ui import api as api_mod

pytestmark = pytest.mark.usefixtures("windows_zapret")

TLS = "tls_clienthello_www_google_com.bin"
Z2_ALT = ["# name: ALT", "# order: 30",
          "--wf-tcp-out=80,443",
          "--lua-init=@{WINWS}/lua/zapret-lib.lua",
          "--blob=tls_google:@{ASSETS}/" + TLS,
          "--filter-tcp=443",
          "--hostlist={LISTS}/list-general.txt",
          "--lua-desync=fake:blob=tls_google"]
Z1_ALT = ["# name: ALT", "# order: 30",
          "--wf-tcp=80,443",
          "--filter-tcp=443",
          "--hostlist={LISTS}/list-general.txt",
          "--dpi-desync=fake",
          "--dpi-desync-fake-tls={ASSETS}/" + TLS,
          "--dpi-desync-fooling=badseq"]
# подходит только winws1: неизвестная для перевода опция
Z1_UNTRANSLATABLE = ["--wf-tcp=80,443", "--filter-tcp=443", "--dpi-desync=fake", "--debug=1"]


class FakeProc:
    """Popen-заглушка: жива, пока её не остановили через terminate/kill."""

    def __init__(self, cmd, **kw):
        self.cmd, self.kw = cmd, kw
        self.returncode = None
        self.terminated = False

    def poll(self):
        return self.returncode

    def terminate(self):
        self.terminated = True
        self.returncode = 0

    kill = terminate

    def wait(self, timeout=None):
        return self.returncode


def _write(path, *lines):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("\n".join(lines) + "\n", encoding="utf-8")


@pytest.fixture
def env(tmp_path, monkeypatch):
    e = SimpleNamespace()
    e.s2 = tmp_path / "strategies"
    e.s1 = e.s2 / "winws1"
    e.user = tmp_path / "data" / "strategies"
    e.assets = e.s2 / "assets"
    e.lists = e.s2 / "hostlists"
    e.w2 = tmp_path / "bin" / "winws"
    e.w1 = tmp_path / "bin" / "winws1"
    e.state = tmp_path / "data" / "winws.json"
    for d in (e.s1, e.assets, e.lists, e.w2, e.w1, e.state.parent):
        d.mkdir(parents=True)
    (e.w2 / "winws2.exe").write_bytes(b"MZ")
    (e.w1 / "winws.exe").write_bytes(b"MZ")
    monkeypatch.setattr(manager, "STRATEGIES_DIR", e.s2)
    monkeypatch.setattr(manager, "WINWS1_STRATEGIES_DIR", e.s1)
    monkeypatch.setattr(manager, "USER_STRATEGIES_DIR", e.user)
    monkeypatch.setattr(manager, "ASSETS_DIR", e.assets)
    monkeypatch.setattr(manager, "HOSTLISTS_DIR", e.lists)
    monkeypatch.setattr(manager, "USER_IPSET_PATH", e.lists / "ipset-user.txt")
    monkeypatch.setattr(manager, "STATE_PATH", e.state)
    monkeypatch.setattr(manager, "LOG_PATH", tmp_path / "winws.log")
    monkeypatch.setattr(manager, "WINWS_DIR", e.w2)
    monkeypatch.setattr(manager, "WINWS_EXE", e.w2 / "winws2.exe")
    monkeypatch.setattr(filters, "IPSET_FILE", e.lists / "ipset-all.txt")
    monkeypatch.setattr(manager.time, "sleep", lambda s: None)
    monkeypatch.setattr(manager.WinwsManager, "_stop_divert", staticmethod(lambda: None))

    dirs = {"winws": e.w2, "winws1": e.w1}
    exes = {"winws": "winws2.exe", "winws1": "winws.exe"}
    monkeypatch.setattr(manager.components, "path", lambda name: dirs[name])
    monkeypatch.setattr(manager.components, "installed",
                        lambda name: {"version": "t"} if (dirs[name] / exes[name]).exists() else None)
    e.ensured = []
    monkeypatch.setattr(manager.components, "ensure", lambda name: e.ensured.append(name) or False)

    # процессы в системе: exe -> список pid
    e.pids = {"winws2.exe": [], "winws.exe": []}
    monkeypatch.setattr(manager.winproc, "pids_by_name", lambda exe: list(e.pids.get(exe, [])))

    e.runs, e.started = [], []

    def run(cmd, *a, **k):
        e.runs.append(cmd)
        return subprocess.CompletedProcess(cmd, 0, "", "")

    def popen(cmd, **kw):
        e.started.append(FakeProc(cmd, **kw))
        return e.started[-1]

    monkeypatch.setattr(subprocess, "run", run)
    monkeypatch.setattr(subprocess, "Popen", popen)

    m = manager.WinwsManager.__new__(manager.WinwsManager)
    m._lock = threading.RLock()
    m._proc = m._log = m._current = m._error = None
    m.config = json.loads(json.dumps(manager.DEFAULTS))
    monkeypatch.setattr(manager.WinwsManager, "state",
                        lambda self: {"engine": self.engine, "current": self._current,
                                      "last_strategy": self.config.get("last_strategy")})
    e.m = m
    yield e
    m._close_log()


def builtin2(env, sid, *lines):
    _write(env.s2 / f"{sid}.txt", *(lines or Z2_ALT))


def builtin1(env, sid, *lines):
    _write(env.s1 / f"{sid}.txt", *(lines or Z1_ALT))


def custom(env, sid, fmt, name, *body):
    _write(env.user / f"{sid}.txt", f"# name: {name}", f"# format: {fmt}", "", *body)


def posix(path):
    return manager._abs_posix(path)


def code_of(excinfo):
    return excinfo.value.code


# --- 1. выбор движка ---------------------------------------------------------------

def test_engine_defaults_to_zapret2(env):
    assert env.m.config["engine"] == "zapret2"
    assert env.m.engine == "zapret2"


@pytest.mark.parametrize("value", ["bogus", "", None, 5, "ZAPRET1", True])
def test_unknown_engine_in_config_falls_back_to_zapret2(env, value):
    env.m.config["engine"] = value
    assert env.m.engine == "zapret2"


@pytest.mark.parametrize("value", [["zapret1"], {"a": 1}])
def test_unhashable_engine_in_config_falls_back_to_zapret2(env, value):
    env.m.config["engine"] = value
    assert env.m.engine == "zapret2"


def test_state_file_with_unknown_engine_is_loaded_as_zapret2(env):
    _write(env.state, json.dumps({"engine": "bogus", "autostart": True}))
    m = env.m
    m.config = m._load()
    assert m.config["autostart"] is True and m.engine == "zapret2"


def test_state_file_remembers_zapret1(env):
    env.m.set_engine("zapret1")
    assert json.loads(env.state.read_text(encoding="utf-8"))["engine"] == "zapret1"
    env.m.config = env.m._load()
    assert env.m.engine == "zapret1"


def test_set_engine_rejects_unknown_value(env):
    with pytest.raises(ChimeraValueError) as e:
        env.m.set_engine("zapret3")
    assert code_of(e) == "err.winws.engine_unknown" and e.value.params == {"p0": "zapret3"}
    assert env.m.engine == "zapret2" and not env.state.exists()


def test_set_engine_to_the_same_engine_changes_nothing(env):
    assert env.m.set_engine("zapret2")["engine"] == "zapret2"
    assert not env.state.exists()


def test_set_engine_without_running_process_only_saves(env, monkeypatch):
    calls = []
    monkeypatch.setattr(env.m, "start", lambda sid: calls.append(("start", sid)))
    monkeypatch.setattr(env.m, "stop", lambda *a, **k: calls.append(("stop",)))
    builtin2(env, "alt")
    env.m.config["last_strategy"] = "alt"

    state = env.m.set_engine("zapret1")

    assert state["engine"] == "zapret1" and calls == []
    saved = json.loads(env.state.read_text(encoding="utf-8"))
    assert saved["engine"] == "zapret1" and saved["last_strategy"] == "alt"
    # и обратно
    env.m.set_engine("zapret2")
    assert env.m.engine == "zapret2" and calls == []


# --- 2. список стратегий -------------------------------------------------------------

def _ids(items):
    return [i["id"] for i in items]


def test_strategies_on_zapret2_are_builtin_then_custom_sorted_by_name(env):
    builtin2(env, "general", "# name: General", "# order: 10", "--wf-tcp-out=80")
    builtin2(env, "alt")
    builtin2(env, "zeta", "# name: Zeta", "--wf-tcp-out=80")  # без order -> 999, после alt
    custom(env, "my-1", "zapret2", "Яблоко", "--wf-tcp-out=80")
    custom(env, "my-2", "zapret1", "banana", "--wf-tcp=80")
    custom(env, "my-3", "zapret2", "Apple", "--wf-tcp-out=80")
    _write(env.user / "foreign.txt", "# name: Foreign", "--wf-tcp-out=80")  # без my- — не наша
    builtin1(env, "only-old")  # winws1-папка на zapret2 не читается

    items = env.m.strategies()

    assert _ids(items) == ["general", "alt", "zeta", "my-3", "my-2", "my-1"]
    builtin = items[:3]
    assert all(i["format"] == "zapret2" and i["custom"] is False and i["runnable"] for i in builtin)
    mine = {i["id"]: i for i in items[3:]}
    assert all(i["custom"] is True and i["order"] == "10000" for i in mine.values())
    assert mine["my-2"]["format"] == "zapret1" and mine["my-2"]["runnable"] is True
    assert mine["my-1"]["format"] == "zapret2" and mine["my-3"]["name"] == "Apple"


def test_strategies_on_zapret1_come_from_winws1_dir(env):
    env.m.config["engine"] = "zapret1"
    builtin2(env, "only-new")
    builtin1(env, "alt")
    builtin1(env, "general", "# name: General", "# order: 10", "--wf-tcp=80")
    custom(env, "my-a", "zapret1", "A one", "--wf-tcp=80")

    items = env.m.strategies()

    assert _ids(items) == ["general", "alt", "my-a"]
    assert items[0]["format"] == "zapret1" and items[0]["custom"] is False
    assert items[2]["format"] == "zapret1" and items[2]["custom"] is True


def test_zapret2_custom_strategy_is_listed_on_zapret1_but_not_runnable(env):
    env.m.config["engine"] = "zapret1"
    custom(env, "my-lua", "zapret2", "Lua one", "--wf-tcp-out=80", "--lua-desync=fake")
    custom(env, "my-plain", "zapret1", "Plain", "--wf-tcp=80")
    custom(env, "my-nofmt", "zapret2", "Nofmt", "--wf-tcp-out=80")
    # шапка без формата считается zapret2
    _write(env.user / "my-nofmt.txt", "# name: Nofmt", "--wf-tcp-out=80")

    by_id = {i["id"]: i for i in env.m.strategies()}

    assert by_id["my-lua"]["runnable"] is False and by_id["my-lua"]["format"] == "zapret2"
    assert by_id["my-nofmt"]["runnable"] is False and by_id["my-nofmt"]["format"] == "zapret2"
    assert by_id["my-plain"]["runnable"] is True
    # на zapret2 те же стратегии все запускаются
    env.m.config["engine"] = "zapret2"
    assert all(i["runnable"] for i in env.m.strategies())


def test_strategies_without_any_directory_are_empty(env, tmp_path, monkeypatch):
    monkeypatch.setattr(manager, "STRATEGIES_DIR", tmp_path / "nope")
    monkeypatch.setattr(manager, "WINWS1_STRATEGIES_DIR", tmp_path / "nope1")
    monkeypatch.setattr(manager, "USER_STRATEGIES_DIR", tmp_path / "nope-user")
    assert env.m.strategies() == []
    env.m.config["engine"] = "zapret1"
    assert env.m.strategies() == []


# --- 3. build_args -------------------------------------------------------------------

def test_builtin_zapret2_strategy_gets_zapret2_paths(env):
    builtin2(env, "alt")

    args = env.m.build_args("alt")

    assert "--lua-desync=fake:blob=tls_google" in args and "--wf-tcp-out=80,443" in args
    assert f"--lua-init=@{posix(env.w2)}/lua/zapret-lib.lua" in args
    assert f"--blob=tls_google:@{posix(env.assets)}/{TLS}" in args
    assert f"--hostlist={posix(env.lists)}/list-general.txt" in args
    assert not any("{" in a for a in args) and not any(a.startswith("#") for a in args)


def test_builtin_zapret1_strategy_runs_as_is_on_zapret1(env):
    env.m.config["engine"] = "zapret1"
    builtin1(env, "alt")

    args = env.m.build_args("alt")

    assert args == ["--wf-tcp=80,443", "--filter-tcp=443",
                    f"--hostlist={posix(env.lists)}/list-general.txt",
                    "--dpi-desync=fake", f"--dpi-desync-fake-tls={posix(env.assets)}/{TLS}",
                    "--dpi-desync-fooling=badseq"]


def test_builtin_is_looked_up_in_the_dir_of_the_engine(env):
    builtin2(env, "only-new")
    builtin1(env, "only-old")
    assert env.m.build_args("only-new")
    with pytest.raises(ChimeraFileNotFoundError) as e:
        env.m.build_args("only-old")
    assert code_of(e) == "err.winws.manager.strategy_was_not_found"
    env.m.config["engine"] = "zapret1"
    assert env.m.build_args("only-old")
    with pytest.raises(ChimeraFileNotFoundError):
        env.m.build_args("only-new")


def test_explicit_engine_argument_beats_the_config(env):
    builtin1(env, "only-old")
    assert env.m.engine == "zapret2"
    assert "--dpi-desync=fake" in env.m.build_args("only-old", "zapret1")


def test_custom_zapret1_strategy_is_translated_for_zapret2(env):
    custom(env, "my-z1", "zapret1", "Z1", *Z1_ALT[2:])

    args = env.m.build_args("my-z1")

    assert "--wf-tcp-out=80,443" in args
    assert any(a.startswith("--lua-desync=") for a in args)
    assert not any(a.startswith(("--dpi-desync", "--wf-tcp=")) for a in args)
    # плейсхолдеры подставлены путями zapret2
    assert f"--lua-init=@{posix(env.w2)}/lua/zapret-lib.lua" in args
    assert f"--blob=tls_google:@{posix(env.assets)}/{TLS}" in args
    assert f"--hostlist={posix(env.lists)}/list-general.txt" in args
    assert not any("{" in a for a in args)


def test_custom_zapret1_strategy_is_not_translated_on_zapret1(env):
    custom(env, "my-z1", "zapret1", "Z1", *Z1_ALT[2:])

    args = env.m.build_args("my-z1", "zapret1")

    assert "--dpi-desync=fake" in args and "--wf-tcp=80,443" in args
    assert not any(a.startswith("--lua") for a in args)
    assert f"--dpi-desync-fake-tls={posix(env.assets)}/{TLS}" in args


def test_translated_strategy_uses_the_winws_dir_of_the_target_engine(env, monkeypatch):
    custom(env, "my-z1", "zapret1", "Z1", *Z1_ALT[2:])
    other = env.w2.parent / "elsewhere"
    other.mkdir()
    monkeypatch.setattr(manager, "WINWS_DIR", other)
    assert f"--lua-init=@{posix(other)}/lua/zapret-lib.lua" in env.m.build_args("my-z1")


def test_custom_zapret2_strategy_is_taken_as_is_on_zapret2(env):
    custom(env, "my-z2", "zapret2", "Z2", *Z2_ALT[2:])
    args = env.m.build_args("my-z2")
    assert "--lua-desync=fake:blob=tls_google" in args
    assert f"--lua-init=@{posix(env.w2)}/lua/zapret-lib.lua" in args


def test_custom_zapret2_strategy_on_zapret1_explains_the_reason(env):
    custom(env, "my-z2", "zapret2", "Z2", *Z2_ALT[2:])
    env.m.config["engine"] = "zapret1"
    with pytest.raises(ChimeraValueError) as e:
        env.m.build_args("my-z2")
    assert code_of(e) == "err.winws.zapret2_strategy_on_zapret1"


def test_zapret2_lines_on_zapret1_raise_the_explaining_error(env):
    with pytest.raises(ChimeraValueError) as e:
        env.m._engine_lines(["--lua-desync=fake"], "zapret2", "zapret1")
    assert code_of(e) == "err.winws.zapret2_strategy_on_zapret1"


def test_untranslatable_zapret1_strategy_fails_on_zapret2_and_works_on_zapret1(env):
    custom(env, "my-bad", "zapret1", "Bad", *Z1_UNTRANSLATABLE)

    with pytest.raises(ChimeraValueError) as e:
        env.m.build_args("my-bad")
    assert code_of(e) == "err.winws.port_failed" and "--debug=1" in e.value.params["p0"]

    env.m.config["engine"] = "zapret1"
    args = env.m.build_args("my-bad")
    assert "--debug=1" in args and "--dpi-desync=fake" in args


def test_build_args_for_missing_or_invalid_strategy(env):
    with pytest.raises(ChimeraFileNotFoundError):
        env.m.build_args("my-missing")
    with pytest.raises(ChimeraFileNotFoundError):
        env.m.build_args("nope")
    for bad in ("../alt", "a b", "", "my-/x"):
        with pytest.raises(ChimeraValueError) as e:
            env.m.build_args(bad)
        assert code_of(e) == "err.winws.manager.invalid_strategy_id"


def test_custom_strategy_with_unknown_format_runs_as_zapret2(env):
    # как и в списке стратегий: неизвестный формат считается winws2
    _write(env.user / "my-weird.txt", "# name: Weird", "# format: zapret9", "", "--wf-tcp-out=80")
    assert env.m.build_args("my-weird") == ["--wf-tcp-out=80"]


# --- 4. переключение движка при работающей стратегии -----------------------------------

def _ours(env, sid):
    env.m._proc = SimpleNamespace(poll=lambda: None)
    env.m._current = sid


@pytest.fixture
def spy(env, monkeypatch):
    calls = []
    monkeypatch.setattr(env.m, "start", lambda sid: calls.append(("start", sid, env.m.engine)) or {})
    monkeypatch.setattr(env.m, "stop", lambda *a, **k: calls.append(("stop",)) or {})
    return calls


def test_running_custom_zapret1_strategy_is_restarted_on_zapret1(env, spy):
    custom(env, "my-z1", "zapret1", "Z1", *Z1_ALT[2:])
    _ours(env, "my-z1")

    env.m.set_engine("zapret1")

    # движок сохранён до запуска: start берёт уже новый
    assert spy == [("start", "my-z1", "zapret1")]


def test_running_custom_zapret2_strategy_is_stopped_when_switching_to_zapret1(env, spy):
    custom(env, "my-z2", "zapret2", "Z2", *Z2_ALT[2:])
    _ours(env, "my-z2")

    state = env.m.set_engine("zapret1")

    assert spy == [("stop",)] and state["engine"] == "zapret1" and state["stopped"] is True
    assert json.loads(env.state.read_text(encoding="utf-8"))["engine"] == "zapret1"


def test_running_custom_zapret2_strategy_is_restarted_when_switching_back(env, spy):
    env.m.config["engine"] = "zapret1"
    custom(env, "my-z2", "zapret2", "Z2", *Z2_ALT[2:])
    _ours(env, "my-z2")
    # zapret1-стратегия работает и на zapret2 — через перевод
    custom(env, "my-z1", "zapret1", "Z1", *Z1_ALT[2:])
    _ours(env, "my-z1")

    env.m.set_engine("zapret2")

    assert spy == [("start", "my-z1", "zapret2")]


def test_running_builtin_is_restarted_only_if_the_new_engine_has_it(env, spy):
    builtin2(env, "both")
    builtin1(env, "both")
    builtin2(env, "only-new")
    _ours(env, "both")
    env.m.set_engine("zapret1")
    assert spy == [("start", "both", "zapret1")]

    spy.clear()
    env.m.config["engine"] = "zapret2"
    _ours(env, "only-new")
    env.m.set_engine("zapret1")
    assert spy == [("stop",)]


def test_foreign_running_winws_is_left_alone_on_engine_switch(env, spy):
    builtin2(env, "alt")
    builtin1(env, "alt")
    env.pids["winws2.exe"] = [111]  # чужой процесс, не наш Popen
    env.m._current = "alt"

    env.m.set_engine("zapret1")

    assert spy == [] and env.m.engine == "zapret1"


def test_switching_engines_restarts_the_real_process_on_the_other_exe(env):
    custom(env, "my-z1", "zapret1", "Z1", *Z1_ALT[2:])
    env.m.start("my-z1")
    first = env.started[0]
    assert first.cmd[0] == str(env.w2 / "winws2.exe")
    assert any(a.startswith("--lua-desync=") for a in first.cmd)

    env.m.set_engine("zapret1")

    assert first.terminated and len(env.started) == 2
    second = env.started[1]
    assert second.cmd[0] == str(env.w1 / "winws.exe") and second.kw["cwd"] == str(env.w1)
    assert "--dpi-desync=fake" in second.cmd and not any(a.startswith("--lua") for a in second.cmd)
    assert env.m._current == "my-z1" and env.m.config["last_strategy"] == "my-z1"


# --- 9. запуск на zapret1 и tcp timestamps -------------------------------------------------

NETSH = ["netsh", "interface", "tcp", "set", "global", "timestamps=enabled"]


def test_start_on_zapret1_uses_winws_exe_of_the_winws1_component(env):
    env.m.config["engine"] = "zapret1"
    builtin1(env, "alt")

    state = env.m.start("alt")

    assert env.ensured == ["winws1"]
    assert len(env.started) == 1
    proc = env.started[0]
    assert proc.cmd[0] == str(env.w1 / "winws.exe") and proc.kw["cwd"] == str(env.w1)
    assert "--dpi-desync=fake" in proc.cmd
    assert state == {"engine": "zapret1", "current": "alt", "last_strategy": "alt"}
    assert json.loads(env.state.read_text(encoding="utf-8"))["last_strategy"] == "alt"
    assert env.runs == []  # fooling=badseq без ts — netsh не нужен


def test_start_on_zapret2_uses_winws2_exe_of_the_winws_component(env):
    builtin2(env, "alt")
    env.m.start("alt")
    assert env.ensured == ["winws"]
    assert env.started[0].cmd[0] == str(env.w2 / "winws2.exe")


def test_start_on_zapret1_without_exe_fails_after_ensure(env):
    (env.w1 / "winws.exe").unlink()
    env.m.config["engine"] = "zapret1"
    builtin1(env, "alt")
    with pytest.raises(ChimeraFileNotFoundError):
        env.m.start("alt")
    assert env.ensured == ["winws1"] and env.started == []


def test_start_on_zapret1_with_fooling_ts_enables_timestamps(env):
    env.m.config["engine"] = "zapret1"
    builtin1(env, "ts", "--wf-tcp=443", "--filter-tcp=443", "--dpi-desync=fake",
             "--dpi-desync-fooling=badseq,ts")
    env.m.start("ts")
    assert env.runs == [NETSH]


def test_start_on_zapret1_with_fooling_badseq_does_not_touch_timestamps(env):
    env.m.config["engine"] = "zapret1"
    builtin1(env, "plain", "--wf-tcp=443", "--filter-tcp=443", "--dpi-desync=fake",
             "--dpi-desync-fooling=badseq")
    env.m.start("plain")
    assert env.runs == []


def test_start_of_zapret2_strategy_on_zapret1_is_refused(env):
    env.m.config["engine"] = "zapret1"
    custom(env, "my-z2", "zapret2", "Z2", *Z2_ALT[2:])
    with pytest.raises(ChimeraError):
        env.m.start("my-z2")
    assert env.started == []


@pytest.mark.parametrize("args, expected", [
    (["--lua-desync=fake:blob=x:tcp_ts=-1000"], True),
    (["--lua-desync=fake:tcp_ts"], True),
    (["--dpi-desync-fooling=badseq,ts"], True),
    (["--dpi-desync-fooling=ts"], True),
    (["--dpi-desync-fooling=ts,md5sig"], True),
    (["--dpi-desync-fooling=badseq"], False),
    (["--dpi-desync-fooling=md5sig,badseq"], False),
    (["--dpi-desync-fooling=tsx"], False),
    (["--comment=ts"], False),
    (["--lua-desync=fake:blob=x:tcp_md5"], False),
    (["--filter-tcp=443", "--dpi-desync=fake"], False),
    ([], False),
])
def test_uses_tcp_ts(args, expected):
    assert manager._uses_tcp_ts(args) is expected


# --- 10. процессы обоих движков -----------------------------------------------------------

def test_system_pids_sum_both_exes(env):
    env.pids = {"winws2.exe": [10, 11], "winws.exe": [20]}
    assert manager._system_pids() == [10, 11, 20]


def test_system_pids_empty_and_single_engine(env):
    assert manager._system_pids() == []
    env.pids["winws.exe"] = [5]
    assert manager._system_pids() == [5]
    assert env.m.running is True  # чужой winws.exe первого zapret тоже считается


def test_system_pids_survives_an_error_for_one_exe(env, monkeypatch):
    def pids(exe):
        if exe == "winws2.exe":
            raise OSError("snapshot failed")
        return [7]

    monkeypatch.setattr(manager.winproc, "pids_by_name", pids)
    assert manager._system_pids() == [7]


def test_kill_leftovers_kills_both_exes_and_waits(env, monkeypatch):
    env.pids = {"winws2.exe": [10], "winws.exe": [20]}
    killed = []

    def run(cmd, *a, **k):
        killed.append(cmd)
        env.pids = {"winws2.exe": [], "winws.exe": []}  # процессы умерли
        return subprocess.CompletedProcess(cmd, 0, "", "")

    monkeypatch.setattr(subprocess, "run", run)

    manager.WinwsManager._kill_leftovers()

    assert killed == [["taskkill", "/F", "/T", "/IM", "winws2.exe"],
                      ["taskkill", "/F", "/T", "/IM", "winws.exe"]]


def test_kill_leftovers_does_nothing_without_processes(env):
    manager.WinwsManager._kill_leftovers()
    assert env.runs == []


def test_kill_leftovers_gives_up_waiting_for_a_stubborn_process(env, monkeypatch):
    env.pids["winws.exe"] = [20]
    sleeps = []
    monkeypatch.setattr(manager.time, "sleep", lambda s: sleeps.append(s))

    manager.WinwsManager._kill_leftovers()

    assert [c[-1] for c in env.runs] == ["winws2.exe", "winws.exe"]
    assert len(sleeps) == 20


def test_kill_leftovers_ignores_taskkill_failure(env, monkeypatch):
    env.pids["winws.exe"] = [20]

    def broken(cmd, *a, **k):
        env.runs.append(cmd)
        raise OSError("taskkill не найден")

    monkeypatch.setattr(subprocess, "run", broken)
    manager.WinwsManager._kill_leftovers()
    assert len(env.runs) == 2


def test_stop_kills_a_foreign_winws1_process(env, monkeypatch):
    env.pids["winws.exe"] = [20]

    def killer(cmd, *a, **k):
        env.runs.append(cmd)
        env.pids["winws.exe"] = []
        return subprocess.CompletedProcess(cmd, 0, "", "")

    monkeypatch.setattr(subprocess, "run", killer)
    env.m.stop()
    assert ["taskkill", "/F", "/T", "/IM", "winws.exe"] in env.runs


# --- 11. стратегия, которая есть не на всех движках -----------------------------------------

def test_strategy_exists_on_any_engine(env):
    builtin1(env, "only-old")
    builtin2(env, "only-new")
    custom(env, "my-z2", "zapret2", "Z2", *Z2_ALT[2:])
    custom(env, "my-z1", "zapret1", "Z1", *Z1_ALT[2:])
    _write(env.user / "my-weird.txt", "# format: zapret9", "", "--wf-tcp-out=80")

    m = env.m
    assert m.strategy_exists("only-old") is True    # есть только в winws1/
    assert m.strategy_exists("only-new") is True
    assert m.strategy_exists("my-z2") is True and m.strategy_exists("my-z1") is True
    assert m.strategy_exists("my-weird") is True
    assert m.strategy_exists("missing") is False
    assert m.strategy_exists("my-missing") is False
    for bad in ("../x", "", "a b"):
        assert m.strategy_exists(bad) is False


def test_select_strategy_accepts_strategy_of_the_other_engine(env):
    builtin1(env, "only-old")
    state = env.m.select_strategy("only-old")
    assert state["last_strategy"] == "only-old"
    assert json.loads(env.state.read_text(encoding="utf-8"))["last_strategy"] == "only-old"
    with pytest.raises(ChimeraFileNotFoundError) as e:
        env.m.select_strategy("missing")
    assert code_of(e) == "err.winws.manager.no_strategy" and e.value.params == {"p0": "missing"}


def test_restore_config_accepts_strategy_and_engine_of_zapret1(env, monkeypatch):
    builtin1(env, "only-old")
    monkeypatch.setattr(env.m, "refresh_user_lists", lambda: None)

    state = env.m.restore_config({"last_strategy": "only-old", "autostart": False, "lists": [],
                                  "engine": "zapret1"})

    assert state["engine"] == "zapret1" and state["last_strategy"] == "only-old"
    assert json.loads(env.state.read_text(encoding="utf-8"))["engine"] == "zapret1"


def test_restore_config_refuses_missing_strategy_and_bad_engine(env, monkeypatch):
    monkeypatch.setattr(env.m, "refresh_user_lists", lambda: None)
    with pytest.raises(ChimeraFileNotFoundError) as e:
        env.m.restore_config({"last_strategy": "missing", "engine": "zapret1"})
    assert code_of(e) == "err.winws.manager.no_strategy"
    with pytest.raises(ChimeraValueError) as e:
        env.m.restore_config({"last_strategy": None, "engine": "zapret3"})
    assert code_of(e) == "err.backup.invalid"
    assert not env.state.exists()


def test_autostart_starts_strategy_that_exists_only_on_zapret1(env, monkeypatch):
    builtin1(env, "only-old")
    started = []
    monkeypatch.setattr(env.m, "start", lambda sid: started.append(sid) or {"running": True})
    env.m.config.update(autostart=True, last_strategy="only-old", engine="zapret1")

    assert env.m.autostart() == {"running": True} and started == ["only-old"]


def test_autostart_skips_deleted_or_disabled(env, monkeypatch):
    started = []
    monkeypatch.setattr(env.m, "start", lambda sid: started.append(sid))
    env.m.config.update(autostart=True, last_strategy="gone")
    assert env.m.autostart() is None
    builtin2(env, "alt")
    env.m.config.update(autostart=False, last_strategy="alt")
    assert env.m.autostart() is None and started == []


# --- 12. движок в снимках настроек -----------------------------------------------------------

def test_backup_snapshot_with_unknown_engine_is_invalid():
    with pytest.raises(ChimeraValueError) as e:
        cb.normalize("winws", {**manager.DEFAULTS, "engine": "zapret3"})
    assert e.value.code == "err.backup.invalid"


@pytest.mark.parametrize("value", [None, 2, "", ["zapret1"], {"a": 1}])
def test_backup_snapshot_with_non_string_engine_is_invalid(value):
    with pytest.raises(ChimeraValueError) as e:
        cb.normalize("winws", {**manager.DEFAULTS, "engine": value})
    assert e.value.code == "err.backup.invalid"


def test_backup_snapshot_keeps_zapret1_engine():
    clean = cb.normalize("winws", {**manager.DEFAULTS, "engine": "zapret1", "last_strategy": "alt"})
    assert clean["engine"] == "zapret1" and clean["last_strategy"] == "alt"


def test_backup_snapshot_without_engine_gets_the_default():
    raw = {k: v for k, v in manager.DEFAULTS.items() if k != "engine"}
    assert cb.normalize("winws", raw)["engine"] == "zapret2"


# --- 13. признаки чтения/записи методов Api ---------------------------------------------------------

@pytest.mark.parametrize("method", ["winws_strategy_get", "winws_strategy_import", "winws_strategy_check",
                                    "winws_state"])
def test_strategy_read_methods_are_reads(method):
    assert api_mod.Api.is_read(method) is True


@pytest.mark.parametrize("method", ["winws_set_engine", "winws_strategy_save", "winws_strategy_delete",
                                    "winws_start"])
def test_engine_and_strategy_changes_are_writes(method):
    assert api_mod.Api.is_read(method) is False


# --- Api: winws_set_engine ---------------------------------------------------------------------

@pytest.fixture
def api(env, monkeypatch):
    a = api_mod.Api.__new__(api_mod.Api)
    a.winws = env.m
    monkeypatch.setattr(api_mod.Api, "_trial_guard", lambda self, name: None)
    monkeypatch.setattr(api_mod.Api, "_backup_owner", lambda self, name, *args: None)
    monkeypatch.setattr(api_mod.configbackups, "automatic", lambda fn: contextlib.nullcontext())
    monkeypatch.setattr(api_mod, "is_admin", lambda: True)
    return a


def test_api_set_engine_switches_and_reports_state(api, env):
    result = api.winws_set_engine("zapret1")
    assert result["ok"] is True
    data = result["data"]
    assert data["engine"] == "zapret1" and data["stopped"] is False
    # список стратегий нового движка приходит сразу, без ожидания хаба
    assert data["strategies"] == env.m.strategies()
    assert env.m.engine == "zapret1"


def test_api_set_engine_reports_unknown_engine_with_code(api, env):
    result = api.winws_set_engine("zapret3")
    assert result["ok"] is False and result["code"] == "err.winws.engine_unknown"
    assert result["params"] == {"p0": "zapret3"} and env.m.engine == "zapret2"


def test_api_set_engine_needs_admin_only_while_winws_is_running(api, env, monkeypatch):
    monkeypatch.setattr(api_mod, "is_admin", lambda: False)
    assert api.winws_set_engine("zapret1")["ok"] is True  # ничего не запущено — права не нужны
    env.pids["winws.exe"] = [5]
    result = api.winws_set_engine("zapret2")
    assert result["ok"] is False and result["code"] == "err.admin.winws"
    assert env.m.engine == "zapret1"
