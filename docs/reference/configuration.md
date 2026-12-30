# Configuration

This page describes every key zox reads from its config, what each one accepts and what it
defaults to.

## Where the config lives

zox reads its config from one of two places in your project's root:

- the `[tool.zox]` table of `pyproject.toml`, or
- a `zox.toml` file, with the same keys and no `tool.zox.` prefix.

A project uses one or the other. If it has both, zox stops with an error rather than ignoring
one. Every example on this site is shown both ways:

=== "pyproject.toml"

    ```toml
    --8<-- "examples/pyproject/config-minimal.toml"
    ```

=== "zox.toml"

    ```toml
    --8<-- "examples/config-minimal.toml"
    ```

The project root is the nearest directory, at or above the one you run zox in, that has a
`zox.toml`, or a `pyproject.toml` with a `[tool.zox]` table. zox runs every command from there
unless the task sets `cwd`.

A `zox.toml` needs no `pyproject.toml` beside it. A task needs `pyproject.toml` only where uv
reads it: a Python task whose [`package`](#package) is not `none`, or that installs
[`groups`](#groups). A `locked` or `frozen` task that installs anything also needs `uv.lock`.
Host tasks, and a Python task with `package = "none"` and no groups, need neither. zox checks
this for the tasks you select, before anything runs, and names the task and the missing file. It
does the same for a group or extra that `pyproject.toml` doesn't define, and lists the ones it has.

The config has two top-level tables: `tasks`, where each `[tasks.NAME]` table declares one task
family, and `env`, the [project environment](#project-environment).

## Tasks

Each `[tasks.NAME]` table declares a task family. Without a `matrix`, the family is a single
task; with one, it is one task per combination of matrix values. Every key is optional.

### `runtime`

How zox prepares the task's environment. Default: `python`.

- `python`: a virtual environment that uv builds, as the keys below describe.
- `host`: no environment. The commands run with the tools already on the machine and the
  caller's `PATH`, and the task needs no uv.

The keys only a Python task reads (`python`, `package`, `env_mode`, `resolution`, `groups`,
`extras`, `packages` and `external`) are an error on a host task, even when written with their
default value.
`runtime` is a plain string: it takes no placeholders or conditions. In a host task, matrix keys
named `python` and `resolution` are plain values.

### `commands`

A list of commands, run in order in the task's environment. The task fails at the first command
that fails. Default: none.

A command is either a list of strings, `["ruff", "check", "."]`, or a table with `argv` and
more keys (see [Commands](#commands)).

### `groups`

A list of dependency groups ([PEP 735](https://peps.python.org/pep-0735/)) from
`pyproject.toml`'s `[dependency-groups]` to install. Default: none. zox never installs the default
groups implicitly: a task gets only the groups it lists.

### `extras`

A list of the project's optional dependencies (`[project.optional-dependencies]`) to install with
it. Not allowed with `package = "none"`, which doesn't install the project. Default: none.

### `packages`

A list of requirements to install, written as for pip (`"ruff>=0.9"`). Only allowed with
`env_mode = "resolved"`: in `locked` and `frozen` modes everything comes from `uv.lock`, so add
the requirement to a dependency group instead. Default: none.

### `external`

A list of programs the task may run from `PATH`, such as `["git"]`. Default: none.

When the task's environment doesn't have the program a command names, zox runs the one on `PATH`
and prints a warning that says which, in the task's output and again after the run's summary. That
catches a task that forgot its `groups` and passed with a tool installed elsewhere on the machine.
Listing the program here turns the warning off for it. Write it as the command does, with no
placeholders.

zox doesn't warn about `uv` and `uvx`, about a program named by its path, or about programs that
your command starts itself.

### `env_mode`

How zox builds the task's environment. Default: `locked`.

- `locked`: install from `uv.lock`, and fail if the lock is out of date with `pyproject.toml`.
  The project needs a `uv.lock`; run `uv lock` to create one.
- `frozen`: install from `uv.lock` without checking that it is up to date.
- `resolved`: resolve the task's requirements from scratch on every run, so a new release can
  change what the task gets, and install exactly that set. No lock file is needed, as with tox
  and nox, and `packages` and `resolution` are allowed.

=== "pyproject.toml"

    ```toml
    --8<-- "examples/pyproject/config-resolved.toml"
    ```

=== "zox.toml"

    ```toml
    --8<-- "examples/config-resolved.toml"
    ```

### `resolution`

Which versions a `resolved` task installs: `highest` (the default), or `lowest-direct`, the lowest
version each direct requirement allows. Use `lowest-direct` to test the minimum versions your
project claims to support. Only allowed with `env_mode = "resolved"`.

### `package`

Whether and how the task installs your project. Default: `none`.

- `none`: don't install the project or its dependencies. Right for tools such as linters.
- `editable`: install the project in editable mode, so the task sees changes to the checkout.
- `wheel`: build a wheel of the project and install that, so the task tests what users would
  install. The build runs once per Python version, before the tasks that need it.
- `sdist`: build an sdist, then a wheel from the sdist, and install that wheel. A file the sdist
  leaves out is missing from the installed package, so the tests catch it.

In `wheel` and `sdist` modes, zox drops an inherited `PYTHONPATH`, so it can't shadow the
installed package. These modes assume a `src/` layout.

### `python`

The Python the task runs on, as a uv request such as `"3.13"`, `"3.13t"` or `"pypy3"`. Default:
uv's own choice for the project, from `.python-version` or `requires-python`. A matrix key named
`python` sets it for each task in the family, unless the family sets `python` itself.

### `matrix`

A table of keys, each with a list of string values. The family has one task for every
combination of values. Default: none.

=== "pyproject.toml"

    ```toml
    --8<-- "examples/pyproject/config-matrix.toml"
    ```

=== "zox.toml"

    ```toml
    --8<-- "examples/config-matrix.toml"
    ```

Values are strings, so write `"3.12"`, not `3.12`. A key named `python` or `resolution` sets that
task key for each task. Use [`{matrix.KEY}`](#placeholders) to put a value into a command or a
requirement.

### `exclude`

A list of tables. Each table removes the tasks whose matrix values match all of its keys. In the
example above, `test` runs on every pair of Python and Django but Python 3.14 with Django 5.1.
Default: none.

### `depends_on`

A list of tasks that must pass before this one starts. Each entry is a family name, which waits
for every task in that family, or a task ID such as `"build[python=3.13]"`. An ID may use the
task's own matrix values: `"build[python={matrix.python}]"`. Default: none.

=== "pyproject.toml"

    ```toml
    --8<-- "examples/pyproject/config-depends-on.toml"
    ```

=== "zox.toml"

    ```toml
    --8<-- "examples/config-depends-on.toml"
    ```

A dependency always runs, even when `-m` filters it out, and it never receives the arguments after
`--`. If it fails, the tasks that depend on it are reported as blocked. An entry can be
conditional, as `{ task = "lint", unless = { env.CI = true } }` (see [Conditions](#conditions)).

### `cpus`

How many CPUs the task reserves from the pool while it runs: an integer, `"auto"` for the whole
pool, or `"{opt.NAME}"` to take it from an option. Default: `1`.

The pool is the number of CPUs zox may use. zox starts a task only when its CPUs are free, and
puts the number into the task's commands as `{cpus}`. A task asking for more than the pool gets the
whole pool.

=== "pyproject.toml"

    ```toml
    --8<-- "examples/pyproject/config-cpus.toml"
    ```

=== "zox.toml"

    ```toml
    --8<-- "examples/config-cpus.toml"
    ```

### `env`

A table of environment variables set for every command of the task, above the [project
environment](#project-environment) and below a command's own `env`. Values are strings or
[conditional values](#conditions). Default: none.

### `cwd`

The directory the task's commands run in, relative to the project root. Default: the project
root.

### `default`

Whether a bare `zox` runs the task: `true`, `false`, or a condition table that picks matrix
values, as `default = { matrix.python = "3.12" }`. Such a table may test `matrix`, `env` and
`host` keys. Default: `true`. Run a task with `default = false` by naming it:
`zox run docs`.

### `interactive`

`true` for a task that needs the terminal, such as a docs server you stop with ++ctrl+c++. An
interactive task runs alone, with the terminal's input and output, and turns off the live
display. Default: `false`.

### `options`

A table of the options the task takes on the command line. See [Options](#options).

## Commands

A command is a list of strings, or a table with these keys. Only `argv` is required.

=== "pyproject.toml"

    ```toml
    --8<-- "examples/pyproject/config-commands.toml"
    ```

=== "zox.toml"

    ```toml
    --8<-- "examples/config-commands.toml"
    ```

`argv`
:   The program and its arguments, as a list. zox doesn't run a shell, so write
    `["sh", "-c", "..."]` when you need one. Items may be [conditional](#conditions).

`success_codes`
:   The exit codes that count as success. Default: `[0]`. pytest's `5`, "no tests collected", is
    a common addition.

`env`
:   Environment variables for this command only, above the task's `env`.

`cwd`
:   The directory this command runs in, relative to the project root. Default: the task's `cwd`.

`allow_failure`
:   `true` to let the task go on when this command fails. zox prints a warning, and the task's
    outcome doesn't change. Default: `false`.

A command table can also take `when` and `unless`, to run only under a condition.

## Options

Options let a task take named arguments on the command line, so its commands don't have to parse
them. A task declares them under `options`:

=== "pyproject.toml"

    ```toml
    --8<-- "examples/pyproject/config-options.toml"
    ```

=== "zox.toml"

    ```toml
    --8<-- "examples/config-options.toml"
    ```

Options follow their target on the command line: `zox run test --workers 8 --slow`, or
`zox run docs --device=cu126`. `zox run test --help` lists a task's options. Names use lowercase
letters, digits and `-`, and start with a letter. `help` and names starting with `no-` are
reserved.

Each option takes these keys:

`type`
:   One of:

    - `flag`: on or off, given as `--name` or `--no-name`;
    - `str`: any string;
    - `int`: an integer;
    - `choice`: one of `choices`.

    Default: `choice` if `choices` is set, otherwise `str`.

`choices`
:   The values a `choice` option accepts.

`default`
:   The value when the command line doesn't give one. It is a literal, a source, or a list of
    them tried in order:

    - `{ env = "NAME" }` reads an environment variable. An unset or empty variable falls through
      to the next entry.
    - `{ file = "PATH" }` reads a file in the project, without its surrounding whitespace. A
      missing or empty file falls through.
    - `{ dev = "NAME" }` reads the answer [`zox dev`](#dev-environment) last built with for its
      option `NAME`, which must be declared in the `dev` table. Falls through when there is none.

    Required for every type but `flag`, which defaults to `false`. For a flag, an `env` source
    turns it on when the variable is set and not empty, a `file` source when the file exists,
    and a `dev` source reads the saved `true` or `false`.

`help`
:   One line, shown by `zox run TASK --help` and `zox list`.

Use an option's value with [`{opt.NAME}`](#placeholders), or test it in a
[condition](#conditions). A bad value stops zox before anything runs, with an error that names the
task, the option and where the value came from. Options don't change a task's ID.

## Sets

A set names a group of tasks, so `zox run check` runs what `zox run lint type test` would. It is
a `[tasks.NAME]` table whose only key is `tasks`:

=== "pyproject.toml"

    ```toml
    --8<-- "examples/pyproject/config-sets.toml"
    ```

=== "zox.toml"

    ```toml
    --8<-- "examples/config-sets.toml"
    ```

Each entry in `tasks` is a family, a task ID or another set, as you would type it after
`zox run`. An entry can also be a table with `task` and, optionally:

- `options`, which pins the target's [options](#options): `true` or `false` for a flag, an
  integer for `int`, and a string otherwise. When the target is a set, they reach every task in
  it that declares them.
- `when` and `unless`, [conditions](#conditions) on `env` and `host` keys, which leave the entry
  out where they don't hold: `{ task = "docs", unless = { host.os = "windows" } }`.

An entry means what you'd type: `zox run fix` runs `zox run lint --fix`, and `zox run quick` runs
`zox run lint 'test[python=3.13]'`. Every task a set reaches gets the arguments after `--`, and
the set itself never shows up in the run, the plan or the report. Two things differ from typing
the tasks, so that a set mixing families stays usable:

- `-m` treats the set as one target. `zox run check -m python=3.13` leaves out the tasks with no
  3.13 cell. It is an error only when no task in the set with a `python` key matches, so a typo
  such as `-m python=3.1` stops the run rather than running only `lint`.
- An option given after a set reaches every task in it, at any depth, that declares the option:
  `zox run check --cov` gives `--cov` to each `test` task. It wins over a value the set pins, as
  an outer set's pin wins over an inner one's. It must mean the same to every task that declares
  it: the same `type` and, for a `choice`, the same `choices`.

`zox run check --help` lists the options of each family in the set, and `zox list` shows the set
with its entries. A set with nothing left on this host is an error when you name it, and adds
nothing when another set includes it.

A task reached twice must get the same option values both times, so `zox run fix check` is an
error: `fix` runs `lint --fix`, and `check` runs `lint` without it. Spelling out a default is no
conflict. The same holds for tasks you type: options belong to a task, not its family, so
`zox run 'test[python=3.13]' --cov 'test[python=3.12]'` measures coverage on 3.13 only.

A set can't be a prerequisite: a task in `depends_on` runs with its default options, which would
drop the ones a set pins, so list the set's tasks there instead. A set takes no `default` key; a
bare `zox` runs the tasks whose own `default` holds.

## Dev environment

The `dev` table, `[tool.zox.dev]` in `pyproject.toml` or `[dev]` in `zox.toml`, tells `zox dev`
how to build your working environment. Every key is optional, and each one works as it does in a
task.

`python`
:   The Python to build with, often `"{opt.python}"`. zox then writes it to `.python-version`,
    so `uv run` keeps the environment, unless `--path` built somewhere else. Default: the one uv
    picks, from `UV_PYTHON`, `.python-version` or `requires-python`.

`groups`
:   Dependency groups to install. Leave it out to get uv's default groups (`dev`, or
    `[tool.uv] default-groups`).

`extras`
:   Extras to install. Items may be [conditional](#conditions).

`env_mode`
:   `locked`, the default, fails if `uv.lock` is out of date; `frozen` installs from it as it is.
    `zox dev` never changes `uv.lock`.

`commands`
:   [Commands](#commands) to run in the new environment once it's built, such as
    `["pre-commit", "install"]`. They can't use `{posargs}`.

`options`
:   [Options](#options) that `zox dev` asks about, or takes as flags. `path` and `ask` are taken
    by `zox dev`'s own flags.

There is no key for where the environment goes: `zox dev` builds `.venv`, or the folder
`UV_PROJECT_ENVIRONMENT` names, so `uv run` finds it. Pass `zox dev --path DIR` to build
somewhere else once.

## Conditions

A condition keeps or drops part of a task's config. `when` keeps it only if every key matches;
`unless` drops it if every key matches. The keys:

| Key | Matches |
| --- | --- |
| `opt.NAME` | The task's value for option `NAME`; `true` or `false` for a flag. |
| `matrix.KEY` | The task's value for matrix key `KEY`. |
| `env.NAME` | `true` if the variable is set, even to an empty value; `false` if it is unset; a string if it is set to exactly that string. |
| `host.os` | The operating system. |
| `host.arch` | The CPU architecture. |
| `posargs` | `true` when the task receives arguments after `--`. |

So the groups a key can start with are `opt`, `matrix`, `env` and `host`. A list of values matches
any one of them: `env.CI = [false, ""]` means "unset or empty". `host.os` takes `linux`, `macos`,
`windows`, `ios`, `android`, `freebsd`, `netbsd`, `openbsd`, `dragonfly`, `solaris` or `illumos`.
`host.arch` takes `x86`, `x86_64`, `arm`, `aarch64`, `loongarch64`, `m68k`, `mips`, `mips64`,
`powerpc`, `powerpc64`, `riscv64`, `s390x` or `sparc64`. A key or value that can never match, such
as `host.os = "darwin"`, is an error.

Conditions attach to:

- **Commands:** `{ argv = [...], when = {...} }`. A dropped command doesn't run.
- **List items** in `argv`, `groups`, `extras` and `packages`:
  `{ add = [...], when = {...}, else = [...] }` puts the `add` values in place, or the `else`
  values when the condition drops it. `else` is optional.
- **Dependencies:** `{ task = "lint", when = {...} }`. A dropped entry isn't a dependency.
- **Environment values**, in `env` tables: `{ value = "...", when = {...} }`. A dropped value
  leaves whatever was set below it, such as the inherited one.
- **`default`**, which takes a condition table directly.

So a conditional element holds its values under `add` (with `else`) in a list, `task` in
`depends_on`, `value` in `env`, or `argv` for a command, beside its `when` or `unless`.

=== "pyproject.toml"

    ```toml
    --8<-- "examples/pyproject/config-conditions.toml"
    ```

=== "zox.toml"

    ```toml
    --8<-- "examples/config-conditions.toml"
    ```

A condition table means "all of these hold". There is no "or" across keys and no expressions:
logic beyond this belongs in a script that a task runs.

## Placeholders

Placeholders put values into strings. zox replaces them while it plans, so `zox graph` shows the
result, except `{cpus}` and `{tmp}`, which it fills in when the task starts.

| Placeholder | Value | Where |
| --- | --- | --- |
| `{matrix.KEY}` | The task's value for matrix key `KEY`. | `argv`, `env` values, `cwd`, `groups`, `extras`, `packages`, `python`, `depends_on` |
| `{opt.NAME}` | The task's value for option `NAME`. | As `{matrix.KEY}`, and `cpus` |
| `{root}` | The project root, as an absolute path. | As `{matrix.KEY}` |
| `{cpus}` | The CPUs the task reserved. | `argv` and `env` values |
| `{tmp}` | The task's temp directory, as an absolute path. | A task's `argv` and `env` values |
| `{posargs}` | The arguments after `--`, as separate arguments; nothing when there are none. | A whole `argv` item only |

Write `{{` and `}}` for literal braces. An unknown placeholder is an error. Arguments after `--`
and option values are inserted as they are, never expanded.

`{tmp}` is the directory in [`ZOX_TMPDIR`](files.md#variables-zox-sets-for-tasks), which each task
has to itself. zox creates it but never empties it, so a task finds what its last run left there. For
a pytest run that starts clean, use `"--basetemp={tmp}/pytest"`: pytest empties that folder first.
`{tmp}` is an error in the [dev environment](#dev-environment) and in the project environment below,
since the commands of `zox dev` have no such directory.

## Project environment

The top-level `env` table, `[tool.zox.env]` in `pyproject.toml`, sets environment variables for
every task:

=== "pyproject.toml"

    ```toml
    --8<-- "examples/pyproject/config-env.toml"
    ```

=== "zox.toml"

    ```toml
    --8<-- "examples/config-env.toml"
    ```

Each command sees, from lowest to highest precedence: the environment zox was started in, the
project `env`, the task's `env`, and the command's `env`. Here `NUMBA_CACHE_DIR` is set unless it
was already set, and `test` overrides `PYTHONDONTWRITEBYTECODE`. Because the table belongs to no
task, its conditions may test only `env` and `host` keys, and its values may use only `{root}` and
`{cpus}`.

## Task IDs and families

A family is a `[tasks.NAME]` table. Each task in it has an ID: the family name alone when there
is no matrix, and otherwise the family name followed by the task's matrix values, sorted by key:
`test[django=5.2,python=3.13]`.

On the command line, a family name selects every task in the family, an ID selects one task, and
a [set](#sets) name selects what its entries name. Quote IDs in the shell, since `[` and `]` are
special to it: `zox run 'test[python=3.13]'`.

`zox NAME` runs the command `NAME` when there is one, so a family or set named `run`, `init`,
`add`, `ci`, `list`, `graph`, `cache`, `dev` or `help` runs only as `zox run NAME`. A family or set
named `dev` also stops `zox dev`, which says so rather than guess which one you meant.

Family and set names, matrix keys and matrix values can't be empty or contain `,`, `[`, `]`, `=`,
`"`, `\` or control characters. The name `zox-wheel` is reserved for wheel builds.

## TOML versions

zox reads TOML 1.1, in which an inline table may span lines. `pyproject.toml` is read by many
other tools, and most use TOML 1.0 parsers, including Python's `tomllib` before Python 3.15. So in
`pyproject.toml`, keep each inline table on one line, as every example on this site does. When a
table gets too long, use a separate table header instead, as `[tasks.docs.options.device]` does
under [Options](#options).
