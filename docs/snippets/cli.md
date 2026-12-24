<!-- Generated from zox's command line by `cargo test --test docs bless -- --ignored`. -->

## `zox`

A uv-native Python task runner that resolves its plan before running anything.

```text
zox [OPTIONS] [TARGET [OPTION]...]...
zox <COMMAND>
```

- [`zox run`](#zox-run): Run the selected tasks (the default command).
- [`zox init`](#zox-init): Write tasks for the tools in the project's dependency groups.
- [`zox add`](#zox-add): Add a task that runs COMMAND, given after `--`.
- [`zox ci`](#zox-ci): Write a CI pipeline that runs the project's default tasks.
- [`zox list`](#zox-list): List every task in declaration order.
- [`zox graph`](#zox-graph): Print the exact plan `run` would execute.
- [`zox dev`](#zox-dev): Build the project's dev environment (.venv by default) from the choices in [dev].
- [`zox cache`](#zox-cache): List or remove the environments zox has built for your projects.

## `zox run`

Run the selected tasks (the default command).

```text
zox run [OPTIONS] [TARGET [OPTION]...]...
```

- `TARGET [OPTION]...`: Task families, task IDs or sets, each followed by its options (`TARGET --help` lists them); defaults to tasks with `default = true`. Arguments after `--` go to `{posargs}`.
- `-m KEY=VALUE`: Matrix filter, repeatable: values for one key are ORed, keys are ANDed.
- `--parallel N`: The most tasks to run at once (default: as many as the CPU pool fits).
- `--fail-fast`: Cancel running tasks and start no more after the first failure.
- `--tail N`: Output lines under each running task in the live display (0 for none). Default: `5`.
- `--verbose`: Stream every output line with a task prefix instead of the live display.

## `zox init`

Write tasks for the tools in the project's dependency groups.

```text
zox init [OPTIONS]
```

- `--zox-toml`: Write zox.toml beside pyproject.toml instead of a [tool.zox] table.

## `zox add`

Add a task that runs COMMAND, given after `--`.

```text
zox add <NAME> -- <COMMAND>...
```

- `NAME`: The task's name.

## `zox ci`

Write a CI pipeline that runs the project's default tasks.

```text
zox ci <github|gitlab>
```

- `HOST`: Where the pipeline runs. Values: `github`, `gitlab`.

## `zox list`

List every task in declaration order.

```text
zox list
```

## `zox graph`

Print the exact plan `run` would execute.

```text
zox graph [OPTIONS] [TARGET [OPTION]...]...
```

- `TARGET [OPTION]...`: Task families, task IDs or sets, each followed by its options (`TARGET --help` lists them); defaults to tasks with `default = true`. Arguments after `--` go to `{posargs}`.
- `-m KEY=VALUE`: Matrix filter, repeatable: values for one key are ORed, keys are ANDed.
- `--format FORMAT`: What to print: the plan as JSON, or its dependency graph as Graphviz DOT. Default: `json`. Values: `json`, `dot`.

## `zox dev`

Build the project's dev environment (.venv by default) from the choices in [dev].

```text
zox dev [OPTIONS] [--OPTION VALUE]...
```

- `--path DIR`: Build in DIR, this once, instead of .venv or $UV_PROJECT_ENVIRONMENT.
- `--ask`: Ask for every option again instead of reusing the answers saved in .zox/dev.toml.
- `--OPTION VALUE`: The options [dev] declares (`zox dev --help` lists them).

## `zox cache`

List or remove the environments zox has built for your projects.

```text
zox cache <COMMAND>
```

- [`zox cache list`](#zox-cache-list): List every project with a cache, the disk space it uses, and when a run last used it.
- [`zox cache clean`](#zox-cache-clean): Remove the current project's cache, or each named project's.

## `zox cache list`

List every project with a cache, the disk space it uses, and when a run last used it.

```text
zox cache list
```

## `zox cache clean`

Remove the current project's cache, or each named project's.

```text
zox cache clean [PROJECT]...
```

- `PROJECT`: A project directory, as `zox cache list` shows it; the project need not exist.
