"""modules/tgproxy/manager._import_core(reload=True) — после обновления ядра его модули
выгружаются и импортируются заново, а не живут старыми до перезапуска программы.

Ядро — фейковый пакет `proxy` во временной папке. sys.modules, sys.path и штамп загрузки
восстанавливаются фикстурой, чтобы не задеть настоящее ядро из сабмодуля в других тестах."""

import importlib
import os
import sys
from pathlib import Path

import pytest

from modules import components
from modules.tgproxy import manager


def _proxy_modules():
    return {k: v for k, v in sys.modules.items() if k == "proxy" or k.startswith("proxy.")}


def make_core(root, mark: str):
    pkg = root / "proxy"
    pkg.mkdir(parents=True, exist_ok=True)
    (pkg / "__init__.py").write_text(f'MARK = "{mark}"\n', encoding="utf-8")
    (pkg / "sub.py").write_text(f'VALUE = "{mark}"\n', encoding="utf-8")
    (root / components.META).write_text("{}", encoding="utf-8")
    return root


@pytest.fixture
def core(tmp_path, monkeypatch):
    saved_modules = _proxy_modules()
    saved_path = list(sys.path)
    saved_bytecode = sys.dont_write_bytecode
    for name in saved_modules:
        del sys.modules[name]
    sys.dont_write_bytecode = True
    # другие тесты могли оставить в sys.path папку настоящего ядра — она перекрыла бы фейковое
    sys.path[:] = [p for p in sys.path if not (Path(p or ".") / "proxy" / "__init__.py").is_file()]
    monkeypatch.setattr(manager, "_loaded_from", None)
    current = {"root": None}
    monkeypatch.setattr(manager.components, "tg_core_dir", lambda: current["root"])
    importlib.invalidate_caches()
    yield current
    for name in _proxy_modules():
        del sys.modules[name]
    sys.modules.update(saved_modules)
    sys.path[:] = saved_path
    sys.dont_write_bytecode = saved_bytecode
    importlib.invalidate_caches()


def test_no_core_is_an_error(core):
    from modules.errors import ChimeraRuntimeError
    with pytest.raises(ChimeraRuntimeError) as e:
        manager._import_core()
    assert e.value.code == "err.tgproxy.manager.core_missing"


def test_first_import_adds_core_to_the_end_of_sys_path(core, tmp_path):
    core["root"] = make_core(tmp_path / "a", "alpha")

    proxy = manager._import_core()

    assert proxy.MARK == "alpha"
    assert sys.path[-1] == str(core["root"])
    assert manager._loaded_from[0] == str(core["root"])


def test_changed_install_without_reload_keeps_loaded_modules(core, tmp_path):
    core["root"] = make_core(tmp_path / "a", "alpha")
    first = manager._import_core()
    core["root"] = make_core(tmp_path / "b", "beta")

    again = manager._import_core()  # reload=False — ядро может работать, трогать нельзя

    assert again is first and again.MARK == "alpha"
    assert manager._loaded_from[0] == str(tmp_path / "a")


def test_other_install_with_reload_unloads_old_modules(core, tmp_path):
    a = make_core(tmp_path / "a", "alpha")
    core["root"] = a
    first = manager._import_core()
    importlib.import_module("proxy.sub")
    assert "proxy.sub" in sys.modules
    b = make_core(tmp_path / "b", "beta")
    core["root"] = b
    sys.modules["proxy_other_thing"] = sys.modules["os"]  # не пакет proxy — выгружать нельзя

    try:
        second = manager._import_core(reload=True)
        assert "proxy_other_thing" in sys.modules
    finally:
        del sys.modules["proxy_other_thing"]

    assert second is not first and second.MARK == "beta"
    assert "proxy.sub" not in sys.modules  # подмодуль тоже выгружен и подтянется заново
    assert importlib.import_module("proxy.sub").VALUE == "beta"
    assert str(a) not in sys.path and str(b) in sys.path
    assert manager._loaded_from[0] == str(b)


def test_same_folder_new_stamp_reloads(core, tmp_path):
    root = make_core(tmp_path / "a", "alpha")
    core["root"] = root
    first = manager._import_core()
    meta = root / components.META
    stamp = os.stat(meta).st_mtime_ns
    # апдейтер переписал файлы ядра и component.json (новый mtime)
    make_core(root, "gamma-longer")
    os.utime(meta, ns=(stamp + 5_000_000_000, stamp + 5_000_000_000))

    second = manager._import_core(reload=True)

    assert second is not first and second.MARK == "gamma-longer"
    assert sys.path.count(str(root)) == 1


def test_unchanged_stamp_with_reload_keeps_modules(core, tmp_path):
    core["root"] = make_core(tmp_path / "a", "alpha")
    first = manager._import_core(reload=True)
    importlib.import_module("proxy.sub")
    again = manager._import_core(reload=True)
    assert again is first and "proxy.sub" in sys.modules
