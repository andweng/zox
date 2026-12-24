# Add zox to an existing project

If your uv project keeps its tools in a dependency group (`uv add --dev ruff pytest` puts them
there) and you run them by hand, with `uv run pytest` or the same line in a Makefile, `zox init`
turns them into zox tasks. It reads `pyproject.toml`, asks nothing, and adds a `[tool.zox]`
section without changing the rest of the file.

## Run zox init

Take a project with this `pyproject.toml`, whose `dev` group includes its `lint` group:

```toml
--8<-- "examples/other/init/pyproject.toml"
```

Run `zox init` in the project. Without zox installed, `uvx zox@latest init` does the same.

```sh
zox init
```

```text
--8<-- "snippets/output/init.txt"
```

It added these tasks to `pyproject.toml`. The `zox.toml` tab shows the same tasks as
`zox init --zox-toml` writes them, in a new `zox.toml` beside `pyproject.toml`, which it leaves as
it was:

=== "pyproject.toml"

    ```toml
    --8<-- "examples/pyproject/init.toml"
    ```

=== "zox.toml"

    ```toml
    --8<-- "examples/init.toml"
    ```

`zox` now runs all three, the tests on each Python at once. Arguments after `--` go to pytest
in place of `{posargs}`:

```sh
zox run test -- -x
```

`zox init` won't touch a project that already configures zox. To add to one, use `zox add`.

To run the same tasks on every pull request, `zox ci github` or `zox ci gitlab` writes the pipeline:
see [Run in CI](ci.md).

## Why each task looks the way it does

- **The tools.** `zox init` knows ruff (`lint`), mypy, pyright and ty (`type`, the first it
  finds), and pytest (`test`). It writes a task only for a tool that one of your dependency
  groups lists, directly or through `include-group`. Other packages in your groups, such as
  plugins and type stubs, get no task.
- **The groups.** `type` and `test` install the groups `uv run` installs (`dev`, or
  `[tool.uv] default-groups` if you set it) when those have the tool, so mypy and pytest see the
  same packages they see under `uv run`. Otherwise, and for `lint`, a task installs only the
  group that lists its tool: the group named like the task if there is one, else `dev`, else the
  first group that lists it.
- **What gets installed.** ruff doesn't import your code, so `lint` installs no project. `type`
  installs it editable. `test` installs a wheel of your project when it has a build system and a
  `src/` layout, so it tests what your users install; otherwise it installs it editable, as
  `uv run` does. [Test your installed package](installed-package.md) says more.
- **The Pythons.** `test` runs on every CPython that uv can download and `requires-python`
  allows: the newest release of each minor version. Trim the
  [`matrix`](../reference/configuration.md#matrix) if you don't support one. When
  `requires-python` uses something other than `>=`, `>`, `<=` and `<`, such as `==3.12.*`,
  `zox init` sets no Python and says why.
- **mypy.** `mypy .` checks the whole project. If mypy's config sets `files` (in mypy.ini,
  `[tool.mypy]` or setup.cfg), `zox init` writes a bare `mypy`, which checks those.

## Add a task zox init doesn't know

`zox add NAME -- COMMAND` adds one task that runs the command:

```sh
zox add docs -- mkdocs build
```

It picks the task's environment from the command, the first of these that matches:

1. A tool `zox init` knows, run directly or as `python -m TOOL`: the install `zox init` would
   give it, with the group named NAME if that group has the tool, else the groups `zox init`
   would pick.
2. A dependency group named NAME: that group.
3. A group that lists the command's program: that group.
4. `python`, or a program in the project's `.venv` that another package brought, such as
   `sphinx-build` from `sphinx`: the groups `uv run` installs.
5. Anything else: a [host task](host-tasks.md), which runs the program from your `PATH`.

`zox add` says which it chose, and the setting to change. It writes to the config zox reads, or,
in a project without one, to a new `[tool.zox]` section in `pyproject.toml`. To keep your tasks
in a `zox.toml` instead, create an empty `zox.toml` first.

- A task's commands run from the project root, wherever you run `zox add`.
- zox leaves out a leading `uv run`, as in `uv run pytest` copied from a Makefile: inside a task,
  `uv run` would use `.venv` instead of the task's own environment.
- Braces stay as you wrote them, so `find . -exec rm {} +` runs as is, except a `{posargs}`
  argument. Quote it, `'{posargs}'`, so PowerShell passes the braces through:

    ```sh
    zox add e2e -- pytest tests/e2e '{posargs}'
    ```

Everything else, such as options, conditions, `depends_on`, `env` and more matrix keys, you write
in the TOML yourself: [Configuration](../reference/configuration.md) has every setting.
