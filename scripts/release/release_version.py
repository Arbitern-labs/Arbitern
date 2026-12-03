"""Version grammar shared by the release changelog and manifest tooling."""
import re

NUMBER = r"(?:0|[1-9][0-9]*)"
FINAL_VERSION = re.compile(rf"{NUMBER}\.{NUMBER}\.{NUMBER}")
RELEASE_VERSION = re.compile(rf"({FINAL_VERSION.pattern})(?:-rc\.{NUMBER})?")


def base_version(version: str) -> str | None:
    match = RELEASE_VERSION.fullmatch(version)
    return match[1] if match else None
