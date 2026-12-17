import os
import tomllib
from pathlib import Path

import nox

nox.options.default_venv_backend = "uv"
nox.options.sessions = ["lint", "tests"]


@nox.session
def lint(session: nox.Session) -> None:
    session.install("ruff")
    session.run("ruff", "check", ".")
    session.run("ruff", "format", "--check", ".")


@nox.session(python=["3.12", "3.13", "3.14"])
def tests(session: nox.Session) -> None:
    session.install(".", "pytest")
    args = session.posargs or ["tests"]
    if "CI" in os.environ:
        args = [f"--junitxml=junit-{session.python}.xml", *args]
    session.run("pytest", *args)


@nox.session(python="3.12")
@nox.parametrize("numpy", ["1.26", "2.3"])
def compat(session: nox.Session, numpy: str) -> None:
    session.install(".", "pytest", f"numpy~={numpy}.0")
    session.run("pytest", "tests")


@nox.session(python=False)
def changelog(session: nox.Session) -> None:
    version = tomllib.loads(Path("pyproject.toml").read_text())["project"]["version"]
    if f"## {version}" not in Path("CHANGELOG.md").read_text():
        session.error(f"CHANGELOG.md has no entry for {version}")
