"""Запуск обхода DPI с выбранной стратегией — на zapret2 (winws2) или zapret1 (winws).

Стратегии — файлы с одним аргументом на строку (# — коммент, плейсхолдеры путей):
  • strategies/*.txt         — встроенные, формат winws2;
  • strategies/winws1/*.txt  — те же стратегии в исходном формате winws1;
  • data/strategies/*.txt    — свои стратегии пользователя, формат в шапке (# format:).
Стратегия winws1 на движке zapret2 запускается через перевод (modules/winws/port.py),
стратегия winws2 на zapret1 — нет: в первом zapret нет lua. Движки — компоненты winws
и winws1 (modules/components.py): программа докачивает их сама, если их нет.

winws2.exe требует прав администратора (манифест). Наше приложение и так
поднимается под админом ради hosts/DNS, поэтому Popen стартует без лишнего UAC.
"""

from modules.i18n import t as _tr

from modules.errors import ChimeraFileNotFoundError, ChimeraRuntimeError, ChimeraValueError
from modules.fileutil import atomic_write_text

import atexit
import json
import os
from copy import deepcopy
import re
import subprocess
import sys
import threading
import time
from pathlib import Path

from .. import components, paths, winproc

ROOT = Path(__file__).parent.parent.parent
STRATEGIES_DIR = ROOT / "strategies"
ASSETS_DIR = STRATEGIES_DIR / "assets"
HOSTLISTS_DIR = STRATEGIES_DIR / "hostlists"
WINWS1_STRATEGIES_DIR = STRATEGIES_DIR / "winws1"
USER_STRATEGIES_DIR = paths.DATA_DIR / "strategies"
WINWS_DIR = components.path("winws")
WINWS_EXE = WINWS_DIR / ("nfqws2" if sys.platform == "linux" else "winws2.exe")
# движок -> (компонент, exe); формат стратегии совпадает с именем движка
ENGINES = {"zapret2": ("winws", "winws2.exe"), "zapret1": ("winws1", "winws.exe")}
if sys.platform == "linux":
    from . import linux

    ENGINES = {"zapret2": ("winws", "nfqws2"), "zapret1": ("winws1", "nfqws")}
_NO_WINDOW = getattr(subprocess, "CREATE_NO_WINDOW", 0)
USER_PREFIX = "my-"  # свои стратегии не пересекаются со встроенными по id
LOG_PATH = paths.log_path("winws.log")
paths.migrate(Path(__file__).parent / "winws.log", LOG_PATH)
STATE_PATH = paths.data_path("winws.json")
paths.migrate(Path(__file__).parent / "state.json", STATE_PATH)  # разовый перенос со старого места
# Управляются выбором списков в UI (set_lists) — перезаписываются целиком на каждое
# изменение выбора, ручные правки между изменениями переживут, но при следующем
# сохранении выбора в UI затрутся. Домены из списков уезжают в hostlist, а IP и
# подсети — в ipset (hostlist матчится по SNI/Host, IP-литерал туда не попадает).
USER_HOSTLIST_PATH = HOSTLISTS_DIR / "list-general-user.txt"
USER_IPSET_PATH = HOSTLISTS_DIR / "ipset-user.txt"
# «Всегда напрямую»: домены и подсети, которые ни один профиль ни одной стратегии не
# трогает. Подключаются исключениями в каждый профиль (_finalize), winws перечитывает
# их на ходу. Суффикс -user — обновление данных такие файлы не перезаписывает.
DIRECT_HOSTLIST_PATH = HOSTLISTS_DIR / "list-direct-user.txt"
DIRECT_IPSET_PATH = HOSTLISTS_DIR / "ipset-direct-user.txt"

# Пустой ipset-файл zapret трактует как «ограничения по IP нет» — то есть профиль
# начал бы бить по ВСЕМУ трафику. Поэтому «пусто» кодируем заглушкой из TEST-NET-3,
# которая не совпадёт ни с чем (тот же приём, что в ipset-exclude-user.txt).
IPSET_PLACEHOLDER = "203.0.113.113/32"

# last_strategy — последняя успешно запущенная стратегия (восстанавливается в UI и
# для автозапуска); autostart — поднимать её при старте программы (нужен админ);
# lists — какие списки (lists/*.txt) гнать через winws — пишутся в list-general-user.txt.
# engine — каким движком запускать стратегии (zapret2 | zapret1).
DEFAULTS = {"last_strategy": None, "autostart": False, "lists": [], "engine": "zapret2"}

_META_RE = re.compile(r"^#\s*(name|desc|source|order|format)\s*:\s*(.+)$", re.I)


def _abs_posix(p: Path) -> str:
    """Абсолютный путь с прямыми слешами — cygwin-winws2 принимает C:/... ."""
    return str(p.resolve()).replace("\\", "/")


def _engine_dir(engine: str) -> Path:
    return WINWS_DIR if engine == "zapret2" else components.path(ENGINES[engine][0])


def _engine_exe(engine: str) -> Path:
    return _engine_dir(engine) / ENGINES[engine][1]


def _placeholders(engine: str = "zapret2") -> dict[str, str]:
    return {
        "{WINWS}": _abs_posix(_engine_dir(engine)),
        "{ASSETS}": _abs_posix(ASSETS_DIR),
        "{FLOWSEAL}": _abs_posix(paths.APP_DIR / "assets" / "flowseal"),
        "{LISTS}": _abs_posix(HOSTLISTS_DIR),
    }


def _uses_tcp_ts(args: list[str]) -> bool:
    """Стратегия правит TCP timestamp: tcp_ts у winws2, fooling=ts у winws1."""
    return any(":tcp_ts" in a or (a.startswith("--dpi-desync-fooling=")
                                   and "ts" in a.split("=", 1)[1].split(",")) for a in args)


def _clean_lines(text: str) -> list[str]:
    return [ln.strip() for ln in text.splitlines() if ln.strip() and not ln.strip().startswith("#")]


def _enable_tcp_timestamps() -> None:
    """fooling tcp_ts правит опцию Timestamp, которой в Windows по умолчанию нет в
    пакетах (zapret2 manual: tcp_ts «only functions if the Timestamp option is already
    present»). Без неё такие фейки уходят неиспорченными. Flowseal включает её так же
    перед каждым запуском; настройка системная и безвредная, повторный вызов ничего
    не меняет. Неудача запуску не мешает — стратегия просто работает слабее."""
    try:
        subprocess.run(["netsh", "interface", "tcp", "set", "global", "timestamps=enabled"],
                       capture_output=True, timeout=10, creationflags=_NO_WINDOW)
    except (OSError, subprocess.SubprocessError):
        pass


def _system_pids() -> list[int]:
    """PID всех живых winws2.exe в системе — включая запущенные ПРОШЛОЙ сессией.

    Менеджер держит только свой Popen, а winws2 от прошлого запуска приложения
    висит дальше и держит WinDivert. Чтобы честно показать состояние и уметь его
    погасить, спрашиваем систему напрямую — ToolHelp32Snapshot (ctypes, не
    требует прав админа), а не tasklist: тот же охват процессов, но без
    подпроцесса cmd.exe на каждый опрос (хаб дёргает это каждые 2-3 c).
    """
    # оба движка: winws.exe первого zapret (наш или, например, служба Flowseal)
    # держит тот же WinDivert и мешает второму так же, как свой winws2
    pids = []
    for _component, exe in ENGINES.values():
        try:
            pids += winproc.pids_by_name(exe)
        except OSError:
            pass
    return pids


# WinDivert ставит драйвер ОТДЕЛЬНОЙ службой ядра в SCM. Убить winws2 мало —
# служба остаётся RUNNING (особенно после taskkill /F). Имена менялись по версиям.
_DIVERT_SERVICES = ("windivert", "windivert14")


def _divert_status() -> str | None:
    """Статус службы WinDivert: 'RUNNING' / 'STOPPED' / None (не установлена).

    Прямой запрос в SCM (winproc.service_status, ctypes) вместо Get-Service —
    хаб дёргает это на каждый опрос winws_state (раз в 2-3 c), а поднимать
    powershell.exe ради одного поля того не стоит (~150-200 мс впустую).
    Если хотя бы одна из служб (имя менялось по версиям WinDivert) жива и
    RUNNING — статус RUNNING; если ни одна не установлена — None.
    """
    try:
        statuses = [winproc.service_status(n) for n in _DIVERT_SERVICES]
    except OSError:
        return _divert_status_ps()  # неожиданный сбой ctypes — не роняем опрос статуса
    if all(s is None for s in statuses):
        return None
    return "RUNNING" if "RUNNING" in statuses else "STOPPED"


def _divert_status_ps() -> str | None:
    """Резервный путь через Get-Service — на случай, если WinAPI-запрос откажет."""
    names = ",".join(f"'{n}'" for n in _DIVERT_SERVICES)
    ps = (
        f"$s=Get-Service -Name {names} -ErrorAction SilentlyContinue;"
        "if(-not $s){'NONE'}elseif($s|Where-Object{$_.Status -eq 'Running'}){'RUNNING'}else{'STOPPED'}"
    )
    try:
        out = subprocess.run(
            ["powershell", "-NoProfile", "-Command", ps],
            capture_output=True, text=True, creationflags=_NO_WINDOW,
        )
    except OSError:
        return None
    val = out.stdout.strip()
    return None if val in ("", "NONE") else val


class WinwsManager:
    # с какими исключениями «напрямую» поднят текущий процесс: (есть домены, есть подсети)
    _direct_shape = (False, False)
    _linux_inputs = None

    @staticmethod
    def direct() -> tuple[list[str], list[str]]:
        """«Всегда напрямую»: (домены, подсети). Подменяет Api — списки выбирают у прокси."""
        return [], []

    def __init__(self):
        self._proc: subprocess.Popen | None = None
        self._current: str | None = None
        self._error: str | None = None
        self._log = None
        self._capture_active = False
        # RLock: start() внутри зовёт stop(); реентрантность нужна, чтобы не словить
        # дедлок. Сериализует запуск/останов — иначе быстрые клики (переключение +
        # авто-применение фильтров) наслаивают несколько winws2 и они бьются по wf-dup-check.
        self._lock = threading.RLock()
        self.config = self._load()
        # рантайм-файлы, не в git — досоздать на свежем клоне
        if not USER_HOSTLIST_PATH.exists() or not USER_IPSET_PATH.exists():
            self._regenerate_user_hostlist()
        atexit.register(self.stop)  # не оставлять winws2 висеть после закрытия приложения

    # --- конфиг (state.json) -------------------------------------------------

    def _load(self) -> dict:
        data = deepcopy(DEFAULTS)
        if STATE_PATH.exists():
            try:
                saved = json.loads(STATE_PATH.read_text(encoding="utf-8"))
                if isinstance(saved, dict):
                    data.update(saved)
            except (json.JSONDecodeError, ValueError, OSError):
                pass
        return data

    def _save(self, data: dict | None = None) -> None:
        target = self.config if data is None else data
        atomic_write_text(STATE_PATH, json.dumps(target, ensure_ascii=False, indent=4) + "\n")
        self.config = target

    def restore_config(self, config: dict) -> dict:
        from modules.configbackups import normalize
        target = normalize("winws", config)
        strategy = target["last_strategy"]
        if strategy is not None and not self.strategy_exists(strategy):
            raise ChimeraFileNotFoundError('err.winws.manager.no_strategy', p0=strategy)
        running = self.running
        if running and not self._ours_alive:
            raise ChimeraRuntimeError('err.winws.foreign')
        changed = self.config.get("last_strategy") != strategy or (running and self._current != strategy)
        self._save(target)
        self.refresh_user_lists()
        if running and changed:
            if strategy:
                self.start(strategy)
            else:
                self.stop()
        return self.state()

    def set_autostart(self, value: bool) -> dict:
        self._save({**self.config, "autostart": bool(value)})
        return self.state()

    def set_lists(self, names) -> dict:
        """Какие списки доменов (lists/*.txt) гнать через winws по hostlist-профилям
        стратегии. Перегенерирует list-general-user.txt и ipset-user.txt; перезапуск
        не нужен — winws2 сам перечитывает hostlist и ipset при изменении файла."""
        from modules import domains
        valid = {i["name"] for i in domains.list_info()}
        before = self.config
        self._save({**self.config, "lists": [n for n in (names or []) if n in valid]})
        try:
            self.refresh_user_lists()
        except Exception:
            self._save(before)   # файлы winws2 остались прежними — выбор тоже, иначе он соврёт
            raise
        return self.state()

    def select_strategy(self, strategy_id: str) -> dict:
        """Запоминает стратегию как последнюю, ничего не запуская и не перезапуская
        (например, при импорте чужого конфига: запуск — решение пользователя)."""
        if not self.strategy_exists(strategy_id):
            raise ChimeraFileNotFoundError('err.winws.manager.no_strategy', p0=strategy_id)
        self._save({**self.config, "last_strategy": strategy_id})
        return self.state()

    def refresh_direct(self) -> None:
        """Переложить «всегда напрямую» в файлы исключений. Запущенный winws перечитает
        их сам; перезапуск нужен, только когда исключение появилось или пропало —
        пустые списки в аргументы не подключаются."""
        dom, nets = self._write_direct()
        if self._ours_alive and self._current and self._direct_shape != (bool(dom), bool(nets)):
            self.start(self._current)

    def _write_direct(self) -> tuple[list[str], list[str]]:
        dom, nets = self.direct()
        atomic_write_text(DIRECT_HOSTLIST_PATH, ("\n".join(dom) + "\n") if dom else "")
        atomic_write_text(DIRECT_IPSET_PATH, ("\n".join(nets) + "\n") if nets else "")
        return dom, nets

    def refresh_user_lists(self) -> None:
        """Перекладывает текущие списки в файлы winws2 (когда изменилось содержимое
        списка, а не их набор). Запущенный winws2 подхватит файлы сам."""
        self._regenerate_user_hostlist()

    def _regenerate_user_hostlist(self) -> None:
        """Раскладывает выбранные списки по двум файлам: домены -> hostlist, IP -> ipset."""
        from modules import domains
        dom, nets = domains.split_lists(self.config.get("lists") or [])
        atomic_write_text(USER_HOSTLIST_PATH, ("\n".join(dom) + "\n") if dom else "")
        atomic_write_text(USER_IPSET_PATH, "\n".join(nets or [IPSET_PLACEHOLDER]) + "\n")

    def autostart(self) -> dict | None:
        """Поднять последнюю стратегию при старте программы, если включён автозапуск.

        Вызывается из Api.__init__. Молча ничего не делает, если автозапуск выключен,
        стратегия не сохранена или её файл удалён — старт без админа бросит наверх (как
        proxy/tg, ошибка уедет в UI через winws_state)."""
        sid = self.config.get("last_strategy")
        if not self.config.get("autostart") or not sid:
            return None
        if not self.strategy_exists(sid):
            return None
        return self.start(sid)

    # --- стратегии -----------------------------------------------------------

    @property
    def engine(self) -> str:
        engine = self.config.get("engine")
        return engine if isinstance(engine, str) and engine in ENGINES else "zapret2"

    def set_engine(self, engine: str) -> dict:
        """Переключить движок. Запущенная стратегия перезапускается на новом, если она
        на нём запускается; иначе winws останавливается — молча гонять старый нельзя."""
        if engine not in ENGINES:
            raise ChimeraValueError('err.winws.engine_unknown', p0=engine)
        if engine == self.engine:
            return self.state()
        sid = self._current if self._ours_alive else None
        self._save({**self.config, "engine": engine})
        stopped = False
        if sid:
            src = self._source(sid, engine)
            if src is not None and self._runnable(src["format"], engine):
                self.start(sid)
            else:
                self.stop()
                stopped = True
        # stopped — стратегия на новом движке не запускается, и winws остановлен
        return {**self.state(), "stopped": stopped}

    # --- источники стратегий ---------------------------------------------------

    @staticmethod
    def _check_id(strategy_id: str) -> None:
        if not re.fullmatch(r"[A-Za-z0-9._-]+", strategy_id or ""):
            raise ChimeraValueError('err.winws.manager.invalid_strategy_id')

    @staticmethod
    def _runnable(fmt: str, engine: str) -> bool:
        """Стратегия winws2 (lua) на zapret1 не запускается; winws1 на zapret2 — через перевод."""
        return not (engine == "zapret1" and fmt == "zapret2")

    def _source(self, strategy_id: str, engine: str | None = None) -> dict | None:
        """Файл стратегии для движка: {path, format, custom} или None — её нет.
        Свою стратегию отдаём на любом движке: запустится ли она, решает _runnable."""
        self._check_id(strategy_id)
        engine = engine or self.engine
        if strategy_id.startswith(USER_PREFIX):
            path = USER_STRATEGIES_DIR / f"{strategy_id}.txt"
            if not path.exists():
                return None
            fmt = self._parse_meta(path).get("format")
            return {"path": path, "format": fmt if fmt in ENGINES else "zapret2", "custom": True}
        if engine == "zapret1":
            path = WINWS1_STRATEGIES_DIR / f"{strategy_id}.txt"
            return {"path": path, "format": "zapret1", "custom": False} if path.exists() else None
        path = STRATEGIES_DIR / f"{strategy_id}.txt"
        return {"path": path, "format": "zapret2", "custom": False} if path.exists() else None

    def strategy_exists(self, strategy_id: str) -> bool:
        """Есть ли стратегия хоть на одном движке (для восстановления выбора)."""
        try:
            return any(self._source(strategy_id, e) is not None for e in ENGINES)
        except ChimeraValueError:
            return False

    def _strategy_path(self, strategy_id: str) -> Path:
        src = self._source(strategy_id)
        if src is None:
            raise ChimeraFileNotFoundError('err.winws.manager.strategy_was_not_found', p0=f'{strategy_id!r}')
        return src["path"]

    def _parse_meta(self, path: Path) -> dict:
        meta = {"id": path.stem, "name": path.stem, "desc": "", "source": "", "order": "999"}
        for line in path.read_text(encoding="utf-8").splitlines():
            m = _META_RE.match(line.strip())
            if m:
                meta[m.group(1).lower()] = m.group(2).strip()
            elif line.strip() and not line.startswith("#"):
                break  # метаданные только в шапке
        return meta

    def strategies(self) -> list[dict]:
        """Стратегии текущего движка — встроенные по полю `order` шапки, затем свои.

        Свои стратегии формата winws2 на движке zapret1 тоже в списке, но с
        runnable=False: пусть пользователь видит, куда они делись."""
        engine = self.engine
        builtin_dir = WINWS1_STRATEGIES_DIR if engine == "zapret1" else STRATEGIES_DIR
        metas = []
        if builtin_dir.exists():
            for p in builtin_dir.glob("*.txt"):
                metas.append({**self._parse_meta(p), "format": engine, "custom": False, "runnable": True})
        if USER_STRATEGIES_DIR.exists():
            for p in USER_STRATEGIES_DIR.glob(f"{USER_PREFIX}*.txt"):
                meta = self._parse_meta(p)
                fmt = meta.get("format") if meta.get("format") in ENGINES else "zapret2"
                metas.append({**meta, "format": fmt, "custom": True, "order": "10000",
                              "runnable": not (engine == "zapret1" and fmt == "zapret2")})

        def key(m):
            try:
                o = int(m.get("order", 999))
            except (TypeError, ValueError):
                o = 999
            return (o, m["name"].casefold() if m["custom"] else m["id"])

        return sorted(metas, key=key)

    def _engine_lines(self, lines: list[str], fmt: str, engine: str) -> list[str]:
        """Строки стратегии -> строки для движка (с плейсхолдерами)."""
        if fmt == engine:
            return lines
        if fmt == "zapret2":
            raise ChimeraValueError('err.winws.zapret2_strategy_on_zapret1')
        from . import port
        try:
            return port.translate(lines)
        except port.PortError as e:
            raise ChimeraValueError('err.winws.port_failed', p0=str(e)) from e

    def build_args(self, strategy_id: str, engine: str | None = None) -> list[str]:
        """Аргументы движка из файла стратегии (без самого exe)."""
        engine = engine or self.engine
        src = self._source(strategy_id, engine)
        if src is None:
            raise ChimeraFileNotFoundError('err.winws.manager.strategy_was_not_found', p0=f'{strategy_id!r}')
        lines = _clean_lines(src["path"].read_text(encoding="utf-8"))
        return self._finalize(self._engine_lines(lines, src["format"], engine), engine)

    def _finalize(self, lines: list[str], engine: str) -> list[str]:
        """Плейсхолдеры путей, режим ipset и game-фильтр."""
        from . import filters
        subs = _placeholders(engine)
        # «Любой IP»: ipset-all пуст, а zapret считает ограничение по IP снятым, только
        # когда пусты ВСЕ ipset профиля. Наш ipset-user с заглушкой это ограничение бы
        # вернул, и «любой» работал бы как «нет» — поэтому в этом режиме его не подключаем.
        any_ip = filters.ipset_state() == "any"
        user_ipset = "--ipset=" + subs["{LISTS}"] + "/" + USER_IPSET_PATH.name
        # исключения «всегда напрямую» — в конец каждого профиля, если есть что исключать
        dom, nets = self.direct()
        direct = ((["--hostlist-exclude=" + _abs_posix(DIRECT_HOSTLIST_PATH)] if dom else [])
                  + (["--ipset-exclude=" + _abs_posix(DIRECT_IPSET_PATH)] if nets else []))
        out: list[str] = []
        for line in lines:
            for ph, val in subs.items():
                line = line.replace(ph, val)
            if any_ip and line == user_ipset:
                continue
            if line == "--new":
                out += direct
            out.append(line)
        out += direct
        self._direct_shape = (bool(dom), bool(nets))
        return self._apply_game_filter(out)

    @staticmethod
    def _prepare_linux(args: list[str]) -> tuple[list[str], str]:
        from . import filters
        if not filters.IPSET_FILE.exists():
            try:
                with filters.IPSET_FILE.open("x", encoding="utf-8") as file:
                    file.write(filters.IPSET_PLACEHOLDER + "\n")
            except FileExistsError:
                pass
        return linux.prepare(args)

    # --- свои стратегии --------------------------------------------------------

    def strategy_get(self, strategy_id: str) -> dict:
        """Стратегия целиком для редактора: шапка отдельно, тело как есть.

        Встроенную отдаём в формате текущего движка — из неё делают свою копию."""
        src = self._source(strategy_id)
        if src is None:
            raise ChimeraFileNotFoundError('err.winws.manager.strategy_was_not_found', p0=f'{strategy_id!r}')
        meta = self._parse_meta(src["path"])
        body = [ln for ln in src["path"].read_text(encoding="utf-8").splitlines()
                if not _META_RE.match(ln.strip())]
        while body and not body[0].strip():
            body.pop(0)
        return {"id": strategy_id, "name": meta["name"], "desc": meta.get("desc", ""),
                "format": src["format"], "custom": src["custom"], "text": "\n".join(body).rstrip() + "\n"}

    def strategy_save(self, strategy_id: str | None, name: str, desc: str, fmt: str, text: str) -> dict:
        """Создать (strategy_id=None) или переписать свою стратегию. -> её запись +
        warning, если стратегию winws1 нельзя перевести для zapret2 (на zapret1 она
        при этом запускается)."""
        name = " ".join(str(name or "").split())
        desc = " ".join(str(desc or "").split())
        if not name:
            raise ChimeraValueError('err.winws.strategy_name_empty')
        if fmt not in ENGINES:
            raise ChimeraValueError('err.winws.engine_unknown', p0=fmt)
        text = str(text or "")
        lines = _clean_lines(text)
        if not lines:
            raise ChimeraValueError('err.winws.strategy_empty')
        bad = next((ln for ln in lines if not ln.startswith("--")), None)
        if bad is not None:
            raise ChimeraValueError('err.winws.strategy_bad_line', p0=bad)
        if strategy_id is None:
            strategy_id = self._new_id(name)
        elif not strategy_id.startswith(USER_PREFIX):
            raise ChimeraValueError('err.winws.strategy_builtin')
        self._check_id(strategy_id)
        warning = None
        if fmt == "zapret1":
            try:
                self._engine_lines(lines, "zapret1", "zapret2")
            except ChimeraValueError as e:
                warning = str(e)
        header = [f"# name: {name}"] + ([f"# desc: {desc}"] if desc else []) + [f"# format: {fmt}", ""]
        # «# name:» и прочие поля шапки в теле перебили бы заданные сейчас — их выкидываем
        body = [ln.rstrip() for ln in text.replace("\r\n", "\n").split("\n") if not _META_RE.match(ln.strip())]
        USER_STRATEGIES_DIR.mkdir(parents=True, exist_ok=True)
        atomic_write_text(USER_STRATEGIES_DIR / f"{strategy_id}.txt", "\n".join(header + body).rstrip() + "\n")
        return {**self.strategy_get(strategy_id), "warning": warning}

    @staticmethod
    def _new_id(name: str) -> str:
        slug = re.sub(r"[^a-z0-9]+", "-", name.lower()).strip("-")[:32] or "strategy"
        base = f"{USER_PREFIX}{slug}"
        sid, n = base, 2
        while (USER_STRATEGIES_DIR / f"{sid}.txt").exists():
            sid, n = f"{base}-{n}", n + 1
        return sid

    def strategy_delete(self, strategy_id: str) -> dict:
        """Удалить свою стратегию. Работающий на ней winws не трогаем, но выбор
        и автозапуск с неё снимаем — файла больше нет."""
        self._check_id(strategy_id)
        if not strategy_id.startswith(USER_PREFIX):
            raise ChimeraValueError('err.winws.strategy_builtin')
        path = USER_STRATEGIES_DIR / f"{strategy_id}.txt"
        if not path.exists():
            raise ChimeraFileNotFoundError('err.winws.manager.strategy_was_not_found', p0=f'{strategy_id!r}')
        path.unlink()
        if self.config.get("last_strategy") == strategy_id:
            self._save({**self.config, "last_strategy": None})
        return self.state()

    @staticmethod
    def strategy_import(text: str) -> dict:
        """Чужая стратегия winws1 — .bat целиком или аргументы — в формат редактора."""
        from . import port
        try:
            lines = port.parse_bat(str(text or ""))
        except port.PortError as e:
            raise ChimeraValueError('err.winws.port_failed', p0=str(e)) from e
        if not lines:
            raise ChimeraValueError('err.winws.strategy_empty')
        fmt = "zapret2" if any(line.startswith("--lua-") for line in lines) else "zapret1"
        return {"format": fmt, "text": "\n".join(lines) + "\n"}

    def strategy_check(self, text: str, fmt: str, engine: str | None = None) -> dict:
        """Проверить стратегию самим движком (--dry-run): опции и доступность файлов.
        Lua-синтаксис winws2 --dry-run не проверяет. Движок при необходимости докачивается."""
        engine = engine or self.engine
        if fmt not in ENGINES or engine not in ENGINES:
            raise ChimeraValueError('err.winws.engine_unknown', p0=fmt if fmt not in ENGINES else engine)
        args = self._finalize(self._engine_lines(_clean_lines(text), fmt, engine), engine)
        components.ensure(ENGINES[engine][0])
        exe = _engine_exe(engine)
        # --dry-run не открывает WinDivert, и права админа ему не нужны; RunAsInvoker
        # снимает требование манифеста, иначе без повышения exe не запустится вовсе
        env = {**os.environ, "__COMPAT_LAYER": "RunAsInvoker"} if sys.platform == "win32" else None
        inputs = None
        if sys.platform == "linux":
            args, _ = self._prepare_linux(args)
            if os.geteuid() == 0:
                inputs = linux.EngineInputs(args, exe.parent)
                args = inputs.args
        try:
            r = subprocess.run([str(exe), "--dry-run", *args], capture_output=True, text=True, timeout=30,
                               cwd=str(exe.parent), env=env, creationflags=_NO_WINDOW,
                               encoding="utf-8", errors="replace")
        except (OSError, subprocess.SubprocessError) as e:
            raise ChimeraRuntimeError('err.winws.manager.could_not_start_winws2', p0=e) from e
        finally:
            if inputs is not None:
                inputs.close()
        out = [ln.strip() for ln in (r.stdout + r.stderr).splitlines() if ln.strip()]
        diag = [ln for ln in out if ln.lower().startswith(("winws2:", "winws:"))] or out[-3:]
        return {"ok": r.returncode == 0, "engine": engine, "message": " | ".join(diag),
                "translated": fmt != engine}

    @staticmethod
    def _apply_game_filter(lines: list[str]) -> list[str]:
        """Game-фильтр: подставляет игровые порты в --wf-*-out и оставляет/убирает
        игровые профили (--filter-tcp/udp={GAME_*}) в зависимости от режима.

        Сами игровые профили теперь в .txt каждой стратегии (per-strategy десинк,
        1:1 с Flowseal) — здесь только их включение/выключение и порты захвата.
        {GAME_*_WF} -> ',<диапазон>' в --wf-*-out (или пусто), блок с {GAME_*} в
        --filter-* выкидывается целиком, если соответствующий режим выключен.
        Диапазоны настраиваются (filters.set_game_ranges), дефолт — 1024-65535."""
        from modules.winws import filters
        gp = filters.game_ports()  # {'tcp':ports|None,'udp':ports|None} или None
        tcp = gp["tcp"] if gp else None
        udp = gp["udp"] if gp else None

        out = []
        for a in lines:
            a = a.replace("{GAME_TCP_WF}", ("," + tcp) if tcp else "")
            a = a.replace("{GAME_UDP_WF}", ("," + udp) if udp else "")
            out.append(a)

        blocks, cur = [], []
        for a in out:
            if a == "--new":
                blocks.append(cur)
                cur = []
            else:
                cur.append(a)
        blocks.append(cur)

        kept = []
        for b in blocks:
            txt = "\n".join(b)
            if "{GAME_TCP}" in txt:
                if not tcp:
                    continue
                b = [x.replace("{GAME_TCP}", tcp) for x in b]
            if "{GAME_UDP}" in txt:
                if not udp:
                    continue
                b = [x.replace("{GAME_UDP}", udp) for x in b]
            kept.append(b)

        args = []
        for i, b in enumerate(kept):
            if i:
                args.append("--new")
            args += b
        return args

    # --- жизненный цикл ------------------------------------------------------

    @property
    def _ours_alive(self) -> bool:
        return self._proc is not None and self._proc.poll() is None

    @property
    def running(self) -> bool:
        """Жив ли winws2 ВООБЩЕ — наш или оставшийся от прошлой сессии."""
        return self._ours_alive or bool(_system_pids())

    def start(self, strategy_id: str) -> dict:
        with self._lock:
            if sys.platform == "linux" and os.geteuid() != 0:
                raise PermissionError("Starting zapret on Linux requires root")
            if self.running and sys.platform != "linux":
                # перезапуск/переключение: глушим старый winws2 (и ЖДЁМ его смерти в
                # _kill_leftovers), но службу WinDivert НЕ удаляем — новый инстанс её
                # переиспользует. Иначе delete+пересоздание драйвера флакает.
                self.stop(clean_divert=False)
            engine = self.engine
            self._write_direct()  # файлы исключений должны быть до старта
            args = self.build_args(strategy_id, engine)
            # нет движка (первый запуск, папку удалили) — докачиваем закреплённый релиз
            components.ensure(ENGINES[engine][0])
            exe = _engine_exe(engine)
            if not exe.exists():
                raise ChimeraFileNotFoundError('err.winws.manager.winws2_exe_was_not_found_check_bin_zapret_win_bu')
            rules = None
            inputs = None
            if sys.platform == "linux":
                args, rules = self._prepare_linux(args)
                inputs = linux.EngineInputs(args, exe.parent)
                try:
                    self.stop(clean_divert=False)
                except BaseException:
                    inputs.close()
                    raise
                args = inputs.args
            elif _uses_tcp_ts(args):
                _enable_tcp_timestamps()
            self._linux_inputs = inputs
            self._error = None
            # вывод winws2 — в файл, не в PIPE: процесс долгоживущий и болтливый,
            # неосушаемый PIPE-буфер забьётся и повесит winws2.
            try:
                self._log = open(LOG_PATH, "w", encoding="utf-8")
                self._proc = subprocess.Popen(
                    [str(exe), *args],
                    cwd=str(exe.parent),  # рядом WinDivert.dll/драйвер
                    stdout=self._log,
                    stderr=subprocess.STDOUT,
                    creationflags=_NO_WINDOW,
                )
            except OSError as e:
                self._close_log()
                self._close_inputs()
                self._proc = None
                raise ChimeraRuntimeError('err.winws.manager.could_not_start_winws2', p0=e) from e
            self._current = strategy_id
            # ловим мгновенную смерть (битые аргументы, нет прав, занят драйвер)
            time.sleep(1.0)
            if self._proc.poll() is not None:
                code = self._proc.returncode
                self._proc = None
                self._current = None
                self._close_log()
                self._close_inputs()
                self._error = self._read_error(code)
                raise RuntimeError(self._error)
            if rules is not None:
                try:
                    linux.activate(rules)
                except Exception:
                    self.stop(clean_divert=False)
                    raise
                self._capture_active = True
                threading.Thread(target=self._watch_capture, args=(self._proc,), daemon=True).start()
            # стратегия поднялась — запоминаем для восстановления выбора и автозапуска
            if self.config.get("last_strategy") != strategy_id:
                self._save({**self.config, "last_strategy": strategy_id})
            return self.state()

    def _watch_capture(self, process) -> None:
        input_error = None
        while True:
            try:
                process.wait(timeout=1)
            except subprocess.TimeoutExpired:
                with self._lock:
                    if self._proc is not process:
                        return
                    try:
                        self._linux_inputs.sync()
                    except (OSError, ValueError) as error:
                        input_error = str(error)
                        self._error = input_error
                    else:
                        if input_error is not None and self._error == input_error:
                            self._error = None
                        input_error = None
            else:
                with self._lock:
                    if self._proc is process and self._capture_active:
                        self.stop()
                return

    def _close_inputs(self) -> None:
        inputs, self._linux_inputs = self._linux_inputs, None
        if inputs is not None:
            inputs.close()

    def _read_error(self, code: int) -> str:
        """Сообщение об ошибке из лога winws2.

        winws2 при битом аргументе печатает строку-диагностику `winws2: ...`,
        а СЛЕДОМ вываливает весь usage. Тащить хвост лога в ошибку нельзя — туда
        попадёт простыня help'а, а не причина. Берём именно строки `winws2: ...`.
        """
        lines = LOG_PATH.read_text(encoding="utf-8", errors="replace").splitlines()
        diag = [ln.strip() for ln in lines if ln.strip().lower().startswith(("winws2:", "winws:"))]
        if not diag:  # неизвестный формат — отдаём последние непустые строки
            diag = [ln.strip() for ln in lines if ln.strip()][-4:]
        detail = " | ".join(diag) if diag else _tr('msg.modules.winws.manager.no_output')
        return _tr('msg.modules.winws.manager.winws2_exited_code', p0=f'{code}', p1=f'{detail}')

    def log_read(self, offset: int = 0) -> dict:
        """Инкрементальное чтение лога winws2 (живой стрим в UI)."""
        from modules import logutil
        return logutil.read_from(LOG_PATH, offset)

    def _close_log(self):
        if self._log:
            try:
                self._log.close()
            except OSError:
                pass
            self._log = None

    def stop(self, clean_divert: bool = True) -> dict:
        with self._lock:
            if sys.platform == "linux" and self._capture_active:
                linux.deactivate()
                self._capture_active = False
            # 1) свой процесс — мягко, потом жёстко
            if self._proc and self._proc.poll() is None:
                self._proc.terminate()
                try:
                    self._proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    self._proc.kill()
                    if sys.platform == "linux":
                        self._proc.wait(timeout=5)
            self._proc = None
            self._current = None
            self._close_log()
            self._close_inputs()
            if sys.platform == "linux":
                return self.state()
            # 2) добиваем все оставшиеся winws2 (в т.ч. от прошлой сессии) и ждём смерти
            self._kill_leftovers()
            # 3) выгружаем и удаляем службу WinDivert — иначе драйвер ядра остаётся
            #    висеть RUNNING. Пропускаем при перезапуске (clean_divert=False).
            if clean_divert:
                self._stop_divert()
            return self.state()

    @staticmethod
    def _kill_leftovers() -> None:
        if not _system_pids():
            return
        for _component, exe in ENGINES.values():
            try:
                subprocess.run(
                    ["taskkill", "/F", "/T", "/IM", exe],
                    capture_output=True, creationflags=_NO_WINDOW,
                )
            except OSError:
                pass
        # ЖДЁМ фактической смерти: иначе следующий winws2 стартует, пока старый ещё
        # держит wf-фильтр, ловит wf-dup-check и падает (код 1), хотя «capture is
        # started» уже залогировал. Без этого переключение/рестарт флакают.
        for _ in range(20):  # до ~3 c
            if not _system_pids():
                return
            time.sleep(0.15)

    @staticmethod
    def _stop_divert() -> None:
        """Остановить и удалить службу(ы) WinDivert (как Remove Services у Flowseal).

        winws2 уже убит, так что хендлов на драйвере нет — `sc stop` его выгрузит.
        `sc delete` снимает регистрацию; при следующем старте WinDivert создаст
        службу заново сам. Требует прав админа — приложение и так под админом.
        """
        if _divert_status() is None:
            return
        for name in _DIVERT_SERVICES:
            for action in ("stop", "delete"):
                try:
                    subprocess.run(
                        ["sc", action, name],
                        capture_output=True, creationflags=_NO_WINDOW,
                    )
                except OSError:
                    pass

    # --- состояние -----------------------------------------------------------

    def version(self) -> str | None:
        """Версия установленного zapret2 (тег релиза) — для отображения в UI."""
        inst = components.installed(ENGINES[self.engine][0])
        return inst and inst["version"]

    def state(self) -> dict:
        from modules import domains
        ours = self._ours_alive
        running = ours or bool(_system_pids())
        _dom, _nets = domains.split_lists(self.config.get("lists") or [])
        return {
            "running": running,
            # external = winws2 жив, но это не наш Popen (остался от прошлой сессии):
            # стратегию мы не знаем, но показать и дать остановить — обязаны.
            "external": running and not ours,
            "current": self._current if ours else None,
            # last_strategy переживает перезапуск программы (в отличие от current):
            # UI подсвечивает её, даже когда winws2 не запущен.
            "last_strategy": self.config.get("last_strategy"),
            "autostart": bool(self.config.get("autostart")),
            # списки доменов, которые гонит через себя winws (list-general-user.txt)
            "lists": self.config.get("lists") or [],
            "all_lists": [i["name"] for i in domains.list_info()],
            "list_domains": len(_dom),
            "list_ips": len(_nets),
            # статус драйвера WinDivert (служба ядра живёт отдельно от winws2):
            "windivert": _divert_status(),  # RUNNING / STOPPED / None
            "version": self.version(),
            "engine": self.engine,
            "engines": {e: components.installed(c) is not None for e, (c, _exe) in ENGINES.items()},
            "error": self._error,
        }
