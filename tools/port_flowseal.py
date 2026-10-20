#!/usr/bin/env python3
"""Портирование стратегий Flowseal (winws1/.bat) -> формат CHIMERA (winws2/.txt).

Зачем генератор, а не ручная правка: каждая стратегия Flowseal — это 7-9 профилей
с десятками числовых параметров (repeats, split-pos, seqovl, cutoff). Переписывать
их руками 1:1 для 20 файлов — гарантированные опечатки. Транслятор читает .bat и
МЕХАНИЧЕСКИ переводит winws1 --dpi-desync-* в winws2 --lua-desync. Числа берутся
прямо из источника => перевод дословный. Файл оставлен для аудита/регенерации.

Кроме перевода генератор кладёт оригинальные аргументы winws1 каждой стратегии в
strategies/winws1/<id>.txt (режим zapret1: те же профили на winws.exe из
bol-van/zapret), синхронизирует блобы, хостлисты и hosts Flowseal.

Соответствия (выверены по upstream/zapret2: docs/manual.en.md, docs/readme.md
«Примеры портирования стратегий nfqws1», lua/zapret-antidpi.lua, lua/zapret-lib.lua;
поведение nfqws1 — по исходникам bol-van/zapret: nfq/desync.c, params.c, nfqws.c):
  --dpi-desync=fake                 -> --lua-desync=fake:blob=<имя> (группа на каждый протокол)
  --dpi-desync=multisplit           -> --lua-desync=multisplit:pos=P:seqovl=S:seqovl_pattern=<blob>
  --dpi-desync=multidisorder        -> --lua-desync=multidisorder_legacy:pos=... (порядок 1:1 с nfqws1)
  --dpi-desync=fakedsplit           -> --lua-desync=fakedsplit:pos=P:pattern=<blob> (+fooling+repeats)
  --dpi-desync=hostfakesplit        -> --lua-desync=hostfakesplit:host=H[:midhost=M][:nofake2]
  --dpi-desync=syndata              -> --payload=empty + --lua-desync=syndata[:blob=..][:repeats=N]
  fooling=ts                        -> tcp_ts=-600000 (TS_INCREMENT_DEFAULT nfqws1)
  fooling=badseq                    -> tcp_seq=N:tcp_ack=-66000:tcp_ts_up
  fooling=md5sig / badsum / datanoack -> tcp_md5 / badsum / tcp_flags_unset=ACK
  --ip-id=zero|rnd|seq              -> ip_id=...
  --dpi-desync-cutoff=nN (dN, sN)   -> --out-range=<nN (граница не включается, как в nfqws1)
  --dpi-desync-fake-tls=!           -> blob=fake_default_tls (побайтно = fake_tls_clienthello_default)

Раскладка по протоколам (как в nfqws1, desync.c). nfqws1 выбирает набор фейков по
протоколу пакета: TCP — HTTP -> fake-http, TLS -> fake-tls, прочее -> fake-unknown
(по умолчанию 256 нулей); UDP — QUIC, WireGuard, DHT, Discord, STUN — свои наборы
(по умолчанию 0x40+619 нулей для QUIC и 64 нуля для остальных), прочее ->
fake-unknown-udp. Без --dpi-desync-any-protocol трогаются только известные протоколы,
с ним — любые непустые пакеты. В winws2 функции zapret-antidpi.lua по умолчанию
работают только по "known" пейлоадам (payload_match_filter), а --payload=all уровня
профиля этого НЕ меняет: без явного payload-аргумента неопознанный трафик молча
пропускался бы. Поэтому:
  * каждый протокол — своя группа --payload=<тип> со своими фейками;
  * при any-protocol группа «прочее» — --payload=known,unknown (всё, кроме пустых
    пакетов) и у функций аргумент payload=~empty,<известные nfqws1 типы>: winws2 знает
    больше протоколов (xmpp, mtproto, bt, dtls, dns, utp...), а nfqws1 считал их
    неизвестными и бил фейком «прочего» — просто payload=unknown их бы пропустил;
  * split-функции при any-protocol получают payload=known,unknown — любые непустые,
    пустые (SYN, голые ACK) не трогаются, как и в nfqws1.
ПРАВИЛО (preset2): в связке fake,<split> fooling+repeats идут ТОЛЬКО на fake;
multisplit/multidisorder получают лишь pos/seqovl (реальные сегменты не портим).
fakedsplit/fakeddisorder/hostfakesplit получают fooling+repeats (у них свои фейки).

Известные расхождения с nfqws1, которые не воспроизводятся:
  * skip-nosni: nfqws1 по умолчанию не трогает ClientHello без SNI
    (--dpi-desync-skip-nosni=1), в winws2 такого фильтра нет — CH без SNI
    обрабатывается.
  * hostfakesplit altorder=1: nfqws1 шлёт before_host, фейк, after_host, настоящий
    хост, второго фейка нет. В winws2 порядок сегментов не настраивается; ближайшее —
    nofake2 (без второго фейка), но настоящий хост уходит раньше after_host.
  * syndata: ip_id у функции syndata в winws2 нет; fooling nfqws1 к syndata не
    применял — не переносится.
  * без any-protocol в UDP-профилях переносятся только явно заданные фейки: nfqws1
    ударил бы фейками по умолчанию и по WireGuard/DHT/Discord/STUN, если такие пакеты
    попадут в QUIC-профиль (udp/443); в TCP-профилях без 80 порта HTTP не трогается.

Белый список: любая неизвестная опция winws1 или метод desync — исключение
PortError, а не молчаливая потеря.

Источник по умолчанию — пиннутый сабмодуль upstream/zapret-discord-youtube
(Flowseal). Путь можно переопределить аргументом.

Запуск:  python tools/port_flowseal.py [path/to/zapret-discord-youtube]
"""
import re
import shutil
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "strategies"
DEFAULT_SRC = ROOT / "upstream" / "zapret-discord-youtube"

# Хостлисты Flowseal берём как есть — они не генерируются, но обновляются вместе
# со стратегиями (в 1.10.0 переехал live-video.net, добавилась пачка исключений).
# Синхроним прямо тут: иначе после обновления сабмодуля стратегии свежие, а списки
# отстают, и десинк уходит не на те домены.
# Не трогаем: *-user.txt (наши, пользовательские) и ipset-all.txt — у Flowseal в
# репозитории заглушка, реальный список качается отдельно (modules/winws/filters.py).
SYNC_LISTS = ("list-general.txt", "list-google.txt", "list-exclude.txt", "ipset-exclude.txt")
# hosts Flowseal (.service/hosts) -> strategies/hosts/flowseal.txt: читает
# hosts-провайдер, а сабмодуль в сборку не попадает.
SYNC_HOSTS = ((".service/hosts", "hosts/flowseal.txt"),)
# слоты fake replace (modules/winws/filters.py, FAKE_SLOTS)
ACTIVE_SLOT_PREFIX = "ACTIVE_"

# имя .bat -> (id, отображаемое имя, порядок в UI, описание)
STRATS = {
    "general.bat": ("general", "GENERAL", 20,
                    "База Flowseal: multisplit pos=1 с seqovl (паттерн google для Discord/Google, "
                    "4pda для остального)."),
    "general (ALT).bat": ("alt", "ALT", 30,
                          "fake + fakedsplit (паттерн 0x00, fooling=ts), HTTP-фейк sferum."),
    "general (ALT2).bat": ("alt2", "ALT2", 31,
                           "multisplit pos=2 seqovl=652 (google-паттерн)."),
    "general (ALT3).bat": ("alt3", "ALT3", 32,
                           "fake на стандартном TLS-фейке (tls-mod rnd,dupsid,sni=google/ya.ru) "
                           "+ hostfakesplit (altorder), fooling=ts."),
    "general (ALT4).bat": ("alt4", "ALT4", 33,
                           "fake + multisplit, fooling=badseq (+1000)."),
    "general (ALT5).bat": ("alt5", "ALT5", 34,
                           "syndata + multidisorder. NOT RECOMMENDED (без TLS-профилей)."),
    "general (ALT6).bat": ("alt6", "ALT6", 35,
                           "multisplit pos=1 seqovl=681 (google-паттерн везде)."),
    "general (ALT7).bat": ("alt7", "ALT7", 36,
                           "multisplit pos=2,sniext+1 seqovl=679; fallback — syndata."),
    "general (ALT8).bat": ("alt8", "ALT8", 37,
                           "чистый fake: стандартный TLS-фейк без tls-mod, HTTP — sferum, "
                           "fooling=badseq (+2)."),
    "general (ALT9).bat": ("alt9", "ALT9", 38,
                           "hostfakesplit (host=google/ozon), fooling=ts(/md5sig)."),
    "general (ALT10).bat": ("alt10", "ALT10", 39,
                            "fake с 4pda-блобом в общем TLS-профиле, fooling=ts."),
    "general (ALT11).bat": ("alt11", "ALT11", 40,
                            "fake + multisplit seqovl (паттерны google/sferum), repeats=8, fooling=ts."),
    "general (ALT12).bat": ("alt12", "ALT12", 41,
                            "fake + multisplit (sferum), hostfakesplit для Google, двойной discord-фейк."),
    "general (ALT13).bat": ("alt13", "ALT13", 42,
                            "fake + hostfakesplit (host=mail.ru, altorder) на sochi-park-блобе, fooling=ts."),
    "general (FAKE TLS AUTO).bat": ("fake-tls-auto", "FAKE TLS AUTO", 50,
                                    "фейки 0x00000000 и стандартный TLS (tls-mod sni=google) "
                                    "+ multidisorder 1,midsld, badseq."),
    "general (FAKE TLS AUTO ALT).bat": ("fake-tls-auto-alt", "FAKE TLS AUTO ALT", 51,
                                        "стандартный TLS-фейк (tls-mod sni=google) + fakedsplit pos=1, "
                                        "badseq (+2)."),
    "general (FAKE TLS AUTO ALT2).bat": ("fake-tls-auto-alt2", "FAKE TLS AUTO ALT2", 52,
                                         "стандартный TLS-фейк (tls-mod sni=google) + multisplit seqovl, "
                                         "badseq (+10000000)."),
    "general (FAKE TLS AUTO ALT3).bat": ("fake-tls-auto-alt3", "FAKE TLS AUTO ALT3", 53,
                                         "стандартный TLS-фейк (tls-mod sni=google) + multisplit seqovl, "
                                         "fooling=ts."),
    "general (SIMPLE FAKE).bat": ("simple-fake", "SIMPLE FAKE", 60,
                                  "fake-пакеты (google-блоб), fooling=ts; для Google — hostfakesplit. "
                                  "Лёгкая, часто берёт Discord/YouTube."),
    "general (SIMPLE FAKE ALT).bat": ("simple-fake-alt", "SIMPLE FAKE ALT", 61,
                                      "чистый fake, fooling=badseq (+2)."),
    "general (SIMPLE FAKE ALT2).bat": ("simple-fake-alt2", "SIMPLE FAKE ALT2", 62,
                                       "чистый fake, в общем TLS-профиле sferum вместо google."),
    "general (EXP).bat": ("exp", "EXP", 70,
                          "Экспериментальная: fake + multisplit со stun2-паттерном, "
                          "hostfakesplit для google, discord/stun/unknown UDP одним профилем."),
}

# .bin Flowseal -> имя blob в нашем формате. Таблица держит уже устоявшиеся имена,
# чтобы перепорт не плодил диффы в стратегиях; новые файлы получают имя из имени
# файла автоматически (blob_name).
# ACTIVE_* появились в 1.10.0: ими заменили quic_dbank в discord/stun/game-профилях.
# quic_dbank оставлен в таблице — нужен для регенерации стратегий до 1.10.0.
BLOBS = {
    "quic_initial_www_google_com.bin": "quic_google",
    "quic_initial_dbankcloud_ru.bin": "quic_dbank",
    # в 1.10.2 файл переименован (4pda.to -> 4pda_to); старое имя оставлено для
    # регенерации стратегий с более ранних тегов
    "quic_initial_4pda.to.bin": "quic_4pda",
    "quic_initial_4pda_to.bin": "quic_4pda",
    "tls_clienthello_www_google_com.bin": "tls_google",
    "tls_clienthello_max_ru.bin": "tls_max",
    "tls_clienthello_4pda_to.bin": "tls_4pda",
    "tls_clienthello_sochi_park.bin": "tls_sochi",  # новый фейк 1.10.2 (ALT13)
    "stun.bin": "stun_fake",
    "stun2.bin": "stun_fake2",
    "ACTIVE_DISCORD_UDP.bin": "udp_discord",
    "ACTIVE_GAME_UDP.bin": "udp_game",
}
_BLOB_ORDER = list(dict.fromkeys(BLOBS.values()))

# Стандартные блобы winws2 (manual.en.md, «Standard blobs»): --blob для них не нужен.
# fake_default_tls побайтно совпадает с fake_tls_clienthello_default nfqws1,
# fake_default_http — с fake_http_request_default, fake_default_quic — с фейком
# QUIC по умолчанию (0x40 + 619 нулей).
STD_TLS, STD_HTTP, STD_QUIC = "fake_default_tls", "fake_default_http", "fake_default_quic"
# фейки по умолчанию nfqws1 (params.c, dp_fake_defaults): fake-unknown — 256 нулей,
# wireguard/dht/discord/stun/unknown-udp — 64 нуля
ZERO_TCP_UNKNOWN, ZERO_UDP = 256, 64
# tls-mod, который nfqws1 вешает на фейк TLS по умолчанию, если tls-mod не задан
# (nfqws.c onetime_tls_mod: «old behavior compat + dup_sid»)
COMPAT_TLS_MOD = "rnd,rndsni,dupsid"
TLS_MODS = ("rnd", "rndsni", "dupsid", "padencap")

# протоколы, которые nfqws1 опознаёт (desync.c): l7-имя -> пейлоад winws2
TCP_KNOWN = (("tls", "tls_client_hello"), ("http", "http_req"))
UDP_KNOWN = (("quic", "quic_initial"), ("wireguard", "wireguard_initiation"), ("dht", "dht"),
             ("discord", "discord_ip_discovery"), ("stun", "stun"))
ANY_NONEMPTY = "known,unknown"  # всё, кроме пустых пакетов — и для --payload, и для lua payload=
TCP_OTHER = "~empty," + ",".join(p for _, p in TCP_KNOWN[::-1])
UDP_OTHER = "~empty," + ",".join(p for _, p in UDP_KNOWN)

SPLIT_METHODS = ("multisplit", "multidisorder", "fakedsplit", "fakeddisorder")
METHODS = ("fake", "hostfakesplit", "syndata") + SPLIT_METHODS

FOOLING_DEFAULTS = {"ts": "-600000", "badseq": "-10000", "badack": "-66000"}  # params.h nfqws1

# фильтры и списки, которые winws2 понимает так же, как winws1, — идут как есть
PASSTHRU = ("--filter-tcp", "--filter-udp", "--filter-l3", "--filter-l7",
            "--hostlist", "--hostlist-domains", "--hostlist-exclude", "--hostlist-exclude-domains",
            "--ipset", "--ipset-ip", "--ipset-exclude", "--ipset-exclude-ip")
# опции десинка winws1 -> ключ в collect_desync
DESYNC_SCALAR = {
    "--dpi-desync-repeats": "repeats",
    "--dpi-desync-badseq-increment": "badseq",
    "--dpi-desync-badack-increment": "badack",
    "--dpi-desync-ts-increment": "ts",
    "--dpi-desync-split-pos": "split_pos",
    "--dpi-desync-split-seqovl": "seqovl",
    "--dpi-desync-split-seqovl-pattern": "seqovl_pat",
    "--dpi-desync-fakedsplit-pattern": "fakedsplit_pat",
    "--dpi-desync-hostfakesplit-mod": "hostfake_mod",
    "--dpi-desync-hostfakesplit-midhost": "midhost",
    "--dpi-desync-cutoff": "cutoff",
    "--dpi-desync-fake-syndata": "fake_syndata",
    "--dpi-desync-skip-nosni": "skip_nosni",  # аналога в winws2 нет, см. docstring
    "--ip-id": "ip_id",
}
DESYNC_APPEND = {
    "--dpi-desync-fake-http": "fake_http",
    "--dpi-desync-fake-unknown": "fake_unknown",
    "--dpi-desync-fake-quic": "fake_quic",
    "--dpi-desync-fake-wireguard": "fake_wg",
    "--dpi-desync-fake-dht": "fake_dht",
    "--dpi-desync-fake-discord": "fake_discord",
    "--dpi-desync-fake-stun": "fake_stun",
    "--dpi-desync-fake-unknown-udp": "fake_unknown_udp",
}


class PortError(ValueError):
    """Опция или значение winws1, которое транслятор не умеет перевести точно."""


def extract_cmd(text: str) -> str:
    """Склейка строк-продолжений (^) и вырезка аргументов после winws.exe."""
    lines = text.splitlines()
    start_i = next(i for i, line in enumerate(lines) if "winws.exe" in line)
    buf, i = [], start_i
    while i < len(lines):
        line = lines[i].rstrip()
        cont = line.endswith("^")
        if cont:
            line = line[:-1]
        buf.append(line)
        i += 1
        if not cont:
            break
    cmd = " ".join(buf).split('winws.exe"', 1)[1]
    return cmd.replace("^", "")  # ^! -> ! (батч-экранирование)


def tokenize(cmd: str) -> list[str]:
    return [t.replace('"', "") for t in cmd.split() if t.strip()]


def split_segments(toks: list[str]) -> list[list[str]]:
    segs, cur = [], []
    for t in toks:
        if t == "--new":
            segs.append(cur)
            cur = []
        else:
            cur.append(t)
    segs.append(cur)
    return segs


def blob_name(fname: str) -> str:
    """Имя blob (переменная Lua) для файла Flowseal.

    Известные файлы — по таблице BLOBS; новые — из имени файла:
    tls_clienthello_www_sferum_ru.bin -> tls_sferum,
    quic_initial_steam_chat_com.bin -> quic_steam_chat."""
    if fname in BLOBS:
        return BLOBS[fname]
    if not fname.endswith(".bin"):
        raise PortError("ожидался .bin-файл блоба: %r" % fname)
    stem = fname[:-4]
    for prefix, short in (("tls_clienthello_", "tls_"), ("quic_initial_", "quic_")):
        if stem.startswith(prefix):
            parts = stem[len(prefix):].split("_")
            if parts[0] == "www" and len(parts) > 1:
                parts = parts[1:]
            if len(parts) > 1 and re.fullmatch(r"[a-z]{2,3}", parts[-1]):
                parts = parts[:-1]  # домен верхнего уровня
            stem = short + "_".join(parts)
            break
    name = re.sub(r"\W", "_", stem)
    if name[0].isdigit():
        name = "b_" + name
    return name


class BlobRegistry:
    """Блобы, на которые ссылается одна стратегия: имя -> объявление --blob."""

    def __init__(self):
        self.files: dict[str, str] = {}  # имя -> файл в {ASSETS}
        self.hex: dict[str, str] = {}    # имя -> 0xHEX (нулевые фейки по умолчанию)

    def ref(self, val: str) -> str:
        """Значение опции winws1 (%BIN%file.bin, 0xHEX, !) -> blob= для winws2."""
        if val == "!":
            return STD_TLS
        if re.fullmatch(r"0x[0-9a-fA-F]+", val):
            return val
        if not val.startswith("%BIN%") or "@" in val or "+" in val:
            raise PortError("неподдерживаемое значение блоба: %r" % val)
        fname = val[len("%BIN%"):]
        name = blob_name(fname)
        known = self.files.get(name)
        if known is not None and known != fname:
            raise PortError("имя блоба %s уже занято файлом %s (а нужно для %s)" % (name, known, fname))
        self.files[name] = fname
        return name

    def zero(self, size: int) -> str:
        name = "zero%d" % size
        self.hex[name] = "0x" + "00" * size
        return name

    def declarations(self) -> list[str]:
        known = sorted((n for n in self.files if n in _BLOB_ORDER), key=_BLOB_ORDER.index)
        new = [n for n in self.files if n not in _BLOB_ORDER]  # в порядке первого упоминания
        out = ["--blob=%s:@{ASSETS}/%s" % (n, self.files[n]) for n in known + new]
        out += ["--blob=%s:%s" % (n, h) for n, h in sorted(self.hex.items())]
        return out


def path_sub(val: str) -> str:
    return val.replace("%LISTS%", "{LISTS}/")


def parse_kv(s: str) -> dict:
    out = {}
    for kv in s.split(","):
        k, _, v = kv.partition("=")
        out[k] = v
    return out


def collect_desync(toks: list[str]) -> dict:
    """Опции --dpi-desync* профиля -> словарь. Неизвестная опция — PortError.

    fake_tls — список [значение, tls_mod]: порядок важен. В nfqws1 --dpi-desync-fake-tls
    берёт текущий tls-mod, а --dpi-desync-fake-tls-mod переписывает мод последнего
    уже заданного фейка и всех следующих (nfqws.c, IDX_DPI_DESYNC_FAKE_TLS[_MOD]).
    tls_mod=None — мод не задавался вовсе."""
    d = {
        "methods": [], "fooling": [], "any": False, "fake_tls": [], "tls_mod": None,
        **{k: None for k in DESYNC_SCALAR.values()},
        **{k: [] for k in DESYNC_APPEND.values()},
    }
    for t in toks:
        k, eq, v = t.partition("=")
        if k == "--dpi-desync":
            d["methods"] = v.split(",")
            bad = [m for m in d["methods"] if m not in METHODS]
            if bad:
                raise PortError("неизвестный метод desync: %s (%s)" % (",".join(bad), t))
        elif k == "--dpi-desync-fooling":
            d["fooling"] = v.split(",")
        elif k == "--dpi-desync-any-protocol":
            d["any"] = not eq or v not in ("0", "")
        elif k == "--dpi-desync-fake-tls":
            d["fake_tls"].append([v, d["tls_mod"]])
        elif k == "--dpi-desync-fake-tls-mod":
            d["tls_mod"] = v
            if d["fake_tls"]:
                d["fake_tls"][-1][1] = v
        elif k in DESYNC_APPEND:
            d[DESYNC_APPEND[k]].append(v)
        elif k in DESYNC_SCALAR:
            d[DESYNC_SCALAR[k]] = v
        else:
            raise PortError("неизвестная опция winws1: %s" % t)
    return d


def fooling_tokens(d: dict) -> list[str]:
    out = []
    for f in d["fooling"]:
        if f == "ts":
            out.append("tcp_ts=%s" % (d["ts"] or FOOLING_DEFAULTS["ts"]))
        elif f == "md5sig":
            out.append("tcp_md5")
        elif f == "badseq":
            # nfqws1 при badseq портит И seq (badseq-increment), И ack (badack-increment,
            # по умолчанию -66000) — darkmagic.c fill_tcphdr. tcp_ts_up — по readme.md
            # zapret2: nfqws1 всегда ставил timestamp первой опцией, а linux отбрасывает
            # сегмент с невалидным ack стабильно только при таком порядке.
            seq = d["badseq"] or FOOLING_DEFAULTS["badseq"]
            ack = d["badack"] or FOOLING_DEFAULTS["badack"]
            if seq not in ("0", "0x0"):
                out.append("tcp_seq=%s" % seq)
            if ack not in ("0", "0x0"):
                out.append("tcp_ack=%s" % ack)
            out.append("tcp_ts_up")
        elif f == "badsum":
            out.append("badsum")
        elif f == "datanoack":
            out.append("tcp_flags_unset=ACK")
        elif f != "none":
            raise PortError("неизвестный fooling: " + f)
    return out


def ip_id_tokens(d: dict) -> list[str]:
    mode = d["ip_id"]
    if mode is None:
        return []
    if mode not in ("zero", "rnd", "seq"):
        raise PortError("неподдерживаемый --ip-id=%s" % mode)
    return ["ip_id=%s" % mode]


def cutoff_line(cutoff: str) -> str:
    # nfqws1 прекращает десинк, когда счётчик >= N (desync.c cutoff_test) — то есть
    # обрабатывает пакеты строго МЕНЬШЕ N. В winws2 '<' — невключающая граница
    # (manual.en.md, In-profile filters), '-' включала бы N-й пакет.
    m = re.fullmatch(r"([nds])(\d+)", cutoff)
    if not m:
        raise PortError("неподдерживаемый --dpi-desync-cutoff=%s" % cutoff)
    return "--out-range=<%s%s" % m.groups()


def tls_mod_of(mod, custom: bool):
    """Итоговый tls_mod фейка TLS по правилам nfqws1 (nfqws.c onetime_tls_mod)."""
    if mod is None:
        return None if custom else COMPAT_TLS_MOD
    mods = [m for m in mod.split(",") if m != "none"]
    for m in mods:
        if m not in TLS_MODS and not m.startswith("sni="):
            raise PortError("неизвестный tls-mod: %s" % m)
    return ",".join(mods) or None


def build_lua(d: dict, both: bool, l4: str = "tcp", l7: tuple = (), blobs: BlobRegistry | None = None) -> list[str]:
    """Перевод группы --dpi-desync* профиля в строки --payload/--out-range/--lua-desync.

    both — в TCP-профиле есть 80 порт (HTTP трогается и без any-protocol);
    l4 — 'tcp' или 'udp'; l7 — значения --filter-l7 профиля (пусто — без фильтра)."""
    blobs = blobs if blobs is not None else BlobRegistry()
    lines = []
    fool = fooling_tokens(d)
    rep = ["repeats=%s" % d["repeats"]] if d["repeats"] else []
    ipid = ip_id_tokens(d)
    methods = d["methods"]
    any_ = d["any"]
    if d["cutoff"]:
        lines.append(cutoff_line(d["cutoff"]))
    if not methods:
        return lines

    def allowed(proto):
        return not l7 or proto in l7

    def fake_line(blob, tls_mod=None, payload=None):
        parts = ["fake", "blob=%s" % blob]
        if tls_mod:
            parts.append("tls_mod=%s" % tls_mod)
        parts += fool + rep + ipid
        if payload:
            parts.append("payload=%s" % payload)
        return "--lua-desync=" + ":".join(parts)

    groups: list[tuple[str, list[str]]] = []  # (--payload, строки --lua-desync)

    def emit():
        last = None
        for payload, body in groups:
            if payload != last:
                lines.append("--payload=%s" % payload)
                last = payload
            lines.extend(body)

    if l4 == "udp":
        bad = [m for m in methods if m != "fake"]
        if bad:
            raise PortError("метод %s не поддерживается в UDP-профиле" % ",".join(bad))
        own = {"quic": d["fake_quic"], "wireguard": d["fake_wg"], "dht": d["fake_dht"],
               "discord": d["fake_discord"], "stun": d["fake_stun"]}
        merged: list[tuple[list[str], list[str]]] = []  # ([пейлоады], [блобы])
        for proto, payload in UDP_KNOWN:
            if own[proto]:
                bl = [blobs.ref(v) for v in own[proto]]
            elif any_ and allowed(proto):
                bl = [STD_QUIC if proto == "quic" else blobs.zero(ZERO_UDP)]
            else:
                continue
            same = next((g for g in merged if g[1] == bl), None)
            if same:
                same[0].append(payload)
            else:
                merged.append(([payload], bl))
        for payloads, bl in merged:
            groups.append((",".join(payloads), [fake_line(b) for b in bl]))
        if any_:
            bl = [blobs.ref(v) for v in d["fake_unknown_udp"]] or [blobs.zero(ZERO_UDP)]
            groups.append((ANY_NONEMPTY, [fake_line(b, payload=UDP_OTHER) for b in bl]))
        emit()
        return lines

    # --- TCP ---
    splits = [m for m in methods if m in SPLIT_METHODS]
    has_hostfake = "hostfakesplit" in methods
    if len(splits) + has_hostfake > 1:
        raise PortError("несовместимые методы: %s" % ",".join(methods))
    splitm = splits[0] if splits else None
    has_fake = "fake" in methods
    http = any_ or both or bool(d["fake_http"])

    # syndata: фейковые данные в SYN. Пейлоад SYN — empty, под фильтром tls/http
    # функция его бы не увидела. fooling nfqws1 к syndata не применял, ip_id у
    # syndata в winws2 нет; repeats — применял (rawsend_rep).
    if "syndata" in methods:
        parts = ["syndata"]
        if d["fake_syndata"]:
            parts.append("blob=%s" % blobs.ref(d["fake_syndata"]))
        parts += rep
        groups.append(("empty", ["--lua-desync=" + ":".join(parts)]))

    if has_fake and allowed("tls"):
        tls = [(v, mod, True) for v, mod in d["fake_tls"]] or [("!", d["tls_mod"], False)]
        groups.append(("tls_client_hello",
                       [fake_line(blobs.ref(v), tls_mod_of(mod, custom)) for v, mod, custom in tls]))
    if has_fake and http and allowed("http"):
        bl = [blobs.ref(v) for v in d["fake_http"]] or [STD_HTTP]
        groups.append(("http_req", [fake_line(b) for b in bl]))
    if has_fake and any_:
        bl = [blobs.ref(v) for v in d["fake_unknown"]] or [blobs.zero(ZERO_TCP_UNKNOWN)]
        groups.append((ANY_NONEMPTY, [fake_line(b, payload=TCP_OTHER) for b in bl]))

    split_payload = ["payload=%s" % ANY_NONEMPTY] if any_ else []

    def split_line():
        # multidisorder -> multidisorder_legacy: алгоритм 1:1 с nfqws1 (winws1).
        # Новый multidisorder иначе тасует сегменты на многопакетных запросах
        # (docs/manual.en.md: legacy «fully compatible with nfqws1»). Flowseal=winws1.
        lua_name = "multidisorder_legacy" if splitm == "multidisorder" else splitm
        parts = [lua_name]
        if d["split_pos"]:
            if splitm in ("fakedsplit", "fakeddisorder") and "," in d["split_pos"]:
                # nfqws1 берёт первую разрешимую позицию списка, у winws2 — одна позиция
                raise PortError("%s со списком позиций не переводится: %s" % (splitm, d["split_pos"]))
            parts.append("pos=%s" % d["split_pos"])
        if splitm in ("multisplit", "multidisorder"):
            if d["seqovl"]:
                parts.append("seqovl=%s" % d["seqovl"])
                if d["seqovl_pat"]:
                    parts.append("seqovl_pattern=%s" % blobs.ref(d["seqovl_pat"]))
            parts += ipid  # split реальных сегментов: ip_id да, fooling/repeats НЕТ
        else:  # fakedsplit / fakeddisorder: свои фейки -> fooling+repeats
            if d["fakedsplit_pat"]:
                parts.append("pattern=%s" % blobs.ref(d["fakedsplit_pat"]))
            if d["seqovl"]:
                parts.append("seqovl=%s" % d["seqovl"])
                if d["seqovl_pat"]:
                    parts.append("seqovl_pattern=%s" % blobs.ref(d["seqovl_pat"]))
            parts += fool + rep + ipid
        return "--lua-desync=" + ":".join(parts + split_payload)

    def hostfake_line():
        parts = ["hostfakesplit"]
        mod = parse_kv(d["hostfake_mod"]) if d["hostfake_mod"] else {}
        unknown = set(mod) - {"host", "altorder", "none"}
        if unknown:
            raise PortError("неизвестный hostfakesplit-mod: %s" % d["hostfake_mod"])
        if mod.get("host"):
            parts.append("host=%s" % mod["host"])
        if d["midhost"]:  # nfqws1: отдельная опция --dpi-desync-hostfakesplit-midhost
            parts.append("midhost=%s" % d["midhost"])
        if mod.get("altorder", "0") not in ("0", "1"):
            raise PortError("неизвестный altorder: %s" % d["hostfake_mod"])
        if mod.get("altorder") == "1":
            # nfqws1 altorder=1: before_host, фейк, after_host, настоящий хост — без
            # второго фейка. В winws2 порядок не настраивается: nofake2 убирает второй
            # фейк, но настоящий хост уходит раньше after_host (не 1:1).
            parts.append("nofake2")
        parts += fool + rep + ipid
        return "--lua-desync=" + ":".join(parts + split_payload)

    if splitm or has_hostfake:
        if any_:
            scope = ANY_NONEMPTY
        else:
            scope = "tls_client_hello,http_req" if http else "tls_client_hello"
        groups.append((scope, [split_line() if splitm else hostfake_line()]))
    emit()
    return lines


def profile_label(passthru: list[str], lua: list[str]) -> str:
    txt = " ".join(passthru)
    # l7 читаем значением, а не подстрокой: в 1.10.0 набор варьируется
    # (discord,stun против discord,stun,unknown), а QUIC-профиль может задаваться
    # и через --filter-l7=quic вместо --filter-udp=443.
    l7 = next((a.split("=", 1)[1] for a in passthru if a.startswith("--filter-l7=")), "")
    if "discord" in l7:
        return "Discord/STUN — голосовой UDP"
    if "{GAME_TCP}" in txt:
        return "GAME TCP (включается game-фильтром)"
    if "{GAME_UDP}" in txt:
        return "GAME UDP (включается game-фильтром)"
    has_ipset = any("--ipset=" in a for a in passthru)
    if l7 == "quic" or any(a.startswith("--filter-udp=443") for a in passthru):
        return "QUIC fallback по IP (ipset)" if has_ipset else "QUIC по hostlist"
    if "hostlist-domains=discord.media" in txt:
        return "discord.media (TCP)"
    if "list-google.txt" in txt:
        return "Google TLS (443)"
    if has_ipset:
        return "TCP fallback по IP (ipset)"
    if "--filter-l3=ipv4" in txt:
        return "Все TCP-порты (IPv4)"
    return "Общий HTTP/TLS по hostlist"


def _l4_of(passthru: list[str], d: dict, l7: tuple) -> str:
    tcp = any(a.startswith("--filter-tcp=") for a in passthru)
    udp = any(a.startswith("--filter-udp=") for a in passthru)
    if tcp and udp:
        raise PortError("профиль одновременно с --filter-tcp и --filter-udp")
    if tcp or udp:
        return "tcp" if tcp else "udp"
    udp_l7 = {p for p, _ in UDP_KNOWN}
    if l7 and set(l7) - {"unknown"} <= udp_l7:
        return "udp"
    if any(d[k] for k in ("fake_quic", "fake_wg", "fake_dht", "fake_discord", "fake_stun",
                          "fake_unknown_udp")):
        return "udp"
    return "tcp"


def translate_profile(seg: list[str], blobs: BlobRegistry | None = None) -> tuple[list[str], list[str]]:
    """seg -> (passthru-аргументы фильтра/списков, строки lua-десинка)."""
    passthru, desync_toks = [], []
    filter_tcp = ""
    for t in seg:
        k, eq, v = t.partition("=")
        if k.startswith("--dpi-desync") or k == "--ip-id":
            desync_toks.append(t)
            continue
        if k not in PASSTHRU:
            raise PortError("неизвестная опция winws1: %s" % t)
        if k == "--filter-tcp":
            filter_tcp = v
            v = "{GAME_TCP}" if v == "%GameFilterTCP%" else v
        elif k == "--filter-udp":
            v = "{GAME_UDP}" if v == "%GameFilterUDP%" else v
        else:
            v = path_sub(v)
        if "%" in v:
            raise PortError("неизвестная переменная батника: %s" % t)
        passthru.append("%s=%s" % (k, v) if eq else k)
        # ipset-all — это реестр РКН от Flowseal; рядом с ним подключаем свой
        # ipset-user: туда winws-менеджер кладёт IP из выбранных в UI списков
        # (домены оттуда же уезжают в list-general-user.txt, который Flowseal
        # объявляет сам). Строка нужна в каждом ipset-профиле, поэтому её ставит
        # генератор — дописанная руками, она терялась бы на каждом перепорте.
        if k == "--ipset" and v.endswith("ipset-all.txt"):
            passthru.append("--ipset={LISTS}/ipset-user.txt")
    both = "80" in [p.strip() for p in filter_tcp.split(",")]
    d = collect_desync(desync_toks)
    l7 = tuple(next((a.split("=", 1)[1].split(",") for a in passthru if a.startswith("--filter-l7=")), ()))
    return passthru, build_lua(d, both, _l4_of(passthru, d, l7), l7, blobs)


def _read_segments(bat_path: Path) -> tuple[dict, list[list[str]]]:
    """.bat -> ({'tcp': wf, 'udp': wf}, профили). --wf-* вынимаются из первого профиля."""
    cmd = extract_cmd(bat_path.read_text(encoding="utf-8-sig"))
    segs = split_segments(tokenize(cmd))
    wf, seg0 = {}, []
    for t in segs[0]:
        if t.startswith("--wf-tcp="):
            wf["tcp"] = t.split("=", 1)[1]
        elif t.startswith("--wf-udp="):
            wf["udp"] = t.split("=", 1)[1]
        else:
            seg0.append(t)
    segs[0] = seg0
    return wf, segs


def _wf_value(wf: dict, kind: str) -> str:
    val = wf.get(kind, "")
    ph = "{GAME_TCP_WF}" if kind == "tcp" else "{GAME_UDP_WF}"
    var = "%GameFilterTCP%" if kind == "tcp" else "%GameFilterUDP%"
    val = val.replace("," + var, ph)
    if "%" in val:
        raise PortError("неизвестная переменная батника в --wf-%s: %s" % (kind, val))
    return val


def render(bat_path: Path, meta: tuple) -> str:
    sid, name, order, desc = meta
    wf, segs = _read_segments(bat_path)
    blobs = BlobRegistry()
    profiles = [translate_profile(s, blobs) for s in segs]

    out = [
        "# name: %s" % name,
        "# desc: %s" % desc,
        '# source: Flowseal "%s" -> winws2 (lua-desync). Генератор: tools/port_flowseal.py' % bat_path.name,
        "# order: %d" % order,
        "#",
        "# Один аргумент winws2 на строку. # — комментарий. Плейсхолдеры путей: {WINWS} {ASSETS} {LISTS}.",
        "# {GAME_TCP}/{GAME_UDP} — игровые профили (управляются game-фильтром),",
        "# {GAME_TCP_WF}/{GAME_UDP_WF} — игровые порты в --wf-*-out (подставляются менеджером).",
        "",
        "--wf-tcp-out=%s" % _wf_value(wf, "tcp"),
        "--wf-udp-out=%s" % _wf_value(wf, "udp"),
        "--lua-init=@{WINWS}/lua/zapret-lib.lua",
        "--lua-init=@{WINWS}/lua/zapret-antidpi.lua",
    ]
    out += blobs.declarations()

    for i, (passthru, lua) in enumerate(profiles):
        out.append("")
        out.append("# --- профиль %d: %s ---" % (i + 1, profile_label(passthru, lua)))
        out += passthru
        out += lua
        if i < len(profiles) - 1:
            out.append("--new")
    return "\n".join(out) + "\n"


def winws1_arg(t: str) -> str:
    """Аргумент .bat -> строка стратегии winws1 с плейсхолдерами CHIMERA."""
    k, eq, v = t.partition("=")
    if k == "--filter-tcp" and v == "%GameFilterTCP%":
        v = "{GAME_TCP}"
    elif k == "--filter-udp" and v == "%GameFilterUDP%":
        v = "{GAME_UDP}"
    # winws1 берёт путь к файлу блоба как есть (без @)
    v = v.replace("%BIN%", "{ASSETS}/").replace("%LISTS%", "{LISTS}/")
    if "%" in v:
        raise PortError("неизвестная переменная батника: %s" % t)
    return "%s=%s" % (k, v) if eq else k


def render_winws1(bat_path: Path, meta: tuple) -> str:
    """Оригинальные аргументы winws1 стратегии (режим zapret1, winws.exe bol-van/zapret)."""
    sid, name, order, desc = meta
    wf, segs = _read_segments(bat_path)
    out = [
        "# name: %s" % name,
        "# desc: %s" % desc,
        '# source: Flowseal "%s" (winws1, без перевода). Генератор: tools/port_flowseal.py' % bat_path.name,
        "# order: %d" % order,
        "#",
        "# Один аргумент winws1 (winws.exe из bol-van/zapret) на строку. # — комментарий.",
        "# Плейсхолдеры путей: {ASSETS} {LISTS}. {GAME_TCP}/{GAME_UDP} — игровые профили",
        "# (управляются game-фильтром), {GAME_TCP_WF}/{GAME_UDP_WF} — игровые порты в --wf-*.",
        "",
        "--wf-tcp=%s" % _wf_value(wf, "tcp"),
        "--wf-udp=%s" % _wf_value(wf, "udp"),
    ]
    for i, seg in enumerate(segs):
        args = []
        for t in seg:
            a = winws1_arg(t)
            args.append(a)
            if a.startswith("--ipset=") and a.endswith("ipset-all.txt"):
                args.append("--ipset={LISTS}/ipset-user.txt")  # см. translate_profile
        passthru = [a for a in args if not a.startswith(("--dpi-desync", "--ip-id"))]
        out.append("")
        out.append("# --- профиль %d: %s ---" % (i + 1, profile_label(passthru, [])))
        out += args
        if i < len(segs) - 1:
            out.append("--new")
    return "\n".join(out) + "\n"


def render_all(src: Path) -> dict[str, str]:
    """Все стратегии в памяти: {относительный путь в strategies/: текст}.

    Любая ошибка перевода — исключение до записи хоть одного файла."""
    files = {}
    for fname, meta in STRATS.items():
        bat = src / fname
        if not bat.exists():
            print("ПРОПУСК (нет файла): %s" % fname)
            continue
        try:
            files["%s.txt" % meta[0]] = render(bat, meta)
            files["winws1/%s.txt" % meta[0]] = render_winws1(bat, meta)
        except PortError as e:
            raise PortError("%s: %s" % (fname, e)) from e
    return files


def sync_resources(src: Path, out: Path = OUT) -> None:
    """Копирует fake-блобы (bin/*.bin), хостлисты и hosts Flowseal рядом со стратегиями.

    Блобы копируем ВСЕ, а не только те, что встречаются в .bat: часть из них —
    кандидаты на подстановку в ACTIVE_*-слоты (см. modules/winws/filters.py,
    fake replace), в самих стратегиях они не упоминаются. Сами ACTIVE_*-слоты только
    создаются, если их нет: внутри лежит выбор пользователя (или проекта), и
    перепорт не должен откатывать его на вариант Flowseal.
    """
    pairs = [(src / "bin" / n, out / "assets" / n) for n in sorted(p.name for p in (src / "bin").glob("*.bin"))]
    pairs += [(src / "lists" / n, out / "hostlists" / n) for n in SYNC_LISTS]
    pairs += [(src / s, out / d) for s, d in SYNC_HOSTS]
    for s, d in pairs:
        if not s.exists():
            print("ПРОПУСК (нет в источнике): %s" % s.relative_to(src).as_posix())
            continue
        d.parent.mkdir(parents=True, exist_ok=True)
        if d.exists() and (d.name.startswith(ACTIVE_SLOT_PREFIX) or d.read_bytes() == s.read_bytes()):
            continue
        shutil.copyfile(s, d)
        print("СИНХР %-36s <- %s" % (d.relative_to(out).as_posix(), s.relative_to(src).as_posix()))


def main(src: Path | None = None, out: Path = OUT):
    """out — выходная папка (по умолчанию strategies/); параметр только для
    тестов (перепорт во временную папку без касания реальных strategies/)."""
    if src is None:
        src = Path(sys.argv[1]) if len(sys.argv) > 1 else DEFAULT_SRC
    if not src.exists():
        sys.exit("Не найден репозиторий Flowseal: %s" % src)
    files = render_all(src)  # сначала всё в памяти: ошибка — ни одного файла не тронуто
    out.mkdir(exist_ok=True)
    sync_resources(src, out)
    for rel, text in files.items():
        path = out / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")
        print("OK %s" % rel)


if __name__ == "__main__":
    main()
