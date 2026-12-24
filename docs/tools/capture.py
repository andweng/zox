# /// script
# requires-python = ">=3.12"
# dependencies = ["pyte==0.8.2"]
# ///
"""Recaptures the docs' terminal output, plan diagrams and JSON excerpts from real zox runs.

    uv run docs/tools/capture.py [--zox PATH]   every snippet, then every clip
    uv run docs/tools/capture.py --no-clips     snippets only
    uv run docs/tools/capture.py --check        exit 1 if a snippet or a tox/nox example is stale
    uv run docs/tools/capture.py --selftest     check the pure functions

Each capture runs zox in a fresh copy of a demo project under docs/tools/demo/, with one of
docs/examples/ appended to its pyproject.toml, in a fixed environment: no CI variables, no
color, 80 columns, four CPUs and the Pythons in PYTHONS. Output is rewritten so no path from
this machine reaches the site, and a snippet is rewritten only when it changed beyond its
durations, run IDs and patch versions.
"""

import argparse
import fcntl
import getpass
import json
import os
import pty
import re
import shlex
import shutil
import struct
import subprocess
import sys
import tempfile
import termios
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path

import pyte

REPO = Path(__file__).resolve().parents[2]
DEMO = REPO / "docs/tools/demo"
EXAMPLES = REPO / "docs/examples"
SNIPPETS = REPO / "docs/snippets"
TAPES = REPO / "docs/tools/tapes"
MEDIA = REPO / "docs/media"
# The newest patch releases on the day the snippets were last captured.
PYTHONS = ("3.12.16", "3.13.18", "3.14.11")
CPUS = "0-3"
WIDTH = 80
# Paths that only exist on the capturing machine, besides its home and scratch directories.
LOCAL = ["/tmp/", "/home/", "/Users/"]
# Where each kind of capture goes under docs/snippets/, and its extension.
OUT = {
    "output": ("output", "txt"),
    "file": ("output", "txt"),
    "plan": ("plans", "mmd"),
    "json": ("json", "json"),
    "report": ("json", "json"),
}


@dataclass
class Capture:
    name: str  # snippet file stem
    kind: str  # "output" | "file" | "plan" | "json" | "report"
    project: str  # docs/tools/demo/<project>
    example: str  # docs/examples/<example>.toml, added in pyproject form to the copy
    argv: list[str]  # run in the copy; for "plan" and "json", the zox graph arguments
    setup: Callable[[Path], None] | None = None  # e.g. write a failing test into the copy
    # "output": keep only the last line starting with this and the lines after it, below a `…`
    start: str | None = None
    path: str | None = None  # "file": glob, in the copy, of the file to capture after the run
    task: str | None = None  # "json", "report": the task ID to excerpt
    fields: list[str] | None = None  # "json", "report": keys kept


def overlay(name: str) -> Callable[[Path], None]:
    """A setup that copies docs/tools/demo/<name> over the copy, such as a change that breaks a
    test."""
    return lambda root: shutil.copytree(DEMO / name, root, dirs_exist_ok=True)


# One test task: the passing, failing and arguments-after-`--` runs.
TEST = ["zox", "run", "test", "-m", "python=3.12"]


CAPTURES: list[Capture] = [
    Capture("hello-lint", "output", "hello", "hello-lint", ["zox"]),
    Capture("hello-list", "output", "hello", "hello", ["zox", "list"]),
    Capture("hello-test", "output", "hello", "hello", TEST, start="$ pytest"),
    Capture(
        "hello-fail",
        "output",
        "hello",
        "hello",
        TEST,
        setup=overlay("hello-fail"),
        start="$ pytest",
    ),
    Capture(
        "hello-fail-report",
        "report",
        "hello",
        "hello",
        TEST,
        setup=overlay("hello-fail"),
        task="test[python=3.12]",
        fields=["id", "outcome", "exit_code"],
    ),
    Capture(
        "hello-posargs",
        "output",
        "hello",
        "hello",
        [*TEST, "--", "-k", "main"],
        start="$ pytest",
    ),
    Capture("hello-plan", "plan", "hello", "hello", []),
    Capture("showcase-plan", "plan", "showcase", "showcase", []),
    Capture(
        "hello-test-json",
        "json",
        "hello",
        "hello",
        [],
        task="test[python=3.12]",
        fields=["commands", "env"],
    ),
    Capture(
        "options-help",
        "output",
        "plain",
        "options-and-conditions",
        ["zox", "run", "docs", "--help"],
    ),
    Capture(
        "options-graph",
        "json",
        "plain",
        "options-and-conditions",
        ["docs", "--device", "cu126"],
        task="docs",
        fields=["options", "commands"],
    ),
    Capture("versions-list", "output", "plain", "versions-matrix", ["zox", "list"]),
]


def terminal(argv: list[str], cwd: Path, env: dict[str, str], fix: Callable[[str], str]) -> str:
    """What a terminal WIDTH columns wide shows once `argv` has run in it, scrollback included:
    the live display as a reader sees it, rather than the plain lines zox prints into a pipe.
    `fix` rewrites the output before the terminal wraps it."""
    rows = 50
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", rows, WIDTH, 0, 0))

    def own_terminal() -> None:
        os.setsid()
        fcntl.ioctl(0, termios.TIOCSCTTY, 0)

    env = {k: v for k, v in env.items() if k != "COLUMNS"}  # the terminal's size says it
    # preexec_fn is unsafe only beside other threads, and this script has none.
    io = {"stdin": slave, "stdout": slave, "stderr": slave}
    p = subprocess.Popen(argv, cwd=cwd, env=env, **io, preexec_fn=own_terminal)  # noqa: PLW1509
    os.close(slave)
    out = bytearray()
    while True:
        try:
            chunk = os.read(master, 65536)
        except OSError:  # EIO: every process holding the terminal has exited
            break
        if not chunk:
            break
        out += chunk
    p.wait()
    os.close(master)
    screen = pyte.HistoryScreen(WIDTH, rows, history=100_000)
    pyte.Stream(screen).feed(fix(out.decode(errors="replace")))
    lines = ["".join(line[x].data for x in range(WIDTH)) for line in screen.history.top]
    lines = [line.rstrip() for line in lines + screen.display]
    while lines and not lines[-1]:
        lines.pop()
    return "\n".join(lines) + "\n"


def tail(text: str, start: str | None) -> str:
    """`text` from its last line that starts with `start`, below a `…` line; all of it without
    `start`."""
    if start is None:
        return text
    lines = text.splitlines(keepends=True)
    [*_, first] = [n for n, line in enumerate(lines) if line.startswith(start)]
    return "…\n" + "".join(lines[first:])


def report_excerpt(report: dict, task: str, fields: list[str]) -> str:
    """One task's entry of a report.json, with only `fields` kept and a `// …` line if any were
    dropped: timings and hashes change on every run, and the rest is on the Files page."""
    [entry] = [t for t in report["tasks"] if t["id"] == task]
    kept = {k: v for k, v in entry.items() if k in fields}
    text = json.dumps({"tasks": [kept]}, indent=2, ensure_ascii=False) + "\n"
    if len(kept) < len(entry):
        text = text.replace("    {\n", "    {\n      // …\n", 1)
    return text


def dot_to_mermaid(dot: str) -> str:
    """zox's `graph --format dot` as a Mermaid flowchart: nodes in dot order, then edges."""
    nodes: dict[str, str] = {}
    edges = []
    for line in dot.splitlines():
        ids = [i.replace('\\"', '"') for i in re.findall(r'"((?:[^"\\]|\\.)*)"', line)]
        if "->" in line:
            edges.append(ids)
        elif len(ids) == 1:
            nodes.setdefault(ids[0], f"n{len(nodes)}")
    out = ["flowchart LR"]
    out += [f'  {n}["{i.replace('"', "#quot;")}"]' for i, n in nodes.items()]
    out += [f"  {nodes[a]} --> {nodes[b]}" for a, b in edges]
    return "\n".join(out) + "\n"


def excerpt(plan: dict, task: str, fields: list[str]) -> str:
    """One task of a plan, with only `fields` kept and a `// …` line if any were dropped."""
    spec = plan["tasks"][task]
    kept = {k: v for k, v in spec.items() if k in fields}
    text = json.dumps({"tasks": {task: kept}}, indent=2, ensure_ascii=False) + "\n"
    if len(kept) < len(spec):
        head = f"    {json.dumps(task, ensure_ascii=False)}: {{\n"
        text = text.replace(head, head + "      // …\n", 1)
    return text


def rewrite(text: str, root: Path, project: str, cache: Path) -> str:
    """The copy's root as `~/<project>`, its entry in zox's cache as `~/.cache/zox/…` (the entry's
    name holds a hash of the copy's temporary path), the uv binary as `uv`, and the home
    directory as `~`."""
    text = text.replace(str(root), f"~/{project}")
    text = re.sub(re.escape(str(cache / "projects")) + r"/[^/\s]+", "~/.cache/zox/…", text)
    uv = shutil.which("uv")
    for path in {uv, uv and os.path.realpath(uv)} - {None}:
        text = text.replace(path, "uv")
    return text.replace(str(Path.home()), "~")


def normalize(text: str) -> str:
    """`text` with what changes from run to run masked: run IDs, X.Y.Z versions, durations and
    memory addresses."""
    text = re.sub(r"\b\d{10}-\d+(?:-\d+)?\b", "<run>", text)
    text = re.sub(r"\b0x[0-9a-f]+\b", "<addr>", text)
    text = re.sub(r"\b\d+\.\d+\.\d+\b", "X.Y.Z", text)
    text = re.sub(r"\b\d+:\d\d\b", "m:ss", text)
    return re.sub(r"\b\d+(?:\.\d+)?m?s\b", "<t>", text)


def leaks(text: str, paths: list[str], user: str, width: int | None = WIDTH) -> list[str]:
    """Why `text` can't be published: a line wider than `width`, or one that holds a local path
    or the user's name."""
    bad = []
    for n, line in enumerate(text.splitlines(), 1):
        if width and len(line) > width:
            bad.append(f"line {n} is {len(line)} columns wide")
        bad += [f"line {n} holds {p}" for p in paths if p in line]
        if re.search(rf"\b{re.escape(user)}\b", line):
            bad.append(f"line {n} holds the user name")
    # A path the terminal wrapped is on no one line.
    unwrapped = text.replace("\n", "")
    bad += [f"a wrapped line holds {p}" for p in paths if p in unwrapped and p not in text]
    return bad


def write_if_changed(path: Path, text: str) -> bool:
    """Writes `text` unless the file already says the same, durations and versions aside."""
    if path.exists() and normalize(path.read_text()) == normalize(text):
        return False
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)
    return True


def environment(base: Path) -> dict[str, str]:
    # Without GITHUB_STEP_SUMMARY, or the demos that fail on purpose would show on the job's page.
    drop = {"CI", "GITHUB_ACTIONS", "GITHUB_STEP_SUMMARY"}
    drop |= {"NO_COLOR", "FORCE_COLOR", "CLICOLOR_FORCE"}
    env = {k: v for k, v in os.environ.items() if k not in drop and not k.startswith("ZOX_")}
    env |= {"NO_COLOR": "1", "TERM": "xterm-256color", "COLUMNS": str(WIDTH)}
    # zox's cache in the scratch directory, not the user's: it goes when the capture ends.
    env["ZOX_CACHE_DIR"] = str(base / "cache")
    env |= {"UV_PYTHON_INSTALL_DIR": str(base / "python"), "UV_PYTHON_PREFERENCE": "only-managed"}
    subprocess.run(["uv", "python", "install", "-q", *PYTHONS], env=env, check=True)
    return env | {"UV_PYTHON_DOWNLOADS": "never"}


def demo(project: str, example: str, base: Path) -> Path:
    """A fresh copy of a demo project under `base`, with `example` added to its pyproject.toml
    and its own git repository, as `uv init` makes."""
    root = Path(tempfile.mkdtemp(dir=base)) / project
    shutil.copytree(DEMO / project, root)
    subprocess.run(["git", "init", "-q"], cwd=root, check=True, capture_output=True)
    config = (EXAMPLES / "pyproject" / f"{example}.toml").read_text()
    pyproject = root / "pyproject.toml"
    pyproject.write_text(pyproject.read_text() + "\n" + config)
    return root


def capture(c: Capture, zox: Path, base: Path, env: dict[str, str], out: Path) -> Path:
    root = demo(c.project, c.example, base)
    if c.setup:
        c.setup(root)

    def zox_run(args: list[str], check: bool) -> str:
        r = subprocess.run(
            ["taskset", "-c", CPUS, str(zox), *args],
            check=False,
            cwd=root,
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
        )
        if check and r.returncode:
            sys.exit(f"{c.name}: zox {shlex.join(args)} failed:\n{r.stdout}")
        return r.stdout

    match c.kind:
        case "output":
            argv = ["taskset", "-c", CPUS, str(zox), *c.argv[1:]]
            cache = Path(env["ZOX_CACHE_DIR"])
            shown = terminal(argv, root, env, lambda s: rewrite(s, root, c.project, cache))
            text = shlex.join(c.argv) + "\n" + tail(shown, c.start)
        case "file":
            zox_run(c.argv[1:], check=False)
            [found] = root.glob(c.path)
            text = found.read_text()
        case "plan":
            text = dot_to_mermaid(zox_run(["graph", "--format", "dot", *c.argv], check=True))
        case "json":
            plan = json.loads(zox_run(["graph", "--format", "json", *c.argv], check=True))
            text = excerpt(plan, c.task, c.fields)
        case "report":
            zox_run(c.argv[1:], check=False)
            [found] = root.glob(".zox/logs/*/report.json")
            text = report_excerpt(json.loads(found.read_text()), c.task, c.fields)
    text = rewrite(text, root, c.project, Path(env["ZOX_CACHE_DIR"]))
    if bad := leaks(text, [str(Path.home()), str(base), *LOCAL], getpass.getuser()):
        sys.exit(f"{c.name}: not publishable:\n  " + "\n  ".join(bad) + "\n" + text)
    sub, ext = OUT[c.kind]
    path = out / sub / f"{c.name}.{ext}"
    write_if_changed(path, text)
    return path


def stale_others() -> list[str]:
    """The tox and nox configs under docs/examples/other/ that their own tools reject. Each is
    checked in a scratch copy, so the tools' own files (.tox, __pycache__) stay out of the repo."""
    other = EXAMPLES / "other"
    checks = [(f, ["uvx", "tox@latest", "config", "-c"]) for f in other.glob("*/tox.toml")]
    checks += [(f, ["uvx", "nox@latest", "-l", "-f"]) for f in other.glob("*/noxfile.py")]
    bad = []
    for f, cmd in sorted(checks):
        with tempfile.TemporaryDirectory() as d:
            copy = shutil.copy(f, d)
            r = subprocess.run([*cmd, copy], check=False, cwd=d, capture_output=True, text=True)
        if r.returncode:
            bad.append(f"{f.relative_to(REPO)}: {shlex.join(cmd)} failed:\n{r.stdout}{r.stderr}")
    return bad


def clips(zox: Path, base: Path, env: dict[str, str]) -> None:
    """Records every tape in TAPES with VHS, in a copy of showcase, into MEDIA. The typed `zox`
    is a wrapper that pins it to CPUS, so the recordings show the same parallelism each time."""
    if not (shutil.which("vhs") and shutil.which("ttyd")):
        sys.exit("clips need vhs and ttyd on PATH; pass --no-clips to recapture snippets only")
    tapes = sorted(TAPES.glob("*.tape"))
    looks = {
        tuple(line for line in t.read_text().splitlines() if line.startswith("Set ")) for t in tapes
    }
    if len(looks) > 1:
        sys.exit(f"every tape in {TAPES.relative_to(REPO)} must use the same Set lines")
    wrap = base / "bin"
    wrap.mkdir(exist_ok=True)
    (wrap / "zox").write_text(f'#!/bin/sh\nexec taskset -c {CPUS} {shlex.quote(str(zox))} "$@"\n')
    (wrap / "zox").chmod(0o755)
    # Color on, and the terminal's own size: the opposite of the snippets.
    env = {k: v for k, v in env.items() if k not in ("NO_COLOR", "COLUMNS")}
    env["PATH"] = f"{wrap}{os.pathsep}{env['PATH']}"
    MEDIA.mkdir(exist_ok=True)
    for tape in tapes:
        root = demo("showcase", "showcase", base)
        r = subprocess.run(
            ["vhs", str(tape)], check=False, cwd=root, env=env, capture_output=True, text=True
        )
        if r.returncode:
            sys.exit(f"{tape.name}: vhs failed:\n{r.stdout}{r.stderr}")
        # The clip's frames as text: what it shows must pass the snippets' leak check.
        # A video can't be rewritten: uv names paths in zox's cache, which is in the scratch
        # directory, so that much may show. Nothing else local may.
        frames = (root / f"{tape.stem}.txt").read_text().replace(str(base), "<scratch>")
        if bad := leaks(frames, [str(Path.home()), *LOCAL], getpass.getuser(), width=None):
            lines = frames.splitlines()
            at = {int(b.split()[1]) for b in bad if b.startswith("line ")}
            shown = [f"{b}" for b in sorted(set(bad))] + [lines[n - 1].strip() for n in sorted(at)]
            sys.exit(f"{tape.name}: not publishable:\n  " + "\n  ".join(shown))
        for made in root.glob(f"{tape.stem}.*"):
            if made.suffix in (".webm", ".mp4", ".gif", ".png"):
                shutil.move(made, MEDIA / made.name)


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--zox", type=Path, default=REPO / "target/release/zox")
    ap.add_argument("--no-clips", action="store_true", help="recapture the snippets only")
    ap.add_argument("--check", action="store_true", help="report stale snippets, change nothing")
    ap.add_argument("--selftest", action="store_true", help="check the pure functions")
    a = ap.parse_args()
    if a.selftest:
        return selftest()
    if not shutil.which("taskset"):
        sys.exit("capture is Linux-only: it pins zox's CPUs with taskset")
    zox = a.zox.resolve()
    if not zox.is_file():
        sys.exit(f"no zox at {zox}: build it with `cargo build --release`, or pass --zox")
    # Under /tmp, whatever TMPDIR says: clips show this directory's name, which must say nothing
    # about the machine or its user.
    with tempfile.TemporaryDirectory(prefix="zox-capture-", dir="/tmp") as tmp:
        base = Path(tmp)
        env = environment(base)
        out = base / "snippets" if a.check else SNIPPETS
        stale = []
        for c in CAPTURES:
            path = capture(c, zox, base, env, out)
            if a.check:
                mine = SNIPPETS / path.relative_to(out)
                if not mine.exists() or normalize(mine.read_text()) != normalize(path.read_text()):
                    stale.append(f"{mine.relative_to(REPO)} is stale")
        if a.check:
            stale += stale_others()
            if stale:
                sys.exit(
                    "\n".join(stale) + "\nrun `uv run docs/tools/capture.py` and commit the result"
                )
        elif not a.no_clips:
            clips(zox, base, env)


def selftest() -> None:
    dot = 'digraph zox {\n  "lint";\n  "test[python=3.12,x=1]";\n  "lint" -> "test[python=3.12,x=1]";\n}\n'
    assert dot_to_mermaid(dot) == (
        'flowchart LR\n  n0["lint"]\n  n1["test[python=3.12,x=1]"]\n  n0 --> n1\n'
    ), dot_to_mermaid(dot)

    plan = {"tasks": {"t": {"id": "t", "commands": [["x"]], "env": {}}}}
    want = '{\n  "tasks": {\n    "t": {\n      // …\n      "commands": [\n        [\n          "x"\n        ]\n      ]\n    }\n  }\n}\n'
    assert excerpt(plan, "t", ["commands"]) == want, excerpt(plan, "t", ["commands"])
    assert "// …" not in excerpt(plan, "t", ["id", "commands", "env"])
    assert tail("a\n$ pytest\nb\n$ pytest -k x\nc\n", "$ pytest") == "…\n$ pytest -k x\nc\n"
    assert tail("a\n", None) == "a\n"
    assert leaks("--python /tmp/\nzox-capture-1/x\n", ["/tmp/zox-capture-1"], "nobody")
    report = {
        "tasks": [
            {"id": "w", "outcome": "passed"},
            {"id": "t", "outcome": "failed", "seconds": 1.5},
        ]
    }
    want = '{\n  "tasks": [\n    {\n      // …\n      "id": "t",\n      "outcome": "failed"\n    }\n  ]\n}\n'
    assert report_excerpt(report, "t", ["id", "outcome"]) == want, report_excerpt(
        report, "t", ["id", "outcome"]
    )

    root = Path("/tmp/zox-capture-1/abc/hello")
    cache = Path("/tmp/c")
    text = f"{root}/src and {Path.home()}/x at /tmp/c/projects/hello-1a2b3c4d/envs/t"
    want = "~/hello/src and ~/x at ~/.cache/zox/…/envs/t"
    assert rewrite(text, root, "hello", cache) == want, rewrite(text, root, "hello", cache)

    assert normalize("0:03") == normalize("1:12")
    assert normalize("(1.2s) 3ms uv 0.13.17 run 1797436800-41235-2") == normalize(
        "(10.0s) 12ms uv 0.14.1 run 1797436899-7"
    )
    assert normalize("python=3.12") == "python=3.12"
    assert normalize("object at 0x768ce034a9f0>") == normalize("object at 0x7a4d617ad760>")

    assert leaks("x" * 81, [], "someone")
    assert leaks("in /tmp/q/hello", ["/tmp/q"], "someone")
    assert leaks("by someone today", [], "someone")
    assert not leaks("x" * 80 + "\nsomeones", ["/tmp/q"], "someone")

    with tempfile.TemporaryDirectory() as d:
        p = Path(d) / "a" / "s.txt"
        assert write_if_changed(p, "took 0:03\n")
        assert not write_if_changed(p, "took 1:12\n")
        assert p.read_text() == "took 0:03\n"
        assert write_if_changed(p, "took 1:12 more\n")
    print("selftest passed")


if __name__ == "__main__":
    main()
