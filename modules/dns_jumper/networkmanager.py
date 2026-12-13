"""Apply and restore DNS on an active NetworkManager connection."""

import ipaddress
import socket
import subprocess
from uuid import UUID

FIELDS = ("ipv4.dns", "ipv6.dns", "ipv4.ignore-auto-dns", "ipv6.ignore-auto-dns")


def nmcli(*args: str) -> str:
    result = subprocess.run(["nmcli", "--escape", "no", *args], capture_output=True, text=True, timeout=15)
    if result.returncode:
        raise RuntimeError(result.stderr.strip() or "NetworkManager command failed")
    return result.stdout.rstrip("\n")


def snapshot(index: int) -> dict:
    name = socket.if_indextoname(index)
    profile = str(UUID(nmcli("-g", "GENERAL.CON-UUID", "device", "show", name)))
    values = [nmcli("-g", field, "connection", "show", "uuid", profile) for field in FIELDS]
    return {
        "name": name, "profile": profile, "settings": values,
        "dns": [ip for value in values[:2] for ip in value.replace(",", " ").split()],
        "static": "yes" in values[2:],
    }


def apply(index: int, settings: list[str], *, expected_profile: str | None = None) -> None:
    before = snapshot(index)
    if expected_profile is not None and before["profile"] != expected_profile:
        raise RuntimeError("The active NetworkManager connection changed")
    if len(settings) != len(FIELDS) or any(value not in ("yes", "no") for value in settings[2:]):
        raise ValueError("Invalid NetworkManager DNS snapshot")

    def modify(values: list[str]) -> None:
        arguments = [item for pair in zip(FIELDS, values, strict=True) for item in pair]
        nmcli("connection", "modify", "uuid", before["profile"], *arguments)

    modify(settings)
    try:
        nmcli("device", "reapply", before["name"])
    except Exception:
        modify(before["settings"])
        raise


def use(index: int, addresses: list[str]) -> None:
    ips = [ipaddress.ip_address(address) for address in addresses]
    before = snapshot(index)
    servers = []
    ignore = []
    for family in (4, 6):
        method = nmcli("-g", f"ipv{family}.method", "connection", "show", "uuid", before["profile"])
        enabled = method not in ("disabled", "ignore", "link-local", "shared")
        servers.append(",".join(str(ip) for ip in ips if enabled and ip.version == family))
        ignore.append("yes" if enabled else "no")
    if not any(servers):
        raise ValueError("The provider has no DNS servers for an enabled address family")
    apply(index, servers + ignore, expected_profile=before["profile"])
