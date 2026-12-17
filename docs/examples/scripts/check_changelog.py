"""Fails unless CHANGELOG.md has an entry for the version in pyproject.toml."""

import sys
import tomllib
from pathlib import Path

version = tomllib.loads(Path("pyproject.toml").read_text())["project"]["version"]
if f"## {version}" not in Path("CHANGELOG.md").read_text():
    sys.exit(f"CHANGELOG.md has no entry for {version}")
