#!/usr/bin/env python3
# /// script
# requires-python = ">=3.11"
# ///
"""Benchmarks zox against tox (with tox-uv) and nox (with nox-uv) on dataeval, a public Python ML library.

    uv run benchmarks/dataeval.py setup [--zox PATH]   # clone dataeval, apply the zox port, install the pinned tools
    uv run benchmarks/dataeval.py run [--reps N] [--only SCENARIO ...]
    uv run benchmarks/dataeval.py report               # write docs/snippets/benchmarks/{cold,warm,memory,stop}.md

Scenarios:

  cold-serial, cold-parallel, warm-serial, warm-parallel
      One task table generates a zox.toml, a tox.toml and a noxfile for an unmodified checkout, so the
      three tools build the same 12 environments with the same uv binary. Every task runs the same
      trivial command, which prints its Python version and a hash of its installed distributions, so
      these runs time each tool's provisioning and scheduling, not dataeval's tests, and a run counts
      only if every tool built identical environments. Cold deletes each tool's environments first;
      uv's cache stays warm, so no run times a download.
  memory
      Each tool's default parallel run of dataeval's real sessions, on the checkout with the zox port,
      limited to 8 CPUs with taskset: the wall time, and the peak PSS of the tool's whole process tree,
      sampled twice a second. The environments are built by an unmeasured run first. A fourth row,
      zox-uncapped, runs the zox port without its thread-pool settings, none of which tox and nox
      make, so the table shows how much of zox's figure they account for.
  stop
      SIGTERM to each tool once its `test` has run pytest on four xdist workers for 5 s, as `docker
      stop` and Kubernetes send: how long the tool takes to exit, and how many of its descendants are still alive
      2 s and 30 s later. Survivors are killed afterwards.

Linux only: the memory and stop scenarios read /proc, and memory uses taskset. Results append to
benchmarks/results/DATE.jsonl; each tool's output goes to target/benchmarks/logs/.
"""

import argparse
import json
import math
import os
import platform
import random
import re
import shutil
import signal
import statistics
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPO = HERE.parent
WORK = REPO / "target" / "benchmarks"
CLONE = WORK / "dataeval"  # unmodified, plus the generated configs
PORT = WORK / "port"  # with the zox port applied
UNCAPPED = WORK / "port-uncapped"  # PORT, less every *_NUM_THREADS line in its zox.toml; memory only
TOOLS = WORK / "tools" / "bin"
LOGS = WORK / "logs"
RESULTS = HERE / "results"
SNIPPETS = REPO / "docs" / "snippets" / "benchmarks"

UPSTREAM = "https://github.com/aria-ml/dataeval"
COMMIT = "710f5612036d27d9dc4d39cf4d295c461ce4b87d"
PATCH = HERE / "dataeval-zox.patch"
TOX_CONFIG = HERE / "tox.toml"
PINS = ["tox==4.69.1", "tox-uv-bare==1.39.3", "nox==2026.10.20", "nox-uv==0.8.2", "uv==0.13.17"]
# nox's own interpreter: the sessions that name no Python run on it, so the tox config and zox
# select the same one.
TOOL_PYTHON = "3.14"
CPU_LIMIT = "0-7"

PYS = ["3.11", "3.12", "3.13", "3.14"]
FULL = ["cpu", "onnx", "ontology", "opencv"]
# dataeval's default sessions. lint and doctest pin 3.12: unpinned, each tool would pick a different
# interpreter. package: none | editable | wheel (dependencies only).
TASKS = [
    dict(name="lint", pythons=["3.12"], package="none", groups=["lint"]),
    dict(name="test", pythons=PYS, package="editable", groups=["test-onnx"], extras=FULL, cpus=4),
    dict(name="type", pythons=PYS, package="editable", groups=["type"], extras=FULL),
    dict(name="deps", pythons=["3.11"], package="wheel", extras=["cpu"], packages=["pytest>=7.3.1"]),
    dict(name="doctest", pythons=["3.12"], package="editable", groups=["test-onnx"], extras=["cpu", "onnx", "opencv"]),
    dict(name="check", pythons=["3.11"], package="none", groups=["lock"]),
]
# Every (task, Python minor) cell a timing run must report.
EXPECTED = {f"{t['name']} {py}" for t in TASKS for py in t["pythons"]}

# Prints `envfp <task> <python> <count> <hash>`. No braces: zox and tox expand `{...}`.
FINGERPRINT = (
    "import hashlib, importlib.metadata as m, platform, sys; "
    "ds = sorted(set('%s==%s' % (d.metadata['Name'].lower().replace('_', '-'), d.version) "
    "for d in m.distributions())); "
    "print('envfp', sys.argv[1], platform.python_version(), len(ds), "
    "hashlib.sha256(chr(10).join(ds).encode()).hexdigest()[:12])"
)

TIMING = {  # (tool, mode) -> argv, run in CLONE
    ("zox", "serial"): ["zox", "run", "--parallel", "1"],
    ("zox", "parallel"): ["zox", "run"],
    ("tox", "serial"): ["tox", "-c", "tox.toml", "run"],
    # --parallel-live: tox otherwise hides passing environments' output, and their fingerprints with it.
    ("tox", "parallel"): ["tox", "-c", "tox.toml", "run-parallel", "-p", "auto", "--parallel-live"],
    ("nox", "serial"): ["nox", "-f", "bench_noxfile.py", "-r"],
    ("nox", "parallel"): ["nox", "-f", "bench_noxfile.py", "-r", "-j", "auto"],
}
# zox builds into its cache directory, set for every run so a cold run can remove it too.
ZOX_CACHE = WORK / "zox-cache"
ENV_DIRS = {"zox": [CLONE / ".zox", ZOX_CACHE], "tox": [CLONE / ".tox"], "nox": [CLONE / ".nox"]}
# Each tool's default run of the real sessions, run in PORT. zox selects the cells nox's default
# sessions run on its own interpreter.
REAL = {
    "zox": ["zox", "run", "lint", "check", "deps", "doctest", "test", "type", "-m", f"python={TOOL_PYTHON}"],
    "tox": ["tox", "-c", str(TOX_CONFIG), "--root", ".", "p", "-p", "auto"],
    "nox": ["nox", "-r", "-j", "auto", "--allow-parallel"],
}
REAL["zox-uncapped"] = REAL["zox"]
REAL_DIR = {"zox-uncapped": UNCAPPED}  # every other tool runs in PORT
LABELS = {"zox-uncapped": "zox, no thread settings"}
STOP = {
    "zox": ["zox", "run", "test", "-m", f"python={TOOL_PYTHON}"],
    "tox": ["tox", "-c", str(TOX_CONFIG), "--root", ".", "-e", f"test-py{TOOL_PYTHON.replace('.', '')}"],
    "nox": ["nox", "-r", "-e", "test"],
}
SCENARIOS = ["cold-serial", "cold-parallel", "warm-serial", "warm-parallel", "memory", "stop"]


def q(value):
    """A TOML (or Python) string or list literal."""
    return json.dumps(value)


def command(task):
    return ["python", "-c", FINGERPRINT, task["name"]]


def zox_toml():
    out = ["# Generated by benchmarks/dataeval.py.\n"]
    for t in TASKS:
        out.append(f"[tasks.{t['name']}]")
        if len(t["pythons"]) > 1:
            out.append(f"matrix = {{ python = {q(t['pythons'])} }}")
        else:
            out.append(f"python = {q(t['pythons'][0])}")
        if t["package"] == "wheel":
            out += ['env_mode = "resolved"', 'resolution = "lowest-direct"', 'package = "wheel"']
            out.append(f"packages = {q(t['packages'])}")
        elif t["package"] == "editable":
            out.append('package = "editable"')
        for key in ("groups", "extras"):
            if t.get(key):
                out.append(f"{key} = {q(t[key])}")
        if t.get("cpus"):
            out.append(f"cpus = {t['cpus']}")
        if t["name"] != "lint":
            out.append('depends_on = ["lint"]')
        out.append(f"commands = [{q(command(t))}]\n")
    return "\n".join(out)


def tox_env(t, py):
    return t["name"] if len(t["pythons"]) == 1 else f"{t['name']}-py{py.replace('.', '')}"


def tox_toml():
    names = [tox_env(t, py) for t in TASKS for py in t["pythons"]]
    out = ["# Generated by benchmarks/dataeval.py.", f"env_list = {q(names)}\n"]
    for t in TASKS:
        for py in t["pythons"]:
            out.append(f"[env.{q(tox_env(t, py))}]")
            out.append(f"base_python = {q([py])}")
            out.append('uv_python_preference = "only-managed"')
            if t["package"] == "wheel":
                # tox-uv's fastest wheel-style install: `uv pip install .[extras]`, not editable.
                out += ['runner = "uv-venv-runner"', 'package = "uv"', 'uv_resolution = "lowest-direct"']
                out.append(f"deps = {q(t['packages'])}")
            else:
                out.append('runner = "uv-venv-lock-runner"')
                if t["package"] == "none":
                    out += ['package = "skip"', f"only_groups = {q(t['groups'])}"]
                else:
                    out.append(f"dependency_groups = {q(t['groups'])}")
            if t.get("extras"):
                out.append(f"extras = {q(t['extras'])}")
            if t["name"] != "lint":
                out.append('depends = ["lint"]')
            out.append(f"commands = [{q(command(t))}]\n")
    return "\n".join(out)


def noxfile():
    out = [
        '"""Generated by benchmarks/dataeval.py."""',
        "import nox",
        'nox.options.default_venv_backend = "uv"',
        f"FINGERPRINT = {FINGERPRINT!r}",
        "",
        "def sync(session, *args):",
        "    env = {'UV_PROJECT_ENVIRONMENT': session.virtualenv.location}",
        "    session.run_install('uv', 'sync', '--locked', '--python', session.python, *args,",
        "                        env=env, external=True)",
        "",
    ]
    for t in TASKS:
        py = q(t["pythons"]) if len(t["pythons"]) > 1 else q(t["pythons"][0])
        requires = "" if t["name"] == "lint" else ', requires=["lint"]'
        out.append(f"@nox.session(python={py}, allow_parallel=True{requires})")
        out.append(f"def {t['name']}(session):")
        extras = [a for e in t.get("extras", []) for a in ("--extra", e)]
        if t["package"] == "none":
            groups = [a for g in t["groups"] for a in ("--only-group", g)]
            out.append(f"    sync(session, *{q(groups)})")
        elif t["package"] == "editable":
            groups = [a for g in t["groups"] for a in ("--group", g)]
            out.append(f"    sync(session, '--no-default-groups', *{q(groups + extras)})")
        else:
            # As dataeval's noxfile does: from the checkout, not editable. A built wheel would make
            # dataeval's own dependencies transitive (not lowered) and skip [tool.uv] sources.
            out.append(
                f"    session.install('--resolution', 'lowest-direct', '.[{','.join(t['extras'])}]', "
                f"*{q(t['packages'])})"
            )
        out.append(f"    session.run(*{q(command(t)[:-1])}, {q(t['name'])})\n")
    return "\n".join(out)


def tool_env():
    drop = ("VIRTUAL_ENV", "PYTHONPATH", "CONDA_PREFIX", "CI", "GITHUB_ACTIONS", "TEST_WORKERS", "UV_PYTHON")
    env = {k: v for k, v in os.environ.items() if k not in drop}
    env["PATH"] = f"{TOOLS}{os.pathsep}{env['PATH']}"
    env["ZOX_UV_BIN"] = str(TOOLS / "uv")
    env["ZOX_CACHE_DIR"] = str(ZOX_CACHE)
    env["UV_PYTHON_PREFERENCE"] = "only-managed"
    return env


def tool(argv):
    """argv with its program taken from the tools venv."""
    return [str(TOOLS / argv[0]), *argv[1:]]


def git(*args, cwd=None):
    subprocess.run(["git", *args], cwd=cwd, check=True)


def setup(args):
    WORK.mkdir(parents=True, exist_ok=True)
    if not CLONE.exists():
        git("clone", "--quiet", UPSTREAM, str(CLONE))
        git("-C", str(CLONE), "checkout", "--quiet", "--detach", COMMIT)
    if not PORT.exists():
        git("-C", str(CLONE), "worktree", "add", "--quiet", "--detach", str(PORT), COMMIT)
        git("-C", str(PORT), "apply", str(PATCH))
    if not UNCAPPED.exists():
        git("-C", str(CLONE), "worktree", "add", "--quiet", "--detach", str(UNCAPPED), COMMIT)
        git("-C", str(UNCAPPED), "apply", str(PATCH))
        config = UNCAPPED / "zox.toml"
        lines = config.read_text().splitlines(keepends=True)
        # Every task's four, plus test's and deps' one per xdist worker: nine lines.
        kept = [line for line in lines if "NUM_THREADS" not in line]
        assert len(lines) - len(kept) == 9, "the port's thread settings moved"
        config.write_text("".join(kept))
    if not (TOOLS / "python").exists():
        subprocess.run(["uv", "venv", "-q", "--python", TOOL_PYTHON, str(TOOLS.parent)], check=True)
    subprocess.run(["uv", "pip", "install", "-q", "--python", str(TOOLS / "python"), *PINS], check=True)
    shutil.copy2(args.zox, TOOLS / "zox")
    (CLONE / "zox.toml").write_text(zox_toml())
    (CLONE / "tox.toml").write_text(tox_toml())
    (CLONE / "bench_noxfile.py").write_text(noxfile())
    print(json.dumps(versions()))


def ask(argv, cwd=CLONE):
    r = subprocess.run(argv, capture_output=True, text=True, env=tool_env(), cwd=cwd)
    return (r.stdout or r.stderr).strip().split("\n")[0]  # nox prints its version on stderr


def versions():
    dist = "import importlib.metadata as m, sys; print(m.version(sys.argv[1]))"
    out = {"zox": ask(tool(["zox", "--version"])).removeprefix("zox ")}
    for pin in PINS:
        name = pin.split("==")[0]
        out[name] = ask([str(TOOLS / "python"), "-c", dist, name])
    return out


def machine():
    cpuinfo = Path("/proc/cpuinfo").read_text()
    model = re.search(r"^model name\s*:\s*(.+)$", cpuinfo, re.M)
    mem_kb = int(re.search(r"^MemTotal:\s*(\d+)", Path("/proc/meminfo").read_text(), re.M).group(1))
    osrel = dict(
        line.split("=", 1) for line in Path("/etc/os-release").read_text().splitlines() if "=" in line
    )
    return {
        "cpu": model.group(1).strip() if model else platform.machine(),
        "cpus": os.cpu_count(),
        "memory_gib": round(mem_kb / 2**20),
        "os": osrel.get("PRETTY_NAME", "Linux").strip('"'),
        "kernel": platform.release(),
    }


def children():
    tree = {}
    for d in Path("/proc").iterdir():
        if d.name.isdigit():
            try:
                ppid = int((d / "stat").read_text().rsplit(")", 1)[1].split()[1])
            except (OSError, IndexError, ValueError):
                continue
            tree.setdefault(ppid, []).append(int(d.name))
    return tree


def descendants(pid):
    tree, out, todo = children(), set(), [pid]
    while todo:
        for c in tree.get(todo.pop(), []):
            out.add(c)
            todo.append(c)
    return out


def pss(pids):
    """The summed proportional set size of `pids`, in bytes; processes that exit meanwhile count 0."""
    total = 0
    for p in pids:
        try:
            m = re.search(r"^Pss:\s*(\d+) kB", Path(f"/proc/{p}/smaps_rollup").read_text(), re.M)
        except OSError:
            continue
        total += int(m.group(1)) * 1024 if m else 0
    return total


def alive(pid):
    """The command line of a live, non-zombie process, or None."""
    try:
        if Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()[0] == "Z":
            return None
        return Path(f"/proc/{pid}/cmdline").read_text().replace("\0", " ").strip()
    except OSError:
        return None


def workers(pids):
    """pytest-xdist workers, which execnet starts as `python -c "import sys;exec(eval(sys.stdin.readline()))"`."""
    return sum(1 for p in pids if "exec(eval(sys.stdin.readline()))" in (alive(p) or ""))


def timed(argv, cwd, log, sample=False):
    """Runs argv to the end: its exit code, wall seconds, and peak PSS of its tree when sampled."""
    log.parent.mkdir(parents=True, exist_ok=True)
    peak = 0
    with log.open("w") as f:
        start = time.perf_counter()
        p = subprocess.Popen(argv, cwd=cwd, env=tool_env(), stdout=f, stderr=subprocess.STDOUT)
        while True:
            try:
                code = p.wait(timeout=0.5 if sample else None)
                break
            except subprocess.TimeoutExpired:
                peak = max(peak, pss({p.pid} | descendants(p.pid)))
        seconds = time.perf_counter() - start
    return code, round(seconds, 2), peak


def fingerprints(text):
    """{"task python": "count:hash"} from a run's output; a cell seen twice must agree."""
    cells = {}
    for m in re.finditer(r"envfp (\S+) (\d+\.\d+)\.\d+ (\d+) ([0-9a-f]{12})", text):
        task, py, count, digest = m.groups()
        key, value = f"{task} {py}", f"{count}:{digest}"
        cells[key] = value if cells.get(key, value) == value else "CONFLICT"
    return cells


def stopped(name, argv, log):
    """SIGTERM once `test` runs four xdist workers for 5 s; what the tool leaves behind."""
    with log.open("w") as f:
        p = subprocess.Popen(argv, cwd=PORT, env=tool_env(), stdout=f, stderr=subprocess.STDOUT, start_new_session=True)
    deadline = time.time() + 600
    while workers(descendants(p.pid)) < 4:
        if time.time() > deadline or p.poll() is not None:
            sys.exit(f"{name}: never saw four xdist workers; see {log}")
        time.sleep(0.2)
    time.sleep(5)
    seen = descendants(p.pid)
    sent = time.time()
    p.send_signal(signal.SIGTERM)
    try:
        code = p.wait(timeout=60)
        took = round(time.time() - sent, 1)
    except subprocess.TimeoutExpired:
        code, took = None, None
    time.sleep(2)
    soon = {q for q in seen if alive(q)}
    time.sleep(28)
    late = {q for q in seen if alive(q)}
    for q in list(late) + ([p.pid] if p.poll() is None else []):
        try:
            os.kill(q, signal.SIGKILL)
        except ProcessLookupError:
            pass
    return dict(exit=code, seconds=took, descendants=len(seen), alive_2s=len(soon), alive_30s=len(late))


def run(args):
    batch = time.strftime("%Y-%m-%dT%H:%M:%S")
    meta = dict(date=batch[:10], batch=batch, versions=versions(), machine=machine())
    print(json.dumps(meta))
    only = args.only or SCENARIOS
    RESULTS.mkdir(exist_ok=True)
    out = RESULTS / f"{meta['date']}.jsonl"
    logs = LOGS / batch

    def record(**row):
        with out.open("a") as f:
            f.write(json.dumps({**row, **meta}) + "\n")
        shown = {k: v for k, v in row.items() if k != "cells"}
        print(json.dumps(shown), flush=True)

    for temp in ("cold", "warm"):
        combos = [(t, m) for (t, m) in TIMING if f"{temp}-{m}" in only]
        for rep in range(args.reps):
            random.shuffle(combos)  # spread drift (heat, page cache) across tools
            for name, mode in combos:
                if temp == "cold":
                    for d in ENV_DIRS[name]:
                        shutil.rmtree(d, ignore_errors=True)
                log = logs / f"{temp}-{mode}-{name}-{rep}.log"
                code, seconds, _ = timed(tool(TIMING[name, mode]), CLONE, log)
                cells = fingerprints(log.read_text())
                valid = code == 0 and set(cells) == EXPECTED and "CONFLICT" not in cells.values()
                record(scenario=f"{temp}-{mode}", tool=name, mode=mode, temp=temp, rep=rep,
                       seconds=seconds, peak_pss=None, exit=code, valid=valid, cells=cells)

    if "memory" in only or "stop" in only:
        # Builds every environment, unmeasured; only memory uses zox-uncapped.
        prepare = [n for n in REAL if "memory" in only or n in STOP]
        for name in prepare:
            code, seconds, _ = timed(tool(REAL[name]), REAL_DIR.get(name, PORT), logs / f"prepare-{name}.log")
            print(f"prepared {name}: exit {code} in {seconds} s", flush=True)
    if "memory" in only:
        names = list(REAL)
        for rep in range(args.reps):
            random.shuffle(names)
            for name in names:
                argv = ["taskset", "-c", CPU_LIMIT, *tool(REAL[name])]
                log = logs / f"memory-{name}-{rep}.log"
                code, seconds, peak = timed(argv, REAL_DIR.get(name, PORT), log, sample=True)
                record(scenario="memory", tool=name, mode="parallel", temp="warm", rep=rep,
                       seconds=seconds, peak_pss=peak, exit=code, valid=code == 0)
    if "stop" in only:
        for rep in range(args.reps):
            for name in STOP:
                r = stopped(name, tool(STOP[name]), logs / f"stop-{name}-{rep}.log")
                record(scenario="stop", tool=name, mode="test", temp="warm", rep=rep, peak_pss=None, valid=True, **r)
    check(args)


def latest(rows, scenario):
    """The rows of the newest batch that ran `scenario`."""
    rs = [r for r in rows if r["scenario"] == scenario]
    return [r for r in rs if r["batch"] == rs[-1]["batch"]] if rs else []


def load():
    return [json.loads(line) for f in sorted(RESULTS.glob("*.jsonl")) for line in f.read_text().splitlines()]


def check(_):
    """Every timing run of the newest batch reported every cell, and each cell has one fingerprint
    across every tool, mode, temperature and repetition; every real run exited 0."""
    rows = load()
    ok = True
    timing = [r for s in SCENARIOS[:4] for r in latest(rows, s)]
    for r in timing + latest(rows, "memory"):
        if not r["valid"]:
            ok = False
            missing = sorted(EXPECTED - set(r.get("cells") or {})) if r.get("cells") is not None else []
            print(f"INVALID {r['scenario']} {r['tool']} #{r['rep']}: exit {r['exit']}, missing {missing}")
    for cell in sorted(EXPECTED if timing else ()):
        seen = {}
        for r in timing:
            if value := r["cells"].get(cell):
                seen.setdefault(value, set()).add(r["tool"])
        ok &= len(seen) == 1
        print(f"{'ok  ' if len(seen) == 1 else 'DIFF'} {cell:13} " + "  ".join(f"{v} ({','.join(sorted(t))})" for v, t in seen.items()))
    if not ok:
        sys.exit(1)


def spread(values, unit, scale=1.0):
    vs = [v / scale for v in values]
    lo, mid, hi = min(vs), statistics.median(vs), max(vs)
    return f"{mid:.1f} {unit}", f"{lo:.1f}–{hi:.1f} {unit}" if len(vs) > 1 else "–"


def chart(title, label, tools, values):
    """A Mermaid bar chart whose axis starts at 0, so bar lengths compare as the numbers do. Gray
    text and a clear background read on the site's light and dark themes alike."""
    step = 10 ** math.floor(math.log10(max(values))) / 2
    top = math.ceil(max(values) / step) * step
    gray = '"#8a8f98"'
    colors = [f"      {k}: {gray}" for k in (
        "titleColor", "xAxisLabelColor", "xAxisTitleColor", "xAxisLineColor", "xAxisTickColor",
        "yAxisLabelColor", "yAxisTitleColor", "yAxisLineColor", "yAxisTickColor")]
    return [
        "```mermaid",
        "---",
        "config:",
        "  xyChart:",
        "    height: 300",
        "  themeVariables:",
        "    xyChart:",
        '      backgroundColor: "transparent"',
        '      plotColorPalette: "#2e70ac"',
        *colors,
        "---",
        "xychart-beta",
        f'    title "{title}"',
        f"    x-axis [{', '.join(tools)}]",
        f'    y-axis "{label}" 0 --> {top:g}',
        f"    bar [{', '.join(f'{v:.1f}' for v in values)}]",
        "```",
    ]


def columns(label, groups, tools, values):
    """An SVG chart of grouped columns, one group per mode and one column per tool, on an axis that
    starts at 0, so lengths compare as the numbers do. Mermaid draws a second bar series over the
    first, hence SVG. values[t][g] is tool t's median in group g. The site's stylesheet colors each
    tool for the light and dark schemes; hovering a column names its tool and value."""
    w, h, left, top_y, base, bar, gap = 480, 224, 36, 30, 196, 24, 2
    hi = max(max(v) for v in values)
    step = 10 ** math.floor(math.log10(hi)) / 2
    top = math.ceil(hi / step) * step
    y = lambda v: base - (base - top_y) * v / top
    out = [f'<div class="bench-chart"><svg viewBox="0 0 {w} {h}" role="img" aria-label="{label}">',
           '<text x="0" y="12">Median seconds</text>']
    for i in range(round(top / step) + 1):
        v, kind = i * step, "base" if i == 0 else "grid"
        out += [f'<line class="{kind}" x1="{left}" x2="{w}" y1="{y(v):.1f}" y2="{y(v):.1f}"/>',
                f'<text x="{left - 6}" y="{y(v) + 4:.1f}" text-anchor="end">{v:g}</text>']
    for k, t in enumerate(tools):
        x, slot = w - 52 * (len(tools) - k), ("zox", "tox", "nox").index(t) + 1
        out += [f'<rect x="{x}" y="3" width="10" height="10" rx="2" style="fill: var(--tool-{slot})"/>',
                f'<text x="{x + 15}" y="12">{t}</text>']
    band = (w - left) / len(groups)
    width = len(tools) * (bar + gap) - gap
    for g, group in enumerate(groups):
        x0 = left + band * g + (band - width) / 2
        out.append(f'<text x="{left + band * (g + 0.5):.1f}" y="{base + 18}" text-anchor="middle">{group}</text>')
        for k, t in enumerate(tools):
            x, top_v, slot = x0 + k * (bar + gap), y(values[k][g]), ("zox", "tox", "nox").index(t) + 1
            r = min(4, base - top_v)
            # A 4px round at the value's end, square at the baseline.
            d = (f"M{x:.1f},{base} V{top_v + r:.1f} a{r:.1f},{r:.1f} 0 0 1 {r:.1f},{-r:.1f} "
                 f"H{x + bar - r:.1f} a{r:.1f},{r:.1f} 0 0 1 {r:.1f},{r:.1f} V{base} Z")
            out.append(f'<path d="{d}" style="fill: var(--tool-{slot})"><title>{t}, {group.lower()}: '
                       f'{values[k][g]:.1f} s</title></path>')
    return out + ["</svg></div>"]


def header(r):
    v, m = r["versions"], r["machine"]
    return (
        f"Measured {r['date']} on {m['cpu']} ({m['cpus']} CPUs, {m['memory_gib']} GiB, {m['os']}, "
        f"Linux {m['kernel']}), with zox {v['zox']}, tox {v['tox']} with tox-uv-bare {v['tox-uv-bare']}, "
        f"nox {v['nox']} with nox-uv {v['nox-uv']}, and uv {v['uv']}."
    )


def report(_):
    rows = load()
    SNIPPETS.mkdir(parents=True, exist_ok=True)
    for name in ("cold", "warm", "memory", "stop"):
        names = [f"{name}-serial", f"{name}-parallel"] if name in ("cold", "warm") else [name]
        sets = [latest(rows, s) for s in names]
        if not all(sets):
            continue
        if len({rs[0]["batch"] for rs in sets}) > 1:
            print(f"skipped {name}.md: its scenarios ran in different batches; rerun them together")
            continue
        rs = [r for s in sets for r in s]
        tools = [t for t in ("zox", "zox-uncapped", "tox", "nox") if any(r["tool"] == t for r in rs)]
        by = {t: [r for r in rs if r["tool"] == t] for t in tools}
        rerun = f"Rerun it with `uv run benchmarks/dataeval.py run --only {' '.join(names)}`."
        lines = [header(rs[0]), ""]
        if name == "stop":
            lines += ["| Tool | Exits after | Descendants alive after 2 s | After 30 s |", "| --- | ---: | ---: | ---: |"]
            for t in tools:
                r = by[t][-1]
                took = "did not exit" if r["seconds"] is None else f"{r['seconds']:.1f} s"
                lines.append(f"| {t} | {took} | {r['alive_2s']} of {r['descendants']} | {r['alive_30s']} of {r['descendants']} |")
        elif name == "memory":
            lines += ["| Tool | Median time | Range | Median peak memory | Range | Runs |", "| --- | ---: | ---: | ---: | ---: | ---: |"]
            peaks = []
            for t in tools:
                secs = spread([r["seconds"] for r in by[t]], "s")
                mem = spread([r["peak_pss"] for r in by[t]], "GiB", 2**30)
                peaks.append(statistics.median(r["peak_pss"] for r in by[t]) / 2**30)
                lines.append(f"| {LABELS.get(t, t)} | {secs[0]} | {secs[1]} | {mem[0]} | {mem[1]} | {len(by[t])} |")
            # The chart compares the tools as they ship; the extra zox row stays in the table.
            shown = [(t, p) for t, p in zip(tools, peaks) if t not in LABELS]
            lines += [""] + chart("Peak memory on 8 CPUs (median)", "GiB", *map(list, zip(*shown)))
        else:
            lines += ["| Tool | Serial median | Range | Parallel median | Range |", "| --- | ---: | ---: | ---: | ---: |"]
            meds = []
            for t in tools:
                secs = [[r["seconds"] for r in s if r["tool"] == t] for s in sets]
                meds.append([statistics.median(v) for v in secs])
                lines.append(f"| {t} | {' | '.join(c for v in secs for c in spread(v, 's'))} |")
            lines += [""] + columns(f"{name.capitalize()} runs: median seconds", ["Serial", "Parallel"], tools, meds)
        (SNIPPETS / f"{name}.md").write_text("\n".join(lines + ["", rerun, ""]))
        print(f"wrote {SNIPPETS / f'{name}.md'}")


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = p.add_subparsers(required=True)
    s = sub.add_parser("setup")
    s.add_argument("--zox", type=Path, default=REPO / "target" / "release" / "zox")
    s.set_defaults(fn=setup)
    r = sub.add_parser("run")
    r.add_argument("--reps", type=int, default=3)
    r.add_argument("--only", nargs="+", choices=SCENARIOS)
    r.set_defaults(fn=run)
    sub.add_parser("check").set_defaults(fn=check)
    sub.add_parser("report").set_defaults(fn=report)
    args = p.parse_args()
    args.fn(args)
