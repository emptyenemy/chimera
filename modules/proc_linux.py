"""Read process information from procfs without controlling other processes."""

import os
from pathlib import Path

PROC = Path("/proc")


def image_path(pid: int) -> str | None:
    try:
        return str((PROC / str(int(pid)) / "exe").resolve(strict=True))
    except (OSError, ValueError):
        return None


def _processes():
    for entry in PROC.iterdir():
        if not entry.name.isdigit():
            continue
        target = image_path(int(entry.name))
        if target:
            yield int(entry.name), target


def pids_by_name(image_name: str) -> list[int]:
    target = image_name.casefold()
    namespace = (PROC / "self" / "ns" / "net").stat()
    pids = []
    for pid, executable in _processes():
        if Path(executable).name.casefold() != target:
            continue
        try:
            other = (PROC / str(pid) / "ns" / "net").stat()
        except OSError:
            continue
        if (namespace.st_dev, namespace.st_ino) == (other.st_dev, other.st_ino):
            pids.append(pid)
    return pids


def user_apps() -> list[dict]:
    """Executable names owned by the current user, grouped for the app picker."""
    uid = os.getuid()
    found: dict[str, dict] = {}
    for pid, executable in _processes():
        try:
            if (PROC / str(pid)).stat().st_uid != uid:
                continue
        except OSError:
            continue
        name = Path(executable).name
        key = name.casefold()
        item = found.setdefault(key, {"name": name, "count": 0})
        item["count"] += 1
    return sorted(found.values(), key=lambda item: item["name"].casefold())


def service_status(_name: str) -> str | None:
    """WinDivert status has no meaning on Linux; nftables status lives elsewhere."""
    return None
