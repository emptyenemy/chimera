#!/usr/bin/env python3
"""Портирование стратегий Flowseal (winws1/.bat) -> формат CHIMERA (winws2/.txt).

Зачем генератор, а не ручная правка: каждая стратегия Flowseal — это 7-9 профилей
с десятками числовых параметров (repeats, split-pos, seqovl, cutoff). Переписывать
их руками 1:1 для 20 файлов — гарантированные опечатки. Транслятор читает .bat и
МЕХАНИЧЕСКИ переводит winws1 --dpi-desync-* в winws2 --lua-desync. Числа берутся
прямо из источника => перевод дословный. Файл оставлен для аудита/регенерации.

Сам переводчик живёт в modules/winws/port.py: им же программа переводит стратегии
winws1, которые пользователь вставляет сам (таблица соответствий, раскладка по
протоколам и известные расхождения с nfqws1 описаны там). Здесь — только то, что
относится к Flowseal: список стратегий (имена, описания, порядок), чтение .bat,
оформление файлов и синхронизация ресурсов.

Кроме перевода генератор кладёт оригинальные аргументы winws1 каждой стратегии в
strategies/winws1/<id>.txt (режим zapret1: те же профили на winws.exe из
bol-van/zapret), синхронизирует блобы, хостлисты и hosts Flowseal.

Источник по умолчанию — пиннутый сабмодуль upstream/zapret-discord-youtube
(Flowseal). Путь можно переопределить аргументом.

Запуск:  python tools/port_flowseal.py [path/to/zapret-discord-youtube]
"""
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

from modules.winws.port import (  # noqa: E402
    LUA_INIT,
    BlobRegistry,
    PortError,
    parse_bat,
    extract_cmd,
    profile_label,
    split_segments,
    tokenize,
    translate_profile,
    wf_value,
    winws1_args,
)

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
    "general (ALT14).bat": ("alt14", "ALT14", 43, "Flowseal · zapret2"),
    "general (FAKE TLS AUTO ALT4).bat": ("fake-tls-auto-alt4", "FAKE TLS AUTO ALT4", 54, "Flowseal · zapret2"),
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
    return wf_value(wf.get(kind, ""), kind)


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
        *LUA_INIT,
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
        args = winws1_args(seg)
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
            text = bat.read_text(encoding="utf-8-sig")
            if "winws2.exe" in text.lower():
                sid, name, order, _ = meta
                header = f'# name: {name}\n# desc: Flowseal · zapret2\n# source: Flowseal "{fname}"\n# order: {order}\n\n'
                files[f"{sid}.txt"] = header + "\n".join(parse_bat(text)) + "\n"
                continue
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
        raw = s.read_bytes()
        if d.suffix == ".txt":
            raw = raw.replace(b"\r\n", b"\n")
        if d.exists() and (d.name.startswith(ACTIVE_SLOT_PREFIX) or d.read_bytes() == raw):
            continue
        d.write_bytes(raw)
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
