"""Перевод стратегий winws1 (zapret, nfqws1: --dpi-desync-*) в формат winws2 (zapret2: --lua-desync).

Переводится любая стратегия winws1, а не только Flowseal: Flowseal — самый
популярный автор, поэтому его .bat — главный источник для генератора
tools/port_flowseal.py, но пользователь может вставить и свою. Переводчик МЕХАНИЧЕСКИ
превращает опции десинка в --lua-desync; числа берутся прямо из источника, так что
перевод дословный.

Входы:
  translate(lines)  — стратегия в нашем формате winws1 (strategies/winws1/*.txt: один
                      аргумент на строку, плейсхолдеры {ASSETS} {LISTS} {GAME_TCP}...)
                      -> строки стратегии winws2;
  parse_bat(text)   — .bat в стиле Flowseal или просто строка аргументов -> строки
                      нашего формата winws1;
  translate_profile — один профиль (между --new), вход для генератора.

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
  --wf-tcp / --wf-udp               -> --wf-tcp-out / --wf-udp-out (в translate)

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
"""
import re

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
# ipset пользователя: рядом с ipset-all.txt подключается в каждом ipset-профиле
USER_IPSET_ARG = "--ipset={LISTS}/ipset-user.txt"
# библиотеки Lua, без которых --lua-desync в winws2 не работает
LUA_INIT = ("--lua-init=@{WINWS}/lua/zapret-lib.lua", "--lua-init=@{WINWS}/lua/zapret-antidpi.lua")
WF_OPTS = ("--wf-tcp", "--wf-udp")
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


_EXE = re.compile(r'winws2?\.exe"?', re.I)
# строка запуска: за именем exe идут аргументы или перенос ^ (а не, скажем, `taskkill /IM winws.exe`)
_EXE_CALL = re.compile(r'winws2?\.exe"?\s*(?:\^\s*$|--)', re.I)


def extract_cmd(text: str) -> str:
    """Склейка строк-продолжений (^) и вырезка аргументов после winws.exe."""
    lines = text.splitlines()
    start_i = next((i for i, line in enumerate(lines) if _EXE_CALL.search(line)), None)
    if start_i is None:
        raise PortError("в тексте нет команды запуска winws.exe с аргументами")
    buf, i = [], start_i
    while i < len(lines):
        line = lines[i].rstrip()
        cont = line.endswith("^")
        if cont:
            line = line[:-1]
        if cont or line.strip():
            buf.append(line)
        i += 1
        if not cont and line.strip():
            break
    cmd = _EXE.split(" ".join(buf), 1)[1]
    return cmd.replace("^", "")  # ^! -> ! (батч-экранирование)


def tokenize(cmd: str) -> list[str]:
    """Строка аргументов -> токены; кавычки снимаются, пробелы внутри кавычек не делят токен."""
    toks = (t.replace('"', "") for t in re.findall(r'(?:[^\s"]|"[^"]*"?)+', cmd))
    return [t for t in toks if t]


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


def _ident(s: str) -> str:
    """Имя блоба — идентификатор: только ASCII-буквы, цифры и _, не с цифры."""
    name = re.sub(r"[^0-9A-Za-z_]", "_", s)
    if not name.strip("_"):
        raise PortError("не удалось получить имя блоба из %r: в имени файла нужны латинские буквы или цифры" % s)
    return "b_" + name if name[0].isdigit() else name


def blob_name(fname: str, strict: bool = True) -> str:
    """Имя blob (переменная Lua) для файла блоба.

    Известные файлы — по таблице BLOBS; новые — из имени файла:
    tls_clienthello_www_sferum_ru.bin -> tls_sferum,
    quic_initial_steam_chat_com.bin -> quic_steam_chat.
    Не .bin: strict — ошибка, иначе имя файла целиком (my.dat -> my_dat)."""
    if fname in BLOBS:
        return BLOBS[fname]
    if not fname.endswith(".bin"):
        if strict:
            raise PortError("ожидался .bin-файл блоба: %r" % fname)
        return _ident(fname)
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
    return _ident(stem)


ASSETS_PREFIX = "{ASSETS}/"


class BlobRegistry:
    """Блобы, на которые ссылается одна стратегия: имя -> объявление --blob."""

    def __init__(self):
        # имя -> путь файла в объявлении: {ASSETS}/file.bin для файлов нашей папки
        # assets, иначе путь пользователя (с прямыми слешами)
        self.files: dict[str, str] = {}
        self.hex: dict[str, str] = {}    # имя -> 0xHEX (нулевые фейки по умолчанию)

    def ref(self, val: str) -> str:
        """Значение опции winws1 -> blob= для winws2.

        Что принимается:
          !                          — стандартный TLS-фейк;
          0xHEX                      — байты прямо в аргументе;
          %BIN%file.bin, {ASSETS}/file.bin — файл из assets (.bat Flowseal и наш формат winws1);
          любой другой путь (C:/x/y.bin, C:\\x\\y.bin, blobs/y.bin) — файл как есть;
            имя блоба берётся из имени файла (не .bin — имя файла целиком)."""
        if val == "!":
            return STD_TLS
        if re.fullmatch(r"0x[0-9a-fA-F]+", val):
            return val
        if not val or val.startswith("0x") or "@" in val or "+" in val:
            raise PortError("неподдерживаемое значение блоба: %r" % val)
        for prefix in ("%BIN%", ASSETS_PREFIX):
            if val.startswith(prefix):
                rel = val[len(prefix):].replace("\\", "/")
                base = rel.rsplit("/", 1)[-1]
                if not base:
                    raise PortError("неподдерживаемое значение блоба: %r" % val)
                name, path = blob_name(base), ASSETS_PREFIX + rel
                break
        else:
            if "%" in val:
                raise PortError("неизвестная переменная батника в пути блоба: %r" % val)
            path = val.replace("\\", "/")
            base = path.rsplit("/", 1)[-1]
            if not base:
                raise PortError("неподдерживаемое значение блоба: %r" % val)
            name = blob_name(base, strict=False)
        if name in (STD_TLS, STD_HTTP, STD_QUIC) or re.fullmatch(r"zero\d+", name):
            raise PortError("имя блоба %s зарезервировано (файл %s) — переименуйте файл" % (name, path))
        known = self.files.get(name)
        if known is not None and known != path:
            raise PortError("имя блоба %s уже занято файлом %s (а нужно для %s)" % (name, known, path))
        self.files[name] = path
        return name

    def zero(self, size: int) -> str:
        name = "zero%d" % size
        self.hex[name] = "0x" + "00" * size
        return name

    def declarations(self) -> list[str]:
        known = sorted((n for n in self.files if n in _BLOB_ORDER), key=_BLOB_ORDER.index)
        new = [n for n in self.files if n not in _BLOB_ORDER]  # в порядке первого упоминания
        out = ["--blob=%s:@%s" % (n, self.files[n]) for n in known + new]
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


def translate_profile(seg: list[str], blobs: BlobRegistry | None = None,
                      add_user_ipset: bool = True) -> tuple[list[str], list[str]]:
    """seg -> (passthru-аргументы фильтра/списков, строки lua-десинка).

    add_user_ipset — дописывать ли USER_IPSET_ARG после ipset-all.txt. Нужно для .bat;
    в нашем формате winws1 (strategies/winws1/*.txt) строка уже стоит в файле."""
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
        if add_user_ipset and k == "--ipset" and v.endswith("ipset-all.txt"):
            passthru.append(USER_IPSET_ARG)
    both = "80" in [p.strip() for p in filter_tcp.split(",")]
    d = collect_desync(desync_toks)
    l7 = tuple(next((a.split("=", 1)[1].split(",") for a in passthru if a.startswith("--filter-l7=")), ()))
    return passthru, build_lua(d, both, _l4_of(passthru, d, l7), l7, blobs)


def wf_value(val: str, kind: str) -> str:
    """Значение --wf-tcp/--wf-udp из .bat -> с плейсхолдером игровых портов.

    kind — 'tcp' или 'udp'; ',%GameFilterTCP%' -> {GAME_TCP_WF}."""
    ph = "{GAME_TCP_WF}" if kind == "tcp" else "{GAME_UDP_WF}"
    var = "%GameFilterTCP%" if kind == "tcp" else "%GameFilterUDP%"
    val = val.replace("," + var, ph)
    if "%" in val:
        raise PortError("неизвестная переменная батника в --wf-%s: %s" % (kind, val))
    return val


def winws1_arg(t: str) -> str:
    """Аргумент .bat -> строка стратегии winws1 с плейсхолдерами CHIMERA."""
    if not t.startswith("--"):
        raise PortError("не похоже на аргумент winws (нужно «--опция»): %s" % t)
    k, eq, v = t.partition("=")
    if eq and k in WF_OPTS:
        return "%s=%s" % (k, wf_value(v, k[len("--wf-"):]))
    if k == "--filter-tcp" and v == "%GameFilterTCP%":
        v = "{GAME_TCP}"
    elif k == "--filter-udp" and v == "%GameFilterUDP%":
        v = "{GAME_UDP}"
    # winws1 берёт путь к файлу блоба как есть (без @)
    v = v.replace("%BIN%", ASSETS_PREFIX).replace("%LISTS%", "{LISTS}/")
    if "%" in v:
        raise PortError("неизвестная переменная батника: %s" % t)
    return "%s=%s" % (k, v) if eq else k


def winws1_args(toks: list[str]) -> list[str]:
    """Аргументы .bat -> строки winws1 (winws1_arg) + ipset-user после каждого ipset-all."""
    out = []
    for t in toks:
        a = winws1_arg(t)
        out.append(a)
        if a.startswith("--ipset=") and a.endswith("ipset-all.txt"):
            out.append(USER_IPSET_ARG)  # см. translate_profile
    return out


def parse_bat(text: str) -> list[str]:
    """Текст стратегии -> строки нашего формата winws1 (как strategies/winws1/*.txt, без комментариев).

    Текст — либо .bat (строка с winws.exe и продолжениями ^, как у Flowseal), либо
    просто командная строка/список аргументов: если winws.exe в тексте нет, весь текст
    считается аргументами (переносы строк и ^ допустимы). %BIN% -> {ASSETS}/,
    %LISTS% -> {LISTS}/, игровые %GameFilterTCP%/%GameFilterUDP% -> плейсхолдеры,
    прочие %VAR% — PortError. Кавычки снимаются."""
    if re.search(r"winws2?\.exe", text, re.I):
        cmd = extract_cmd(text)
    else:
        cmd = " ".join(ln.rstrip().removesuffix("^") for ln in text.splitlines()).replace("^", "")
    toks = tokenize(cmd)
    if not toks:
        raise PortError("в стратегии нет аргументов winws")
    if re.search(r"winws2\.exe",text,re.I) or any(t.startswith("--lua-") for t in toks):
        return native_args(toks)
    return winws1_args(toks)


def native_args(tokens: list[str]) -> list[str]:
    """Flowseal 2.0 publishes native profiles. Only named, bundled Lua helpers are allowed."""
    import json
    from pathlib import Path
    data = json.loads((Path(__file__).resolve().parents[2] / "assets/flowseal/profiles.json").read_text(encoding="utf-8"))
    result = []
    cmd = " ".join(tokens)
    for arg in tokens:
        if arg == "%YoutubeWSOptions%":
            result.extend(data["options"])
        elif arg == "%YoutubeWSProfile%":
            result.extend(data["profile"] + data["modes"]["ws-disorder"] + ["--new"])
        elif arg == "--lua-init=@%LUA%blobs.lua":
            result.extend(f"--blob={k}:@{{ASSETS}}/{v}" for k, v in sorted(data["blobs"].items()) if f"={k}" in cmd)
        elif arg == "--lua-init=zero256=string.rep(string.char(0),256)":
            result.append("--blob=zero256:0x" + "00"*256)
        elif arg == "--lua-init=@%LUA%quic-upgrade.lua":
            result.append("--lua-init=@{FLOWSEAL}/quic-upgrade.lua")
        elif arg.startswith(("--wf-tcp-out=", "--wf-udp-out=")):
            result.append(arg.replace(",%GameFilterTCP%", "{GAME_TCP_WF}").replace(",%GameFilterUDP%", "{GAME_UDP_WF}"))
        else:
            if arg.startswith("--lua-init=") and arg not in ("--lua-init=@%LUA%zapret-lib.lua", "--lua-init=@%LUA%zapret-antidpi.lua"):
                raise PortError("Неизвестный модуль Lua")
            result.extend(winws1_args([arg.replace("%LUA%", "{WINWS}/lua/")]))
    if any("%" in arg for arg in result):
        raise PortError("Неизвестная переменная Flowseal")
    return result


def translate(lines: list[str]) -> list[str]:
    """Стратегия winws1 в нашем формате -> строки стратегии winws2 (с плейсхолдерами).

    Вход, как в strategies/winws1/*.txt: один аргумент на строку, # и пустые строки
    пропускаются, профили разделены --new, плейсхолдеры {ASSETS} {LISTS} {GAME_TCP}
    {GAME_UDP} {GAME_TCP_WF} {GAME_UDP_WF}. Выход — как strategies/*.txt без
    комментариев: --wf-*-out, --lua-init, --blob, профили; плейсхолдеры те же плюс
    {WINWS}. --wf-tcp/--wf-udp вынимаются из первого профиля. ipset-user в профили не
    добавляется: в нашем формате winws1 он уже есть. Всё непонятое — PortError."""
    toks = [s for s in (ln.strip() for ln in lines) if s and not s.startswith("#")]
    segs = split_segments(toks)
    wf, first = {}, []
    for t in segs[0]:
        k, eq, v = t.partition("=")
        if k not in WF_OPTS:
            first.append(t)
            continue
        if not eq:
            raise PortError("у опции %s нет значения" % k)
        if "%" in v:
            raise PortError("неизвестная переменная батника в %s: %s" % (k, v))
        wf[k[len("--wf-"):]] = v
    segs[0] = first
    for seg in segs[1:]:
        for t in seg:
            if t.partition("=")[0] in WF_OPTS:
                raise PortError("%s должна стоять в первом профиле стратегии, до первого --new: %s" % (t.partition("=")[0], t))
    if not wf:
        raise PortError("в стратегии нет --wf-tcp и --wf-udp: winws нечего перехватывать")

    blobs = BlobRegistry()
    profiles = [translate_profile(seg, blobs, add_user_ipset=False) for seg in segs if seg]
    if not profiles:
        raise PortError("в стратегии нет ни одного профиля с фильтрами или десинком")
    out = ["--wf-%s-out=%s" % (kind, wf[kind]) for kind in ("tcp", "udp") if kind in wf]
    out += LUA_INIT
    out += blobs.declarations()
    for i, (passthru, lua) in enumerate(profiles):
        out += passthru + lua
        if i < len(profiles) - 1:
            out.append("--new")
    return out
