# Files and environment variables

This page describes what zox writes to disk, the report files you can build on, the
environment variables zox reads and sets, and its exit codes.

## The .zox directory

zox keeps the logs of the last 10 runs, the lock files that let runs share a project, and the
answers `zox dev` last built with, in `.zox/` at the project root. The first run creates it with
a `.gitignore` of `*`, so git ignores the whole directory; if you replace that `.gitignore` with
your own, zox leaves it alone. You can delete `.zox/` whenever no run is in progress: the next run
recreates what it needs, and the next `zox dev` asks its questions again.

```text
.zox/
├── .gitignore
├── logs/<run_id>/            one directory per run; each run removes all but the last 10
│   ├── run.lock              held while the run is going, so no other run removes it
│   ├── plan.json
│   ├── report.json
│   ├── junit.xml
│   └── <slug>.log            one log per task and per build
├── tree.lock                 held while anything reads the source tree
├── locks/<slug>.lock         held while a task runs
└── dev.toml                  the answers `zox dev` last built with
```

`dev.toml` holds one `[options]` table of option names and values, as text. `zox dev` reads it
for answers it doesn't get as flags, and skips one its option no longer accepts, with a note. A
task reads it through a `{ dev = "NAME" }` default, where such an answer is an error, as any bad
value is.

Outside `.zox/`, `zox dev` writes one file: when the `dev` table sets `python`, it writes the
version it built with to `.python-version` in the project root, as `uv python pin` does, unless
`--path` built somewhere else. See
[Set up a dev environment](../how-to/dev-env.md).

A **slug** is a task or build ID made safe for a file name: characters other than letters,
digits, `.`, `_` and `-` become `-`, and a short hash keeps IDs that differ only in those
characters apart. `test[python=3.12]` becomes `test-python-3.12-5cef6aa2`.

A **run ID** is the run's start time in Unix seconds and zox's process ID, such as
`1797436800-41235`. If two runs claim the same one, the second gets `-2` added, and so on.

The lock files let two zox runs share a project: a run that needs a task another run is using
waits its turn instead of rebuilding the environment underneath it.

## The cache directory

What zox builds for a project lives outside the project, so build backends and linters that
walk the project's files never walk its environments. Each project gets an entry in zox's cache
directory:

```text
~/.cache/zox/projects/<name>-<hash>/
├── envs/<slug>/              one virtual environment per task
├── manifests/<env_id>.json   what each environment was built from
├── tmp/<slug>/               each task's ZOX_TMPDIR, kept between runs
├── wheels/<run_id>/<slug>/   built wheels, removed when the run ends, or with the run's logs if it was killed
├── project                   the project's path, rewritten by every run
└── in-use.lock               held while a run uses the entry
```

The cache directory is `ZOX_CACHE_DIR` when that's set, else `$XDG_CACHE_HOME/zox` when that's
an absolute path, else `~/.cache/zox`. On Windows it is `ZOX_CACHE_DIR` when that's set, else
`%LOCALAPPDATA%\zox`. `<name>` is the project directory's name and `<hash>` a
short hash of its full path with symbolic links resolved, so every path to a project finds the
same entry, and two projects with the same name get their own. A project that moves gets a new
entry; the old one stays until you remove it.

`zox cache list` shows every project with an entry, the disk space the entry uses, and when a
run last used it; a project that no longer exists is marked `(missing)`. `zox cache clean`
removes the current project's entry, and `zox cache clean PROJECT...` removes the entries of the
projects named, which needn't exist any more. It leaves an entry that a run is using and exits
with code 1. You can also delete an entry, or the whole cache directory, whenever no run is
using it.

When uv's cache and zox's are on one file system, uv links the packages it installs from its own
cache: hard links on Linux, copy-on-write clones on macOS. Those files count toward an entry's
size but share their space with uv's cache, so removing an entry can free less space than
`zox cache list` shows.

## report.json

Every `zox run` writes `.zox/logs/<run_id>/report.json` when it ends, including when a task
failed or a signal stopped it. It holds one object:

| Field | Type | What it holds |
|-------|------|---------------|
| `version` | integer | The format version, currently `2`. |
| `run_id` | string | The run ID, which is also the name of the directory the report is in. |
| `seconds` | number | The run's wall-clock time, up to writing the report. |
| `stop` | object or null | What stopped the run before its plan finished, or `null` if nothing did. |
| `tasks` | array | One entry for every task and build in the plan, in plan order. |

`stop` takes one of two forms, told apart by `reason`:

| `reason` | Other field | When |
|----------|-------------|------|
| `"fail_fast"` | `task`: the ID of the task whose failure stopped the run | `--fail-fast` was given and a task failed. |
| `"signal"` | `signal`: the signal's number, such as `2` for SIGINT; on Windows, `2` for Ctrl+C and `21` for Ctrl+Break | zox received SIGINT, SIGTERM or SIGHUP; on Windows, Ctrl+C or Ctrl+Break. |

Each entry of `tasks`:

| Field | Type | What it holds |
|-------|------|---------------|
| `id` | string | The task or build ID. |
| `runtime` | string | The task's runtime, `"python"` or `"host"`; `"python"` for builds. New values may come without a new format version, so accept any string. |
| `outcome` | string | `"passed"`, `"failed"`, `"blocked"` (a prerequisite didn't pass) or `"cancelled"` (the run stopped first). |
| `seconds` | number | Wall-clock time from the task's start to its end, `0` if it never started. |
| `exit_code` | integer or null | The exit code of the last command that ran, or of the `uv` call that failed; `127` if a program wasn't found. `null` if the process was killed by a signal, or nothing ran. |
| `env_id` | string or null | The ID of what the task's environment held: the name of its manifest in the cache entry's `manifests/`. Tasks with the same `env_id` ran in identical environments. `null` for builds, host tasks, and tasks that didn't get that far. |
| `provision_seconds` | number or null | Time spent in `uv` provisioning the environment, not counting waits for a lock. `null` for builds, host tasks, and when provisioning didn't finish. |
| `command_seconds` | array of numbers | The time each command took, in order, for every command that ran. |
| `log` | string | The path of the task's log file. |
| `blocked_by` | string or null | For a blocked task, the ID of the prerequisite that didn't pass. |
| `log_error` | string or null | If writing the log failed partway, the first error; the log is incomplete. |

`seconds` minus `provision_seconds` and the sum of `command_seconds` is the time a task spent
waiting for locks and in zox itself.

```json
{
  "version": 2,
  "run_id": "1797436800-41235",
  "seconds": 41.8,
  "stop": null,
  "tasks": [
    {
      "id": "lint",
      "runtime": "python",
      "outcome": "passed",
      "seconds": 1.9,
      "exit_code": 0,
      "env_id": "3f1c…",
      "provision_seconds": 0.4,
      "command_seconds": [1.4],
      "log": "/srv/demo/.zox/logs/1797436800-41235/lint-….log",
      "blocked_by": null,
      "log_error": null
    }
  ]
}
```

## junit.xml

Every `zox run` also writes `.zox/logs/<run_id>/junit.xml`, the same results as a JUnit report,
which GitLab and other CI hosts can show. It has one test case for every task and build in the
plan, in plan order, named by its ID, with the class name `zox`:

| Outcome | In the test case |
|---------|------------------|
| passed | nothing |
| failed | a `failure` with the reason, such as `failed (exit 1)` |
| blocked or cancelled | a `skipped` with the reason, such as `blocked by lint` |

It holds no task output, since a CI host hides your secrets in a job's log, but not in a file the
job uploads. If zox can't write it, it prints a warning and exits as it would have.

## plan.json

The plan is what zox decided to run, before running any of it. `zox graph --format json` prints
it, and every `zox run` writes it to `.zox/logs/<run_id>/plan.json` before its first task
starts.

The fields below are the documented part of the plan. The plan holds others, which describe how
zox builds environments; those are internal, may change in any release, and `version` doesn't
cover them.

| Field | Type | What it holds |
|-------|------|---------------|
| `version` | integer | The format version, currently `3`. |
| `tasks` | object | The tasks to run, keyed by task ID. |
| `builds` | object | The package builds the tasks need, keyed by build ID. Empty unless a task sets `package = "wheel"` or `"sdist"`. |

Each value in `tasks`:

| Field | Type | What it holds |
|-------|------|---------------|
| `id` | string | The task ID, such as `lint` or `test[python=3.12]`. Also its key in `tasks`. |
| `family` | string | The family the task belongs to: its `[tasks.NAME]`. |
| `default` | boolean | Whether `zox run` with no targets runs it. |
| `params` | object | Its matrix values, such as `{"python": "3.12"}`. Empty without a matrix. |
| `options` | object | Its [options](configuration.md#options), keyed by name. Each is an object of `value` (a string; `"true"` or `"false"` for a flag) and `source`, where the value came from: `"cli"`, `"env:NAME"`, `"file:PATH"`, `"dev:NAME"`, `"set:NAME"` (the [set](configuration.md#sets) whose entry pinned it) or `"default"`. |
| `cpus` | integer or `"auto"` | The CPUs the task reserves, after `{opt.NAME}` is resolved. `"auto"` reserves every CPU. |
| `runtime` | string | How the task's environment is prepared: `"python"` or `"host"`. New values may come without a new format version, so accept any string. |
| `python` | string or null | The Python request passed to `uv`, or `null` for uv's default. Always `null` for a host task. |
| `env` | object | Environment variables set for every command, after resolving `{matrix.NAME}`, `{opt.NAME}` and `{root}`. |
| `depends_on` | array | What the task waits for. Each item has one field: `task`, the ID of one task, or `family`, a family whose every task it waits for. |
| `commands` | array | The commands to run, in order. |

Each item of `commands`:

| Field | Type | What it holds |
|-------|------|---------------|
| `argv` | array of strings | The program and its arguments, run without a shell. |
| `success_codes` | array of integers | The exit codes that count as passing. |
| `env` | object | Environment variables for this command only, on top of the task's. |
| `cwd` | string or null | The command's working directory, or `null` for the task's. |
| `allow_failure` | boolean | Whether a failure is logged as a warning and the task carries on. |

`{cpus}` and `{tmp}` stay as written in `argv` and `env`: zox fills them in when the command starts,
with the CPUs the task was given and the path of its temp directory.

Each value in `builds`:

| Field | Type | What it holds |
|-------|------|---------------|
| `id` | string | The build ID, such as `zox-wheel[python=3.13]`. Its entry in `report.json` has the same ID. |
| `python` | string or null | The Python request the wheel is built with. |
| `depends_on` | array | What the build waits for, in the same form as a task's `depends_on`: it reads the source tree only after these finish. |
| `sdist` | boolean | Whether it builds an sdist first and the wheel from that, for `package = "sdist"`. |

## Format versions

`report.json` and `plan.json` each carry a `version`. When a documented field is added, removed
or changes meaning, its file's `version` goes up. Until zox 1.0 either format may change in a
minor release, so a script that reads them should check `version` first.

## Environment variables

zox passes your environment to every task command unchanged, apart from the variables below.
On Windows, where variable names ignore case, zox passes every name in upper case: a task sees
`PATH` and `PROGRAMFILES`, not `Path` and `ProgramFiles`. Windows programs don't notice, but a
Git Bash script must spell the name in upper case, as `$PROGRAMFILES`.

### Variables zox reads

| Variable | Effect |
|----------|--------|
| `ZOX_UV_BIN` | The `uv` binary to use. Without it, zox looks for `uv` beside its own executable, where `pip install 'zox[uv]'` puts it, then on `PATH`. zox needs uv 0.8.0 or later. |
| `PATH` | Where zox looks for `uv`. |
| `NO_COLOR` | When non-empty, zox doesn't color its output. |
| `FORCE_COLOR` | When non-empty, zox colors its output even when it isn't a terminal. |
| `CLICOLOR_FORCE` | When non-empty and not `0`, the same as `FORCE_COLOR`. |
| `TERM` | When unset, empty or `dumb`, zox prints plain lines instead of a live display. |
| `CI` | When non-empty, zox prints plain lines instead of a live display. |
| `GITHUB_STEP_SUMMARY` | On GitHub Actions, the file that holds the step's part of the run's page. When non-empty, `zox run` adds a table of the run to it, with the end of each failed task's log. `GITHUB_STEP_SUMMARY= uvx zox` turns the table off. |
| `ZOX_CACHE_DIR` | Where zox keeps what it builds; a relative path counts from the directory zox runs in. See [The cache directory](#the-cache-directory). |
| `XDG_CACHE_HOME` | When `ZOX_CACHE_DIR` is unset and this is an absolute path, zox's cache directory is `$XDG_CACHE_HOME/zox`. |
| `HOME` | When neither is set, zox's cache directory is `$HOME/.cache/zox`. |
| `LOCALAPPDATA` | On Windows, when `ZOX_CACHE_DIR` is unset, zox's cache directory is `%LOCALAPPDATA%\zox`. |
| `ZOX_COMPLETE` | When set to a shell's name (`bash`, `zsh`, `fish`, `powershell` or `elvish`), zox prints that shell's completion script, or answers its completion request, instead of running. The bash, zsh and elvish scripts set `_CLAP_COMPLETE_INDEX` to the position of the word being completed. Empty or `0` is the same as unset; any other value is an error. See [Turn on tab completion](../getting-started.md#turn-on-tab-completion). |
| `PATHEXT` | On Windows, the extensions zox tries, in order, when a command names a program without one. Unset, it is `.COM;.EXE;.BAT;.CMD`. |

### Variables zox sets for tasks

| Variable | Value |
|----------|-------|
| `VIRTUAL_ENV` | A Python task's environment, `envs/<slug>` in the project's cache entry. zox leaves it alone for a host task. |
| `PATH` | For a Python task, the environment's `bin` directory (`Scripts` on Windows), then the `PATH` the task would otherwise get. A host task gets that `PATH` unchanged. |
| `UV_PROJECT_ENVIRONMENT` | A Python task's environment, so `uv run` and `uv sync` inside the task use it. zox leaves it alone for a host task. |
| `ZOX_TMPDIR` | `tmp/<slug>` in the project's cache entry, a directory of the task's own that persists between runs. A command's arguments can name it as [`{tmp}`](configuration.md#placeholders). |
| `FORCE_COLOR`, `CLICOLOR_FORCE`, `PY_COLORS` | `1`, when zox colors its own output and the task doesn't set them, so tools that check for a terminal color theirs too. |
| `COLUMNS` | The width left for task output, when zox runs in a terminal, unless the task is interactive or sets it. |
| `PYTHONIOENCODING` | `utf-8` on Windows, unless the task sets it, so Python can write any character to zox's pipes. |

A task's `env` and a command's `env` override inherited variables. They can't override
`ZOX_TMPDIR`. In a Python task they can't override `VIRTUAL_ENV` or `UV_PROJECT_ENVIRONMENT`
either, and a `PATH` they set still gets the environment's `bin` in front.

`zox dev`'s commands get `VIRTUAL_ENV`, `PATH` and `UV_PROJECT_ENVIRONMENT` as a Python task's
do, for the environment it built, which
[Choose where it builds](../how-to/dev-env.md#choose-where-it-builds) describes. On Windows they
get `PYTHONIOENCODING` too. They get no `ZOX_TMPDIR`, `COLUMNS` or color variables.

### Variables zox removes

- **`PYTHONPATH`**, for tasks with `package = "wheel"` or `"sdist"`, so tests import the
  installed package rather than the source tree. Set it in the task's `env` to bring it back.
- When zox calls `uv` to build a task's environment, it leaves out these variables, each of
  which would override a choice zox makes: `UV_LOCKED`, `UV_FROZEN`, `UV_PYTHON`,
  `UV_NO_GROUP`, `UV_NO_DEV`, `UV_NO_EDITABLE`, `UV_NO_INSTALL_PROJECT`,
  `UV_NO_INSTALL_WORKSPACE`, `UV_PROJECT`, `UV_WORKING_DIR` and `VIRTUAL_ENV`. Task commands
  still see them. `zox dev`'s `uv sync` leaves them out too, except `UV_PYTHON` when the `dev`
  table sets no `python`.

## Exit codes

| Code | Meaning |
|------|---------|
| `0` | Every task passed. |
| `1` | At least one task failed, was blocked or was cancelled; `zox dev`'s `uv sync` or one of its commands failed; or `zox cache clean` left an entry a run was using. |
| `2` | zox hit an error of its own: in the config or the command line, a missing `uv.lock`, no `uv`, or a file of the run it couldn't write, such as `report.json`. A task whose log or manifest can't be written fails instead, with `1`. |
| `128` + N | A signal stopped the run: `130` for Ctrl+C (SIGINT), `143` for SIGTERM, `129` for SIGHUP. zox ends by the same signal, after writing `report.json`, so a shell script stops just as it would for the task itself. |
| `0xC000013A` | On Windows, Ctrl+C or Ctrl+Break stopped the run. cmd and PowerShell show it as `-1073741510`. It's the code a console program gets when Ctrl+C ends it, so a script that ran zox sees it was stopped. |
