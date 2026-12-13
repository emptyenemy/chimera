"""Linux packet capture for the existing zapret strategy format."""

import os
import pwd
import stat
import subprocess
from pathlib import Path
from tempfile import TemporaryDirectory

from modules.fileutil import atomic_write_bytes
from .filters import validate_game_range

TABLE = "chimera_managed"
QUEUE = 201
MARK = "0x40000000"
DEFAULT_GID = 0x7FFFFFFF
READ_ONLY_INPUTS = {"--hostlist", "--hostlist-exclude", "--ipset", "--ipset-exclude"}
CAPTURE = {
    "--wf-tcp=": "tcp", "--wf-tcp-out=": "tcp",
    "--wf-udp=": "udp", "--wf-udp-out=": "udp",
}
RAW_PARTS = {
    "windivert_part.discord_media.txt": ("tcp", "2053,2083,2087,2096,8443"),
    "windivert_part.stun.txt": ("udp", "@th,96,32 0x2112a442"),
    "windivert_part.wireguard.txt": ("udp", "@th,64,32 { 0x01000000, 0x02000000, 0x03000000 }"),
    "windivert_part.quic_initial_ietf.txt": ("udp", "443"),
}


class EngineInputs:
    """Read-only copies reachable after nfqws leaves root, even from a private home."""

    def __init__(self, args: list[str], cwd: Path):
        self._gid = DEFAULT_GID
        for arg in args:
            key, _, value = arg.partition("=")
            if key == "--user":
                self._gid = pwd.getpwnam(value).pw_gid
            elif key == "--uid":
                groups = value.partition(":")[2]
                self._gid = int(groups.split(",")[0]) if groups else DEFAULT_GID
        self._temporary = TemporaryDirectory(prefix="chimera-zapret-", dir="/run")
        root = Path(self._temporary.name)
        self._paths: dict[Path, Path] = {}
        self._signatures = {}
        self.args = []
        try:
            os.chown(root, -1, self._gid)
            root.chmod(0o750)
            for arg in args:
                key, _, value = arg.partition("=")
                lua_file = key == "--lua-init" and value.startswith("@")
                if value and (key in READ_ONLY_INPUTS or lua_file):
                    source = cwd / (value[1:] if lua_file else value)
                    target = self._paths.setdefault(source, root / f"{len(self._paths)}-{source.name}")
                    arg = f"{key}={'@' if lua_file else ''}{target}"
                self.args.append(arg)
            self.sync()
        except BaseException:
            self.close()
            raise

    def sync(self) -> None:
        def grant_read(path: Path) -> None:
            os.chown(path, -1, self._gid)
            path.chmod(0o640)

        for source, target in self._paths.items():
            info = source.stat()
            if not stat.S_ISREG(info.st_mode):
                raise ValueError(f"Expected a regular zapret input file: {source}")
            signature = (info.st_ino, info.st_size, info.st_mtime_ns)
            if self._signatures.get(source) != signature:
                atomic_write_bytes(target, source.read_bytes(), prepare=grant_read)
                self._signatures[source] = signature

    def close(self) -> None:
        self._temporary.cleanup()


def prepare(args: list[str]) -> tuple[list[str], str]:
    ports: dict[str, list[str]] = {"tcp": [], "udp": []}
    payload_filters = set()
    native = [f"--qnum={QUEUE}"]
    for arg in args:
        key, sep, value = arg.partition("=")
        if key + sep in CAPTURE:
            ports[CAPTURE[key + sep]].append(validate_game_range(value))
        elif key == "--wf-tcp-empty" and value == "1":
            continue
        elif key == "--wf-raw-part":
            part = value.rsplit("/", 1)[-1]
            if part not in RAW_PARTS:
                raise ValueError(f"Unsupported Linux capture filter: {part}")
            protocol, ranges = RAW_PARTS[part]
            if ranges.startswith("@"):
                payload_filters.add(ranges)
            else:
                ports[protocol].append(ranges)
        elif key.startswith("--wf-") or key in {
            "--qnum", "--fwmark", "--dpi-desync-fwmark", "--daemon", "--pidfile",
        }:
            raise ValueError(f"Unsupported managed Linux argument: {key}")
        else:
            native.append(arg)

    rules = [f"create table inet {TABLE}"]
    for chain, hook, priority, field, direction in (
        ("outbound", "postrouting", 101, "dport", "original"),
        ("inbound", "prerouting", -101, "sport", "reply"),
    ):
        rules.append(f"add chain inet {TABLE} {chain} {{ type filter hook {hook} priority {priority}; }}")
        prefix = f"add rule inet {TABLE} {chain} meta mark & {MARK} == 0 ct direction {direction}"
        enqueue = f"counter queue num {QUEUE} bypass"
        for protocol, ranges in ports.items():
            if ranges:
                rules.append(f"{prefix} {protocol} {field} {{ {_merge_ports(ranges)} }} {enqueue}")
        for expression in sorted(payload_filters):
            rules.append(f"{prefix} meta l4proto udp {expression} {enqueue}")
    if not any(ports.values()) and not payload_filters:
        raise ValueError("Linux strategy requires a TCP or UDP capture filter")
    return native, "\n".join(rules) + "\n"


def _merge_ports(ranges: list[str]) -> str:
    intervals = []
    for item in ",".join(ranges).split(","):
        start, _, end = item.partition("-")
        intervals.append((int(start), int(end or start)))
    merged: list[tuple[int, int]] = []
    for start, end in sorted(intervals):
        if merged and start <= merged[-1][1] + 1:
            previous, last = merged.pop()
            merged.append((previous, max(last, end)))
        else:
            merged.append((start, end))
    return ", ".join(str(start) if start == end else f"{start}-{end}" for start, end in merged)


def activate(rules: str) -> None:
    _nft(["-f", "-"], rules)


def deactivate() -> None:
    _nft(["delete", "table", "inet", TABLE])


def _nft(args: list[str], rules: str | None = None) -> None:
    result = subprocess.run(["nft", *args], input=rules, capture_output=True, text=True, timeout=10)
    if result.returncode:
        raise RuntimeError(result.stderr.strip() or "nft failed")
