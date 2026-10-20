"""«Всегда напрямую» — общий слой: списки выбирают у прокси, а уважают winws и hosts."""

from types import SimpleNamespace

import pytest

from modules import domains, liveapply
from modules.hosts import manager as hosts_mod
from modules.winws import filters
from modules.winws import manager as winws_mod


def test_covered_by_matches_domain_and_its_subdomains():
    direct = {"gosuslugi.ru", "su"}
    assert domains.covered_by("gosuslugi.ru", direct)
    assert domains.covered_by("lk.GosUslugi.ru.", direct)
    assert domains.covered_by("forum.example.su", direct)
    assert not domains.covered_by("notgosuslugi.ru", direct)
    assert not domains.covered_by("", direct)


@pytest.fixture
def wm(tmp_path, monkeypatch):
    monkeypatch.setattr(winws_mod, "DIRECT_HOSTLIST_PATH", tmp_path / "list-direct-user.txt")
    monkeypatch.setattr(winws_mod, "DIRECT_IPSET_PATH", tmp_path / "ipset-direct-user.txt")
    monkeypatch.setattr(filters, "ipset_state", lambda: "loaded")
    monkeypatch.setattr(filters, "game_ports", lambda: None)
    m = winws_mod.WinwsManager.__new__(winws_mod.WinwsManager)
    m.config = {"lists": []}
    m._proc = None
    m._current = None
    return m


LINES = ["--wf-tcp-out=443", "--filter-tcp=443", "--new", "--filter-udp=443"]


def test_without_direct_lists_strategy_args_stay_as_they_are(wm):
    assert wm._finalize(LINES, "zapret2") == LINES


def test_direct_excludes_go_into_every_profile(wm):
    wm.direct = lambda: (["sber.ru"], ["10.0.0.0/8"])
    wm._write_direct()
    args = wm._finalize(LINES, "zapret2")
    host = "--hostlist-exclude=" + winws_mod._abs_posix(winws_mod.DIRECT_HOSTLIST_PATH)
    ip = "--ipset-exclude=" + winws_mod._abs_posix(winws_mod.DIRECT_IPSET_PATH)
    assert args == ["--wf-tcp-out=443", "--filter-tcp=443", host, ip, "--new", "--filter-udp=443", host, ip]
    assert winws_mod.DIRECT_HOSTLIST_PATH.read_text(encoding="utf-8") == "sber.ru\n"


def test_only_non_empty_halves_are_excluded(wm):
    wm.direct = lambda: (["sber.ru"], [])
    args = wm._finalize(["--filter-tcp=443"], "zapret1")
    assert [a.split("=")[0] for a in args] == ["--filter-tcp", "--hostlist-exclude"]


def test_refresh_restarts_only_when_an_exclusion_appears_or_goes(wm, monkeypatch):
    starts = []
    monkeypatch.setattr(winws_mod.WinwsManager, "_ours_alive", property(lambda self: True))
    wm._current = "general"
    wm.start = lambda sid: starts.append(sid) or wm._finalize(LINES, "zapret2")
    wm._finalize(LINES, "zapret2")                    # поднят без исключений
    wm.direct = lambda: (["sber.ru"], [])
    wm.refresh_direct()                               # исключение появилось — перезапуск
    wm.direct = lambda: (["sber.ru", "vtb.ru"], [])
    wm.refresh_direct()                               # поменялось содержимое — winws перечитает сам
    assert starts == ["general"]
    assert "vtb.ru" in winws_mod.DIRECT_HOSTLIST_PATH.read_text(encoding="utf-8")


def test_hosts_does_not_write_direct_domains(tmp_path, monkeypatch):
    hosts_file = tmp_path / "hosts"
    hosts_file.write_text("", encoding="utf-8")
    hm = hosts_mod.HostsManager(state_path=tmp_path / "hosts.json", hosts_path=hosts_file)
    monkeypatch.setattr(hosts_mod, "is_admin", lambda: True)
    monkeypatch.setattr(hosts_mod.static_providers, "read_entries",
                        lambda pid: [{"ip": "1.1.1.1", "host": "discord.com"}, {"ip": "2.2.2.2", "host": "www.sber.ru"}])
    monkeypatch.setattr(hm, "get_provider", lambda pid: {"id": pid, "name": "Static", "type": "static"})
    hm._save_state({"assignments": {"flowseal-hosts": True}, "enabled": True})
    hm.direct = lambda: ["sber.ru"]
    hm.resync()
    text = hosts_file.read_text(encoding="utf-8")
    assert "discord.com" in text and "sber.ru" not in text


def test_direct_change_refreshes_winws_and_resyncs_only_applied_hosts():
    calls = []
    winws = SimpleNamespace(refresh_direct=lambda: calls.append("winws"))
    applied = SimpleNamespace(state=lambda: {"applied": True}, resync=lambda: calls.append("hosts"))
    idle = SimpleNamespace(state=lambda: {"applied": False}, resync=lambda: calls.append("never"))
    assert liveapply.direct_changed(winws, applied) == [] and calls == ["winws", "hosts"]
    assert liveapply.direct_changed(winws, idle) == [] and calls == ["winws", "hosts", "winws"]
