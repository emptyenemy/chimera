"""Подготовка к сборке и разработке: компоненты в bin/, versions.json, manifest.txt.

    python tools/fetch_bins.py                 скачать недостающие компоненты в bin/
    python tools/fetch_bins.py --force         перекачать их
    python tools/fetch_bins.py --versions F    записать версии git-источников в F (versions.json)
    python tools/fetch_bins.py --manifest D    записать D/manifest.txt — список файлов сборки
                                               (по нему самообновление отличает свои файлы от чужих)

winws2 и sing-box в сборку не входят: собранная программа докачивает их сама
(modules/components.py). Здесь их ставят для запуска из исходников и тестов — тем же
кодом и тех же закреплённых версий, со сверкой хешей. Ядро tg-ws-proxy из исходников
берётся из сабмодуля, его качать не нужно.

versions.json читает modules/upstream.py в собранной программе: там нет ни
сабмодулей, ни .git, и `chimera sources versions` иначе показывал бы «—».
"""

import argparse
import json
import shutil
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

from modules import components, selfupdate, upstream  # noqa: E402

# что нужно запуску из исходников; tgproxy там берётся из сабмодуля
DEV_COMPONENTS = ("winws", "singbox")


def fetch_components(force: bool = False) -> None:
    for name in DEV_COMPONENTS:
        if components.installed(name) is not None and not force:
            print(f"{name}: уже есть, пропускаю")
            continue
        entry = components.install(name, "pinned")
        print(f"{name}: {entry['version']}")


QT_RUNTIME = ("msvcp140.dll", "msvcp140_1.dll", "msvcp140_2.dll")


def use_qt_runtime(build_dir: Path, qt_dir: Path | None = None) -> list[str]:
    """Кладёт в сборку msvcp140*.dll из PySide6 поверх тех, что положила Nuitka.

    Nuitka берёт C++-рантайм из своего компилятора (у VS2019 это 14.29), а Qt 6.11
    собран новее и требует 14.44+: на старой msvcp140 рендерер QtWebEngine падает
    с 0xC0000005, и окно программы остаётся пустым. DLL из рядом с exe грузится
    раньше системной, поэтому класть надо именно ту, с которой поставляется Qt.
    """
    if qt_dir is None:
        import PySide6
        qt_dir = Path(PySide6.__file__).parent
    copied = []
    for name in QT_RUNTIME:
        src = qt_dir / name
        if src.exists():
            shutil.copy2(src, build_dir / name)
            copied.append(name)
    return copied


def write_versions(out: Path) -> dict:
    """Версии git-источников на момент сборки — для «Источников» в собранной программе."""
    data = {src["path"]: upstream._current(src) for src in upstream._SOURCES if src["kind"] == "tag"}
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n", encoding="utf-8", newline="\n")
    return data


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--force", action="store_true", help="перекачать, даже если уже есть")
    ap.add_argument("--versions", type=Path, help="записать versions.json и выйти")
    ap.add_argument("--manifest", type=Path, help="записать manifest.txt в папку сборки и выйти")
    ap.add_argument("--qt-runtime", type=Path, help="положить в папку сборки msvcp140*.dll из PySide6 и выйти")
    args = ap.parse_args(argv)
    if args.qt_runtime:
        print("C++-рантайм из PySide6:", ", ".join(use_qt_runtime(args.qt_runtime)) or "не найден")
        return 0
    if args.versions:
        for name, ver in write_versions(args.versions).items():
            print(f"{name}: {ver}")
        return 0
    if args.manifest:
        print(f"manifest.txt: {len(selfupdate.write_manifest(args.manifest))} файлов")
        return 0
    fetch_components(args.force)
    return 0


if __name__ == "__main__":
    sys.exit(main())
