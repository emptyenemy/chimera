"""Offline developer tool. Input is a pinned v2fly/domain-list-community checkout."""
import argparse
import re
from pathlib import Path

from gen_direct_lists import ROOT, Resolver, collect, dedupe_suffix


def build(repo, revision):
    data = repo / "data"
    resolver = Resolver(lambda name: (data / name).read_text(encoding="utf-8"))
    lines = [f"# https://github.com/v2fly/domain-list-community/tree/{revision}/data"]
    for file in sorted(data.iterdir()):
        name = file.name
        if not re.fullmatch(r"[a-z0-9][a-z0-9.-]*", name):
            continue
        if name == "cn" or name.startswith(("category-", "geolocation-", "tld-", "private", "cn-", "geoip-")):
            continue
        # Exact-host filters must never turn into suffix rules.
        rules = collect(r for r in resolver.expand(name) if r.kind == "domain")
        domains = dedupe_suffix(d for d in rules.domains if "." in d)
        if domains:
            lines.append(" ".join([name, *domains]))
    output = ROOT / "assets" / "catalog"
    (output / "services.txt").write_text("\n".join(lines) + "\n", encoding="utf-8", newline="\n")
    (output / "LICENSE.txt").write_bytes((repo / "LICENSE").read_bytes())


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("checkout", type=Path)
    parser.add_argument("revision")
    args = parser.parse_args()
    if not re.fullmatch("[0-9a-f]{40}", args.revision):
        parser.error("Expected a commit SHA")
    build(args.checkout, args.revision)
