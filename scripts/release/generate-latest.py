#!/usr/bin/env python3
"""Generate the JSON manifest consumed by the standalone host updater."""
from __future__ import annotations

import argparse
import json
from pathlib import Path

from release_version import base_version


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("version")
    parser.add_argument("changelog", type=Path)
    parser.add_argument("output", type=Path)
    arguments = parser.parse_args()
    document = json.loads(arguments.changelog.read_text(encoding="utf-8"))
    versions = document["versions"]
    if not versions or versions[0]["version"] != base_version(arguments.version):
        raise SystemExit("the requested version is not the newest changelog entry")
    current = versions[0]
    manifest = {
        "version": arguments.version,
        "image": f"ghcr.io/arbitern-labs/arbitern:v{arguments.version}",
        "changes": current["changes"],
        "history": [{**current, "version": arguments.version}, *versions[1:5]],
        "notes": "\n".join(f"- {change['zh']}" for change in current["changes"]),
    }
    arguments.output.write_text(json.dumps(manifest, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
