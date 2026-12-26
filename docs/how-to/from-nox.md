# Coming from nox

This page maps nox's concepts to zox's, and shows what becomes of the Python logic in a
noxfile.

## The concepts, mapped

| nox | zox |
| --- | --- |
| A session | A task |
| `python=[...]` on a session | A [`matrix`](../reference/configuration.md#matrix) key named `python` |
| `@nox.parametrize` | [`matrix`](../reference/configuration.md#matrix) |
| `session.install(...)` | [`groups`](../reference/configuration.md#groups) with a `uv.lock`, or [`packages`](../reference/configuration.md#packages) with `env_mode = "resolved"` and no lock file |
| `session.install(".")`, `session.install("-e", ".")` | `package = "wheel"`, `package = "editable"`: see [`package`](../reference/configuration.md#package) |
| `session.run(...)` | [`commands`](../reference/configuration.md#commands) |
| `session.run(..., external=True)` | [`external`](../reference/configuration.md#external), a list of programs |
| `session.posargs` | `{posargs}` |
| `session.create_tmp()` | [`{tmp}`](../reference/configuration.md#placeholders), which zox never empties |
| `session.env`, `env=` | [`env`](../reference/configuration.md#env) |
| `requires=` | [`depends_on`](../reference/configuration.md#depends_on) |
| `tags=`, `nox -t NAME` | A [set](../reference/configuration.md#sets), run as `zox run NAME` |
| `nox.options.sessions`, `default=False` | [`default`](../reference/configuration.md#default) |
| `nox.options.default_venv_backend = "uv"` | Nothing to set: zox always uses uv |
| `venv_backend="none"`, `python=False` | A [host task](host-tasks.md), with `runtime = "host"` |
| `nox -s NAME` | `zox run NAME` |

## Logic becomes config, or a script

A noxfile is a Python program, so a session can branch on anything. A zox config is data: zox
works out its whole plan before it runs anything, and `zox graph` prints that plan. So the logic in
a noxfile takes one of two forms in zox:

- **A choice** that depends on the command line, the environment, the matrix or the host becomes
  an [option or a condition](options.md). `if "CI" in os.environ` becomes
  `when = { env.CI = true }`.
- **Work** such as reading files or computing values stays in Python, in an ordinary script that a
  task runs.

## An example

This noxfile lints, tests on three Python versions, checks two numpy versions, and checks the
changelog:

```python
--8<-- "examples/other/from-nox/noxfile.py"
```

Here it is in zox:

=== "pyproject.toml"

    ```toml
    --8<-- "examples/pyproject/from-nox.toml"
    ```

=== "zox.toml"

    ```toml
    --8<-- "examples/from-nox.toml"
    ```

The `changelog` session's logic moved into `scripts/check_changelog.py`:

```python
--8<-- "examples/scripts/check_changelog.py"
```

What changed:

- `tests` gets a matrix of three Python versions. `session.install(".")` became
  `package = "wheel"`, and pytest moved into the `test` dependency group.
- The `if "CI"` branch became a list item that zox adds only when `CI` is set. `{matrix.python}`
  takes the place of `session.python` in the file name.
- `session.posargs or ["tests"]` became a list item that zox adds only when no arguments follow
  `--`.
- `compat` installs a different numpy in each task, and a lock file pins only one. So it uses
  `env_mode = "resolved"`, with the version in its requirement from `{matrix.numpy}`.
- `nox.options.sessions` left out `compat` and `changelog`, so they set `default = false`. Run
  them by name.

Move what the sessions install into dependency groups, which also writes `uv.lock`:

```sh
uv add --group lint ruff
uv add --group test pytest
```

## Run it

| nox | zox |
| --- | --- |
| `nox` | `zox` |
| `nox -s lint` | `zox run lint` |
| `nox -s tests-3.12` | `zox run tests -m python=3.12` |
| `nox -P 3.12 -s tests` | `zox run tests -m python=3.12` |
| `nox -s "compat(numpy='2.3')"` | `zox run 'compat[numpy=2.3]'` |
| `nox -s tests -- -k slow` | `zox run tests -- -k slow` |
| `nox -j auto --allow-parallel` | `zox` |
| `nox -x` | `zox --fail-fast` |
| `nox -l` | `zox list` |

## Differences to watch for

- **Tasks run in parallel by default,** sharing a pool of CPUs. nox runs one session at a time
  unless you pass `-j` and the session allows it. Two tasks that write the same file need
  different file names, as the JUnit report above has.
- **Every task has an environment.** A session with `python=False` runs on your system's Python;
  a zox task without `package` or `groups` still gets an environment, with only Python in it.
- **Your environment passes through in full,** as it does in nox.
