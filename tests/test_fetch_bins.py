"""Подготовка бинарников для сборки (tools/fetch_bins.py) — без сети."""

import importlib.util
import json
from pathlib import Path


ROOT = Path(__file__).resolve().parent.parent
_spec = importlib.util.spec_from_file_location("fetch_bins", ROOT / "tools" / "fetch_bins.py")
fetch_bins = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(fetch_bins)


def test_fetch_installs_missing_dev_components(monkeypatch):
    # из исходников нужны winws2 и sing-box; ядро tg-ws-proxy берётся из сабмодуля
    installed = {"winws": {"version": "v1"}, "singbox": None}
    calls = []
    monkeypatch.setattr(fetch_bins.components, "installed", lambda name: installed.get(name))
    monkeypatch.setattr(fetch_bins.components, "install",
                        lambda name, version: calls.append((name, version)) or {"version": "v2"})
    fetch_bins.fetch_components()
    assert calls == [("singbox", "pinned")]
    fetch_bins.fetch_components(force=True)
    assert calls[1:] == [("winws", "pinned"), ("singbox", "pinned")]


def test_manifest_flag_lists_build_files(tmp_path):
    # build.bat зовёт это последним шагом — самообновление по этому списку отличает свои файлы от чужих
    (tmp_path / "bin").mkdir()
    (tmp_path / "Chimera.exe").write_bytes(b"exe")
    (tmp_path / "bin" / "x.dll").write_bytes(b"dll")
    assert fetch_bins.main(["--manifest", str(tmp_path)]) == 0
    lines = (tmp_path / "manifest.txt").read_text(encoding="utf-8").split()
    assert lines == ["Chimera.exe", "bin/x.dll"]


def test_qt_runtime_replaces_old_msvcp_in_build(tmp_path):
    # Nuitka кладёт msvcp140 от VS2019 (14.29), а Qt 6.11 собран новее и на ней падает
    # рендерер QtWebEngine (0xC0000005 — пустое окно). В сборку идут копии из PySide6.
    qt, build = tmp_path / "PySide6", tmp_path / "build"
    qt.mkdir()
    build.mkdir()
    for name in ("msvcp140.dll", "msvcp140_1.dll", "msvcp140_2.dll"):
        (qt / name).write_bytes(b"new")
        (build / name).write_bytes(b"old")
    (qt / "Qt6Core.dll").write_bytes(b"qt")  # не runtime — не трогаем
    copied = fetch_bins.use_qt_runtime(build, qt)
    assert sorted(copied) == ["msvcp140.dll", "msvcp140_1.dll", "msvcp140_2.dll"]
    assert all((build / n).read_bytes() == b"new" for n in copied)
    assert not (build / "Qt6Core.dll").exists()


def test_write_versions_records_submodule_tags(tmp_path, monkeypatch):
    monkeypatch.setattr(fetch_bins.upstream, "_current", lambda src: f"cur-{src['kind']}")
    out = tmp_path / "versions.json"
    fetch_bins.write_versions(out)
    data = json.loads(out.read_text(encoding="utf-8"))
    assert data["upstream/zapret2"] == "cur-tag"
    assert "Python" not in data  # не git-источники в файл не пишутся


def test_build_metadata_does_not_depend_on_ui_language(tmp_path, monkeypatch):
    from modules import i18n

    monkeypatch.setattr(fetch_bins.upstream, "_current", lambda src: "v1.2.3")
    with i18n.request_language("ru"):
        russian = fetch_bins.write_versions(tmp_path / "ru.json")
    with i18n.request_language("en"):
        english = fetch_bins.write_versions(tmp_path / "en.json")
    assert russian == english
    assert russian["upstream/tg-ws-proxy"] == "v1.2.3"
