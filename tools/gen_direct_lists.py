#!/usr/bin/env python3
"""Списки «всегда напрямую» для России из v2fly/domain-list-community.

Что получается:
  lists/russia-tld.txt     российские зоны (ru, su, xn--p1ai ...) — всё, что v2fly держит в tld-ru;
  lists/russia-direct.txt  сервисы из data/category-ru (банки, госсайты, маркетплейсы, почта ...)
                           плюс ручная база tools/data/russia-direct-base.txt.

Источник — https://github.com/v2fly/domain-list-community (лицензия MIT). Качаем на
конкретном коммите: по умолчанию последний коммит master, его SHA попадает в шапку списков;
для воспроизводимости --ref принимает SHA, тег или ветку. Без токена, через urllib.

Как читается синтаксис v2fly (data/<имя>):
  # комментарий                    — отбрасывается;
  include:имя                      — разворачивается рекурсивно (циклы пропускаются);
  include:имя @атрибут             — только записи с этим атрибутом; @-атрибут / @!атрибут —
                                     без записей с ним (как в v2fly);
  домен, domain:домен, full:домен  — запись списка (для наших списков full: — тот же домен);
  keyword:..., regexp:...          — пропускаются: наши списки их не понимают;
  запись с @ads                    — пропускается; прочие атрибуты на записи отбрасываются.

Любая ошибка (не скачался include, непонятная строка) — ничего не записывается: файлы
собираются в памяти и пишутся только после того, как всё удалось.

Запуск:  python tools/gen_direct_lists.py [--ref SHA|тег|ветка] [--dry-run]
"""
import argparse
import re
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

from modules import domains  # noqa: E402
from modules.fileutil import atomic_write_bytes  # noqa: E402

REPO = "v2fly/domain-list-community"
REPO_URL = f"https://github.com/{REPO}"
RAW_URL = f"https://raw.githubusercontent.com/{REPO}/{{ref}}/data/{{name}}"
COMMIT_URL = f"https://api.github.com/repos/{REPO}/commits/{{ref}}"
LICENSE_LINE = "лицензия MIT, © 2018-2019 V2Ray"

ROOT_LIST = "category-ru"
TLD_LIST = "tld-ru"
DIRECT = "russia-direct"
TLD = "russia-tld"
BASE_PATH = ROOT / "tools" / "data" / "russia-direct-base.txt"
LISTS_DIR = ROOT / "lists"

# Первые две строки russia-direct — описание списка; они были в ручной версии и остаются прежними
DIRECT_INTRO = (
    "Всегда напрямую: банки, госсервисы и магазины не пускают зарубежные IP или требуют российский",
    "Прокси отправляет эти адреса мимо себя, даже в полном TUN; подключается на странице «Прокси»",
)
TLD_INTRO = (
    "Российские зоны: сайты в .ru, .su, .рф и других зонах — всегда напрямую",
    "Запись из одной метки (ru) — это все домены зоны; подключается на странице «Прокси», как russia-direct",
)

NAME_RE = re.compile(r"^[A-Za-z0-9_.!-]+$")
KINDS = ("include", "domain", "full", "keyword", "regexp")
FETCH_TRIES = 3
FETCH_TIMEOUT = 30
SHA_RE = re.compile(r"^[0-9a-f]{40}$")


class GenError(Exception):
    """Генерация не удалась: ничего не записано."""


# --- разбор синтаксиса v2fly ------------------------------------------------------


@dataclass(frozen=True)
class Line:
    kind: str                  # include | domain | full | keyword | regexp
    value: str
    attrs: tuple[str, ...] = ()   # @атрибуты строки без «@»


def parse_text(text: str, source: str = "?") -> list[Line]:
    lines = []
    for number, raw in enumerate(text.splitlines(), 1):
        body = raw.split("#", 1)[0].strip()
        if not body:
            continue
        head, *rest = body.split()
        bad = [p for p in rest if not p.startswith("@") or len(p) < 2]
        if bad:
            raise GenError(f"{source}:{number}: непонятный фрагмент {bad[0]!r} в строке {raw.strip()!r}")
        attrs = tuple(p[1:] for p in rest)
        kind, sep, value = head.partition(":")
        if sep and kind in KINDS:
            pass
        elif sep and kind.isalpha():
            raise GenError(f"{source}:{number}: неизвестный тип записи {kind!r}")
        else:
            kind, value = "domain", head
        if not value:
            raise GenError(f"{source}:{number}: пустая запись {raw.strip()!r}")
        if kind == "include" and not NAME_RE.match(value):
            raise GenError(f"{source}:{number}: странное имя в include: {value!r}")
        lines.append(Line(kind, value, attrs))
    return lines


def passes(attrs, include_attrs) -> bool:
    """Подходит ли запись с атрибутами attrs под фильтр include (@a — нужен, @-a / @!a — не должно быть)."""
    have = set(attrs)
    for attr in include_attrs:
        if attr[0] in "-!":
            if attr[1:] in have:
                return False
        elif attr not in have:
            return False
    return True


class Resolver:
    """Разворачивает include. load(имя) -> текст файла data/<имя>; skip — имена, чей include пропускаем."""

    def __init__(self, load, skip=()):
        self.load = load
        self.skip = frozenset(skip)
        self._parsed: dict[str, list[Line]] = {}
        self._expanded: dict[str, list[Line]] = {}
        self.cycles: list[str] = []
        self.files: set[str] = set()

    def parsed(self, name: str) -> list[Line]:
        if name not in self._parsed:
            self._parsed[name] = parse_text(self.load(name), name)
            self.files.add(name)
        return self._parsed[name]

    def expand(self, name: str, stack: tuple[str, ...] = ()) -> list[Line]:
        """Все не-include строки файла и его include, с их собственными атрибутами."""
        if name in stack:
            self.cycles.append(" -> ".join((*stack, name)))
            return []
        if name in self._expanded:
            return self._expanded[name]
        cycles_before = len(self.cycles)
        items: list[Line] = []
        for line in self.parsed(name):
            if line.kind != "include":
                items.append(line)
            elif line.value not in self.skip:
                items += [i for i in self.expand(line.value, (*stack, name)) if passes(i.attrs, line.attrs)]
        if len(self.cycles) == cycles_before:   # результат внутри цикла зависит от точки входа — не кэшируем
            self._expanded[name] = items
        return items


@dataclass
class Collected:
    domains: list[str]
    keyword: int = 0
    regexp: int = 0
    ads: int = 0
    invalid: tuple[tuple[str, str], ...] = ()


def collect(items: list[Line]) -> Collected:
    """Записи списка из развёрнутых строк: домены нормализованы, keyword/regexp/@ads отброшены."""
    result = Collected([])
    seen = set()
    invalid = []
    counted = set()
    for item in items:
        mark = (item.kind, item.value)
        if "ads" in item.attrs:
            if mark not in counted:
                counted.add(mark)
                result.ads += 1
            continue
        if item.kind in ("keyword", "regexp"):
            if mark not in counted:
                counted.add(mark)
                setattr(result, item.kind, getattr(result, item.kind) + 1)
            continue
        entry = domains.normalize_entry(item.value)
        problem = domains._entry_problem(entry) if entry else "пусто"
        if problem or domains.as_network(entry) is not None:
            if mark not in counted:
                counted.add(mark)
                invalid.append((item.value, problem or "IP или подсеть"))
            continue
        if entry not in seen:
            seen.add(entry)
            result.domains.append(entry)
    result.invalid = tuple(invalid)
    return result


def dedupe_suffix(entries) -> list[str]:
    """Отсортированный список без дублей и без записей, покрытых родителем из того же списка."""
    unique = sorted(set(entries))
    known = set(unique)
    result = []
    for entry in unique:
        labels = entry.split(".")
        if not any(".".join(labels[i:]) in known for i in range(1, len(labels))):
            result.append(entry)
    return result


def read_base(path: Path = BASE_PATH) -> list[str]:
    if not path.is_file():
        raise GenError(f"нет ручной базы {path}")
    return [line for line in (raw.split("#", 1)[0].strip() for raw in path.read_text(encoding="utf-8").splitlines()) if line]


# --- сборка ------------------------------------------------------------------------


def header(intro, title: str, sha: str, extra: str) -> list[str]:
    return [
        *(f"# {line}" for line in intro),
        f"# Источник: {title} из {REPO}, коммит {sha}",
        f"# {REPO_URL}/tree/{sha}/data — {LICENSE_LINE}",
        f"# {extra}",
        "# Сгенерировано tools/gen_direct_lists.py — правьте tools/data/russia-direct-base.txt, а не этот файл.",
    ]


def clean_base(base_entries) -> list[str]:
    cleaned = []
    for raw in base_entries:
        entry = domains.normalize_entry(raw)
        problem = domains._entry_problem(entry) if entry else "пусто"
        if problem:
            raise GenError(f"ручная база: {raw!r}: {problem}")
        cleaned.append(entry)
    return cleaned


def generate(load, sha: str, base_entries) -> tuple[dict[str, str], dict]:
    """(имя списка -> текст файла, статистика). Сеть — только через load(имя)."""
    services = Resolver(load, skip={TLD_LIST})
    zones = Resolver(load)
    direct_part = collect(services.expand(ROOT_LIST))
    tld_part = collect(zones.expand(TLD_LIST))
    cycles = services.cycles + zones.cycles
    if not tld_part.domains:
        raise GenError(f"{TLD_LIST} оказался пустым: что-то не так с источником")
    if not direct_part.domains:
        raise GenError(f"{ROOT_LIST} оказался пустым: что-то не так с источником")
    base = clean_base(base_entries)
    merged = {*direct_part.domains, *base}
    # зоны живут в своём списке; одиночная метка среди сервисов — не терять, а сложить туда же
    zone_labels = [e for e in merged if "." not in e]
    direct_entries = dedupe_suffix(e for e in merged if "." in e)
    tld_entries = dedupe_suffix([*tld_part.domains, *zone_labels])

    files = {
        DIRECT: "\n".join([
            *header(DIRECT_INTRO, f"data/{ROOT_LIST}", sha,
                    f"Зоны ({TLD}) сюда не входят. Ручная база — {len(base)} записей."),
            *direct_entries, ""]),
        TLD: "\n".join([
            *header(TLD_INTRO, f"data/{TLD_LIST}", sha, f"Сервисы — в списке {DIRECT}."),
            *tld_entries, ""]),
    }
    stats = {
        "sha": sha,
        "direct": len(direct_entries), "tld": len(tld_entries), "base": len(base),
        "from_v2fly": len(direct_part.domains),
        "deduped": len(merged) - len(zone_labels) - len(direct_entries),
        "keyword": direct_part.keyword + tld_part.keyword,
        "regexp": direct_part.regexp + tld_part.regexp,
        "ads": direct_part.ads + tld_part.ads,
        "invalid": [*direct_part.invalid, *tld_part.invalid],
        "cycles": cycles,
        "files": len(services.files | zones.files),
    }
    return files, stats


def write_files(files: dict[str, str], out_dir: Path) -> None:
    """Пишет готовые тексты (LF, UTF-8) по одному атомарной подменой."""
    out_dir.mkdir(parents=True, exist_ok=True)
    for name, text in files.items():
        atomic_write_bytes(out_dir / f"{name}.txt", text.encode("utf-8"))


# --- сеть --------------------------------------------------------------------------


def _get(url: str, accept: str | None = None) -> str:
    headers = {"User-Agent": "chimera-gen-direct-lists"}
    if accept:
        headers["Accept"] = accept
    error: Exception | None = None
    for attempt in range(FETCH_TRIES):
        try:
            with urllib.request.urlopen(urllib.request.Request(url, headers=headers), timeout=FETCH_TIMEOUT) as response:
                return response.read().decode("utf-8")
        except urllib.error.HTTPError as e:
            error = e
            if e.code < 500 and e.code != 429:
                break
        except (urllib.error.URLError, TimeoutError, UnicodeDecodeError) as e:
            error = e
        time.sleep(1 + attempt)
    raise GenError(f"не скачалось {url}: {error}")


def resolve_ref(ref: str) -> str:
    """SHA коммита для ветки, тега или сокращённого хэша; полный SHA возвращается как есть."""
    if SHA_RE.match(ref):
        return ref
    sha = _get(COMMIT_URL.format(ref=urllib.parse.quote(ref, safe="")), accept="application/vnd.github.sha").strip()
    if not SHA_RE.match(sha):
        raise GenError(f"GitHub вернул не SHA для {ref!r}: {sha[:80]!r}")
    return sha


def make_loader(sha: str):
    def load(name: str) -> str:
        if not NAME_RE.match(name):
            raise GenError(f"странное имя файла: {name!r}")
        return _get(RAW_URL.format(ref=sha, name=urllib.parse.quote(name, safe="!")))
    return load


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description="Списки «напрямую» для России из v2fly/domain-list-community")
    parser.add_argument("--ref", default="master", help="коммит, тег или ветка v2fly (по умолчанию master; в шапку идёт SHA коммита)")
    parser.add_argument("--out", type=Path, default=LISTS_DIR, help="куда писать списки (по умолчанию lists/)")
    parser.add_argument("--dry-run", action="store_true", help="только посчитать, файлы не писать")
    args = parser.parse_args(argv)
    try:
        sha = resolve_ref(args.ref)
        files, stats = generate(make_loader(sha), sha, read_base())
        if not args.dry_run:
            write_files(files, args.out)
    except GenError as e:
        print(f"Ошибка: {e}. Файлы не тронуты.", file=sys.stderr)
        return 1
    print(f"v2fly {REPO_URL}/commit/{sha}, файлов data/: {stats['files']}")
    print(f"{DIRECT}: {stats['direct']} записей (из v2fly {stats['from_v2fly']}, ручная база {stats['base']})")
    print(f"{TLD}: {stats['tld']} записей")
    print(f"пропущено: keyword {stats['keyword']}, regexp {stats['regexp']}, @ads {stats['ads']}")
    for value, problem in stats["invalid"]:
        print(f"пропущена непригодная запись {value!r}: {problem}")
    for cycle in stats["cycles"]:
        print(f"цикл include пропущен: {cycle}")
    if args.dry_run:
        print("--dry-run: файлы не записаны")
    return 0


if __name__ == "__main__":
    sys.exit(main())
