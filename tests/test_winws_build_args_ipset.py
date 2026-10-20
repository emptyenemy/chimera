"""WinwsManager.build_args — строка с ipset-user.txt зависит от режима «IP-фильтра».

В режиме «any» (пустой ipset-all) zapret снимает ограничение по IP, только если пусты ВСЕ
ipset профиля; наш ipset-user.txt с заглушкой вернул бы ограничение — его не подключаем.
Режим берётся от настоящего filters.ipset_state() по файлу ipset-all.txt во временной папке."""

import pytest

from modules.winws import filters, manager

STRATEGY = """\
# name: Test
--wf-tcp-out=80,443
--filter-tcp=443
--hostlist={LISTS}/list-general-user.txt
--ipset={LISTS}/ipset-user.txt
--lua-desync=fake:blob=tls_google
--new
--filter-udp=443
--ipset={LISTS}/ipset-all.txt
--lua-desync=fake:blob=quic
"""


@pytest.fixture
def wm(tmp_path, monkeypatch):
    lists = tmp_path / "hostlists"
    lists.mkdir()
    strategies = tmp_path / "strategies"
    strategies.mkdir()
    (strategies / "test.txt").write_text(STRATEGY, encoding="utf-8")
    monkeypatch.setattr(manager, "STRATEGIES_DIR", strategies)
    monkeypatch.setattr(manager, "HOSTLISTS_DIR", lists)
    monkeypatch.setattr(manager, "USER_IPSET_PATH", lists / "ipset-user.txt")
    monkeypatch.setattr(filters, "IPSET_FILE", lists / "ipset-all.txt")
    m = manager.WinwsManager.__new__(manager.WinwsManager)
    m.config = dict(manager.DEFAULTS)
    return m


def _ipset_file(state: str) -> str | None:
    return {"any": "", "none": filters.IPSET_PLACEHOLDER + "\n", "loaded": "10.0.0.0/8\n192.168.0.0/16\n"}[state]


def _user_ipset_arg() -> str:
    return "--ipset=" + manager._abs_posix(manager.HOSTLISTS_DIR) + "/ipset-user.txt"


def test_user_ipset_is_dropped_in_any_mode(wm):
    filters.IPSET_FILE.write_text(_ipset_file("any"), encoding="utf-8")
    assert filters.ipset_state() == "any"

    args = wm.build_args("test")

    assert _user_ipset_arg() not in args
    assert not any(a.endswith("/ipset-user.txt") for a in args)
    # остальное на месте, включая чужой ipset-all и разделитель профилей
    lists = manager._abs_posix(manager.HOSTLISTS_DIR)
    assert f"--hostlist={lists}/list-general-user.txt" in args
    assert f"--ipset={lists}/ipset-all.txt" in args
    assert args.count("--new") == 1 and "--lua-desync=fake:blob=tls_google" in args


@pytest.mark.parametrize("state", ["none", "loaded"])
def test_user_ipset_is_kept_in_none_and_loaded_modes(wm, state):
    filters.IPSET_FILE.write_text(_ipset_file(state), encoding="utf-8")
    assert filters.ipset_state() == state

    args = wm.build_args("test")

    assert args.count(_user_ipset_arg()) == 1
    lists = manager._abs_posix(manager.HOSTLISTS_DIR)
    assert f"--ipset={lists}/ipset-all.txt" in args


def test_missing_ipset_file_counts_as_any(wm):
    # файла ipset-all.txt нет — для фильтра это то же «any»
    assert not filters.IPSET_FILE.exists()
    assert _user_ipset_arg() not in wm.build_args("test")


def test_placeholders_are_substituted_and_comments_dropped(wm):
    filters.IPSET_FILE.write_text(_ipset_file("none"), encoding="utf-8")
    args = wm.build_args("test")
    assert not any("{" in a or a.startswith("#") for a in args)
    assert args[0] == "--wf-tcp-out=80,443"
