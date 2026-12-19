# Set up a dev environment

`zox dev` builds the environment you work in: the `.venv` that your editor and `uv run` use. The
project declares what there is to choose, such as the Python version or a CPU or CUDA build of
PyTorch. `zox dev` asks once, builds with `uv sync`, and remembers your answers for next time.

## When you don't need zox dev

If there's nothing to choose, with one Python and no build variants, `uv sync` builds the same
environment. Keep using it.

`zox dev` earns its place when developers pick between builds that exclude each other, like cpu
or CUDA torch. uv can pin a Python for a checkout, but it can't remember extras. It also helps
when tasks should follow those picks, or when setup commands should run after the build. Either
way, the build itself is always `uv sync`.

## Declare the choices

This config is from a data science project that builds for a CPU or one of two CUDA versions:

=== "pyproject.toml"

    ```toml
    --8<-- "examples/pyproject/dev.toml"
    ```

=== "zox.toml"

    ```toml
    --8<-- "examples/dev.toml"
    ```

The `dev` table takes a task's keys: `python`, `groups`, `extras`, `env_mode`, `commands` and
`options`, with the same conditions and `{opt.NAME}` placeholders. The project is always
installed editable. Without `groups`, you get uv's default groups (`dev`, unless
`[tool.uv] default-groups` says otherwise).
[Dev environment](../reference/configuration.md#dev-environment) lists every key.

Here `device` picks the PyTorch extra, and the matching `onnx` one. `commands` installs the
pre-commit hooks once the environment is built.

## Answer the questions

Each option's value comes from the first of these that has one:

1. a flag: `zox dev --device cu130 --python 3.12`;
2. the answer you saved last time, in `.zox/dev.toml`;
3. a question, when zox runs in a terminal;
4. the option's default.

The first run in a terminal asks about each option. Enter keeps the value in parentheses, which
is the option's default, and says where it came from when that isn't the config:

```text
$ zox dev
python  Python version [3.11/3.12/3.13/3.14] (3.11): 3.12
device  PyTorch build [cpu/cu126/cu130] (cu130, from .cuda-version):
uv sync --locked --python 3.12 --extra cu130 --extra opencv --extra onnx-cu130
…
Pinned Python 3.12 in .python-version
pre-commit install
…
Built .venv/bin/python (Python 3.12) with python=3.12 device=cu130; answers saved in .zox/dev.toml
```

The next run asks nothing:

```text
$ zox dev
Using saved answers: python=3.12 device=cu130 (--ask to change)
```

A flag changes one answer and keeps the rest. `zox dev --ask` asks every question again, and
Enter keeps your saved answer. When none of an option's defaults gives a value, such as an
environment variable that isn't set, its question shows nothing in parentheses, and needs an
answer.

Without a terminal, as in CI or with input piped in, zox never asks: give flags, or let the
defaults stand. `--ask` there is an error. In Git Bash, zox can ask only when Git Bash gives
programs a console; see [Git Bash](windows.md#git-bash).

## Choose where it builds

`zox dev` builds in the first of:

1. `--path DIR`, from the current directory, for this run only;
2. the folder in `UV_PROJECT_ENVIRONMENT`, from the project root, as uv reads it;
3. `.venv` in the project root.

zox doesn't remember `--path`. To build somewhere else every time, set `UV_PROJECT_ENVIRONMENT`,
which also points `uv run` there.

When `python` is set, zox writes the version it built with to `.python-version`, as
`uv python pin` does. Without the pin, the next `uv run` would see a different Python wanted and
rebuild the environment, losing your extras. If your project commits `.python-version`, the change
shows up in git. A `--path` build leaves the pin alone, since `uv run` doesn't use that folder.

A `UV_PYTHON` in your shell beats `.python-version`. If it names a different version from
`python`, zox warns you that `uv run` will rebuild with it. Without `python`, zox builds with your
`UV_PYTHON`, as `uv sync` would.

## Let tasks follow your answers

A task option can default to what `zox dev` saved, with `{ dev = "NAME" }`. In the example,
`zox run test` installs the PyTorch build you chose. Before you've run `zox dev`, it falls through
to `cpu`, and a flag still wins: `zox run test --device cpu`.

## Live alongside uv

- `uv run` keeps the extras `zox dev` installed. A plain `uv sync` removes them, so run `zox dev`
  again afterwards.
- `zox dev` builds from `uv.lock` and fails if it's out of date. After you edit
  `pyproject.toml`, run `uv lock` first, or set `env_mode = "frozen"` to build from the lock as
  it is.
- If `uv sync` fails, zox saves nothing. If a command fails, the answers are already saved, and
  zox exits with 1.

Run zox from outside the environment it builds. If zox is installed in `.venv`, rebuilding could
delete it mid-run, so it stops:

```text
zox: error: zox is running from .venv, the environment `zox dev` rebuilds
  run it with uvx instead: uvx zox dev
```
