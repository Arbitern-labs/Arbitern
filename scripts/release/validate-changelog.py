#!/usr/bin/env python3
"""Validate the user-facing release changelog.

The release workflow passes the package version and therefore requires that
version to be the first entry. CI uses --structure while the package is still
on the preceding development version and the next release is staged here.
"""
from __future__ import annotations

import argparse
import json
from pathlib import Path
from typing import NoReturn

from release_version import FINAL_VERSION, base_version

LEVELS = {"major", "feature", "fix"}


def fail(message: str) -> NoReturn:
    raise SystemExit(f"changelog: {message}")


def load(path: Path) -> list[dict]:
    try:
        document = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as error:
        fail(f"cannot read {path}: {error}")
    if not isinstance(document, dict) or not isinstance(document.get("versions"), list):
        fail("top-level versions must be an array")

    versions = document["versions"]
    if not versions:
        fail("versions must not be empty")
    seen: set[str] = set()
    keys: list[tuple[int, int, int]] = []
    for index, entry in enumerate(versions):
        if not isinstance(entry, dict):
            fail(f"entry {index} must be an object")
        version = entry.get("version")
        if not isinstance(version, str) or not FINAL_VERSION.fullmatch(version):
            fail(f"entry {index} has an invalid version: {version!r}")
        if version in seen:
            fail(f"version is duplicated: {version}")
        seen.add(version)
        keys.append(tuple(int(part) for part in version.split(".")))
        changes = entry.get("changes")
        if not isinstance(changes, list) or not 1 <= len(changes) <= 4:
            fail(f"{version} must have 1-4 changes")
        for change in changes:
            level = change.get("level") if isinstance(change, dict) else None
            if not isinstance(level, str) or level not in LEVELS:
                fail(f"{version} has an invalid level")
            for language in ("zh", "en"):
                if not isinstance(change.get(language), str) or not change[language].strip():
                    fail(f"{version} has a change missing {language}")
    if keys != sorted(keys, reverse=True):
        fail("versions must be newest first")
    return versions


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("path", nargs="?", type=Path, default=Path("release/changelog.json"))
    parser.add_argument("version", nargs="?", help="release version that must be first")
    parser.add_argument("--version", dest="version_option", help="release version that must be first")
    parser.add_argument("--structure", action="store_true", help="validate structure without requiring a package version")
    arguments = parser.parse_args()
    versions = load(arguments.path)
    expected = arguments.version_option or arguments.version
    if not arguments.structure and not expected:
        fail("a release version is required (or use --structure in CI)")
    if expected and versions[0]["version"] != base_version(expected):
        fail(f"{expected} must have its base version as the first entry (first is {versions[0]['version']})")
    print(f"valid changelog: {len(versions)} version(s), newest {versions[0]['version']}")


if __name__ == "__main__":
    main()
