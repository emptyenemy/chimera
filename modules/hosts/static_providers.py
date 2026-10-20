"""Static-провайдеры hosts — готовые наборы записей host -> IP, без резолвинга.

В отличие от DNS-провайдера (домены из lists/*.txt резолвятся на лету через его
DoH/UDP), static-провайдер отдаёт фиксированный набор записей из файла в формате
hosts. Источники бывают двух видов:
  • встроенный — hosts-блок Flowseal (GitHub, Telegram, Discord CDN):
    tools/port_flowseal.py копирует его из сабмодуля в strategies/hosts/flowseal.txt,
    и дальше он ездит обновлением данных вместе со стратегиями;
  • свои — любая https-ссылка на файл hosts, которую добавил пользователь; копия
    лежит в data/hosts-sources/.
Включать можно сколько угодно источников и переключаться между ними в любой момент
(привязка в hosts-менеджере: True — включён). Файл читается заново при КАЖДОМ
применении (см. read_entries), поэтому обновлённая копия подхватывается сама.

Актуальность у всех источников проверяется одинаково — как пункт «Update Hosts
File» в service.bat Flowseal: check() скачивает файл по ссылке и считает, сколько
записей добавилось и пропало, update() кладёт свежую копию. Свежая копия
встроенного источника ложится в data/ и действует, пока не придёт обновление
программы или данных с другой версией файла: тогда снова главная та, что приехала
с ним. Автообновление включается на каждый источник отдельно и по умолчанию
выключено: hosts может направить любой домен на чужой адрес, и тянуть изменения со
сторонней ссылки молча можно только с явного согласия.
"""

from modules.i18n import t as _tr

from modules.errors import ChimeraFileNotFoundError, ChimeraKeyError, ChimeraRuntimeError, ChimeraValueError
from modules.fileutil import atomic_write_text

import hashlib
import ipaddress
import json
import re
import time
import urllib.parse
import urllib.request
from pathlib import Path

from .. import paths

FLOWSEAL_ID = "flowseal-hosts"
FLOWSEAL_HOSTS_PATH = paths.APP_DIR / "strategies" / "hosts" / "flowseal.txt"
FLOWSEAL_URL = "https://raw.githubusercontent.com/Flowseal/zapret-discord-youtube/main/.service/hosts"
SOURCES_PATH = paths.DATA_DIR / "hosts-sources.json"   # свои источники и итоги сверок
SOURCES_DIR = paths.DATA_DIR / "hosts-sources"          # скачанные копии
_HTTP_TIMEOUT = 20
_MAX_BYTES = 5 * 1024 * 1024  # hosts на десятки тысяч строк — уже не hosts, а блоклист
# маски в hosts не работают, поэтому «*» не пропускаем
_HOST_RE = re.compile(r"^[A-Za-z0-9_](?:[A-Za-z0-9_.-]{0,251}[A-Za-z0-9])?$")

_BUILTIN = [
    {"id": FLOWSEAL_ID, "name": "Flowseal (GitHub/Telegram/Discord)", "url": FLOWSEAL_URL},
]


# --- хранилище своих источников и итогов сверок ---------------------------------------

def _load() -> dict:
    try:
        data = json.loads(SOURCES_PATH.read_text(encoding="utf-8"))
        if isinstance(data, dict):
            return {"sources": list(data.get("sources") or []), "meta": dict(data.get("meta") or {}),
                    "builtin_auto": list(data.get("builtin_auto") or [])}
    except (OSError, ValueError):
        pass
    return {"sources": [], "meta": {}, "builtin_auto": []}


def _save(data: dict) -> None:
    paths.DATA_DIR.mkdir(parents=True, exist_ok=True)
    atomic_write_text(SOURCES_PATH, json.dumps(data, ensure_ascii=False, indent=2))


def _all() -> list[dict]:
    """Все источники: встроенные, затем свои — в порядке добавления."""
    data = _load()
    return ([{**b, "builtin": True, "auto": b["id"] in data["builtin_auto"]} for b in _BUILTIN]
            + [{**s, "builtin": False} for s in data["sources"]])


def _find(source_id: str) -> dict:
    for s in _all():
        if s["id"] == source_id:
            return s
    raise ChimeraKeyError('err.hosts.static_providers.static_provider_was_not_found', p0=f'{source_id!r}')


def _sha(p: Path) -> str | None:
    try:
        return hashlib.sha256(p.read_bytes()).hexdigest()
    except OSError:
        return None


def _fresh_path(source_id: str) -> Path:
    return SOURCES_DIR / f"{source_id}.txt"


def _path(src: dict) -> Path:
    """Действующий файл источника. У встроенного — свежая копия, если она скачана
    поверх той же версии, что лежит в программе, иначе — та, что приехала с ней."""
    fresh = _fresh_path(src["id"])
    if not src["builtin"]:
        return fresh
    meta = _load()["meta"].get(src["id"]) or {}
    if fresh.exists() and meta.get("base") == _sha(FLOWSEAL_HOSTS_PATH):
        return fresh
    return FLOWSEAL_HOSTS_PATH


def _safe_read(p: Path) -> str:
    try:
        return p.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return ""


# --- разбор ------------------------------------------------------------------------------

def parse_hosts_text(text: str) -> list[dict]:
    """Разбор текста в формате hosts: `IP host1 host2 ...`.

    `#` и всё после него на строке — комментарий, пустые строки пропускаются.
    Один IP может нести несколько имён (обычный hosts-синтаксис) — каждое
    становится отдельной записью. Один host может повторяться с разными IP
    (так Flowseal раздаёт discord.com сразу на несколько CDN-адресов) — не
    схлопываем, пишем все, как в исходнике. Строки с невалидным IP или именем
    пропускаются: файл со сторонней ссылки не должен ломать системный hosts.
    """
    entries = []
    for line in text.splitlines():
        line = line.split("#", 1)[0].strip()
        if not line:
            continue
        parts = line.split()
        if len(parts) < 2:
            continue
        ip, hosts = parts[0], parts[1:]
        if "%" in ip:  # IPv6 с зоной (fe80::1%eth0) hosts не понимает
            continue
        try:
            ipaddress.ip_address(ip)
        except ValueError:
            continue
        for host in hosts:
            if _HOST_RE.match(host):
                entries.append({"ip": ip, "host": host})
    return entries


def _pairs(text: str) -> set[tuple[str, str]]:
    return {(e["ip"], e["host"].lower()) for e in parse_hosts_text(text)}


# --- провайдеры для hosts-менеджера и UI -------------------------------------------------

def _status(src: dict, meta: dict) -> dict:
    m = meta.get(src["id"]) or {}
    return {"check": m.get("check"), "updated_at": m.get("updated_at"),
            "copy": ("fresh" if _path(src) == _fresh_path(src["id"]) else "shipped") if src["builtin"] else "fresh"}


def providers() -> list[dict]:
    """Публичный список static-провайдеров для UI (JSON-safe, без Path)."""
    meta = _load()["meta"]
    out = []
    for src in _all():
        available = _path(src).exists()
        out.append({
            "id": src["id"], "name": src["name"], "type": "static", "unblock": True,
            "builtin": src["builtin"], "url": src["url"], "auto": bool(src.get("auto")),
            "available": available, "source": _status(src, meta),
            "reason": None if available else
            _tr('msg.modules.hosts.static_providers.the_zapret_discord_youtube_submodule_was_not_fou'),
        })
    return out


def get(provider_id: str) -> dict:
    """Внутренний дескриптор (с Path) — для manager.py. Неизвестный id — KeyError."""
    src = _find(provider_id)
    return {**src, "path": _path(src)}


def is_user_source(provider_id: str) -> bool:
    return any(s["id"] == provider_id for s in _load()["sources"])


def read_entries(provider_id: str) -> list[dict]:
    """Читает и парсит файл заново — актуально на момент вызова.

    Нет файла — FileNotFoundError с понятной причиной, ловится вызывающим кодом
    (manager._sync) как «провайдер недоступен».
    """
    p = get(provider_id)
    if not p["path"].exists():
        raise ChimeraFileNotFoundError('err.hosts.static_providers.file_not_found_the_zapret_discord_youtube_submod', p0=p['name'], p1=p['path'])
    return parse_hosts_text(p["path"].read_text(encoding="utf-8", errors="replace"))


# --- ссылки: проверка, обновление, свои источники ----------------------------------------

def _check_url(url: str) -> str:
    url = str(url or "").strip()
    parsed = urllib.parse.urlsplit(url)
    if parsed.scheme != "https" or not parsed.hostname:
        raise ChimeraValueError("err.hosts.source_https_only")
    return url


def _fetch(url: str) -> str:
    # без кэша: raw.githubusercontent отдаёт закэшированную копию до нескольких минут
    sep = "&" if "?" in url else "?"
    req = urllib.request.Request(f"{url}{sep}t={int(time.time())}", headers={"User-Agent": "chimera"})
    with urllib.request.urlopen(req, timeout=_HTTP_TIMEOUT) as resp:
        data = resp.read(_MAX_BYTES + 1)
    if len(data) > _MAX_BYTES:
        raise ChimeraRuntimeError("err.hosts.source_too_big")
    text = data.decode("utf-8", "replace")
    if not parse_hosts_text(text):
        raise ChimeraRuntimeError("err.hosts.source_empty")
    return text


def check(source_id: str) -> dict:
    """Сверить действующий файл источника со свежим по его ссылке (сеть)."""
    src = _find(source_id)
    upstream = _pairs(_fetch(src["url"]))
    current = _pairs(_safe_read(_path(src)))
    result = {"fresh": upstream == current, "added": len(upstream - current),
              "removed": len(current - upstream), "count": len(upstream), "checked_at": int(time.time())}
    data = _load()
    data["meta"][source_id] = {**(data["meta"].get(source_id) or {}), "check": result}
    _save(data)
    return next(p for p in providers() if p["id"] == source_id)


def update(source_id: str) -> dict:
    """Скачать свежий файл источника. -> провайдер + changed (поменялись ли записи)."""
    src = _find(source_id)
    text = _fetch(src["url"])
    changed = _pairs(text) != _pairs(_safe_read(_path(src)))
    SOURCES_DIR.mkdir(parents=True, exist_ok=True)
    atomic_write_text(_fresh_path(source_id), text)
    now = int(time.time())
    meta = {"updated_at": now, "check": {"fresh": True, "added": 0, "removed": 0,
                                         "count": len(_pairs(text)), "checked_at": now}}
    if src["builtin"]:
        meta["base"] = _sha(FLOWSEAL_HOSTS_PATH)
    data = _load()
    data["meta"][source_id] = meta
    _save(data)
    return {**next(p for p in providers() if p["id"] == source_id), "changed": changed}


def add_source(name: str, url: str) -> dict:
    """Свой источник hosts по ссылке: сразу скачивается, пустой или битый не добавится."""
    name = str(name or "").strip()
    if not name:
        raise ChimeraValueError("err.hosts.source_name_empty")
    url = _check_url(url)
    if any(s["name"].casefold() == name.casefold() for s in _all()):
        raise ChimeraValueError("err.hosts.source_name_taken", p0=name)
    text = _fetch(url)
    source_id = "url-" + hashlib.sha1(f"{name}\n{url}\n{time.time()}".encode()).hexdigest()[:10]
    SOURCES_DIR.mkdir(parents=True, exist_ok=True)
    atomic_write_text(_fresh_path(source_id), text)
    data = _load()
    data["sources"].append({"id": source_id, "name": name, "url": url, "auto": False})
    now = int(time.time())
    data["meta"][source_id] = {"updated_at": now, "check": {"fresh": True, "added": 0, "removed": 0,
                                                            "count": len(_pairs(text)), "checked_at": now}}
    _save(data)
    return next(p for p in providers() if p["id"] == source_id)


def delete_source(source_id: str) -> None:
    if not is_user_source(source_id):
        _find(source_id)  # неизвестный id — «не найден», а не «встроенный»
        raise ChimeraValueError("err.hosts.source_builtin")
    data = _load()
    data["sources"] = [s for s in data["sources"] if s["id"] != source_id]
    data["meta"].pop(source_id, None)
    _save(data)
    try:
        _fresh_path(source_id).unlink()
    except OSError:
        pass


def set_auto(source_id: str, value: bool) -> dict:
    """Автообновление источника: раз в сутки качать и сразу применять изменения."""
    src = _find(source_id)
    data = _load()
    if src["builtin"]:
        auto = set(data["builtin_auto"])
        data["builtin_auto"] = sorted(auto | {source_id} if value else auto - {source_id})
    else:
        for s in data["sources"]:
            if s["id"] == source_id:
                s["auto"] = bool(value)
    _save(data)
    return next(p for p in providers() if p["id"] == source_id)
