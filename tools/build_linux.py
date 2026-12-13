"""Build a portable Linux x86-64 archive with the same frontend as Windows."""

import os
import platform
import subprocess
import sys
import tarfile
from pathlib import Path
from tempfile import TemporaryDirectory

ROOT = Path(__file__).resolve().parents[1]
OUTPUT = ROOT / "build" / "linux"
DATA_DIRS = ("assets/flowseal", "modules/locales", "release-notes", "themes", "strategies", "lists", "ui/web-next")
RUNTIME_FILES = ("ipset-all.txt", "ipset-all.txt.backup", "ipset-direct-user.txt",
                 "ipset-user.txt", "list-direct-user.txt", "list-general-user.txt")


def main() -> None:
    if sys.platform != "linux" or platform.machine() != "x86_64":
        raise SystemExit("Build this archive on Linux x86-64")
    if not (ROOT / "ui/web-next/index.html").is_file():
        raise SystemExit("Build the frontend first: npm --prefix frontend ci && npm --prefix frontend run build")
    command = [
        sys.executable, "-m", "nuitka", "--standalone", "--assume-yes-for-downloads",
        "--enable-plugin=pyside6", "--include-qt-plugins=sensible",
        "--include-module=ui.backend_qt", "--include-module=ui.backend_browser",
        "--include-module=ui.backend_headless", "--include-package=tui",
        "--include-package=textual", "--include-package-data=textual",
        "--include-package=httpx", "--include-package=httpcore", "--include-package=h2",
        "--include-package=cryptography", "--include-package=certifi",
        "--include-module=ctypes.util", "--include-module=math", "--include-module=contextlib",
        "--include-package=anyio", "--nofollow-import-to=webview",
        "--include-data-files=modules/dns_providers.json=modules/dns_providers.json",
        "--include-data-files=strategies/assets=strategies/assets/=*.bin",
        "--include-data-files=assets/logo/chimera.ico=assets/logo/chimera.ico",
        *(f"--noinclude-data-files=strategies/hostlists/{name}" for name in RUNTIME_FILES),
        f"--output-dir={OUTPUT}", "--output-filename=chimera",
        *(f"--include-data-dir={directory}={directory}" for directory in DATA_DIRS),
        "main.py",
    ]
    subprocess.run(command, cwd=ROOT, check=True)
    bundle = OUTPUT / "main.dist"
    with TemporaryDirectory() as state:
        subprocess.run([bundle / "chimera", "--version"], check=True, cwd=OUTPUT,
                       env={**os.environ, "CHIMERA_DATA": state})
    archive = OUTPUT / "Chimera-linux-x86_64.tar.gz"
    with TemporaryDirectory(dir=OUTPUT) as scratch:
        staged = Path(scratch) / archive.name
        with tarfile.open(staged, "w:gz", compresslevel=6) as out:
            for entry in sorted(bundle.iterdir()):
                if entry.name not in ("data", "config.json", "bin"):
                    out.add(entry, arcname=f"Chimera/{entry.name}")
        staged.replace(archive)
    print(archive)


if __name__ == "__main__":
    main()
