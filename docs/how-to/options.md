# Options and conditions

This page shows how to give a task named arguments on the command line, and how to change what a
task runs depending on those arguments, the environment, the matrix or the host.

This config, from a data science project whose docs build on a CPU or a GPU, uses each of them:

=== "pyproject.toml"

    ```toml
    --8<-- "examples/pyproject/options-and-conditions.toml"
    ```

=== "zox.toml"

    ```toml
    --8<-- "examples/options-and-conditions.toml"
    ```

## Declare options

A task declares its options under `options`, each with a `type`, a `default` and a line of
`help`. The types are `flag`, `str`, `int` and `choice`. A default can be a value, an environment
variable, `{ env = "NAME" }`, or a file in the project, `{ file = "PATH" }`. A list of them is
tried in order, so `docs` builds for the device in `DATAEVAL_NOX_UV_EXTRAS_OVERRIDE`, then the one
in `.cuda-version`, then the CPU.

`device` has its own `[tasks.docs.options.device]` table because it is too long for one line, and
an inline table in `pyproject.toml` must fit on one.

`TARGET --help` lists a task's options, with their defaults:

```sh
zox run docs --help
```

```text
--8<-- "snippets/output/options-help.txt"
```

## Pass options

Options follow their task on the command line. A flag takes `--name` to turn it on and `--no-name`
to turn it off:

```sh
zox run docs --device cu126 --skip
zox run test --workers 8 --clear-cache
zox run lint --no-check
```

With several targets, each option goes to the target before it:

```sh
zox run lint --check test --workers 2
```

## Use an option's value

`{opt.NAME}` puts an option's value into a command, a requirement or another key. `test` reserves
as many CPUs as it has workers with `cpus = "{opt.workers}"`, and pytest gets that number through
`{cpus}`. `docs` installs the extra named by `{opt.device}`.

## Add conditions

A condition keeps or drops part of a task. `when` keeps it only if every key matches, and `unless`
drops it if every key matches. A condition can test an option (`opt.NAME`), a matrix value
(`matrix.KEY`), an environment variable (`env.NAME`), the host (`host.os`, `host.arch`), and
whether arguments follow `--` (`posargs`). The config above uses them like this:

- **A flag only in CI.** `lint`'s `check` option defaults to on when `CI` is set and not empty.
  It adds `--check`, so CI checks the formatting; otherwise `else` puts `.` in its place, and
  `ruff` fixes the files.
- **A dependency only outside CI.** `test` waits for `lint` when `CI` is unset or empty, as
  `[false, ""]` says: a list matches any of its values. In CI, the tests don't wait for `lint`.
- **A command on request.** `test` clears its cache first only with `--clear-cache`.
- **Defaults for `{posargs}`.** `doctest` adds its paths only when no arguments follow `--`.
- **Extras for each device.** `docs` installs the `onnx` extra on the CPU, and `onnx-cu126` or
  `onnx-cu130` on a GPU.

Conditions attach to commands, to list items, to `depends_on` entries and to environment values.
There is no "or" across keys and no expressions; logic beyond that belongs in a script that a task
runs. [Conditions](../reference/configuration.md#conditions) lists every key and where each can
go.

## See what a task resolves to

zox applies options and conditions while it plans, before anything runs. `zox graph` shows the
result:

```sh
zox graph docs --device cu126
```

Here is part of what it prints:

```json
--8<-- "snippets/json/options-graph.json"
```

`device` holds the value you gave, and records that it came from the command line; `skip` kept
its default, so the cache-fetching command is in the plan.

## Set variables for every task

The top-level `[env]` table sets environment variables for every task. Here it points Numba's
cache into the project, unless you set `NUMBA_CACHE_DIR` yourself. A task's own `env` overrides
it, and a command's `env` overrides both. See
[Project environment](../reference/configuration.md#project-environment).

## Placeholders

| Placeholder | Value |
| --- | --- |
| `{opt.NAME}` | The task's value for option `NAME` |
| `{matrix.KEY}` | The task's value for matrix key `KEY` |
| `{root}` | The project root, as an absolute path |
| `{cpus}` | The CPUs the task reserved |
| `{tmp}` | The task's temp directory, as an absolute path |
| `{posargs}` | The arguments after `--` |

[Placeholders](../reference/configuration.md#placeholders) says where each one can go.
