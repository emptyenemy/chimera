"""Источники hosts по ссылке (modules/hosts/static_providers.py и обвязка вокруг них).

Сеть подменяется на границе: `_fetch` (логика проверки/обновления) или
`urllib.request.urlopen` (сам `_fetch`). Файлы источников, итоги сверок и шипнутый
файл Flowseal лежат во временной папке; системные hosts, права администратора и
менеджеры Api — заглушки. Ни сети, ни настоящего hosts, ни окна.
"""

import re
from contextlib import nullcontext
from types import SimpleNamespace

import pytest

from modules import dns_providers, provider_registry
from modules.errors import ChimeraError
from modules.hosts import manager as hosts_manager
from modules.hosts import static_providers as sp
from modules.hosts.manager import BEGIN_MARK, HostsManager
from ui import api as api_mod

_REAL_FETCH = sp._fetch  # до подмены фикстурой env

SHIPPED = "1.1.1.1 a.example\n2.2.2.2 b.example\n"
UPSTREAM = "1.1.1.1 a.example\n3.3.3.3 c.example\n4.4.4.4 d.example\n"
A = "10.0.0.1 one.example\n10.0.0.2 two.example\n10.0.0.3 three.example\n"
B = "10.0.0.1 one.example\n10.0.0.4 four.example\n10.0.0.5 five.example\n"
OWN_URL = "https://example.com/hosts.txt"


def code_of(fn, *args):
    with pytest.raises(ChimeraError) as ei:
        fn(*args)
    return ei.value.code


class Fetcher:
    """Подмена sp._fetch: ответ по ссылке (текст или исключение), журнал обращений."""

    def __init__(self):
        self.responses = {}
        self.calls = []

    def __call__(self, url):
        self.calls.append(url)
        res = self.responses.get(url, A)
        if isinstance(res, Exception):
            raise res
        return res


@pytest.fixture
def env(tmp_path, monkeypatch):
    data = tmp_path / "data"
    shipped = tmp_path / "shipped" / "flowseal.txt"
    shipped.parent.mkdir()
    shipped.write_text(SHIPPED, encoding="utf-8")
    monkeypatch.setattr(sp.paths, "DATA_DIR", data)
    monkeypatch.setattr(sp, "SOURCES_PATH", data / "hosts-sources.json")
    monkeypatch.setattr(sp, "SOURCES_DIR", data / "hosts-sources")
    monkeypatch.setattr(sp, "FLOWSEAL_HOSTS_PATH", shipped)
    fetch = Fetcher()
    fetch.responses[sp.FLOWSEAL_URL] = UPSTREAM
    fetch.responses[OWN_URL] = A
    monkeypatch.setattr(sp, "_fetch", fetch)
    # провайдеры DNS в этих тестах не участвуют (и не читают настоящие данные)
    monkeypatch.setattr(dns_providers, "load_all", lambda: [])
    monkeypatch.setattr(provider_registry, "hidden_ids", lambda: set())
    return SimpleNamespace(fetch=fetch, shipped=shipped, data=data, tmp=tmp_path)


def by_id(items, source_id):
    return next(p for p in items if p["id"] == source_id)


def hosts_of(entries):
    return sorted((e["ip"], e["host"]) for e in entries)


# --- 1. parse_hosts_text -------------------------------------------------------------

def test_parse_skips_invalid_ip_keeps_good_lines():
    text = "999.1.1.1 bad.example\nnot-an-ip bad2.example\n1.2.3.4 good.example\n1.2.3 short.example\n"
    assert sp.parse_hosts_text(text) == [{"ip": "1.2.3.4", "host": "good.example"}]


@pytest.mark.parametrize("host", ["-lead.example", "bad!host", "trail.example.", "with/slash", "-", ".dot"])
def test_parse_skips_invalid_host_name(host):
    assert sp.parse_hosts_text(f"1.2.3.4 {host}\n") == []


def test_parse_invalid_name_does_not_drop_valid_neighbours_on_same_line():
    entries = sp.parse_hosts_text("1.2.3.4 ok.example -bad bad! also.example\n")
    assert [e["host"] for e in entries] == ["ok.example", "also.example"]


def test_parse_accepts_underscores_and_single_label_but_not_masks():
    # маски в hosts не работают — такие строки отбрасываются, а не пишутся впустую
    entries = sp.parse_hosts_text("1.2.3.4 *.example.com _dmarc.example.com a localhost\n")
    assert [e["host"] for e in entries] == ["_dmarc.example.com", "a", "localhost"]


def test_parse_skips_ipv6_with_zone():
    assert sp.parse_hosts_text("fe80::1%eth0 a.example\n::1 b.example\n") == [{"ip": "::1", "host": "b.example"}]


def test_delete_unknown_source_is_not_found():
    with pytest.raises(KeyError):
        sp.delete_source("url-nope")


def test_parse_host_length_limit_is_253():
    ok = "a" * 249 + ".com"   # 253
    too_long = "a" * 250 + ".com"   # 254
    assert len(ok) == 253 and len(too_long) == 254
    assert sp.parse_hosts_text(f"1.2.3.4 {ok}\n") == [{"ip": "1.2.3.4", "host": ok}]
    assert sp.parse_hosts_text(f"1.2.3.4 {too_long}\n") == []


def test_parse_ipv6_forms():
    entries = sp.parse_hosts_text("::1 localhost6\n2001:db8::1 v6.example\n")
    assert entries == [{"ip": "::1", "host": "localhost6"}, {"ip": "2001:db8::1", "host": "v6.example"}]


def test_parse_comments_blank_lines_tabs_and_crlf():
    text = "# only comment\r\n\r\n   \r\n1.2.3.4\ta.example\t# tail\r\n  # indented comment\r\n5.6.7.8   b.example\r\n"
    assert sp.parse_hosts_text(text) == [{"ip": "1.2.3.4", "host": "a.example"},
                                         {"ip": "5.6.7.8", "host": "b.example"}]


def test_parse_ip_with_only_comment_after_it_is_skipped():
    assert sp.parse_hosts_text("1.2.3.4 # nothing here\n") == []


def test_parse_hash_glued_to_host_cuts_the_rest():
    assert sp.parse_hosts_text("1.2.3.4 a.example#note b.example\n") == [{"ip": "1.2.3.4", "host": "a.example"}]


# --- 2. _fetch -----------------------------------------------------------------------

class _Resp:
    def __init__(self, data):
        self._data = data

    def read(self, n=-1):
        return self._data if n < 0 else self._data[:n]

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        return False


@pytest.fixture
def urlopen(monkeypatch):
    """Подмена urllib.request.urlopen: ответ задаёт тест, запросы пишутся в seen."""
    state = SimpleNamespace(data=b"1.2.3.4 a.example\n", seen=[], timeouts=[])

    def fake(req, timeout=None):
        state.seen.append(req)
        state.timeouts.append(timeout)
        return _Resp(state.data)

    monkeypatch.setattr(sp.urllib.request, "urlopen", fake)
    return state


def test_fetch_returns_decoded_text(urlopen):
    urlopen.data = "# заголовок\n1.2.3.4 a.example\n".encode()
    assert _REAL_FETCH("https://example.com/h") == "# заголовок\n1.2.3.4 a.example\n"


def test_fetch_adds_cache_buster_with_question_mark(urlopen):
    _REAL_FETCH("https://example.com/h.txt")
    assert re.fullmatch(r"https://example\.com/h\.txt\?t=\d+", urlopen.seen[0].full_url)


def test_fetch_adds_cache_buster_with_ampersand_when_query_exists(urlopen):
    _REAL_FETCH("https://example.com/h.txt?token=abc")
    assert re.fullmatch(r"https://example\.com/h\.txt\?token=abc&t=\d+", urlopen.seen[0].full_url)


def test_fetch_sends_user_agent_and_timeout(urlopen):
    _REAL_FETCH("https://example.com/h")
    assert urlopen.seen[0].get_header("User-agent") == "chimera"
    assert urlopen.timeouts == [sp._HTTP_TIMEOUT]


def test_fetch_too_big_is_rejected(urlopen):
    head = b"1.2.3.4 a.example\n"
    urlopen.data = head + b"#" * (sp._MAX_BYTES + 1 - len(head))   # ровно на байт больше предела
    assert code_of(_REAL_FETCH, "https://example.com/h") == "err.hosts.source_too_big"


def test_fetch_exactly_at_limit_is_accepted(urlopen):
    head = b"1.2.3.4 a.example\n"
    urlopen.data = head + b"#" * (sp._MAX_BYTES - len(head))
    assert len(urlopen.data) == sp._MAX_BYTES
    assert _REAL_FETCH("https://example.com/h").startswith("1.2.3.4 a.example")


@pytest.mark.parametrize("body", [b"", b"# only comments\n\n", b"999.9.9.9 bad.example\njunk\n", b"<html>404</html>"])
def test_fetch_without_valid_entries_is_empty_source(urlopen, body):
    urlopen.data = body
    assert code_of(_REAL_FETCH, "https://example.com/h") == "err.hosts.source_empty"


def test_fetch_survives_non_utf8_bytes(urlopen):
    urlopen.data = b"# \xff\xfe broken comment\n1.2.3.4 a.example\n"
    assert "a.example" in _REAL_FETCH("https://example.com/h")


# --- 3. add_source -------------------------------------------------------------------

def test_add_source_requires_https(env):
    for url in ("http://example.com/h", "ftp://example.com/h", "example.com/h", "", "https://", "file:///c:/hosts"):
        assert code_of(sp.add_source, "X", url) == "err.hosts.source_https_only", url
    assert env.fetch.calls == []   # в сеть даже не пошли


def test_add_source_empty_name(env):
    for name in ("", "   ", None):
        assert code_of(sp.add_source, name, OWN_URL) == "err.hosts.source_name_empty"
    assert env.fetch.calls == []


def test_add_source_name_is_checked_before_url(env):
    assert code_of(sp.add_source, " ", "http://example.com") == "err.hosts.source_name_empty"


def test_add_source_duplicate_name_ignores_case_and_spaces(env):
    sp.add_source("Mine", OWN_URL)
    env.fetch.calls.clear()
    with pytest.raises(ChimeraError) as ei:
        sp.add_source("  mINe ", "https://example.com/other")
    assert ei.value.code == "err.hosts.source_name_taken"
    assert ei.value.params == {"p0": "mINe"}
    assert env.fetch.calls == []   # дубль отсекается до скачивания
    assert len([p for p in sp.providers() if not p["builtin"]]) == 1


def test_add_source_name_of_builtin_flowseal_is_taken_in_any_case(env):
    name = sp._BUILTIN[0]["name"]
    assert code_of(sp.add_source, name.upper(), OWN_URL) == "err.hosts.source_name_taken"
    assert code_of(sp.add_source, name.lower(), OWN_URL) == "err.hosts.source_name_taken"


def test_add_source_success_writes_file_registry_and_provider(env):
    p = sp.add_source("  My list  ", OWN_URL)

    assert p["name"] == "My list"          # пробелы по краям срезаны
    assert p["id"].startswith("url-")
    assert p["builtin"] is False and p["auto"] is False and p["available"] is True
    assert p["type"] == "static" and p["unblock"] is True and p["url"] == OWN_URL
    assert p["reason"] is None
    assert p["source"]["copy"] == "fresh"
    assert p["source"]["check"]["fresh"] is True and p["source"]["check"]["count"] == 3
    assert (env.data / "hosts-sources" / f"{p['id']}.txt").read_text(encoding="utf-8") == A
    assert sp.SOURCES_PATH.is_file()
    stored = sp._load()
    assert stored["sources"] == [{"id": p["id"], "name": "My list", "url": OWN_URL, "auto": False}]
    assert p["source"]["updated_at"] == stored["meta"][p["id"]]["updated_at"]
    assert by_id(sp.providers(), p["id"]) == p
    assert sp.is_user_source(p["id"]) and not sp.is_user_source(sp.FLOWSEAL_ID)


def test_add_source_two_sources_get_distinct_ids_and_keep_order(env):
    env.fetch.responses["https://example.com/2"] = B
    first = sp.add_source("First", OWN_URL)
    second = sp.add_source("Second", "https://example.com/2")
    assert first["id"] != second["id"]
    assert [p["id"] for p in sp.providers()] == [sp.FLOWSEAL_ID, first["id"], second["id"]]
    assert hosts_of(sp.read_entries(second["id"])) == hosts_of(sp.parse_hosts_text(B))


def test_add_source_fetch_failure_leaves_nothing_behind(env):
    env.fetch.responses[OWN_URL] = ChimeraError("err.hosts.source_empty")
    assert code_of(sp.add_source, "Broken", OWN_URL) == "err.hosts.source_empty"
    assert [p["id"] for p in sp.providers()] == [sp.FLOWSEAL_ID]
    assert not sp.SOURCES_PATH.exists()
    assert not sp.SOURCES_DIR.exists() or list(sp.SOURCES_DIR.iterdir()) == []


def test_add_source_failed_name_can_be_reused(env):
    env.fetch.responses[OWN_URL] = ChimeraError("err.hosts.source_empty")
    with pytest.raises(ChimeraError):
        sp.add_source("Retry", OWN_URL)
    env.fetch.responses[OWN_URL] = A
    assert sp.add_source("Retry", OWN_URL)["name"] == "Retry"


# --- 4. check ------------------------------------------------------------------------

def test_check_counts_added_removed_against_current_file(env):
    p = sp.add_source("Own", OWN_URL)
    env.fetch.responses[OWN_URL] = B

    res = sp.check(p["id"])

    chk = res["source"]["check"]
    assert (chk["fresh"], chk["added"], chk["removed"], chk["count"]) == (False, 2, 2, 3)
    assert isinstance(chk["checked_at"], int)
    # check ничего не качает на диск: действующий файл прежний
    assert (sp.SOURCES_DIR / f"{p['id']}.txt").read_text(encoding="utf-8") == A
    assert hosts_of(sp.read_entries(p["id"])) == hosts_of(sp.parse_hosts_text(A))


def test_check_fresh_when_upstream_equals_current_ignoring_order_comments_and_case(env):
    p = sp.add_source("Own", OWN_URL)
    env.fetch.responses[OWN_URL] = "# new header\n10.0.0.3 THREE.example\n10.0.0.2 two.example\n10.0.0.1 one.example\n"

    chk = sp.check(p["id"])["source"]["check"]

    assert (chk["fresh"], chk["added"], chk["removed"], chk["count"]) == (True, 0, 0, 3)


def test_check_is_persisted_and_returned_by_providers(env):
    p = sp.add_source("Own", OWN_URL)
    env.fetch.responses[OWN_URL] = B
    returned = sp.check(p["id"])

    assert sp._load()["meta"][p["id"]]["check"] == returned["source"]["check"]
    again = by_id(sp.providers(), p["id"])
    assert again["source"]["check"] == returned["source"]["check"]
    assert again["source"]["check"]["added"] == 2
    # updated_at, поставленный при добавлении, check не затирает
    assert again["source"]["updated_at"] == p["source"]["updated_at"]


def test_check_builtin_compares_with_shipped_file(env):
    res = sp.check(sp.FLOWSEAL_ID)

    chk = res["source"]["check"]
    # SHIPPED: a, b; UPSTREAM: a, c, d
    assert (chk["fresh"], chk["added"], chk["removed"], chk["count"]) == (False, 2, 1, 3)
    assert res["source"]["copy"] == "shipped"
    assert not (sp.SOURCES_DIR / "flowseal-hosts.txt").exists()


def test_check_builtin_compares_with_fresh_copy_when_it_is_in_force(env):
    sp.update(sp.FLOWSEAL_ID)
    env.fetch.responses[sp.FLOWSEAL_URL] = UPSTREAM + "5.5.5.5 e.example\n"

    chk = sp.check(sp.FLOWSEAL_ID)["source"]["check"]

    assert (chk["fresh"], chk["added"], chk["removed"], chk["count"]) == (False, 1, 0, 4)


def test_check_network_error_keeps_previous_result(env):
    p = sp.add_source("Own", OWN_URL)
    before = by_id(sp.providers(), p["id"])["source"]["check"]
    env.fetch.responses[OWN_URL] = ChimeraError("err.hosts.source_too_big")

    assert code_of(sp.check, p["id"]) == "err.hosts.source_too_big"
    assert by_id(sp.providers(), p["id"])["source"]["check"] == before


def test_check_unknown_source(env):
    assert code_of(sp.check, "nope") == "err.hosts.static_providers.static_provider_was_not_found"


# --- 5. update -----------------------------------------------------------------------

def test_update_own_changed_true_then_false(env):
    p = sp.add_source("Own", OWN_URL)
    env.fetch.responses[OWN_URL] = B

    first = sp.update(p["id"])
    assert first["changed"] is True
    assert (sp.SOURCES_DIR / f"{p['id']}.txt").read_text(encoding="utf-8") == B
    assert hosts_of(sp.read_entries(p["id"])) == hosts_of(sp.parse_hosts_text(B))
    assert first["source"]["check"] == {"fresh": True, "added": 0, "removed": 0, "count": 3,
                                        "checked_at": first["source"]["check"]["checked_at"]}

    second = sp.update(p["id"])
    assert second["changed"] is False


def test_update_with_only_comment_changes_rewrites_file_but_not_changed(env):
    p = sp.add_source("Own", OWN_URL)
    env.fetch.responses[OWN_URL] = "# обновлено\n" + A

    res = sp.update(p["id"])

    assert res["changed"] is False
    assert (sp.SOURCES_DIR / f"{p['id']}.txt").read_text(encoding="utf-8") == "# обновлено\n" + A


def test_update_resets_stale_check_result(env):
    p = sp.add_source("Own", OWN_URL)
    env.fetch.responses[OWN_URL] = B
    assert sp.check(p["id"])["source"]["check"]["fresh"] is False

    res = sp.update(p["id"])

    assert res["source"]["check"]["fresh"] is True
    assert by_id(sp.providers(), p["id"])["source"]["check"]["fresh"] is True


def test_update_failure_keeps_old_copy(env):
    p = sp.add_source("Own", OWN_URL)
    env.fetch.responses[OWN_URL] = ChimeraError("err.hosts.source_empty")

    assert code_of(sp.update, p["id"]) == "err.hosts.source_empty"
    assert (sp.SOURCES_DIR / f"{p['id']}.txt").read_text(encoding="utf-8") == A


def test_update_builtin_writes_fresh_copy_and_it_becomes_current(env):
    before = by_id(sp.providers(), sp.FLOWSEAL_ID)
    assert before["source"]["copy"] == "shipped" and before["source"]["updated_at"] is None
    assert hosts_of(sp.read_entries(sp.FLOWSEAL_ID)) == hosts_of(sp.parse_hosts_text(SHIPPED))

    res = sp.update(sp.FLOWSEAL_ID)

    assert res["changed"] is True
    assert res["source"]["copy"] == "fresh"
    assert (sp.SOURCES_DIR / "flowseal-hosts.txt").read_text(encoding="utf-8") == UPSTREAM
    assert sp._load()["meta"][sp.FLOWSEAL_ID]["base"] == sp._sha(env.shipped)
    assert hosts_of(sp.read_entries(sp.FLOWSEAL_ID)) == hosts_of(sp.parse_hosts_text(UPSTREAM))
    assert sp.get(sp.FLOWSEAL_ID)["path"] == sp.SOURCES_DIR / "flowseal-hosts.txt"
    # shipped-файл программа не трогает
    assert env.shipped.read_text(encoding="utf-8") == SHIPPED


def test_update_builtin_second_time_is_unchanged(env):
    sp.update(sp.FLOWSEAL_ID)
    assert sp.update(sp.FLOWSEAL_ID)["changed"] is False


def test_update_builtin_equal_to_shipped_is_not_changed_but_fresh_copy_is_kept(env):
    env.fetch.responses[sp.FLOWSEAL_URL] = SHIPPED
    res = sp.update(sp.FLOWSEAL_ID)
    assert res["changed"] is False
    assert res["source"]["copy"] == "fresh"


def test_builtin_falls_back_to_shipped_when_shipped_file_changes(env):
    sp.update(sp.FLOWSEAL_ID)
    assert by_id(sp.providers(), sp.FLOWSEAL_ID)["source"]["copy"] == "fresh"

    # обновление программы/данных привезло другой файл Flowseal
    env.shipped.write_text("7.7.7.7 new-shipped.example\n", encoding="utf-8")

    p = by_id(sp.providers(), sp.FLOWSEAL_ID)
    assert p["source"]["copy"] == "shipped"
    assert sp.read_entries(sp.FLOWSEAL_ID) == [{"ip": "7.7.7.7", "host": "new-shipped.example"}]
    assert sp.get(sp.FLOWSEAL_ID)["path"] == env.shipped
    # старая свежая копия осталась на диске, но не действует
    assert (sp.SOURCES_DIR / "flowseal-hosts.txt").exists()


def test_builtin_fresh_copy_returns_after_a_new_update_on_top_of_new_shipped(env):
    sp.update(sp.FLOWSEAL_ID)
    env.shipped.write_text("7.7.7.7 new-shipped.example\n", encoding="utf-8")
    assert by_id(sp.providers(), sp.FLOWSEAL_ID)["source"]["copy"] == "shipped"

    sp.update(sp.FLOWSEAL_ID)

    assert by_id(sp.providers(), sp.FLOWSEAL_ID)["source"]["copy"] == "fresh"
    assert sp._load()["meta"][sp.FLOWSEAL_ID]["base"] == sp._sha(env.shipped)


def test_builtin_after_shipped_change_check_compares_with_new_shipped(env):
    sp.update(sp.FLOWSEAL_ID)
    env.shipped.write_text("7.7.7.7 new-shipped.example\n", encoding="utf-8")

    chk = sp.check(sp.FLOWSEAL_ID)["source"]["check"]

    # UPSTREAM: a, c, d против одной записи new-shipped
    assert (chk["added"], chk["removed"], chk["count"]) == (3, 1, 3)


def test_update_changed_when_current_file_is_missing(env):
    p = sp.add_source("Own", OWN_URL)
    (sp.SOURCES_DIR / f"{p['id']}.txt").unlink()
    assert by_id(sp.providers(), p["id"])["available"] is False

    res = sp.update(p["id"])

    assert res["changed"] is True and res["available"] is True


def test_update_unknown_source(env):
    assert code_of(sp.update, "nope") == "err.hosts.static_providers.static_provider_was_not_found"


# --- 6. set_auto ---------------------------------------------------------------------

def test_set_auto_own_source_survives_reload_check_and_update(env):
    p = sp.add_source("Own", OWN_URL)
    assert sp.set_auto(p["id"], True)["auto"] is True
    assert sp._load()["sources"][0]["auto"] is True
    assert by_id(sp.providers(), p["id"])["auto"] is True

    env.fetch.responses[OWN_URL] = B
    assert sp.check(p["id"])["auto"] is True
    assert sp.update(p["id"])["auto"] is True
    assert by_id(sp.providers(), p["id"])["auto"] is True

    assert sp.set_auto(p["id"], False)["auto"] is False
    assert by_id(sp.providers(), p["id"])["auto"] is False


def test_set_auto_builtin_survives_reload_check_and_update(env):
    assert by_id(sp.providers(), sp.FLOWSEAL_ID)["auto"] is False
    assert sp.set_auto(sp.FLOWSEAL_ID, True)["auto"] is True
    assert sp._load()["builtin_auto"] == [sp.FLOWSEAL_ID]

    assert sp.check(sp.FLOWSEAL_ID)["auto"] is True
    assert sp.update(sp.FLOWSEAL_ID)["auto"] is True
    assert by_id(sp.providers(), sp.FLOWSEAL_ID)["auto"] is True
    assert sp._load()["builtin_auto"] == [sp.FLOWSEAL_ID]

    assert sp.set_auto(sp.FLOWSEAL_ID, False)["auto"] is False
    assert sp._load()["builtin_auto"] == []


def test_set_auto_is_idempotent_and_does_not_duplicate_builtin(env):
    sp.set_auto(sp.FLOWSEAL_ID, True)
    sp.set_auto(sp.FLOWSEAL_ID, True)
    assert sp._load()["builtin_auto"] == [sp.FLOWSEAL_ID]
    sp.set_auto(sp.FLOWSEAL_ID, False)
    sp.set_auto(sp.FLOWSEAL_ID, False)
    assert sp._load()["builtin_auto"] == []


def test_set_auto_one_source_does_not_touch_the_others(env):
    env.fetch.responses["https://example.com/2"] = B
    first = sp.add_source("First", OWN_URL)
    second = sp.add_source("Second", "https://example.com/2")

    sp.set_auto(second["id"], True)

    items = sp.providers()
    assert by_id(items, first["id"])["auto"] is False
    assert by_id(items, second["id"])["auto"] is True
    assert by_id(items, sp.FLOWSEAL_ID)["auto"] is False


def test_set_auto_flag_survives_adding_another_source(env):
    env.fetch.responses["https://example.com/2"] = B
    first = sp.add_source("First", OWN_URL)
    sp.set_auto(first["id"], True)
    sp.set_auto(sp.FLOWSEAL_ID, True)

    sp.add_source("Second", "https://example.com/2")

    items = sp.providers()
    assert by_id(items, first["id"])["auto"] is True
    assert by_id(items, sp.FLOWSEAL_ID)["auto"] is True


def test_set_auto_unknown_source(env):
    assert code_of(sp.set_auto, "nope", True) == "err.hosts.static_providers.static_provider_was_not_found"


def test_load_tolerates_missing_and_broken_registry(env):
    assert sp._load() == {"sources": [], "meta": {}, "builtin_auto": []}
    env.data.mkdir(parents=True, exist_ok=True)
    sp.SOURCES_PATH.write_text("{ not json", encoding="utf-8")
    assert sp._load() == {"sources": [], "meta": {}, "builtin_auto": []}
    sp.SOURCES_PATH.write_text("[1, 2]", encoding="utf-8")
    assert sp._load() == {"sources": [], "meta": {}, "builtin_auto": []}
    assert [p["id"] for p in sp.providers()] == [sp.FLOWSEAL_ID]


# --- 7. delete_source / HostsManager.delete_provider ---------------------------------

def test_delete_source_removes_file_registry_and_meta(env):
    keep = sp.add_source("Keep", OWN_URL)
    env.fetch.responses["https://example.com/2"] = B
    gone = sp.add_source("Gone", "https://example.com/2")
    sp.set_auto(gone["id"], True)

    sp.delete_source(gone["id"])

    assert not (sp.SOURCES_DIR / f"{gone['id']}.txt").exists()
    stored = sp._load()
    assert [s["id"] for s in stored["sources"]] == [keep["id"]]
    assert gone["id"] not in stored["meta"] and keep["id"] in stored["meta"]
    assert [p["id"] for p in sp.providers()] == [sp.FLOWSEAL_ID, keep["id"]]
    assert sp.is_user_source(gone["id"]) is False
    assert (sp.SOURCES_DIR / f"{keep['id']}.txt").exists()


def test_delete_source_works_when_file_is_already_gone(env):
    p = sp.add_source("Own", OWN_URL)
    (sp.SOURCES_DIR / f"{p['id']}.txt").unlink()
    sp.delete_source(p["id"])
    assert sp._load()["sources"] == []


def test_delete_source_name_becomes_free_again(env):
    p = sp.add_source("Own", OWN_URL)
    sp.delete_source(p["id"])
    assert sp.add_source("Own", OWN_URL)["name"] == "Own"


def test_delete_builtin_source_is_refused(env):
    sp.update(sp.FLOWSEAL_ID)
    assert code_of(sp.delete_source, sp.FLOWSEAL_ID) == "err.hosts.source_builtin"
    assert (sp.SOURCES_DIR / "flowseal-hosts.txt").exists()
    assert sp._load()["meta"][sp.FLOWSEAL_ID]["base"]
    assert by_id(sp.providers(), sp.FLOWSEAL_ID)["source"]["copy"] == "fresh"


@pytest.fixture
def hm(env, tmp_path, monkeypatch):
    hosts_path = tmp_path / "hosts"
    hosts_path.write_text("127.0.0.1 localhost\n", encoding="utf-8")
    monkeypatch.setattr(hosts_manager.subprocess, "run", lambda *a, **kw: None)   # ipconfig /flushdns
    monkeypatch.setattr(hosts_manager, "is_admin", lambda: True)
    deleted = []
    monkeypatch.setattr(dns_providers, "delete", lambda pid: deleted.append(pid))
    mgr = HostsManager(state_path=tmp_path / "state.json", hosts_path=hosts_path)
    mgr.dns_deleted = deleted
    return mgr


def test_manager_add_source_and_delete_provider_for_own_source(hm, env):
    p = hm.add_source("Own", OWN_URL)
    hm.set_assignments({p["id"]: True})
    assert BEGIN_MARK in hm.hosts_path.read_text(encoding="utf-8")
    assert hm.assignments() == {p["id"]: True}

    state = hm.delete_provider(p["id"])

    assert hm.dns_deleted == []                        # dns_providers.delete не зовётся
    assert state["assignments"] == {} and hm.assignments() == {}
    assert BEGIN_MARK not in hm.hosts_path.read_text(encoding="utf-8")   # блок снят
    assert "127.0.0.1 localhost" in hm.hosts_path.read_text(encoding="utf-8")
    assert not (sp.SOURCES_DIR / f"{p['id']}.txt").exists()
    assert all(x["id"] != p["id"] for x in hm.providers())


def test_manager_delete_own_source_without_binding_does_not_touch_hosts(hm, env):
    p = hm.add_source("Own", OWN_URL)
    before = hm.hosts_path.read_bytes()

    hm.delete_provider(p["id"])

    assert hm.hosts_path.read_bytes() == before
    assert hm.dns_deleted == []
    assert not sp.is_user_source(p["id"])


def test_manager_delete_own_source_keeps_other_bindings(hm, env):
    env.fetch.responses["https://example.com/2"] = B
    a = hm.add_source("A", OWN_URL)
    b = hm.add_source("B", "https://example.com/2")
    hm.set_assignments({a["id"]: True, b["id"]: True})

    hm.delete_provider(a["id"])

    assert hm.assignments() == {b["id"]: True}
    text = hm.hosts_path.read_text(encoding="utf-8")
    assert "four.example" in text and "two.example" not in text


def test_manager_delete_non_source_goes_to_dns_providers(hm, env):
    hm.delete_provider("some-dns")
    assert hm.dns_deleted == ["some-dns"]


def test_manager_delete_builtin_flowseal_goes_to_dns_and_is_not_a_source_delete(hm, env, monkeypatch):
    # для встроенного is_user_source ложен, так что уходит в ветку dns_providers.delete (там KeyError/ошибка)
    def boom(pid):
        raise KeyError(pid)
    monkeypatch.setattr(dns_providers, "delete", boom)
    with pytest.raises(KeyError):
        hm.delete_provider(sp.FLOWSEAL_ID)
    assert [p["id"] for p in sp.providers()][0] == sp.FLOWSEAL_ID


# --- 8. providers() / listing() / read_entries ---------------------------------------

def test_manager_providers_marks_builtin_and_own(hm, env):
    own = hm.add_source("Own", OWN_URL)

    items = hm.providers()

    flow = by_id(items, sp.FLOWSEAL_ID)
    mine = by_id(items, own["id"])
    assert flow["builtin"] is True and flow["type"] == "static" and flow["available"] is True
    assert mine["builtin"] is False and mine["type"] == "static" and mine["available"] is True
    assert mine["auto"] is False and mine["name"] == "Own" and mine["url"] == OWN_URL


def test_manager_visible_providers_hides_only_builtin_hidden(hm, env, monkeypatch):
    own = hm.add_source("Own", OWN_URL)
    monkeypatch.setattr(provider_registry, "hidden_ids", lambda: {sp.FLOWSEAL_ID, own["id"]})
    visible = [p["id"] for p in hm.visible_providers()]
    assert visible == [own["id"]]   # скрыть можно только встроенный; свой остаётся


def test_listing_builtin_flags_and_hosts_lists(env):
    own = sp.add_source("Own", OWN_URL)

    items = provider_registry.listing({own["id"]: True, sp.FLOWSEAL_ID: True})

    flow = by_id(items, sp.FLOWSEAL_ID)
    mine = by_id(items, own["id"])
    assert flow["builtin"] is True and mine["builtin"] is False
    assert flow["kind"] == mine["kind"] == "static"
    assert flow["hosts_lists"] == 1 and mine["hosts_lists"] == 1
    assert flow["hidden"] is False and mine["hidden"] is False


def test_listing_unbound_own_source_has_zero_lists_and_is_never_hidden(env, monkeypatch):
    own = sp.add_source("Own", OWN_URL)
    monkeypatch.setattr(provider_registry, "hidden_ids", lambda: {sp.FLOWSEAL_ID, own["id"]})

    items = provider_registry.listing({})

    assert by_id(items, own["id"])["hosts_lists"] == 0
    assert by_id(items, own["id"])["hidden"] is False
    assert by_id(items, sp.FLOWSEAL_ID)["hidden"] is True


def test_listing_carries_source_info_for_the_links_tab(env):
    own = sp.add_source("Own", OWN_URL)
    env.fetch.responses[OWN_URL] = B
    sp.check(own["id"])
    sp.set_auto(own["id"], True)

    mine = by_id(provider_registry.listing({}), own["id"])

    assert mine["auto"] is True and mine["source"]["check"]["added"] == 2


def test_read_entries_reads_own_source_file_and_rereads_it(env):
    p = sp.add_source("Own", OWN_URL)
    assert hosts_of(sp.read_entries(p["id"])) == hosts_of(sp.parse_hosts_text(A))

    (sp.SOURCES_DIR / f"{p['id']}.txt").write_text("9.9.9.9 edited.example\n", encoding="utf-8")

    assert sp.read_entries(p["id"]) == [{"ip": "9.9.9.9", "host": "edited.example"}]


def test_read_entries_own_source_without_file_is_file_not_found(env):
    p = sp.add_source("Own", OWN_URL)
    (sp.SOURCES_DIR / f"{p['id']}.txt").unlink()
    with pytest.raises(FileNotFoundError):
        sp.read_entries(p["id"])


def test_manager_get_provider_of_own_source_is_static_with_path(hm, env):
    p = hm.add_source("Own", OWN_URL)
    got = hm.get_provider(p["id"])
    assert got["type"] == "static" and got["path"] == sp.SOURCES_DIR / f"{p['id']}.txt"


# --- 9. Api --------------------------------------------------------------------------

class FakeHosts:
    """Менеджер hosts для Api: привязки и счётчик resync; add_source — настоящий."""

    def __init__(self, assignments=None):
        self._assignments = dict(assignments or {})
        self.calls = []

    def assignments(self):
        return self._assignments

    def resync(self):
        self.calls.append("resync")
        return {}

    def add_source(self, name, url):
        return sp.add_source(name, url)


@pytest.fixture
def api(env, monkeypatch):
    monkeypatch.setattr(api_mod.configbackups, "automatic", lambda *a, **kw: nullcontext())
    monkeypatch.setattr(api_mod.service, "is_running", lambda: False)
    monkeypatch.setattr(api_mod, "is_admin", lambda: True)
    log = []
    monkeypatch.setattr(api_mod.applog, "write", lambda msg, *a, **kw: log.append(msg))
    a = api_mod.Api.__new__(api_mod.Api)
    a.hosts = FakeHosts()
    a.log = log
    return a


def test_api_check_returns_provider_with_check(api, env):
    p = sp.add_source("Own", OWN_URL)
    env.fetch.responses[OWN_URL] = B

    res = api.hosts_source_check(p["id"])

    assert res["ok"] is True
    assert res["data"]["source"]["check"]["added"] == 2
    assert api.hosts.calls == []   # проверка ничего не применяет


def test_api_check_error_is_returned_not_raised(api, env):
    p = sp.add_source("Own", OWN_URL)
    env.fetch.responses[OWN_URL] = ChimeraError("err.hosts.source_empty")

    res = api.hosts_source_check(p["id"])

    assert res["ok"] is False and res["code"] == "err.hosts.source_empty"


def test_api_update_bound_and_changed_resyncs_and_applies(api, env):
    p = sp.add_source("Own", OWN_URL)
    api.hosts._assignments = {p["id"]: True}
    env.fetch.responses[OWN_URL] = B

    res = api.hosts_source_update(p["id"])

    assert res["ok"] is True
    assert res["data"]["changed"] is True and res["data"]["applied"] is True
    assert api.hosts.calls == ["resync"]


def test_api_update_bound_but_unchanged_does_not_resync(api, env):
    p = sp.add_source("Own", OWN_URL)
    api.hosts._assignments = {p["id"]: True}

    res = api.hosts_source_update(p["id"])

    assert res["ok"] is True
    assert res["data"]["changed"] is False and res["data"]["applied"] is False
    assert api.hosts.calls == []


def test_api_update_unbound_changed_does_not_resync(api, env):
    p = sp.add_source("Own", OWN_URL)
    env.fetch.responses[OWN_URL] = B

    res = api.hosts_source_update(p["id"])

    assert res["ok"] is True
    assert res["data"]["changed"] is True and res["data"]["applied"] is False
    assert api.hosts.calls == []
    assert (sp.SOURCES_DIR / f"{p['id']}.txt").read_text(encoding="utf-8") == B   # копия всё равно обновлена


def test_api_update_binding_to_other_source_does_not_count(api, env):
    p = sp.add_source("Own", OWN_URL)
    api.hosts._assignments = {"somebody-else": True, p["id"]: False}
    env.fetch.responses[OWN_URL] = B

    assert api.hosts_source_update(p["id"])["data"]["applied"] is False
    assert api.hosts.calls == []


def test_api_update_changed_and_bound_without_admin_is_error(api, env, monkeypatch):
    monkeypatch.setattr(api_mod, "is_admin", lambda: False)
    p = sp.add_source("Own", OWN_URL)
    api.hosts._assignments = {p["id"]: True}
    env.fetch.responses[OWN_URL] = B

    res = api.hosts_source_update(p["id"])

    assert res["ok"] is False and res["code"] == "err.admin.hosts"
    assert api.hosts.calls == []
    # не применить — значит и не качать: свежая копия не должна молча ждать resync
    assert sp.get(p["id"])["path"].read_text(encoding="utf-8") != B


def test_api_update_without_admin_is_fine_when_nothing_to_apply(api, env, monkeypatch):
    monkeypatch.setattr(api_mod, "is_admin", lambda: False)
    p = sp.add_source("Own", OWN_URL)
    env.fetch.responses[OWN_URL] = B   # изменилось, но источник не привязан

    res = api.hosts_source_update(p["id"])

    assert res["ok"] is True and res["data"]["applied"] is False


def test_api_update_builtin_bound_resyncs(api, env):
    api.hosts._assignments = {sp.FLOWSEAL_ID: True}

    res = api.hosts_source_update(sp.FLOWSEAL_ID)

    assert res["data"]["changed"] is True and res["data"]["applied"] is True
    assert api.hosts.calls == ["resync"]


def test_api_update_unknown_source_is_error(api):
    res = api.hosts_source_update("nope")
    assert res["ok"] is False and res["code"] == "err.hosts.static_providers.static_provider_was_not_found"


def test_api_add_creates_source_via_hosts_manager(api, env):
    res = api.hosts_source_add("Own", OWN_URL)

    assert res["ok"] is True
    assert res["data"]["builtin"] is False and res["data"]["name"] == "Own"
    assert sp.is_user_source(res["data"]["id"])


def test_api_add_errors_are_returned(api, env):
    assert api.hosts_source_add("Own", "http://example.com")["code"] == "err.hosts.source_https_only"
    assert api.hosts_source_add("", OWN_URL)["code"] == "err.hosts.source_name_empty"
    api.hosts_source_add("Own", OWN_URL)
    dup = api.hosts_source_add("own", OWN_URL)
    assert dup["ok"] is False and dup["code"] == "err.hosts.source_name_taken"


def test_api_set_auto(api, env):
    p = sp.add_source("Own", OWN_URL)

    on = api.hosts_source_set_auto(p["id"], 1)
    assert on["ok"] is True and on["data"]["auto"] is True
    off = api.hosts_source_set_auto(p["id"], 0)
    assert off["data"]["auto"] is False
    assert api.hosts_source_set_auto(sp.FLOWSEAL_ID, True)["data"]["auto"] is True
    assert api.hosts_source_set_auto("nope", True)["ok"] is False


def test_background_auto_updates_checks_and_skips_unbound(api, env):
    auto = sp.add_source("Auto", "https://example.com/auto")
    manual = sp.add_source("Manual", "https://example.com/manual")
    free = sp.add_source("Free", "https://example.com/free")
    sp.set_auto(auto["id"], True)
    sp.set_auto(free["id"], True)       # автообновление есть, но не привязан — не трогаем
    api.hosts._assignments = {auto["id"]: True, manual["id"]: True}
    for u in ("auto", "manual", "free"):
        env.fetch.responses[f"https://example.com/{u}"] = B
    env.fetch.calls.clear()

    api._hosts_sources_background()

    assert sorted(env.fetch.calls) == ["https://example.com/auto", "https://example.com/manual"]
    # с автообновлением: копия обновлена и применена
    assert (sp.SOURCES_DIR / f"{auto['id']}.txt").read_text(encoding="utf-8") == B
    assert api.hosts.calls == ["resync"]
    # без автообновления: только сверка, копия прежняя
    assert (sp.SOURCES_DIR / f"{manual['id']}.txt").read_text(encoding="utf-8") == A
    chk = by_id(sp.providers(), manual["id"])["source"]["check"]
    assert chk["fresh"] is False and chk["added"] == 2
    # не привязанный — ни скачивания, ни сверки
    assert (sp.SOURCES_DIR / f"{free['id']}.txt").read_text(encoding="utf-8") == A
    assert by_id(sp.providers(), free["id"])["source"]["check"]["added"] == 0


def test_background_builtin_bound_with_auto_updates(api, env):
    sp.set_auto(sp.FLOWSEAL_ID, True)
    api.hosts._assignments = {sp.FLOWSEAL_ID: True}

    api._hosts_sources_background()

    assert env.fetch.calls == [sp.FLOWSEAL_URL]
    assert by_id(sp.providers(), sp.FLOWSEAL_ID)["source"]["copy"] == "fresh"
    assert api.hosts.calls == ["resync"]


def test_background_nothing_bound_does_nothing(api, env):
    sp.add_source("Own", OWN_URL)
    env.fetch.calls.clear()

    api._hosts_sources_background()

    assert env.fetch.calls == [] and api.hosts.calls == []


def test_background_one_failure_does_not_stop_the_rest(api, env):
    broken = sp.add_source("Broken", "https://example.com/broken")
    ok_auto = sp.add_source("OkAuto", "https://example.com/ok-auto")
    ok_manual = sp.add_source("OkManual", "https://example.com/ok-manual")
    sp.set_auto(broken["id"], True)
    sp.set_auto(ok_auto["id"], True)
    api.hosts._assignments = {broken["id"]: True, ok_auto["id"]: True, ok_manual["id"]: True}
    env.fetch.responses["https://example.com/broken"] = RuntimeError("сеть упала")
    env.fetch.responses["https://example.com/ok-auto"] = B
    env.fetch.responses["https://example.com/ok-manual"] = B

    api._hosts_sources_background()   # не должно бросать

    assert (sp.SOURCES_DIR / f"{ok_auto['id']}.txt").read_text(encoding="utf-8") == B
    assert by_id(sp.providers(), ok_manual["id"])["source"]["check"]["added"] == 2
    assert api.hosts.calls == ["resync"]
    assert any("Broken" in line and "сеть упала" in line for line in api.log)


def test_background_failing_check_is_logged_and_next_still_runs(api, env):
    first = sp.add_source("First", "https://example.com/first")
    second = sp.add_source("Second", "https://example.com/second")
    api.hosts._assignments = {first["id"]: True, second["id"]: True}
    env.fetch.responses["https://example.com/first"] = ChimeraError("err.hosts.source_empty")
    env.fetch.responses["https://example.com/second"] = B

    api._hosts_sources_background()

    assert by_id(sp.providers(), second["id"])["source"]["check"]["added"] == 2
    assert len(api.log) == 1 and "First" in api.log[0]


def test_background_without_admin_logs_error_but_keeps_downloaded_copy(api, env, monkeypatch):
    monkeypatch.setattr(api_mod, "is_admin", lambda: False)
    p = sp.add_source("Own", OWN_URL)
    sp.set_auto(p["id"], True)
    api.hosts._assignments = {p["id"]: True}
    env.fetch.responses[OWN_URL] = B

    api._hosts_sources_background()

    assert api.hosts.calls == []
    assert len(api.log) == 1 and "Own" in api.log[0]


# --- 10. классификация методов -------------------------------------------------------

def test_is_read_classification():
    assert api_mod.Api.is_read("hosts_source_check") is True
    for method in ("hosts_source_update", "hosts_source_add", "hosts_source_set_auto"):
        assert api_mod.Api.is_read(method) is False, method
