"""Свои стратегии winws: data/strategies/my-*.txt — создание, чтение, удаление, импорт .bat,
проверка движком (--dry-run) и обёртки Api.

Систему не трогаем: пути — во временной папке, subprocess.run и components.* подменены на
границе. Перевод winws1 -> winws2 (modules/winws/port.py) настоящий."""

import contextlib
import json
import os
import subprocess
import threading
from types import SimpleNamespace

import pytest

from modules.errors import ChimeraFileNotFoundError, ChimeraRuntimeError, ChimeraValueError
from modules.winws import filters, manager
from ui import api as api_mod

pytestmark = pytest.mark.usefixtures("windows_zapret")

TLS = "tls_clienthello_www_google_com.bin"
Z2_TEXT = "\n".join(["--wf-tcp-out=80,443",
                     "--lua-init=@{WINWS}/lua/zapret-lib.lua",
                     "--blob=tls_google:@{ASSETS}/" + TLS,
                     "--filter-tcp=443",
                     "--hostlist={LISTS}/list-general.txt",
                     "--lua-desync=fake:blob=tls_google"]) + "\n"
Z1_TEXT = "\n".join(["--wf-tcp=80,443",
                     "--filter-tcp=443",
                     "--hostlist={LISTS}/list-general.txt",
                     "--dpi-desync=fake",
                     "--dpi-desync-fake-tls={ASSETS}/" + TLS,
                     "--dpi-desync-fooling=badseq"]) + "\n"
Z1_UNTRANSLATABLE = "--wf-tcp=80,443\n--filter-tcp=443\n--dpi-desync=fake\n--debug=1\n"

BAT = """@echo off
chcp 65001 > nul
cd /d "%~dp0"
set "BIN=%~dp0bin\\"
set "LISTS=%~dp0lists\\"
start "zapret: general" /min "%BIN%winws.exe" --wf-tcp=80,443 --wf-udp=443 ^
--filter-tcp=443 --hostlist="%LISTS%list-general.txt" ^
--dpi-desync=fake --dpi-desync-fake-tls="%BIN%""" + TLS + """" --dpi-desync-fooling=badseq --new ^
--filter-udp=443 --dpi-desync=fake
"""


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
    monkeypatch.setattr(manager, "STRATEGIES_DIR", e.s2)
    monkeypatch.setattr(manager, "WINWS1_STRATEGIES_DIR", e.s1)
    monkeypatch.setattr(manager, "USER_STRATEGIES_DIR", e.user)
    monkeypatch.setattr(manager, "ASSETS_DIR", e.assets)
    monkeypatch.setattr(manager, "HOSTLISTS_DIR", e.lists)
    monkeypatch.setattr(manager, "USER_IPSET_PATH", e.lists / "ipset-user.txt")
    monkeypatch.setattr(manager, "STATE_PATH", e.state)
    monkeypatch.setattr(manager, "LOG_PATH", tmp_path / "winws.log")
    monkeypatch.setattr(manager, "WINWS_DIR", e.w2)
    monkeypatch.setattr(filters, "IPSET_FILE", e.lists / "ipset-all.txt")
    dirs = {"winws": e.w2, "winws1": e.w1}
    monkeypatch.setattr(manager.components, "path", lambda name: dirs[name])
    e.ensured = []
    monkeypatch.setattr(manager.components, "ensure", lambda name: e.ensured.append(name) or False)

    # --dry-run: ответ движка настраивает тест
    e.runs = []
    e.reply = subprocess.CompletedProcess([], 0, "", "")

    def run(cmd, *a, **k):
        e.runs.append((cmd, k))
        if isinstance(e.reply, BaseException):
            raise e.reply
        return e.reply

    monkeypatch.setattr(subprocess, "run", run)

    m = manager.WinwsManager.__new__(manager.WinwsManager)
    m._lock = threading.RLock()
    m._proc = m._log = m._current = m._error = None
    m.config = json.loads(json.dumps(manager.DEFAULTS))
    monkeypatch.setattr(manager.WinwsManager, "state",
                        lambda self: {"engine": self.engine, "current": self._current,
                                      "last_strategy": self.config.get("last_strategy")})
    e.m = m
    return e


def _write(path, *lines):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("\n".join(lines) + "\n", encoding="utf-8")


def saved(env, sid):
    """Файл свой стратегии; перевод строк платформы (CRLF на Windows) приведён к \\n."""
    return (env.user / f"{sid}.txt").read_bytes().decode("utf-8").replace("\r\n", "\n")


def posix(path):
    return manager._abs_posix(path)


# --- 5. strategy_save --------------------------------------------------------------------------

def test_save_creates_my_strategy_with_header_and_body(env):
    result = env.m.strategy_save(None, "My ALT", "Моё описание", "zapret2", Z2_TEXT)

    assert result["id"] == "my-my-alt"
    assert saved(env, "my-my-alt") == ("# name: My ALT\n# desc: Моё описание\n# format: zapret2\n\n"
                                       + Z2_TEXT)
    assert result["name"] == "My ALT" and result["desc"] == "Моё описание"
    assert result["format"] == "zapret2" and result["custom"] is True and result["warning"] is None
    assert result["text"] == Z2_TEXT


def test_save_without_description_skips_the_desc_line(env):
    env.m.strategy_save(None, "Plain", "  ", "zapret2", Z2_TEXT)
    assert saved(env, "my-plain").startswith("# name: Plain\n# format: zapret2\n\n--wf-tcp-out")


def test_save_normalises_name_and_description_whitespace(env):
    result = env.m.strategy_save(None, "  My    ALT \n", " a\n b\t c ", "zapret2", Z2_TEXT)
    assert result["name"] == "My ALT" and result["desc"] == "a b c"
    assert saved(env, result["id"]).startswith("# name: My ALT\n# desc: a b c\n")


def test_save_id_collision_gets_a_numeric_suffix(env):
    ids = [env.m.strategy_save(None, "My ALT", "", "zapret2", Z2_TEXT)["id"] for _ in range(3)]
    assert ids == ["my-my-alt", "my-my-alt-2", "my-my-alt-3"]
    assert {p.name for p in env.user.iterdir()} == {f"{i}.txt" for i in ids}


@pytest.mark.parametrize("name, expected", [
    ("Alt (v2)!", "my-alt-v2"),
    ("Привет", "my-strategy"),            # в имени нет латиницы — запасной слаг
    ("___", "my-strategy"),
    ("A" * 60, "my-" + "a" * 32),         # слаг короче 32 знаков
    ("UPPER Case", "my-upper-case"),
])
def test_save_id_is_built_from_the_name(env, name, expected):
    assert env.m.strategy_save(None, name, "", "zapret2", Z2_TEXT)["id"] == expected


def test_save_keeps_body_comments_blank_lines_and_strips_trailing_spaces(env):
    text = "# первая строка комментария\r\n--wf-tcp-out=80   \r\n\r\n--filter-tcp=443\t\r\n# хвост\r\n\r\n\r\n"
    env.m.strategy_save(None, "Body", "", "zapret2", text)

    body = saved(env, "my-body").split("\n\n", 1)[1]
    assert body == "# первая строка комментария\n--wf-tcp-out=80\n\n--filter-tcp=443\n# хвост\n"
    assert "\r" not in env.m.strategy_get("my-body")["text"]


def test_save_rewrites_own_strategy_by_id(env):
    first = env.m.strategy_save(None, "Old name", "old", "zapret2", Z2_TEXT)["id"]

    result = env.m.strategy_save(first, "New name", "", "zapret1", Z1_TEXT)

    assert result["id"] == first and result["name"] == "New name" and result["format"] == "zapret1"
    assert [p.name for p in env.user.iterdir()] == [f"{first}.txt"]
    assert saved(env, first) == "# name: New name\n# format: zapret1\n\n" + Z1_TEXT


def test_save_with_a_fresh_my_id_creates_that_file(env):
    result = env.m.strategy_save("my-chosen-id", "Chosen", "", "zapret2", Z2_TEXT)
    assert result["id"] == "my-chosen-id" and (env.user / "my-chosen-id.txt").exists()


def test_save_refuses_builtin_id(env):
    _write(env.s2 / "alt.txt", "--wf-tcp-out=80")
    with pytest.raises(ChimeraValueError) as e:
        env.m.strategy_save("alt", "Hack", "", "zapret2", Z2_TEXT)
    assert e.value.code == "err.winws.strategy_builtin"
    assert not env.user.exists() and (env.s2 / "alt.txt").read_text(encoding="utf-8") == "--wf-tcp-out=80\n"


def test_save_refuses_unsafe_id_without_writing(env, tmp_path):
    with pytest.raises(ChimeraValueError) as e:
        env.m.strategy_save("my-../../evil", "Evil", "", "zapret2", Z2_TEXT)
    assert e.value.code == "err.winws.manager.invalid_strategy_id"
    assert not list(tmp_path.rglob("*evil*"))


@pytest.mark.parametrize("name", ["", "   ", "\n\t", None])
def test_save_refuses_empty_name(env, name):
    with pytest.raises(ChimeraValueError) as e:
        env.m.strategy_save(None, name, "", "zapret2", Z2_TEXT)
    assert e.value.code == "err.winws.strategy_name_empty"
    assert not env.user.exists()


@pytest.mark.parametrize("text", ["", "   \n\n", "# только комментарий\n# ещё\n"])
def test_save_refuses_empty_body(env, text):
    with pytest.raises(ChimeraValueError) as e:
        env.m.strategy_save(None, "Empty", "", "zapret2", text)
    assert e.value.code == "err.winws.strategy_empty"
    assert not env.user.exists()


def test_save_with_null_text_is_reported_as_empty(env):
    with pytest.raises(ChimeraValueError) as e:
        env.m.strategy_save(None, "Empty", "", "zapret2", None)
    assert e.value.code == "err.winws.strategy_empty"


def test_save_refuses_a_line_without_dashes(env):
    with pytest.raises(ChimeraValueError) as e:
        env.m.strategy_save(None, "Bad", "", "zapret2", "--wf-tcp-out=80\n  dpi-desync=fake  \n--new\n")
    assert e.value.code == "err.winws.strategy_bad_line" and e.value.params == {"p0": "dpi-desync=fake"}
    assert not env.user.exists()


def test_save_refuses_unknown_format(env):
    with pytest.raises(ChimeraValueError) as e:
        env.m.strategy_save(None, "Fmt", "", "zapret3", Z2_TEXT)
    assert e.value.code == "err.winws.engine_unknown" and e.value.params == {"p0": "zapret3"}
    assert not env.user.exists()


def test_save_zapret1_with_untranslatable_body_is_saved_with_a_warning(env):
    result = env.m.strategy_save(None, "Old only", "", "zapret1", Z1_UNTRANSLATABLE)

    assert result["id"] == "my-old-only" and result["format"] == "zapret1"
    assert result["warning"] and "--debug=1" in result["warning"]
    assert "--debug=1" in saved(env, "my-old-only")
    # на zapret2 такую не собрать, на zapret1 — собирается
    with pytest.raises(ChimeraValueError):
        env.m.build_args("my-old-only")
    assert "--debug=1" in env.m.build_args("my-old-only", "zapret1")


def test_save_zapret1_with_translatable_body_has_no_warning(env):
    assert env.m.strategy_save(None, "Fine", "", "zapret1", Z1_TEXT)["warning"] is None


def test_save_zapret2_never_warns_even_for_odd_content(env):
    # проверки перевода к формату zapret2 не относятся
    assert env.m.strategy_save(None, "Z2", "", "zapret2", "--debug=1\n")["warning"] is None


def test_save_zapret2_on_zapret1_engine_is_editable(env):
    # на zapret1 такую стратегию не запустить, но открыть и поправить можно
    env.m.config["engine"] = "zapret1"
    result = env.m.strategy_save(None, "Lua", "d", "zapret2", Z2_TEXT)
    assert result["id"] == "my-lua" and result["format"] == "zapret2" and result["warning"] is None
    assert env.m.strategy_get("my-lua")["text"] == Z2_TEXT


def test_save_zapret1_on_zapret2_engine_reads_back_as_zapret1(env):
    result = env.m.strategy_save(None, "Old", "", "zapret1", Z1_TEXT)
    assert result["format"] == "zapret1" and result["text"] == Z1_TEXT


def test_save_meta_lines_inside_the_text_do_not_override_the_header(env):
    text = "# name: Evil\n# format: zapret1\n" + Z2_TEXT
    result = env.m.strategy_save(None, "Mine", "", "zapret2", text)
    assert env.m._parse_meta(env.user / f"{result['id']}.txt")["name"] == "Mine"
    assert env.m.strategies()[0]["format"] == "zapret2"


# --- strategy_get --------------------------------------------------------------------------------

def test_get_returns_text_without_the_header(env):
    sid = env.m.strategy_save(None, "Round trip", "desc", "zapret2", "\n\n# заметка\n" + Z2_TEXT)["id"]

    got = env.m.strategy_get(sid)

    assert got == {"id": sid, "name": "Round trip", "desc": "desc", "format": "zapret2",
                   "custom": True, "text": "# заметка\n" + Z2_TEXT}
    assert "# name" not in got["text"] and "# format" not in got["text"]


def test_get_then_save_is_stable(env):
    sid = env.m.strategy_save(None, "Stable", "d", "zapret2", Z2_TEXT)["id"]
    before = saved(env, sid)
    got = env.m.strategy_get(sid)
    env.m.strategy_save(sid, got["name"], got["desc"], got["format"], got["text"])
    assert saved(env, sid) == before


def test_get_builtin_is_in_the_format_of_the_current_engine(env):
    _write(env.s2 / "alt.txt", "# name: ALT", "# desc: описание", "# source: Flowseal", "# order: 30",
           "", "# пояснение", "--wf-tcp-out=80")
    _write(env.s1 / "alt.txt", "# name: ALT", "", "--wf-tcp=80")

    got = env.m.strategy_get("alt")
    assert got == {"id": "alt", "name": "ALT", "desc": "описание", "format": "zapret2", "custom": False,
                   "text": "# пояснение\n--wf-tcp-out=80\n"}

    env.m.config["engine"] = "zapret1"
    got = env.m.strategy_get("alt")
    assert got["format"] == "zapret1" and got["custom"] is False and got["text"] == "--wf-tcp=80\n"


def test_get_unknown_strategy(env):
    with pytest.raises(ChimeraFileNotFoundError) as e:
        env.m.strategy_get("my-nope")
    assert e.value.code == "err.winws.manager.strategy_was_not_found"
    with pytest.raises(ChimeraValueError):
        env.m.strategy_get("../x")


# --- 6. strategy_delete -------------------------------------------------------------------------------

def test_delete_removes_file_and_clears_selection(env):
    sid = env.m.strategy_save(None, "Doomed", "", "zapret2", Z2_TEXT)["id"]
    env.m.config["last_strategy"] = sid

    state = env.m.strategy_delete(sid)

    assert not (env.user / f"{sid}.txt").exists()
    assert state["last_strategy"] is None
    assert json.loads(env.state.read_text(encoding="utf-8"))["last_strategy"] is None
    assert env.m.strategy_exists(sid) is False


def test_delete_keeps_the_selection_of_another_strategy(env):
    doomed = env.m.strategy_save(None, "Doomed", "", "zapret2", Z2_TEXT)["id"]
    env.m.config["last_strategy"] = "alt"
    env.m.strategy_delete(doomed)
    assert env.m.config["last_strategy"] == "alt" and not env.state.exists()


def test_delete_does_not_stop_a_running_winws(env, monkeypatch):
    sid = env.m.strategy_save(None, "Doomed", "", "zapret2", Z2_TEXT)["id"]
    stopped = []
    monkeypatch.setattr(env.m, "stop", lambda *a, **k: stopped.append(1))
    env.m._proc = SimpleNamespace(poll=lambda: None)
    env.m._current = sid
    env.m.strategy_delete(sid)
    assert stopped == [] and env.m._current == sid


def test_delete_refuses_builtin(env):
    _write(env.s2 / "alt.txt", "--wf-tcp-out=80")
    env.m.config["last_strategy"] = "alt"
    with pytest.raises(ChimeraValueError) as e:
        env.m.strategy_delete("alt")
    assert e.value.code == "err.winws.strategy_builtin"
    assert (env.s2 / "alt.txt").exists() and env.m.config["last_strategy"] == "alt"


def test_delete_missing_or_invalid(env):
    with pytest.raises(ChimeraFileNotFoundError) as e:
        env.m.strategy_delete("my-nope")
    assert e.value.code == "err.winws.manager.strategy_was_not_found"
    with pytest.raises(ChimeraValueError) as e:
        env.m.strategy_delete("my-../x")
    assert e.value.code == "err.winws.manager.invalid_strategy_id"


# --- 7. strategy_import ----------------------------------------------------------------------------------

def test_import_bat_gives_zapret1_lines_with_placeholders(env):
    result = env.m.strategy_import(BAT)

    assert result["format"] == "zapret1"
    lines = result["text"].splitlines()
    assert lines == ["--wf-tcp=80,443", "--wf-udp=443", "--filter-tcp=443",
                     "--hostlist={LISTS}/list-general.txt", "--dpi-desync=fake",
                     "--dpi-desync-fake-tls={ASSETS}/" + TLS, "--dpi-desync-fooling=badseq", "--new",
                     "--filter-udp=443", "--dpi-desync=fake"]
    assert result["text"].endswith("\n") and "^" not in result["text"] and "%" not in result["text"]


def test_import_bare_arguments_without_winws_exe(env):
    result = env.m.strategy_import("--wf-tcp=80 ^\n--filter-tcp=80 --dpi-desync=fake\n")
    assert result == {"format": "zapret1", "text": "--wf-tcp=80\n--filter-tcp=80\n--dpi-desync=fake\n"}


def test_import_works_on_the_class_without_instance():
    assert manager.WinwsManager.strategy_import("--wf-tcp=80 --filter-tcp=80")["format"] == "zapret1"


def test_import_unknown_batch_variable_fails(env):
    with pytest.raises(ChimeraValueError) as e:
        env.m.strategy_import('winws.exe --wf-tcp=80 --hostlist="%UNKNOWN%x.txt" --dpi-desync=fake')
    assert e.value.code == "err.winws.port_failed" and "%UNKNOWN%" in e.value.params["p0"]


def test_import_bare_unknown_variable_fails(env):
    with pytest.raises(ChimeraValueError) as e:
        env.m.strategy_import("--wf-tcp=80 %UNKNOWN%")
    assert e.value.code == "err.winws.port_failed"


@pytest.mark.parametrize("text", ["", None, "   \n", "@echo off\nwinws.exe\n"])
def test_import_without_arguments_fails(env, text):
    with pytest.raises(ChimeraValueError) as e:
        env.m.strategy_import(text)
    assert e.value.code == "err.winws.port_failed"


def test_imported_text_can_be_saved_and_runs_on_both_engines(env):
    imported = env.m.strategy_import(BAT)

    saved_ = env.m.strategy_save(None, "From bat", "", imported["format"], imported["text"])

    assert saved_["warning"] is None
    on2 = env.m.build_args(saved_["id"])
    assert any(a.startswith("--lua-desync=") for a in on2) and "--wf-tcp-out=80,443" in on2
    on1 = env.m.build_args(saved_["id"], "zapret1")
    assert f"--hostlist={posix(env.lists)}/list-general.txt" in on1
    assert f"--dpi-desync-fake-tls={posix(env.assets)}/{TLS}" in on1


# --- 8. strategy_check -----------------------------------------------------------------------------------

def _expected_args(env, text, fmt, engine):
    lines = [ln.strip() for ln in text.splitlines() if ln.strip() and not ln.strip().startswith("#")]
    return env.m._finalize(env.m._engine_lines(lines, fmt, engine), engine)


def test_check_runs_dry_run_of_the_engine_exe(env):
    env.reply = subprocess.CompletedProcess([], 0, "winws2: ok\n", "")

    result = env.m.strategy_check(Z2_TEXT, "zapret2")

    assert result == {"ok": True, "engine": "zapret2", "message": "winws2: ok", "translated": False}
    assert env.ensured == ["winws"]
    [(cmd, kw)] = env.runs
    exe = env.w2 / "winws2.exe"
    assert cmd[:2] == [str(exe), "--dry-run"]
    assert cmd[2:] == _expected_args(env, Z2_TEXT, "zapret2", "zapret2")
    assert kw["env"]["__COMPAT_LAYER"] == "RunAsInvoker"
    assert kw["env"] == {**os.environ, "__COMPAT_LAYER": "RunAsInvoker"}
    assert kw["cwd"] == str(env.w2) and kw["timeout"] == 30
    assert kw["capture_output"] is True and kw["creationflags"] == getattr(subprocess, "CREATE_NO_WINDOW", 0)
    assert kw["encoding"] == "utf-8" and kw["errors"] == "replace"


def test_check_with_failing_exit_code_reports_diagnostic_lines(env):
    env.reply = subprocess.CompletedProcess([], 1, "usage: winws2 ...\nWinws2: unknown option --foo\n  \n",
                                            "winws: another line\nsome noise\n")

    result = env.m.strategy_check(Z2_TEXT, "zapret2")

    assert result["ok"] is False
    assert result["message"] == "Winws2: unknown option --foo | winws: another line"


def test_check_without_diagnostics_shows_the_last_three_lines(env):
    env.reply = subprocess.CompletedProcess([], 2, "one\ntwo\n", "three\nfour\n")
    result = env.m.strategy_check(Z2_TEXT, "zapret2")
    assert result["ok"] is False and result["message"] == "two | three | four"


def test_check_with_silent_exe(env):
    result = env.m.strategy_check(Z2_TEXT, "zapret2")
    assert result["ok"] is True and result["message"] == ""


def test_check_zapret1_text_on_zapret2_is_translated(env):
    result = env.m.strategy_check(Z1_TEXT, "zapret1")  # движок по умолчанию — zapret2

    assert result["translated"] is True and result["engine"] == "zapret2"
    assert env.ensured == ["winws"]
    cmd = env.runs[0][0]
    assert cmd[0] == str(env.w2 / "winws2.exe") and "--wf-tcp-out=80,443" in cmd
    assert any(a.startswith("--lua-desync=") for a in cmd) and not any("{" in a for a in cmd)


def test_check_on_explicit_engine_zapret1_uses_winws_exe_and_native_args(env):
    result = env.m.strategy_check(Z1_TEXT, "zapret1", "zapret1")

    assert result["translated"] is False and result["engine"] == "zapret1"
    assert env.ensured == ["winws1"]
    [(cmd, kw)] = env.runs
    assert cmd[:2] == [str(env.w1 / "winws.exe"), "--dry-run"]
    assert cmd[2:] == _expected_args(env, Z1_TEXT, "zapret1", "zapret1")
    assert kw["cwd"] == str(env.w1)
    assert env.m.engine == "zapret2"  # конфиг не тронут


def test_check_uses_the_configured_engine_when_none_given(env):
    env.m.config["engine"] = "zapret1"
    result = env.m.strategy_check(Z1_TEXT, "zapret1", None)
    assert result["engine"] == "zapret1" and env.ensured == ["winws1"]


def test_check_applies_the_ipset_filter_like_a_real_start(env):
    # «any»: ipset-user.txt из аргументов убирается — dry-run проверяет то же, что запустится
    text = "--wf-tcp=443\n--filter-tcp=443\n--ipset={LISTS}/ipset-user.txt\n--dpi-desync=fake\n"
    env.m.strategy_check(text, "zapret1", "zapret1")
    assert not any(a.endswith("ipset-user.txt") for a in env.runs[0][0])
    (env.lists / "ipset-all.txt").write_text("10.0.0.0/8\n", encoding="utf-8")
    env.m.strategy_check(text, "zapret1", "zapret1")
    assert f"--ipset={posix(env.lists)}/ipset-user.txt" in env.runs[1][0]


def test_check_zapret2_text_on_zapret1_is_refused_before_running(env):
    with pytest.raises(ChimeraValueError) as e:
        env.m.strategy_check(Z2_TEXT, "zapret2", "zapret1")
    assert e.value.code == "err.winws.zapret2_strategy_on_zapret1"
    assert env.runs == [] and env.ensured == []


def test_check_untranslatable_text_is_refused_before_running(env):
    with pytest.raises(ChimeraValueError) as e:
        env.m.strategy_check(Z1_UNTRANSLATABLE, "zapret1")
    assert e.value.code == "err.winws.port_failed"
    assert env.runs == [] and env.ensured == []
    # движок zapret1 принимает то же
    assert env.m.strategy_check(Z1_UNTRANSLATABLE, "zapret1", "zapret1")["ok"] is True


@pytest.mark.parametrize("fmt, engine, bad", [("zapret3", None, "zapret3"), ("zapret2", "zapret9", "zapret9"),
                                              ("zapret3", "zapret9", "zapret3")])
def test_check_unknown_format_or_engine(env, fmt, engine, bad):
    with pytest.raises(ChimeraValueError) as e:
        env.m.strategy_check(Z2_TEXT, fmt, engine)
    assert e.value.code == "err.winws.engine_unknown" and e.value.params == {"p0": bad}
    assert env.runs == [] and env.ensured == []


@pytest.mark.parametrize("failure", [OSError("нет exe"), subprocess.TimeoutExpired("winws2", 30)])
def test_check_wraps_launch_failures(env, failure):
    env.reply = failure
    with pytest.raises(ChimeraRuntimeError) as e:
        env.m.strategy_check(Z2_TEXT, "zapret2")
    assert e.value.code == "err.winws.manager.could_not_start_winws2"


def test_check_propagates_a_failed_engine_download(env, monkeypatch):
    def broken(name):
        raise ChimeraRuntimeError("err.raw", message="нет сети")

    monkeypatch.setattr(manager.components, "ensure", broken)
    with pytest.raises(ChimeraRuntimeError):
        env.m.strategy_check(Z2_TEXT, "zapret2")
    assert env.runs == []


# --- Api: обёртки над менеджером -----------------------------------------------------------------------------

@pytest.fixture
def api(env, monkeypatch):
    a = api_mod.Api.__new__(api_mod.Api)
    a.winws = env.m
    monkeypatch.setattr(api_mod.Api, "_trial_guard", lambda self, name: None)
    monkeypatch.setattr(api_mod.Api, "_backup_owner", lambda self, name, *args: None)
    monkeypatch.setattr(api_mod.configbackups, "automatic", lambda fn: contextlib.nullcontext())
    return a


def test_api_save_get_delete_round_trip(api, env):
    created = api.winws_strategy_save(None, "Via api", "d", "zapret2", Z2_TEXT)
    assert created["ok"] is True and created["data"]["id"] == "my-via-api"

    got = api.winws_strategy_get("my-via-api")
    assert got["ok"] is True and got["data"]["text"] == Z2_TEXT and got["data"]["custom"] is True

    renamed = api.winws_strategy_save("my-via-api", "Renamed", "", "zapret2", Z2_TEXT)
    assert renamed["data"]["id"] == "my-via-api" and renamed["data"]["name"] == "Renamed"

    deleted = api.winws_strategy_delete("my-via-api")
    assert deleted["ok"] is True and not (env.user / "my-via-api.txt").exists()
    assert api.winws_strategy_get("my-via-api")["code"] == "err.winws.manager.strategy_was_not_found"


@pytest.mark.parametrize("empty_id", ["", None])
def test_api_save_treats_an_empty_id_as_a_new_strategy(api, env, empty_id):
    first = api.winws_strategy_save(empty_id, "Same", "", "zapret2", Z2_TEXT)["data"]["id"]
    second = api.winws_strategy_save(empty_id, "Same", "", "zapret2", Z2_TEXT)["data"]["id"]
    assert (first, second) == ("my-same", "my-same-2")


def test_api_errors_carry_codes(api, env):
    assert api.winws_strategy_save("alt", "X", "", "zapret2", Z2_TEXT)["code"] == "err.winws.strategy_builtin"
    assert api.winws_strategy_save(None, "", "", "zapret2", Z2_TEXT)["code"] == "err.winws.strategy_name_empty"
    assert api.winws_strategy_save(None, "X", "", "zapret2", "")["code"] == "err.winws.strategy_empty"
    bad = api.winws_strategy_save(None, "X", "", "zapret2", "oops\n")
    assert bad["code"] == "err.winws.strategy_bad_line" and bad["params"] == {"p0": "oops"}
    assert api.winws_strategy_delete("alt")["code"] == "err.winws.strategy_builtin"


def test_api_save_reports_the_warning(api, env):
    result = api.winws_strategy_save(None, "Old only", "", "zapret1", Z1_UNTRANSLATABLE)
    assert result["ok"] is True and "--debug=1" in result["data"]["warning"]


def test_api_import_does_not_save_anything(api, env):
    result = api.winws_strategy_import(BAT)
    assert result["ok"] is True and result["data"]["format"] == "zapret1"
    assert not env.user.exists()
    assert api.winws_strategy_import("--hostlist=%UNKNOWN%")["code"] == "err.winws.port_failed"


def test_api_check_passes_engine_and_treats_empty_engine_as_default(api, env):
    env.reply = subprocess.CompletedProcess([], 0, "winws: ok", "")

    on1 = api.winws_strategy_check(Z1_TEXT, "zapret1", "zapret1")
    default = api.winws_strategy_check(Z1_TEXT, "zapret1", "")
    omitted = api.winws_strategy_check(Z1_TEXT, "zapret1")

    assert on1["data"] == {"ok": True, "engine": "zapret1", "message": "winws: ok", "translated": False}
    assert default["data"]["engine"] == "zapret2" and default["data"]["translated"] is True
    assert omitted["data"] == default["data"]
    assert api.winws_strategy_check(Z1_TEXT, "zapret3")["code"] == "err.winws.engine_unknown"
