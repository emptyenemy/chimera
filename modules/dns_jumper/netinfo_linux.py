"""Linux network adapter snapshot with the same shape as the Windows API."""

import json
import re
import subprocess
from pathlib import Path

SYS_NET = Path("/sys/class/net")


def _dns_by_link() -> dict[str, list[str]]:
    try:
        output = subprocess.run(["resolvectl", "dns"], capture_output=True, text=True,
                                check=True, timeout=5).stdout
    except (OSError, subprocess.SubprocessError):
        return {}
    result = {}
    for line in output.splitlines():
        match = re.match(r"Link \d+ \(([^)]+)\):\s*(.*)", line)
        if match:
            result[match.group(1)] = match.group(2).split()
    return result


def _speed(name: str) -> str:
    try:
        mbps = int((SYS_NET / name / "speed").read_text().strip())
    except (OSError, ValueError):
        return ""
    if mbps <= 0:
        return ""
    return f"{mbps / 1000:g} Gbps" if mbps >= 1000 else f"{mbps} Mbps"


def adapters() -> list[dict]:
    try:
        output = subprocess.run(["ip", "-j", "address", "show"], capture_output=True,
                                text=True, check=True, timeout=5).stdout
        records = json.loads(output)
    except (OSError, subprocess.SubprocessError, ValueError):
        return []
    dns = _dns_by_link()
    result = []
    for record in records:
        name = record["ifname"]
        if name == "lo":
            continue
        physical = (SYS_NET / name / "device").exists()
        result.append({
            "index": record["ifindex"],
            "name": name,
            "desc": name,
            "status": "Up" if record.get("operstate") == "UP" else "Disconnected",
            "physical": physical,
            "mac": record.get("address", "").replace(":", "-").upper(),
            "speed": _speed(name),
            "ipv4": [addr["local"] for addr in record.get("addr_info", [])
                     if addr.get("family") == "inet"],
            "dns": dns.get(name, []),
            "guid": name,
        })
    result.sort(key=lambda item: (item["status"] != "Up", not item["physical"], item["name"]))
    return result
