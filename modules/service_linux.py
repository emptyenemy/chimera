"""Manage Chimera's unprivileged systemd user service."""

import os
import subprocess
from pathlib import Path

from modules import control
from modules.fileutil import atomic_write_text

UNIT_NAME = "chimera-background.service"


def _unit_path() -> Path:
    config = Path(os.environ.get("XDG_CONFIG_HOME") or (Path.home() / ".config"))
    return config / "systemd" / "user" / UNIT_NAME


def _unit() -> str:
    def quote(arg: str) -> str:
        if "\n" in arg or "\r" in arg:
            raise ValueError("Invalid newline in systemd command")
        escaped = arg.replace("\\", "\\\\").replace('"', '\\"').replace("%", "%%").replace("$", "$$")
        return f'"{escaped}"'

    args = [*control.relaunch_command()[:-1], "--headless"]
    command = " ".join(map(quote, args))
    return ("[Unit]\nDescription=Chimera background process\n"
            f"[Service]\nExecStart={command}\n"
            "[Install]\nWantedBy=default.target\n")


def _systemctl(*args: str) -> None:
    subprocess.run(["systemctl", "--user", *args], timeout=30, check=True)


def cli(command: str, dry_run: bool = False) -> int:
    if command == "run":
        from ui.backend_headless import run
        return run()
    path = _unit_path()
    if command == "status":
        print("Installed" if path.is_file() else "Not installed")
        subprocess.run(["systemctl", "--user", "is-active", UNIT_NAME], timeout=10, check=False)
        return 0
    if command == "install":
        if dry_run:
            print(_unit(), end="")
        else:
            path.parent.mkdir(parents=True, exist_ok=True)
            previous = path.read_text(encoding="utf-8") if path.is_file() else None
            atomic_write_text(path, _unit())
            try:
                _systemctl("daemon-reload")
                _systemctl("enable", UNIT_NAME)
            except Exception:
                if previous is None:
                    path.unlink(missing_ok=True)
                else:
                    atomic_write_text(path, previous)
                raise
    elif command == "uninstall":
        if dry_run:
            print(f"systemctl --user disable --now {UNIT_NAME}\nRemove {path}")
        elif path.is_file():
            _systemctl("disable", "--now", UNIT_NAME)
            path.unlink()
            _systemctl("daemon-reload")
    else:
        _systemctl(command, UNIT_NAME)
    return 0
