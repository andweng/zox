# Getting started

This page takes you from nothing to a passing run of your own tasks: a linter, then a test suite
on three Python versions. It takes about five minutes.

You need [uv](https://docs.astral.sh/uv/) 0.8.0 or later, on Linux, macOS or Windows.

## Install zox

```sh
uv tool install zox
```

To try zox without installing it, put `uvx` in front of each `zox` command on this page:
`uvx zox list`.

Without uv, or with only PyPI to install from, install zox with pipx or pip and its `uv` extra,
which brings uv along. zox runs the uv installed beside it:

```sh
pipx install 'zox[uv]'
```

On Windows, where pipx copies zox instead of linking to it, add `--include-deps` so that pipx puts
uv on `PATH` too.

zox comes ready to run on Linux (x86-64 and ARM64, with glibc 2.17 or later, or musl, as on
Alpine), macOS (Intel and Apple silicon) and Windows (x64 and ARM64). Anywhere else, such as on
a 32-bit system, uv has to build zox from source, which needs [Rust](https://rustup.rs/): with it,
`uv tool install zox` and `cargo install --locked zox` both work.

### Turn on tab completion

With zox installed, your shell can complete the names of your tasks, their options and the
values of `-m`. Add the line for your shell to its startup file, then open a new shell:

=== "bash"

    ```sh
    echo 'source <(ZOX_COMPLETE=bash zox)' >> ~/.bashrc
    ```

=== "zsh"

    zsh's completion system has to be on first. If your `~/.zshrc` doesn't run `compinit`
    already, as a fresh one on macOS doesn't, add the first line too:

    ```sh
    echo 'autoload -Uz compinit && compinit' >> ~/.zshrc
    echo 'source <(ZOX_COMPLETE=zsh zox)' >> ~/.zshrc
    ```

=== "fish"

    ```fish
    echo 'ZOX_COMPLETE=fish zox | source' >> ~/.config/fish/completions/zox.fish
    ```

=== "PowerShell"

    ```powershell
    Add-Content $PROFILE '$env:ZOX_COMPLETE = "powershell"; zox | Out-String | Invoke-Expression; Remove-Item Env:\ZOX_COMPLETE'
    ```

## Set up a project

Already have a uv project? [Add zox to an existing project](how-to/existing-project.md)
shows `zox init`, which writes tasks for the tools in its dependency groups.

Start a project with uv. `--package` gives it a `src/hello` package and a build system, which
zox needs to build a wheel of it later on:

```sh
uv init --package hello
cd hello
```

`uv init` sets `requires-python` to the Python it found, which may be newer than the versions
you're about to test. Open `pyproject.toml` and lower it to cover them:

```toml
requires-python = ">=3.12"
```

Then add ruff and pytest to the project's `dev` dependency group, which also writes `uv.lock`:

```sh
uv add --dev ruff pytest
```

Finally, give pytest something to test. Save this as `tests/test_hello.py`:

```python
--8<-- "tools/demo/hello/tests/test_hello.py"
```

## Add a lint task

zox reads its tasks from the `[tool.zox]` table of `pyproject.toml`, or from a `zox.toml` file
beside it. Add a `lint` task:

=== "pyproject.toml"

    ```toml
    --8<-- "examples/pyproject/hello-lint.toml"
    ```

=== "zox.toml"

    ```toml
    --8<-- "examples/hello-lint.toml"
    ```

`groups = ["dev"]` installs the `dev` group, and nothing else, from `uv.lock`. Installing from
the lock file is zox's default, so the task gets the same versions on every machine. If you'd
rather list a task's requirements in the task itself, with no lock file, as tox and nox do, use
`env_mode = "resolved"` with `packages`; see [Configuration](reference/configuration.md#env_mode).

## Run it

```sh
zox
```

With no arguments, zox runs every default task, and a task is a default unless you set
[`default`](reference/configuration.md#default) to say otherwise. The first run builds the
task's environment, so it takes a few seconds; later runs reuse it. Environments live in zox's
cache, outside your project, so linters and build tools that walk your project never walk them.

```text
--8<-- "snippets/output/hello-lint.txt"
```

## Add a test matrix

Add a `test` task below `lint`, to run pytest on three Python versions:

=== "pyproject.toml"

    ```toml
    --8<-- "examples/pyproject/hello-test.toml"
    ```

=== "zox.toml"

    ```toml
    --8<-- "examples/hello-test.toml"
    ```

A `matrix` makes one task per value: the `test` family now holds three tasks. A matrix key named
`python` also picks the Python each one runs on. `package = "wheel"` builds a wheel of your
project and installs it into each test environment, so the tests run against what a user would
install rather than against your checkout. `{posargs}` is where arguments after `--` go; see
[the last step](#pass-arguments-to-a-tool).

## List the tasks

```sh
zox list
```

```text
--8<-- "snippets/output/hello-list.txt"
```

Each line is a task ID. A task in a matrix has its matrix values in brackets.

## Run one task

Name a family to run its tasks, and use `-m` to pick matrix values:

```sh
zox run test -m python=3.12
```

zox builds a wheel of your project on Python 3.12, then the task's environment, and shows each
step's output as it goes. Here is the end of it, from the moment pytest starts:

```text
--8<-- "snippets/output/hello-test.txt"
```

You can also name one task by its ID. Quote it, because brackets mean something to your shell:

```sh
zox run 'test[python=3.12]'
```

## Run everything in parallel

```sh
zox
```

zox runs all four tasks at once, as far as your CPUs allow, and draws a live display of them in
your terminal. A failing task shows the end of its output as it happens, and a table of results
follows at the end. Here it is on a project where one test fails:

<figure class="clip" markdown>
  <video loop muted playsinline controls poster="../media/home.png" aria-describedby="home-clip">
    <source src="media/home.webm" type="video/webm">
    <source src="media/home.mp4" type="video/mp4">
  </video>
  <figcaption id="home-clip">zox runs lint and a three-version test matrix at once. One test task fails, its output appears, and a table of results ends the run.</figcaption>
</figure>

In a pipe or in CI, zox prints plain lines instead of the live display.

## When a task fails

Suppose you change the greeting in `src/hello/__init__.py` and forget the test:

```python
--8<-- "tools/demo/hello-fail/src/hello/__init__.py"
```

Run the test again:

```sh
zox run test -m python=3.12
```

```text
--8<-- "snippets/output/hello-fail.txt"
```

zox exits with code 1, and the table at the end names the task that failed and its log. Each
run gets its own directory in `.zox/logs/`, holding a log for every task, the plan the run
followed, and `report.json`, which records every task's outcome, timings and log for scripts
and CI. Here is part of the failed task's entry:

```json
--8<-- "snippets/json/hello-fail-report.json"
```

[Files and environment variables](reference/files.md) describes every field.

Put the greeting back to `Hello from hello!` before you go on.

## See the plan

zox works out its whole plan before it runs anything: every task, its environment and its
commands, with every value filled in. `zox graph` prints that plan without running it. Here it is
as a diagram, from `zox graph --format dot`:

```mermaid
--8<-- "snippets/plans/hello-plan.mmd"
```

Each test task waits for a wheel built on its own Python version. `zox graph` prints the plan as
JSON by default; here is the part of it for `test[python=3.12]`:

```json
--8<-- "snippets/json/hello-test-json.json"
```

## Pass arguments to a tool

Arguments after `--` go to every task that has `{posargs}` in a command:

```sh
zox run test -m python=3.12 -- -k main
```

```text
--8<-- "snippets/output/hello-posargs.txt"
```

## Next steps

- [Coming from tox](how-to/from-tox.md) and [Coming from nox](how-to/from-nox.md) map what you
  know to zox, and move a real config across.
- [Test across Python and dependency versions](how-to/versions.md) and
  [Run in CI](how-to/ci.md) take this project further; `zox ci github` or `zox ci gitlab` writes
  the pipeline.
- [Concepts](concepts.md) explains how zox plans, schedules and stops a run.
- [Why zox](why.md) compares zox with tox and nox, with measurements.
- [Configuration](reference/configuration.md) describes every key a task can have.
- [Command line](reference/cli.md) lists every command and flag.
