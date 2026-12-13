"""Перевод стратегий winws1 -> winws2 в программе: modules/winws/port.py.

translate() берёт стратегию в нашем формате winws1 (strategies/winws1/*.txt),
parse_bat() — текст .bat или голые аргументы. Перевод отдельных опций и золотой
перепорт Flowseal проверяет test_port_flowseal.py; здесь главное — инвариант:
После миграции Flowseal на winws2 перевод старых профилей сохраняется по контрольным суммам.
"""

import hashlib
import importlib.util
import json
from pathlib import Path

import pytest

from modules.winws import port

ROOT = Path(__file__).resolve().parent.parent
STRATEGIES = ROOT / "strategies"
SRC = ROOT / "upstream" / "zapret-discord-youtube"
IDS = sorted(p.stem for p in (STRATEGIES / "winws1").glob("*.txt"))


def read(path: Path) -> list[str]:
    return path.read_text(encoding="utf-8").splitlines()


def payload(lines: list[str]) -> list[str]:
    """Строки без комментариев и пустых."""
    return [ln for ln in lines if ln.strip() and not ln.startswith("#")]


# --- инвариант: перевод нашего winws1 = сгенерированный winws2 -----------------


def test_strategies_found():
    assert len(IDS) >= 20


@pytest.mark.parametrize("sid", IDS)
def test_translate_equals_generated_strategy(sid):
    got = port.translate(read(STRATEGIES / "winws1" / ("%s.txt" % sid)))
    known = json.loads((ROOT / "tests" / "winws1-translations.json").read_text(encoding="utf-8"))
    assert hashlib.sha256("\n".join(got).encode()).hexdigest() == known[sid]


@pytest.mark.parametrize("sid", IDS)
def test_translate_ignores_comments_and_blank_lines(sid):
    lines = read(STRATEGIES / "winws1" / ("%s.txt" % sid))
    noisy = ["", "# комментарий"] + [x for ln in lines for x in (ln, "   ", "  # ещё")]
    assert port.translate(noisy) == port.translate(payload(lines))


@pytest.mark.skipif(not (SRC / "general.bat").exists(), reason="сабмодуль upstream/zapret-discord-youtube не инициализирован")
def test_parse_bat_equals_stored_native_profile():
    """parse_bat(.bat Flowseal 2) = сохранённый strategies/<id>.txt (без комментариев)."""
    spec = importlib.util.spec_from_file_location("port_flowseal", ROOT / "tools" / "port_flowseal.py")
    port_flowseal = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(port_flowseal)

    for fname, meta in port_flowseal.STRATS.items():
        bat = SRC / fname
        if not bat.exists():
            continue
        stored = payload(read(STRATEGIES / ("%s.txt" % meta[0])))
        assert port.parse_bat(bat.read_text(encoding="utf-8-sig")) == stored, fname


# --- translate: синтетика -----------------------------------------------------

WF = ["--wf-tcp=80,443", "--wf-udp=443"]


def test_translate_basic_shape():
    out = port.translate([*WF, "--filter-tcp=443", "--hostlist={LISTS}/list-general.txt",
                          "--dpi-desync=fake", "--dpi-desync-fake-tls={ASSETS}/stun.bin", "--dpi-desync-fooling=ts"])
    assert out == [
        "--wf-tcp-out=80,443", "--wf-udp-out=443",
        "--lua-init=@{WINWS}/lua/zapret-lib.lua", "--lua-init=@{WINWS}/lua/zapret-antidpi.lua",
        "--blob=stun_fake:@{ASSETS}/stun.bin",
        "--filter-tcp=443", "--hostlist={LISTS}/list-general.txt",
        "--payload=tls_client_hello", "--lua-desync=fake:blob=stun_fake:tcp_ts=-600000",
    ]


def test_translate_wf_from_anywhere_in_first_profile():
    out = port.translate(["--filter-tcp=443", "--wf-tcp=443", "--dpi-desync=multisplit", "--wf-udp=443,{GAME_UDP_WF}",
                          "--new", "--filter-udp=443"])
    assert out[:2] == ["--wf-tcp-out=443", "--wf-udp-out=443,{GAME_UDP_WF}"]
    assert out.count("--new") == 1
    assert "--wf-tcp=443" not in out


def test_translate_wf_in_later_profile_is_error():
    with pytest.raises(port.PortError, match="--wf-udp"):
        port.translate(["--wf-tcp=443", "--filter-tcp=443", "--new", "--wf-udp=443", "--filter-udp=443"])


def test_translate_without_wf_is_error():
    with pytest.raises(port.PortError, match="--wf-tcp"):
        port.translate(["--filter-tcp=443", "--dpi-desync=multisplit"])


def test_translate_empty_is_error():
    with pytest.raises(port.PortError):
        port.translate(["# только комментарий", "", *WF])


@pytest.mark.parametrize("opt", ["--wf-l3=ipv4", "--debug", "--daemon", "--pidfile=x", "--wf-raw=true"])
def test_translate_unknown_option_names_the_option(opt):
    with pytest.raises(port.PortError) as e:
        port.translate([*WF, opt, "--filter-tcp=443", "--dpi-desync=fake"])
    assert opt in str(e.value)


def test_translate_unknown_option_in_later_profile():
    with pytest.raises(port.PortError, match="--debug"):
        port.translate([*WF, "--filter-tcp=443", "--new", "--filter-udp=443", "--debug"])


def test_translate_unknown_method_and_batch_variable_are_errors():
    with pytest.raises(port.PortError, match="метод"):
        port.translate([*WF, "--filter-tcp=443", "--dpi-desync=disorder2"])
    with pytest.raises(port.PortError, match="переменная"):
        port.translate([*WF, "--filter-tcp=%PORTS%", "--dpi-desync=fake"])
    with pytest.raises(port.PortError, match="переменная"):
        port.translate(["--wf-tcp=80,%GameFilterTCP%", "--filter-tcp=443"])


@pytest.mark.parametrize("path,decl", [
    ("C:/blobs/my fake.bin", "--blob=my_fake:@C:/blobs/my fake.bin"),
    ("C:/blobs/fake1.bin", "--blob=fake1:@C:/blobs/fake1.bin"),
    ("C:\\blobs\\fake1.bin", "--blob=fake1:@C:/blobs/fake1.bin"),
    ("blobs/fake1.bin", "--blob=fake1:@blobs/fake1.bin"),
    ("fake1.bin", "--blob=fake1:@fake1.bin"),
    ("D:/x/payload.dat", "--blob=payload_dat:@D:/x/payload.dat"),
    ("D:/x/tls_clienthello_www_sferum_ru.bin", "--blob=tls_sferum:@D:/x/tls_clienthello_www_sferum_ru.bin"),
])
def test_translate_arbitrary_blob_path(path, decl):
    out = port.translate([*WF, "--filter-udp=443", "--dpi-desync=fake", "--dpi-desync-fake-quic=" + path])
    name = decl.split(":", 1)[0].removeprefix("--blob=")
    assert decl in out
    assert out[-1] == "--lua-desync=fake:blob=%s" % name


def test_translate_blob_name_clash_of_two_paths_is_error():
    with pytest.raises(port.PortError, match="уже занято"):
        port.translate([*WF, "--filter-udp=443", "--dpi-desync=fake",
                        "--dpi-desync-fake-quic=C:/a/x.bin", "--dpi-desync-fake-discord=D:/b/x.bin"])


def test_translate_no_user_ipset_duplicate():
    """В нашем winws1 ipset-user уже стоит в файле — транслятор второй раз не добавляет."""
    lines = [*WF, "--filter-tcp=443", "--ipset={LISTS}/ipset-all.txt", "--ipset={LISTS}/ipset-user.txt", "--dpi-desync=multisplit"]
    out = port.translate(lines)
    assert out.count("--ipset={LISTS}/ipset-user.txt") == 1
    # без ipset-user в источнике его и не появляется
    assert "--ipset={LISTS}/ipset-user.txt" not in port.translate([x for x in lines if "ipset-user" not in x])


def test_translate_profile_add_user_ipset():
    seg = ["--filter-tcp=443", "--ipset={LISTS}/ipset-all.txt", "--dpi-desync=multisplit"]
    assert port.translate_profile(seg)[0].count("--ipset={LISTS}/ipset-user.txt") == 1
    assert port.translate_profile(seg, add_user_ipset=False)[0] == ["--filter-tcp=443", "--ipset={LISTS}/ipset-all.txt"]


def test_translate_our_placeholders_pass_through():
    out = port.translate(["--wf-tcp=443{GAME_TCP_WF}", "--wf-udp=443{GAME_UDP_WF}",
                          "--filter-tcp={GAME_TCP}", "--ipset={LISTS}/ipset-all.txt", "--dpi-desync=multisplit",
                          "--new", "--filter-udp={GAME_UDP}", "--dpi-desync=fake", "--dpi-desync-any-protocol=1"])
    assert out[:2] == ["--wf-tcp-out=443{GAME_TCP_WF}", "--wf-udp-out=443{GAME_UDP_WF}"]
    assert "--filter-tcp={GAME_TCP}" in out and "--filter-udp={GAME_UDP}" in out


def test_translate_skips_empty_profiles():
    out = port.translate([*WF, "--new", "--filter-tcp=443", "--dpi-desync=multisplit", "--new"])
    assert out.count("--new") == 0
    assert "--filter-tcp=443" in out


# --- BlobRegistry.ref -----------------------------------------------------------


def test_blob_ref_assets_forms_are_the_same_blob():
    r = port.BlobRegistry()
    assert r.ref("%BIN%stun.bin") == r.ref("{ASSETS}/stun.bin") == "stun_fake"
    assert r.declarations() == ["--blob=stun_fake:@{ASSETS}/stun.bin"]


def test_blob_ref_declarations_order_unchanged():
    """Известные блобы — в порядке таблицы, новые — по первому упоминанию, hex — в конце."""
    r = port.BlobRegistry()
    r.ref("C:/z/zzz.bin")
    r.ref("{ASSETS}/stun2.bin")
    r.ref("%BIN%quic_initial_www_google_com.bin")
    r.zero(4)
    assert r.declarations() == [
        "--blob=quic_google:@{ASSETS}/quic_initial_www_google_com.bin",
        "--blob=stun_fake2:@{ASSETS}/stun2.bin",
        "--blob=zzz:@C:/z/zzz.bin",
        "--blob=zero4:0x00000000",
    ]


def test_blob_ref_simple_values():
    r = port.BlobRegistry()
    assert r.ref("!") == port.STD_TLS
    assert r.ref("0xAB01") == "0xAB01"
    assert r.declarations() == []


@pytest.mark.parametrize("val", ["", "0xZZ", "a+b.bin", "@x.bin", "C:/dir/", "{ASSETS}/", "%X%/a.bin",
                                 "{ASSETS}/foo.dat", "C:/fake_default_tls.bin", "C:/zero64.bin", "C:/.bin"])
def test_blob_ref_rejects(val):
    with pytest.raises(port.PortError):
        port.BlobRegistry().ref(val)


# --- parse_bat ------------------------------------------------------------------

BAT = '''@echo off
set "BIN=%~dp0bin\\"
set "LISTS=%~dp0lists\\"
taskkill /IM winws.exe /F >nul 2>&1
start "zapret: %~n0" /min "%BIN%winws.exe" --wf-tcp=80,443,%GameFilterTCP% --wf-udp=443,%GameFilterUDP% ^
--filter-udp=443 --hostlist="%LISTS%list-general.txt" --dpi-desync=fake ^
--dpi-desync-fake-quic="%BIN%quic_initial_www_google_com.bin" --new ^
--filter-tcp=%GameFilterTCP% --ipset="%LISTS%ipset-all.txt" ^
--dpi-desync=multisplit --dpi-desync-split-pos=1 --new --filter-udp=%GameFilterUDP% --dpi-desync=fake
echo done
'''


def test_parse_bat_bat_file():
    assert port.parse_bat(BAT) == [
        "--wf-tcp=80,443{GAME_TCP_WF}", "--wf-udp=443{GAME_UDP_WF}",
        "--filter-udp=443", "--hostlist={LISTS}/list-general.txt", "--dpi-desync=fake",
        "--dpi-desync-fake-quic={ASSETS}/quic_initial_www_google_com.bin", "--new",
        "--filter-tcp={GAME_TCP}", "--ipset={LISTS}/ipset-all.txt", "--ipset={LISTS}/ipset-user.txt",
        "--dpi-desync=multisplit", "--dpi-desync-split-pos=1", "--new", "--filter-udp={GAME_UDP}", "--dpi-desync=fake",
    ]


def test_parse_bat_result_goes_straight_into_translate():
    out = port.translate(port.parse_bat(BAT))
    assert out[:2] == ["--wf-tcp-out=80,443{GAME_TCP_WF}", "--wf-udp-out=443{GAME_UDP_WF}"]
    assert "--blob=quic_google:@{ASSETS}/quic_initial_www_google_com.bin" in out
    assert out.count("--ipset={LISTS}/ipset-user.txt") == 1


def test_parse_bat_crlf_and_exe_without_quotes():
    text = 'start "x" /min C:\\zapret\\winws.exe --wf-tcp=443 ^\r\n  --filter-tcp=443 ^\r\n  --dpi-desync=fake\r\n'
    assert port.parse_bat(text) == ["--wf-tcp=443", "--filter-tcp=443", "--dpi-desync=fake"]


def test_parse_bat_bare_arguments():
    one = port.parse_bat('--wf-tcp=443 --filter-tcp=443 --dpi-desync=fake --dpi-desync-fake-tls="%BIN%stun.bin"')
    assert one == ["--wf-tcp=443", "--filter-tcp=443", "--dpi-desync=fake", "--dpi-desync-fake-tls={ASSETS}/stun.bin"]
    multi = port.parse_bat("--wf-tcp=443 ^\n--filter-tcp=443 ^\n   --dpi-desync=fake\n")
    assert multi == ["--wf-tcp=443", "--filter-tcp=443", "--dpi-desync=fake"]
    assert port.parse_bat("--wf-tcp=443\n--filter-tcp=443\n") == ["--wf-tcp=443", "--filter-tcp=443"]


def test_parse_bat_quotes_with_spaces_stay_one_token():
    out = port.parse_bat('--dpi-desync-fake-tls="C:\\My Dir\\fake.bin" --filter-tcp=443')
    assert out == ["--dpi-desync-fake-tls=C:\\My Dir\\fake.bin", "--filter-tcp=443"]


def test_parse_bat_game_filters_only_in_their_places():
    assert port.parse_bat("--filter-tcp=%GameFilterTCP% --filter-udp=%GameFilterUDP%") == [
        "--filter-tcp={GAME_TCP}", "--filter-udp={GAME_UDP}"]


@pytest.mark.parametrize("text", [
    "--filter-tcp=%PORTS% --dpi-desync=fake",
    '--hostlist="%~dp0list.txt"',
    "--wf-tcp=80,%PORTS%",
    "--wf-tcp=%GameFilterTCP%",
    "--dpi-desync-fake-tls=%MYDIR%x.bin",
])
def test_parse_bat_unknown_variable_is_error(text):
    with pytest.raises(port.PortError, match="переменн"):
        port.parse_bat(text)


@pytest.mark.parametrize("text", ["", "   \n\n", "taskkill /IM winws.exe /F", "echo winws.exe"])
def test_parse_bat_nothing_to_parse(text):
    with pytest.raises(port.PortError):
        port.parse_bat(text)


def test_parse_bat_unknown_option_is_caught_by_translate():
    """parse_bat только приводит формат; неизвестную опцию называет translate."""
    lines = port.parse_bat("--wf-tcp=443 --wf-l3=ipv4 --filter-tcp=443 --dpi-desync=fake")
    with pytest.raises(port.PortError, match="--wf-l3"):
        port.translate(lines)
