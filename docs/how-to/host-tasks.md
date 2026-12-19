# Run other tools

Not every check a Python project runs comes from PyPI. Its docs may be linted by tools from npm,
a native extension tested with `cargo`, or a frontend tested with its own package manager. Host
tasks put these checks in the same plan as your Python tasks: they show in `zox list` and
`zox graph`, run in parallel with the rest, can wait for other tasks or be waited on, and end up
in the same report.

## Declare a host task

A host task sets `runtime = "host"`. zox builds no environment for it: its commands run with the
programs already on the machine, found on your `PATH`.

=== "pyproject.toml"

    ```toml
    --8<-- "examples/pyproject/host-task.toml"
    ```

=== "zox.toml"

    ```toml
    --8<-- "examples/host-task.toml"
    ```

- `cwd` runs a task's commands from a folder of the project.
- `cpus = 4` reserves four of zox's CPUs for the task, and `{cpus}` passes that number to
  `cargo`. Without `cpus`, a task reserves one.
- A host task needs no uv, unless it depends on a Python task. A project with only host tasks
  needs no `pyproject.toml` either: a `zox.toml` alone holds its config.
- zox doesn't check that a host task's programs exist. A missing one fails the task with exit
  code 127.
- The keys that shape a Python environment, such as `python` and `groups`, are an error on a host
  task. [`runtime`](../reference/configuration.md#runtime) lists them.

A host task's commands see your environment, the project's and the task's `env`, and the
[variables zox sets](../reference/files.md#variables-zox-sets-for-tasks) for every task, such as
`ZOX_TMPDIR`.

## Run Node tools with npx

npx comes with Node. It downloads an npm package into npm's cache and runs it, so a Node tool
needs no `package.json` in your project. These tasks lint every Markdown file in the project root
and `docs/`, and check the links in the README, the contributing guide and `docs/`:

=== "pyproject.toml"

    ```toml
    --8<-- "examples/pyproject/node-tools.toml"
    ```

=== "zox.toml"

    ```toml
    --8<-- "examples/node-tools.toml"
    ```

- Pin each tool to an exact version, `NAME@VERSION`, so every machine runs the same release of it.
  `--yes` tells npx to download the tool without asking.
- zox runs no shell, so a glob reaches the tool as written. markdownlint-cli2 expands `*.md`
  itself; markdown-link-check doesn't, so its task names files, and a folder, which it checks
  recursively.
- `linkcheck` sets `default = false`, so a plain `zox` skips it and `zox run linkcheck` runs it.
  Its `allow_failure` makes a dead link, or a flaky site, a warning rather than a failed run.
- On Windows, npx is a batch file, `npx.cmd`. zox runs it like any other program, passes spaces,
  `%` and `&` in its arguments through unchanged, and Ctrl+C stops it and the tool it started.

Install Node as you would any other tool: from [nodejs.org](https://nodejs.org/en/download),
with a version manager such as nvm, or from your package manager. Without it, these tasks fail
with `command not found: npx`. [Run in CI](ci.md#tools-for-host-tasks) shows how to pin Node in
CI.

## What a version pins

`npx tool@1.2.3` pins the tool, not the packages it depends on. Where npm's cache doesn't hold the
tool yet, as on a fresh CI runner, npx resolves its dependencies again, to the newest versions
their ranges allow. A dependency's new release can then change what runs, or break it, with no
change in your project.

That's often fine for a linter. When it isn't, lock the tools.

## Lock the tools

A lock file pins every package the tools need. Give the tools a folder of their own, such as
`tools/`, with a `package.json` that names them:

```json
{
  "private": true,
  "devDependencies": {
    "markdownlint-cli2": "0.25.0",
    "markdown-link-check": "3.15.0"
  }
}
```

Run `npm install --prefix tools` once, commit `tools/package.json` and the
`tools/package-lock.json` it writes, and add `tools/node_modules/` to `.gitignore`. Then one task
installs the tools, and the others wait for it:

=== "pyproject.toml"

    ```toml
    --8<-- "examples/pyproject/node-tools-locked.toml"
    ```

=== "zox.toml"

    ```toml
    --8<-- "examples/node-tools-locked.toml"
    ```

- `npm ci` installs exactly what the lock file holds, and checks every package against the lock
  file's checksum. With npm's cache warm, it takes about a second.
- `npx --no --prefix tools` runs a tool from `tools/node_modules`, in the project root. `--no`
  makes npx fail rather than download a tool the lock file doesn't hold.
- Naming one of the lint tasks, as in `zox run markdownlint`, runs `tools` first too.
- A pattern such as `**/*.md` reaches into `tools/node_modules`. `#tools/node_modules` is how
  markdownlint-cli2 leaves a folder out; other tools have their own way.
- A tool's plugins go in the same `package.json`, where the tool finds them, such as the rules
  markdownlint-cli2's `customRules` names.
- Dependabot and Renovate update `tools/package-lock.json` as they do any npm lock file. Point
  Dependabot at it with `directory: "/tools"`.
