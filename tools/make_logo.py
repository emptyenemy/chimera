"""Совместимость со старой командой. Исходник знака — assets/logo/chimera.svg."""

import subprocess
from pathlib import Path


if __name__ == "__main__":
    subprocess.run(
        ["cargo", "run", "--locked", "--example", "icons"],
        cwd=Path(__file__).resolve().parents[1],
        check=True,
    )
