# Changelog

This page lists the changes in each release of zox, newest first.

## 0.5.0 (unreleased)

- On GitHub Actions, `zox run` adds a table of its tasks to the run's page, with the end of each
  failed task's log. It needs no setup, so a workflow that runs zox already gets it. GitHub masks
  your secrets there too, but output a step hides from its log, as `uvx zox > out.txt` does, can
  show in it. `GITHUB_STEP_SUMMARY= uvx zox` turns it off.
- Every run writes `junit.xml` beside `report.json`, with a test case for each task, which GitLab
  shows in merge requests and in a pipeline's Tests tab.
- `zox ci github` and `zox ci gitlab` write a pipeline that runs your default tasks. If you already
  have a `.gitlab-ci.yml`, zox prints the job to add to it. [Run in CI](how-to/ci.md) describes both
  files and the reports.
- A task or set named `ci` now runs only as `zox run ci`, as `init` and `add` do.
- A Python task that runs a program its environment lacks now gets a warning that names the program
  zox found on `PATH`, in the task's output and after the run's summary. Before, a task that forgot
  its `groups` could pass with a tool installed elsewhere, and nothing said so.
  [`external`](reference/configuration.md#external) lists the programs a task may run this way.
- `{tmp}` in a task's `argv` and `env` values is the path of the task's temp directory, the one in
  `ZOX_TMPDIR`, as in `"--basetemp={tmp}/pytest"`. An option whose default contains `{tmp}` is now
  an error, as with the other [placeholders](reference/configuration.md#placeholders).
- A name in `groups` or `extras` that `pyproject.toml` doesn't define now stops `zox run` and
  `zox graph` before any task starts, with an error that lists the names it has. Before, the run
  failed only when uv built that task's environment.
- In CI, and wherever zox prints plain lines, a line longer than 64 KiB is left out of zox's output,
  with a note in its place; the task's log file has it. zox printed such a line in pieces, and a
  secret cut in two showed up unmasked in the job's log.

## 0.4.0 (2026-12-22)

- `zox init` writes tasks for the tools already in your dependency groups: `lint` for ruff, `type`
  for mypy, pyright or ty, and `test` for pytest on every Python `requires-python` allows; `type`
  and `test` get the groups `uv run` would install, and `lint` the group that lists ruff. It asks
  nothing and leaves the rest of pyproject.toml as it was; `zox init --zox-toml` writes a zox.toml
  instead. In a project with no zox config, zox's error now points at it. [Add zox to an existing
  project](how-to/existing-project.md) walks through it.
- `zox add NAME -- COMMAND` adds one task, in the environment `uv run` would give its command:
  a known tool's groups, the group named NAME, or the group that lists the program; the default
  groups for `python` or a program in `.venv`; and otherwise a host task.
- A task family named `init` or `add` now runs only as `zox run init` or `zox run add`, as `list`
  and `graph` do.
- Sets: `[tasks.check]` with `tasks = ["lint", "type", "test"]` makes `zox run check` run those
  tasks as if you typed them, with `-m`, their options and the arguments after `--` reaching
  them. An entry can pin a matrix cell or options, as `{ task = "lint", options = { fix = true } }`
  does. See [Sets](reference/configuration.md#sets).
- Options belong to a task, not its family, so
  `zox run 'test[python=3.13]' --cov 'test[python=3.12]'` now runs, with coverage on 3.13 only.
- `plan.json` and `zox graph --format json` are version 3: an option's `source` can be
  `"set:NAME"`, the set that pinned its value.
- `pipx install 'zox[uv]'` or `pip install 'zox[uv]'` installs uv along with zox, for a machine
  without it. zox now runs the uv beside its own executable before the one on `PATH`;
  `ZOX_UV_BIN` still comes first.

## 0.3.2 (2026-12-19)

- `.zox/logs` keeps the last 10 runs: each run removes the logs of older runs that have ended,
  and any wheels they left in the cache.
- Tab completion for bash, zsh, fish and PowerShell: task families, their options, and the
  values of `-m`. [Getting started](getting-started.md#turn-on-tab-completion) shows how to turn
  it on.

## 0.3.1 (2026-12-19)

- `zox dev` asks its questions whenever its input and its error output are a terminal, so
  `zox dev | tee log` asks, and `zox dev --ask > log` works.
- `zox dev` notes a saved answer it can't use, and lists the saved answers it uses, before it
  asks anything.
- On a terminal, `zox dev` asks about an option that none of its defaults gives a value, instead
  of stopping with an error.
- `zox dev --help` and `zox dev` no longer crash when their output is closed early, as with
  `zox dev --help | head -1`.
- Wheels for Linux with musl, as on Alpine, on x86-64 and ARM64.
  [Getting started](getting-started.md) lists the platforms zox has wheels for.
- On Windows, a command no longer stays suspended when a debugger or security tool added a
  thread to it before zox started it.
- On Windows, the note that zox stopped reading a command's output names the command's job, not
  a process group.

## 0.3.0 (2026-12-19)

- Host tasks: `runtime = "host"` runs a task's commands with the programs already on the machine.
  zox builds no environment for them, and a run of host tasks needs no uv.
  [Run other tools](how-to/host-tasks.md) shows how, with Node tools run through npx.
- A `zox.toml` alone marks a project's root, and a task needs `pyproject.toml` only where uv reads
  it: a Python task that installs the project or dependency groups.
- **Changed:** a `zox.toml` without a `pyproject.toml` beside it, inside another project, is now
  its own project's root. zox used to skip it and use the project above.
- `plan.json` and `report.json` are at `version` 2, and each task gains `runtime`. Later releases
  may add values to it without a new version.
- `zox dev --ask` offers your saved answers: Enter keeps them, where it used to keep the option's
  default.
- [Run in CI](how-to/ci.md) has a GitLab CI/CD job, which runs zox in one of uv's images.
- If zox crashes during a live run, it no longer leaves the terminal not echoing what you type.

## 0.2.0 (2026-12-18)

- Windows, from cmd, PowerShell and Git Bash: the live display in a console, Ctrl+C that reaches
  every task, and each command in a job, so nothing it starts outlives it.
  [Use zox on Windows](how-to/windows.md) covers what's different there.
- Wheels on PyPI for Windows on x64 and ARM64, so `uvx zox` works there.
- `zox dev`, which builds the project's `.venv` with `uv sync` from choices declared in a `dev`
  table, asks for them on a terminal, remembers the answers in `.zox/dev.toml`, pins the Python,
  and runs setup commands. Tasks can follow its answers with `{ dev = "NAME" }`.
  [Set up a dev environment](how-to/dev-env.md) shows how.
- Output lines that end in CRLF are shown and logged as plain lines, on every platform.

## 0.1.0 (2026-12-17)

The first release.

- Tasks in the `[tool.zox]` table of `pyproject.toml`, or in `zox.toml`, with matrices, options,
  conditions and dependencies.
- Environments built by uv, from `uv.lock` by default, kept in zox's cache outside your project.
- Parallel runs from a shared pool of CPUs, with a live display in a terminal and plain lines in CI.
- A log for every task, and a `report.json` for every run.
- `zox graph`, which prints the plan as JSON or as a Graphviz graph.
- `zox cache list` and `zox cache clean`.
- Linux and macOS.
