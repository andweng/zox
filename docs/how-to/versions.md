# Test across Python and dependency versions

This page shows how to run your tests on several Python versions and several versions of a
dependency, and how to choose which of those tasks run.

## Make a matrix

A task's `matrix` lists values for one or more keys, and zox makes one task for every combination
of them:

=== "pyproject.toml"

    ```toml
    --8<-- "examples/pyproject/versions-matrix.toml"
    ```

=== "zox.toml"

    ```toml
    --8<-- "examples/versions-matrix.toml"
    ```

- `test` runs on three Python versions. A matrix key named `python` sets the Python each task runs
  on, and uv installs any version you don't have.
- `compat` crosses three Python versions with two numpy versions, and `exclude` drops the two
  pairs that numpy 1.26 can't install. `{matrix.numpy}` puts each task's numpy version into its
  requirement. Testing several versions of one package takes `env_mode = "resolved"`, since
  `uv.lock` pins only one.
- `minimum` installs the lowest version of each direct requirement that your project allows, on
  Python 3.12. That's `resolution = "lowest-direct"`, with `python` set on the task itself. A
  matrix key named `resolution` sets it for each task instead, to test both ends in one family.

Matrix values are strings: write `"3.12"`, not `3.12`.

## Family names and task IDs

`zox list` prints the ID of every task:

```sh
zox list
```

```text
--8<-- "snippets/output/versions-list.txt"
```

Each `[tasks.NAME]` table is a family. A task's ID is the family name, followed by its matrix
values in brackets, sorted by key. A family without a matrix has one task, whose ID is the family
name.

`(default)` marks the tasks a bare `zox` runs. `compat` sets `default = { matrix.python = "3.12" }`,
so by default only its Python 3.12 tasks run, and the rest wait until you ask for them.

## Choose what runs

A family name runs every task in the family, default or not:

```sh
zox run compat
```

`-m KEY=VALUE` keeps the tasks whose matrix has that value. Repeat it with the same key to allow
several values, or with different keys to require all of them:

```sh
zox run test -m python=3.12 -m python=3.13
zox run compat -m numpy=2.3 -m python=3.14
```

With no target, `-m` moves the default tasks instead. This runs each default task on Python 3.13,
including `compat`, whose default is 3.12. `minimum` has no `python` key, so it runs as usual:

```sh
zox -m python=3.13
```

An ID runs exactly one task. Quote it, since `[` and `]` are special to the shell:

```sh
zox run 'compat[numpy=2.3,python=3.14]'
```

`zox graph` takes the same arguments and prints the plan without running it, so you can check a
selection first.
