"""Генератор стратегий tools/port_flowseal.py (ядро перевода — modules/winws/port.py).

Две части:
* перевод отдельных профилей winws1 -> winws2 на маленьких синтетических
  фрагментах .bat (поведение nfqws1 сверено с исходниками bol-van/zapret);
* «золотой» перепорт сабмодуля upstream/zapret-discord-youtube во временную
  папку: должен дать БАЙТ-В-БАЙТ те же strategies/, что лежат в репозитории.
  Если это не так — либо кто-то поправил сгенерированный .txt руками (и правка
  потеряется при следующем перепорте), либо генератор разошёлся с исходником.

Реальная strategies/ не трогается — main()/sync_resources() пишут только в
tmp_path (параметр `out`). Если сабмодуль не инициализирован — золотые тесты
скипаются.
"""

import importlib.util
from pathlib import Path

import pytest

from modules.winws import port as core

ROOT = Path(__file__).resolve().parent.parent
STRATEGIES_DIR = ROOT / "strategies"
SRC = ROOT / "upstream" / "zapret-discord-youtube"

spec = importlib.util.spec_from_file_location("port_flowseal", ROOT / "tools" / "port_flowseal.py")
port_flowseal = importlib.util.module_from_spec(spec)
spec.loader.exec_module(port_flowseal)
P = port_flowseal
C = core  # ядро перевода: modules/winws/port.py

needs_src = pytest.mark.skipif(
    not (SRC / "general.bat").exists(),
    reason="сабмодуль upstream/zapret-discord-youtube не инициализирован",
)

GAME_TCP = ["--filter-tcp=%GameFilterTCP%", '--ipset="%LISTS%ipset-all.txt"']
GAME_UDP = ["--filter-udp=%GameFilterUDP%", '--ipset="%LISTS%ipset-all.txt"']


def lua(*toks, blobs=None):
    return C.translate_profile([t.replace('"', "") for t in toks], blobs)[1]


def groups(lines):
    """--payload -> строки --lua-desync под ним (порядок сохраняется)."""
    out, cur = [], None
    for ln in lines:
        if ln.startswith("--payload="):
            cur = (ln.split("=", 1)[1], [])
            out.append(cur)
        elif ln.startswith("--lua-desync="):
            assert cur is not None, "lua-desync без --payload: %s" % ln
            cur[1].append(ln.split("=", 1)[1])
    return out


def bat(tmp_path, *profiles, name="general.bat"):
    """Синтетический .bat Flowseal из профилей (списков аргументов)."""
    lines = ['start "zapret: %~n0" /min "%BIN%winws.exe" --wf-tcp=80,443,%GameFilterTCP% '
             "--wf-udp=443,%GameFilterUDP% ^"]
    for i, p in enumerate(profiles):
        lines.append(" ".join(p) + (" --new ^" if i < len(profiles) - 1 else ""))
    path = tmp_path / name
    path.write_text("@echo off\n" + "\n".join(lines) + "\n", encoding="utf-8")
    return path


# --- any-protocol: раскладка по протоколам, как в nfqws1 -----------------------


def test_any_protocol_tcp_splits_fakes_by_protocol():
    out = lua(*GAME_TCP, "--dpi-desync=fake,multisplit", "--dpi-desync-any-protocol=1",
              "--dpi-desync-split-pos=1", "--dpi-desync-fooling=ts",
              '--dpi-desync-fake-tls="%BIN%stun.bin"', '--dpi-desync-fake-http="%BIN%tls_clienthello_www_google_com.bin"',
              '--dpi-desync-fake-unknown="%BIN%stun2.bin"')
    g = groups(out)
    assert [p for p, _ in g] == ["tls_client_hello", "http_req", "known,unknown"]
    assert g[0][1] == ["fake:blob=stun_fake:tcp_ts=-600000"]
    assert g[1][1] == ["fake:blob=tls_google:tcp_ts=-600000"]
    # «прочее» nfqws1 = всё непустое, кроме HTTP/TLS: winws2 знает больше протоколов
    # (xmpp, mtproto, bt), nfqws1 считал их неизвестными
    assert g[2][1] == ["fake:blob=stun_fake2:tcp_ts=-600000:payload=~empty,http_req,tls_client_hello",
                       "multisplit:pos=1:payload=known,unknown"]
    assert "--payload=all" not in out


def test_any_protocol_never_touches_empty_packets():
    """SYN и голые ACK (пейлоад empty) не фейкуются и не режутся: ни --payload=all,
    ни функций без payload-аргумента под фильтром, пропускающим empty."""
    for toks in (
        [*GAME_TCP, "--dpi-desync=multisplit", "--dpi-desync-any-protocol=1"],
        [*GAME_TCP, "--dpi-desync=fake,hostfakesplit", "--dpi-desync-any-protocol=1"],
        [*GAME_UDP, "--dpi-desync=fake", "--dpi-desync-any-protocol=1",
         '--dpi-desync-fake-unknown-udp="%BIN%ACTIVE_GAME_UDP.bin"'],
    ):
        for payload, funcs in groups(lua(*toks)):
            assert payload not in ("all", "empty")
            for f in funcs:
                if payload == "known,unknown":
                    assert ":payload=" in f, f


def test_any_protocol_split_only_gets_unknown_payload():
    out = lua(*GAME_TCP, "--dpi-desync=multisplit", "--dpi-desync-any-protocol=1", "--dpi-desync-cutoff=n3",
              "--dpi-desync-split-seqovl=568", "--dpi-desync-split-pos=1",
              '--dpi-desync-split-seqovl-pattern="%BIN%tls_clienthello_4pda_to.bin"')
    assert out == ["--out-range=<n3", "--payload=known,unknown",
                   "--lua-desync=multisplit:pos=1:seqovl=568:seqovl_pattern=tls_4pda:payload=known,unknown"]


def test_without_any_protocol_only_known_payloads():
    out = lua("--filter-tcp=80,443", "--dpi-desync=fake,multisplit", '--dpi-desync-fake-tls="%BIN%stun.bin"',
              '--dpi-desync-fake-http="%BIN%stun.bin"', '--dpi-desync-fake-unknown="%BIN%stun2.bin"')
    # fake-unknown без any-protocol nfqws1 не использует
    assert groups(out) == [("tls_client_hello", ["fake:blob=stun_fake"]),
                           ("http_req", ["fake:blob=stun_fake"]),
                           ("tls_client_hello,http_req", ["multisplit"])]
    assert all(":payload=" not in ln for ln in out)


def test_same_blob_for_tls_and_http_is_not_collapsed():
    """Раньше при any-protocol оба фейка попадали под --payload=all и схлопывались.
    Теперь у каждого протокола своя группа — по одному фейку на пакет, как в nfqws1."""
    g = groups(lua(*GAME_TCP, "--dpi-desync=fake", "--dpi-desync-any-protocol=1",
                   '--dpi-desync-fake-tls="%BIN%stun.bin"', '--dpi-desync-fake-http="%BIN%stun.bin"',
                   '--dpi-desync-fake-unknown="%BIN%stun.bin"'))
    assert [len(f) for _, f in g] == [1, 1, 1]


def test_any_protocol_udp_groups_like_nfqws1():
    blobs = C.BlobRegistry()
    g = groups(lua(*GAME_UDP, "--dpi-desync=fake", "--dpi-desync-repeats=12", "--dpi-desync-any-protocol=1",
                   '--dpi-desync-fake-unknown-udp="%BIN%ACTIVE_GAME_UDP.bin"', "--dpi-desync-cutoff=n2", blobs=blobs))
    assert g == [
        ("quic_initial", ["fake:blob=fake_default_quic:repeats=12"]),
        ("wireguard_initiation,dht,discord_ip_discovery,stun", ["fake:blob=zero64:repeats=12"]),
        ("known,unknown", ["fake:blob=udp_game:repeats=12:payload="
                           "~empty,quic_initial,wireguard_initiation,dht,discord_ip_discovery,stun"]),
    ]
    assert "--blob=zero64:0x" + "00" * 64 in blobs.declarations()


def test_udp_filter_l7_limits_default_groups():
    g = groups(lua("--filter-udp=50000-50100", "--filter-l7=discord,stun,unknown", "--dpi-desync=fake",
                   "--dpi-desync-any-protocol=1", '--dpi-desync-fake-discord="%BIN%quic_initial_www_google_com.bin"',
                   '--dpi-desync-fake-discord="%BIN%ACTIVE_DISCORD_UDP.bin"',
                   '--dpi-desync-fake-stun="%BIN%ACTIVE_DISCORD_UDP.bin"',
                   '--dpi-desync-fake-unknown-udp="%BIN%ACTIVE_DISCORD_UDP.bin"'))
    assert [p for p, _ in g] == ["discord_ip_discovery", "stun", "known,unknown"]
    assert g[0][1] == ["fake:blob=quic_google", "fake:blob=udp_discord"]


def test_udp_discord_and_stun_with_same_blobs_share_group():
    assert lua("--filter-udp=50000-50100", "--filter-l7=discord,stun", "--dpi-desync=fake",
               '--dpi-desync-fake-discord="%BIN%ACTIVE_DISCORD_UDP.bin"',
               '--dpi-desync-fake-stun="%BIN%ACTIVE_DISCORD_UDP.bin"', "--dpi-desync-repeats=6") == [
        "--payload=discord_ip_discovery,stun", "--lua-desync=fake:blob=udp_discord:repeats=6"]


# --- fake-unknown (TCP) ---------------------------------------------------------


def test_fake_unknown_default_is_256_zero_bytes():
    blobs = C.BlobRegistry()
    g = groups(lua(*GAME_TCP, "--dpi-desync=fake", "--dpi-desync-any-protocol=1",
                   '--dpi-desync-fake-tls="%BIN%stun.bin"', blobs=blobs))
    assert g[-1] == ("known,unknown", ["fake:blob=zero256:payload=~empty,http_req,tls_client_hello"])
    # HTTP без fake-http — стандартный HTTP-фейк (= fake_http_request_default nfqws1)
    assert g[1] == ("http_req", ["fake:blob=fake_default_http"])
    assert "--blob=zero256:0x" + "00" * 256 in blobs.declarations()


def test_fake_unknown_keeps_all_blobs_in_order():
    g = groups(lua(*GAME_TCP, "--dpi-desync=fake", "--dpi-desync-any-protocol=1",
                   "--dpi-desync-fake-unknown=0x00000000", '--dpi-desync-fake-unknown="%BIN%stun.bin"'))
    assert [f.split(":")[1] for f in g[-1][1]] == ["blob=0x00000000", "blob=stun_fake"]


# --- cutoff ---------------------------------------------------------------------


@pytest.mark.parametrize("cutoff,expected", [("n3", "--out-range=<n3"), ("d2", "--out-range=<d2"),
                                             ("s5000", "--out-range=<s5000")])
def test_cutoff_is_exclusive_bound(cutoff, expected):
    out = lua(*GAME_UDP, "--dpi-desync=fake", "--dpi-desync-any-protocol=1", "--dpi-desync-cutoff=" + cutoff)
    assert out[0] == expected


def test_cutoff_unknown_mode_raises():
    with pytest.raises(C.PortError):
        lua(*GAME_UDP, "--dpi-desync=fake", "--dpi-desync-cutoff=x3")


# --- fooling --------------------------------------------------------------------


def test_badseq_breaks_seq_and_ack_like_nfqws1():
    out = lua("--filter-tcp=443", "--dpi-desync=fake", "--dpi-desync-fooling=badseq",
              "--dpi-desync-badseq-increment=2", '--dpi-desync-fake-tls="%BIN%stun.bin"')
    assert out[-1] == "--lua-desync=fake:blob=stun_fake:tcp_seq=2:tcp_ack=-66000:tcp_ts_up"


def test_badseq_defaults_and_badack_override():
    out = lua("--filter-tcp=443", "--dpi-desync=fake", "--dpi-desync-fooling=badseq",
              '--dpi-desync-fake-tls="%BIN%stun.bin"')
    assert out[-1].endswith(":tcp_seq=-10000:tcp_ack=-66000:tcp_ts_up")
    out = lua("--filter-tcp=443", "--dpi-desync=fake", "--dpi-desync-fooling=badseq",
              "--dpi-desync-badseq-increment=0", "--dpi-desync-badack-increment=-5",
              '--dpi-desync-fake-tls="%BIN%stun.bin"')
    assert out[-1].endswith(":blob=stun_fake:tcp_ack=-5:tcp_ts_up")


def test_ts_fooling_uses_nfqws1_default_increment():
    out = lua("--filter-tcp=443", "--dpi-desync=fake", "--dpi-desync-fooling=ts,md5sig",
              '--dpi-desync-fake-tls="%BIN%stun.bin"')
    assert out[-1] == "--lua-desync=fake:blob=stun_fake:tcp_ts=-600000:tcp_md5"
    out = lua("--filter-tcp=443", "--dpi-desync=fake", "--dpi-desync-fooling=ts", "--dpi-desync-ts-increment=-7",
              '--dpi-desync-fake-tls="%BIN%stun.bin"')
    assert out[-1].endswith(":tcp_ts=-7")


def test_unknown_fooling_raises():
    with pytest.raises(C.PortError):
        lua("--filter-tcp=443", "--dpi-desync=fake", "--dpi-desync-fooling=hopbyhop")


def test_fooling_goes_to_fakes_not_to_real_segments():
    g = groups(lua("--filter-tcp=443", "--dpi-desync=fake,multisplit", "--dpi-desync-fooling=ts",
                   "--dpi-desync-repeats=6", "--ip-id=zero", '--dpi-desync-fake-tls="%BIN%stun.bin"'))
    assert g[0][1][-1] == "multisplit:ip_id=zero"


# --- fake-tls и tls-mod ---------------------------------------------------------


def _tls_fakes(*toks):
    g = groups(lua("--filter-tcp=443", "--dpi-desync=fake", *toks))
    return g[0][1]


def test_fake_tls_bang_is_standard_fake():
    # nfqws1 '!' = встроенный fake_tls_clienthello_default; без tls-mod модов нет
    assert _tls_fakes("--dpi-desync-fake-tls=!") == ["fake:blob=fake_default_tls"]


def test_default_tls_fake_gets_compat_mods_without_tls_mod():
    # nfqws1 onetime_tls_mod: фейк по умолчанию без tls-mod -> rnd,rndsni,dupsid
    assert _tls_fakes() == ["fake:blob=fake_default_tls:tls_mod=rnd,rndsni,dupsid"]


def test_tls_mod_without_fake_tls_applies_to_standard_fake():
    assert _tls_fakes("--dpi-desync-fake-tls-mod=rnd,dupsid,sni=ya.ru") == [
        "fake:blob=fake_default_tls:tls_mod=rnd,dupsid,sni=ya.ru"]
    assert _tls_fakes("--dpi-desync-fake-tls-mod=none") == ["fake:blob=fake_default_tls"]


def test_custom_fake_without_mod_has_no_mods():
    assert _tls_fakes('--dpi-desync-fake-tls="%BIN%tls_clienthello_www_google_com.bin"') == [
        "fake:blob=tls_google"]


def test_tls_mod_order_follows_nfqws1():
    # мод после фейка переписывает только последний заданный фейк
    assert _tls_fakes("--dpi-desync-fake-tls=0x00000000", "--dpi-desync-fake-tls=!",
                      "--dpi-desync-fake-tls-mod=rnd,dupsid,sni=www.google.com") == [
        "fake:blob=0x00000000", "fake:blob=fake_default_tls:tls_mod=rnd,dupsid,sni=www.google.com"]
    # мод до фейка достаётся всем следующим
    assert _tls_fakes("--dpi-desync-fake-tls-mod=rnd", '--dpi-desync-fake-tls="%BIN%stun.bin"') == [
        "fake:blob=stun_fake:tls_mod=rnd"]


# --- hostfakesplit --------------------------------------------------------------


def test_hostfakesplit_altorder_drops_second_fake():
    out = lua("--filter-tcp=443", "--dpi-desync=hostfakesplit", "--dpi-desync-fooling=ts",
              "--dpi-desync-hostfakesplit-mod=host=mail.ru,altorder=1")
    assert out[-1] == "--lua-desync=hostfakesplit:host=mail.ru:nofake2:tcp_ts=-600000"


def test_hostfakesplit_midhost_is_separate_option():
    out = lua("--filter-tcp=443", "--dpi-desync=hostfakesplit", "--dpi-desync-hostfakesplit-mod=host=ya.ru",
              "--dpi-desync-hostfakesplit-midhost=midsld")
    assert out[-1] == "--lua-desync=hostfakesplit:host=ya.ru:midhost=midsld"


def test_hostfakesplit_unknown_mod_raises():
    with pytest.raises(C.PortError):
        lua("--filter-tcp=443", "--dpi-desync=hostfakesplit", "--dpi-desync-hostfakesplit-mod=midhost=sld")


# --- белый список и syndata -----------------------------------------------------


@pytest.mark.parametrize("tok", ["--dpi-desync-start=n2", "--dpi-desync-ttl=5", "--dpi-desync-fakedsplit-mod=altorder=1",
                                 "--dup=1", "--hostcase"])
def test_unknown_option_raises(tok):
    with pytest.raises(C.PortError, match="неизвестная опция"):
        lua("--filter-tcp=443", "--dpi-desync=fake", tok)


@pytest.mark.parametrize("method", ["split2", "fake,disorder", "rst", "fakeknown"])
def test_unknown_method_raises(method):
    with pytest.raises(C.PortError, match="метод"):
        lua("--filter-tcp=443", "--dpi-desync=" + method)


def test_fakedsplit_with_position_list_raises():
    with pytest.raises(C.PortError):
        lua("--filter-tcp=443", "--dpi-desync=fakedsplit", "--dpi-desync-split-pos=1,midsld")


def test_syndata_runs_on_syn_with_repeats_and_blob():
    out = lua(*GAME_TCP, "--dpi-desync=syndata,multidisorder", "--dpi-desync-any-protocol=1",
              "--dpi-desync-cutoff=n4", "--dpi-desync-repeats=3", "--dpi-desync-fooling=ts", "--ip-id=zero",
              "--dpi-desync-fake-syndata=0x1603")
    assert out == [
        "--out-range=<n4",
        # пейлоад SYN — empty; fooling nfqws1 к syndata не применял, ip_id у syndata в winws2 нет
        "--payload=empty", "--lua-desync=syndata:blob=0x1603:repeats=3",
        "--payload=known,unknown", "--lua-desync=multidisorder_legacy:ip_id=zero:payload=known,unknown",
    ]


def test_syndata_without_any_protocol():
    assert lua("--filter-tcp=80,443", "--dpi-desync=syndata,multidisorder") == [
        "--payload=empty", "--lua-desync=syndata",
        "--payload=tls_client_hello,http_req", "--lua-desync=multidisorder_legacy"]


# --- блобы ----------------------------------------------------------------------


@pytest.mark.parametrize("fname,name", [
    ("tls_clienthello_www_google_com.bin", "tls_google"),        # из таблицы
    ("tls_clienthello_max_ru.bin", "tls_max"),
    ("tls_clienthello_www_sferum_ru.bin", "tls_sferum"),         # выведено из имени
    ("tls_clienthello_steam_chat_com.bin", "tls_steam_chat"),
    ("quic_initial_lemana_pro.bin", "quic_lemana"),
    ("quic_initial_5ka_ru.bin", "quic_5ka"),
    ("ACTIVE_GAME_UDP.bin", "udp_game"),
    ("NEW-ONE.bin", "NEW_ONE"),
    ("9lives.bin", "b_9lives"),
])
def test_blob_name(fname, name):
    assert C.blob_name(fname) == name


def test_new_blob_is_declared_by_file_name(tmp_path):
    path = bat(tmp_path, ["--filter-tcp=443", "--dpi-desync=fake",
                          '--dpi-desync-fake-tls="%BIN%tls_clienthello_www_sferum_ru.bin"'])
    text = P.render(path, ("x", "X", 1, "d"))
    assert "--blob=tls_sferum:@{ASSETS}/tls_clienthello_www_sferum_ru.bin" in text.splitlines()
    assert "--lua-desync=fake:blob=tls_sferum" in text.splitlines()


def test_render_all_is_atomic(tmp_path):
    src = tmp_path / "src"
    src.mkdir()
    (src / "bin").mkdir()
    (src / "lists").mkdir()
    bat(src, ["--filter-tcp=443", "--dpi-desync=fake"], name="general.bat")
    bat(src, ["--filter-tcp=443", "--dpi-desync=fake", "--dpi-desync-bogus=1"], name="general (ALT).bat")
    out = tmp_path / "out"
    with pytest.raises(C.PortError, match=r"general \(ALT\)\.bat"):
        P.main(src=src, out=out)
    assert not out.exists()


# --- режим zapret1 --------------------------------------------------------------


def test_winws1_copy_keeps_original_args_with_placeholders(tmp_path):
    path = bat(tmp_path,
               ["--filter-tcp=80,443", '--hostlist="%LISTS%list-general.txt"', '--ipset="%LISTS%ipset-all.txt"',
                "--dpi-desync=fake", '--dpi-desync-fake-tls="%BIN%tls_clienthello_www_google_com.bin"',
                "--dpi-desync-fake-tls=^!"],
               ["--filter-udp=%GameFilterUDP%", "--dpi-desync=fake", "--dpi-desync-any-protocol=1"])
    lines = P.render_winws1(path, ("x", "X", 7, "d")).splitlines()
    assert lines[:4] == ["# name: X", "# desc: d", lines[2], "# order: 7"]
    args = [ln for ln in lines if ln and not ln.startswith("#")]
    assert args == [
        "--wf-tcp=80,443{GAME_TCP_WF}", "--wf-udp=443{GAME_UDP_WF}",
        "--filter-tcp=80,443", "--hostlist={LISTS}/list-general.txt",
        "--ipset={LISTS}/ipset-all.txt", "--ipset={LISTS}/ipset-user.txt",
        "--dpi-desync=fake", "--dpi-desync-fake-tls={ASSETS}/tls_clienthello_www_google_com.bin",
        "--dpi-desync-fake-tls=!",
        "--new",
        "--filter-udp={GAME_UDP}", "--dpi-desync=fake", "--dpi-desync-any-protocol=1",
    ]
    assert not any("%" in a for a in args)


# --- перепорт тега целиком ------------------------------------------------------


@needs_src
def test_generated_strategy_ids_match_stratsdict():
    """STRATS — единственный источник того, какие id генератор производит."""
    generated_ids = {meta[0] for meta in P.STRATS.values()}
    on_disk = {p.stem for p in STRATEGIES_DIR.glob("*.txt")}
    # default.txt — ручная стратегия, генератором не производится и не трогается
    assert "default" in on_disk
    assert "default" not in generated_ids
    assert generated_ids == on_disk - {"default"}
    assert generated_ids == {p.stem for p in (STRATEGIES_DIR / "winws1").glob("*.txt")}


@needs_src
def test_full_report_is_deterministic(tmp_path):
    P.main(src=SRC, out=tmp_path / "a")
    P.main(src=SRC, out=tmp_path / "b")
    a = {p.relative_to(tmp_path / "a"): p.read_bytes() for p in (tmp_path / "a").rglob("*") if p.is_file()}
    b = {p.relative_to(tmp_path / "b"): p.read_bytes() for p in (tmp_path / "b").rglob("*") if p.is_file()}
    assert a == b


@needs_src
def test_report_matches_current_strategies(tmp_path):
    P.main(src=SRC, out=tmp_path)

    ids = sorted(meta[0] for meta in P.STRATS.values())
    expected = [i + ".txt" for i in ids] + ["winws1/%s.txt" % i for i in ids]
    generated = sorted(p.relative_to(tmp_path).as_posix() for p in tmp_path.rglob("*.txt")
                       if p.parent.name in (tmp_path.name, "winws1"))
    assert generated == sorted(expected)

    mismatches = []
    for name in expected:
        want = (STRATEGIES_DIR / name).read_text(encoding="utf-8")
        got = (tmp_path / name).read_text(encoding="utf-8")
        if want != got:
            mismatches.append(name)
    assert not mismatches, f"перепорт разошёлся с strategies/ для: {mismatches}"


@needs_src
def test_every_declared_blob_file_is_synced(tmp_path):
    P.main(src=SRC, out=tmp_path)
    for txt in tmp_path.glob("*.txt"):
        for ln in txt.read_text(encoding="utf-8").splitlines():
            if ln.startswith("--blob=") and "@{ASSETS}/" in ln:
                assert (tmp_path / "assets" / ln.split("@{ASSETS}/", 1)[1]).is_file(), ln


@needs_src
def test_generated_files_ship_with_data_updates(tmp_path):
    """Всё, что пишет генератор (кроме слотов пользователя), доезжает обновлением данных."""
    from modules import dataupdate

    P.main(src=SRC, out=tmp_path)
    rels = ["strategies/" + p.relative_to(tmp_path).as_posix() for p in tmp_path.rglob("*") if p.is_file()]
    missing = [r for r in rels if not dataupdate.is_data_path(r) and r not in dataupdate.USER_FILES]
    assert not missing
    assert "strategies/winws1/general.txt" in rels and "strategies/hosts/flowseal.txt" in rels


@needs_src
def test_flowseal_hosts_synced(tmp_path):
    P.sync_resources(SRC, tmp_path)
    assert (tmp_path / "hosts" / "flowseal.txt").read_bytes() == (SRC / ".service" / "hosts").read_bytes()
    assert (tmp_path / "hostlists" / "list-general.txt").is_file()


def test_sync_keeps_chosen_active_slot(tmp_path):
    src, out = tmp_path / "src", tmp_path / "out"
    (src / "bin").mkdir(parents=True)
    (src / "bin" / "ACTIVE_GAME_UDP.bin").write_bytes(b"flowseal")
    (src / "bin" / "ACTIVE_DISCORD_UDP.bin").write_bytes(b"flowseal")
    (src / "bin" / "stun.bin").write_bytes(b"new")
    (out / "assets").mkdir(parents=True)
    (out / "assets" / "ACTIVE_GAME_UDP.bin").write_bytes(b"chosen")
    (out / "assets" / "stun.bin").write_bytes(b"old")
    P.sync_resources(src, out)
    assert (out / "assets" / "ACTIVE_GAME_UDP.bin").read_bytes() == b"chosen"  # выбор не откатывается
    assert (out / "assets" / "ACTIVE_DISCORD_UDP.bin").read_bytes() == b"flowseal"  # нет слота — создаётся
    assert (out / "assets" / "stun.bin").read_bytes() == b"new"


@needs_src
def test_default_strategy_not_touched_by_generator(tmp_path):
    """Ручная стратегия default.txt не должна появляться в выходной папке генератора."""
    P.main(src=SRC, out=tmp_path)
    assert not (tmp_path / "default.txt").exists()
