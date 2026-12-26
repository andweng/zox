# Coming from tox

This page maps tox's concepts to zox's and walks through moving a `tox.toml` to zox.

## The concepts, mapped

| tox | zox |
| --- | --- |
| An environment and its factors | A task and its [`matrix`](../reference/configuration.md#matrix) |
| `env_list` | The tasks a bare `zox` runs: every task, unless it sets [`default`](../reference/configuration.md#default) |
| `base_python` | [`python`](../reference/configuration.md#python) |
| `deps` | [`groups`](../reference/configuration.md#groups) with a `uv.lock`, or [`packages`](../reference/configuration.md#packages) with `env_mode = "resolved"` and no lock file: see [Dependencies](#dependencies) |
| `set_env` | [`env`](../reference/configuration.md#env), or the [project environment](../reference/configuration.md#project-environment) for every task |
| `pass_env` | Nothing to set: zox passes your whole environment through, as nox does |
| `allowlist_externals` | [`external`](../reference/configuration.md#external). It only turns off a warning: a task can run any program on `PATH` |
| An environment that only runs programs from outside it, with no `deps` | A [host task](host-tasks.md), with `runtime = "host"` and no environment |
| `depends` | [`depends_on`](../reference/configuration.md#depends_on) |
| `labels`, `tox -m NAME` | A [set](../reference/configuration.md#sets), run as `zox run NAME` |
| `skip_install`, `package`, `use_develop` | [`package`](../reference/configuration.md#package): `none`, `editable`, `wheel` or `sdist` |
| `{posargs}` | `{posargs}` |
| `{env_tmp_dir}` | [`{tmp}`](../reference/configuration.md#placeholders), which zox doesn't empty before each run |
| `tox -e NAME` | `zox run NAME` |
| `tox -p` | `zox`: tasks run in parallel by default |

## An example

This `tox.toml` lints, type-checks and runs the tests on three Python versions:

```toml
--8<-- "examples/other/from-tox/tox.toml"
```

Here it is in zox:

=== "pyproject.toml"

    ```toml
    --8<-- "examples/pyproject/from-tox.toml"
    ```

=== "zox.toml"

    ```toml
    --8<-- "examples/from-tox.toml"
    ```

What changed:

- The three `py3*` environments became one `test` task with a matrix. Its tasks are
  `test[python=3.12]`, `test[python=3.13]` and `test[python=3.14]`.
- In tox, `[env_run_base]` applies to every environment, so `type` installs the project as a
  wheel and every environment gets `PYTHONDEVMODE`. In zox, each task says what it installs, and
  the top-level `[env]` table sets variables for every task.
- `lint` drops `skip_install`: zox installs your project only into tasks that set `package`.
- tox's default for `{posargs}` became a list item that zox adds only when no arguments follow
  `--`. See [Conditions](../reference/configuration.md#conditions).
- `pass_env` is gone. `CI` and `GITHUB_*` reach every task, along with the rest of your
  environment.

## Dependencies

tox installs each environment's `deps` when it builds the environment. zox gives you two ways to
do the same.

**From a lock file, zox's default.** Move each environment's `deps` into a
[dependency group](https://docs.astral.sh/uv/concepts/projects/dependencies/#dependency-groups)
in `pyproject.toml`:

```sh
uv add --group lint ruff
uv add --group type mypy
uv add --group test "pytest>=8"
```

`uv add` writes the groups and `uv.lock`. Each task lists its groups, and every machine that runs
it installs the versions the lock pins. Commit `uv.lock`.

**Without a lock file, as tox does.** Set `env_mode = "resolved"` and list requirements under
`packages`. zox resolves them from scratch on every run:

=== "pyproject.toml"

    ```toml
    --8<-- "examples/pyproject/config-resolved.toml"
    ```

=== "zox.toml"

    ```toml
    --8<-- "examples/config-resolved.toml"
    ```

## Run it

| tox | zox |
| --- | --- |
| `tox` | `zox` |
| `tox -e lint` | `zox run lint` |
| `tox -e py312` | `zox run test -m python=3.12` |
| `tox -e py312 -- -k slow` | `zox run test -m python=3.12 -- -k slow` |
| `tox -p` | `zox` |
| `tox list` | `zox list` |
| `tox config` | `zox graph` |

## Differences to watch for

- **Your project is installed only where you ask.** tox installs it into every environment unless
  you set `skip_install`. zox installs it only into tasks that set `package`.
- **A dependency runs even when you didn't select it.** If `test` has `depends_on = ["lint"]`,
  `zox run test` runs `lint` first. tox's `depends` only orders the environments you selected.
- **Tasks run in parallel,** sharing a pool of CPUs. Two tasks that write the same file need
  different file names, as with `{matrix.python}` in a file name.
- **Your environment passes through in full.** A variable set in your shell reaches every task.
  Set it in a task's `env` to override it.
- **Resolved requirements move.** tox installs `deps` again only when the list changes, so its
  versions stay put until you recreate the environment. With `env_mode = "resolved"`, zox
  resolves on every run, so a new release can reach your next run.
- **uv is built in.** There's no plugin to install, and no `tox-uv` to configure.
