# Run Node tools

Many Python projects lint their docs with tools from npm, such as markdownlint and a link checker.
A Node task runs them without a `package.json` in your project: you pin Node and each tool in the
config, and zox has pnpm install them into [zox's cache](../reference/files.md#the-cache-directory),
as uv installs a Python task's packages.

## Get pnpm

zox needs pnpm 12.30 or later. pnpm 12 is a single executable that doesn't need Node: it
installs the Node each task asks for.

- Linux and macOS: `curl -fsSL https://get.pnpm.io/install.sh | env PNPM_VERSION=12.30.1 sh -`
- Windows: `winget install -e --id pnpm.pnpm` or `scoop install pnpm`. pnpm's
  [installation page](https://pnpm.io/installation) warns that Windows Defender may block the
  executable its PowerShell script installs.

zox uses `ZOX_PNPM_BIN` when it's set, else `pnpm` on `PATH`, and looks for it only when you
select a Node task. A missing or older pnpm stops the run with exit code 2, before any task
starts.

## Declare the tasks

These two tasks lint every Markdown file in the project root and `docs/`, and check the links in
the README, the contributing guide and `docs/`:

=== "pyproject.toml"

    ```toml
    --8<-- "examples/pyproject/node-tools.toml"
    ```

=== "zox.toml"

    ```toml
    --8<-- "examples/node-tools.toml"
    ```

- `node` is an exact Node version, and each `npm` item is `NAME@VERSION` with an exact version.
  The commands find the tools, and `node`, on `PATH`.
- `linkcheck` sets `default = false`, so a plain `zox` skips it and `zox run linkcheck` runs it.
  Its `allow_failure` keeps a flaky site from failing the run; zox prints a warning instead.
- zox runs no shell, so a glob reaches the tool as written. markdownlint-cli2 expands `*.md`
  itself; markdown-link-check doesn't, so the task names files, and a directory it checks
  recursively.

A project with only Node or host tasks needs no `pyproject.toml`: a `zox.toml` alone marks its
root.

## How the pins hold

pnpm installs the tools' own dependencies by time: each gets the newest version published before
the newest of the task's pins, the Node version included. One cutoff holds for the whole task,
so the same pins install the same packages next month, and a dependency's new release can't
break the task until you move a pin.

The cutoff belongs to the task, not to each tool. Moving one pin, or Node, to a newer release
moves the cutoff, and the other tools' dependencies can move with it. Give a tool a task of its
own when you want its dependencies to stay put.

The pins aren't a lock file. zox commits no checksums to your project, so it trusts the registry
to serve the same files for the same versions, as npm's registry does. A fix in a dependency
reaches you when you move a pin past its release.

zox keeps a task's environment while its pins, its Node and the pnpm version stay the same, and
reinstalls it from scratch when one changes. Moving a pin back resolves again, and gets the
packages it had before.

## What the tools get

- **No install scripts.** pnpm skips the install scripts of every dependency, and the task's log
  lists the ones it skipped after "Packages awaiting approval". Most tools work without them. A
  tool that needs its script fails when it runs; look for that line in its log.
- **No `npm` or `npx`.** The Node that pnpm installs comes without `npm`, `npx` or `corepack`, so
  a tool that calls them fails.
- **zox's settings win.** zox fixes the pnpm settings that decide what installs, such as the
  resolution mode, and leaves out any `pnpm_config_*` variable that would change them.
  [Variables zox removes](../reference/files.md#variables-zox-removes) lists them.

## In a closed network

The rest of your pnpm configuration applies, from pnpm's
[global config](https://pnpm.io/configuring) or `pnpm_config_*` variables: a registry
(`pnpm_config_registry`), a proxy (`HTTPS_PROXY`), and a mirror for the Node download
(`nodeDownloadMirrors`). A project's own `.npmrc` doesn't apply, since the install runs in zox's
cache.

If your organization sets `minimumReleaseAge`, a pin newer than that age fails to install. Pick
an older release, or ask for the tool to be exempted.

## Where pnpm keeps its store

pnpm downloads each package once, into its store, and links it into each task's environment.
Two installs at once can collide in the store, so a run installs one Node task at a time; the
tasks' commands still run in parallel.
That needs the store and zox's cache on one file system. When they aren't, as when
`ZOX_CACHE_DIR` points at another disk, pnpm makes a store at the root of that file system, or
inside each environment, where a reinstall downloads everything again. Set pnpm's store beside
zox's cache to share it:

```sh
export pnpm_config_store_dir=/mnt/fast/pnpm-store ZOX_CACHE_DIR=/mnt/fast/zox
```

[Run in CI](ci.md) shows how to cache the store between CI runs.

## When a Node task isn't the answer

A Node task's tools live in zox's cache, not in your project. A tool that loads a plugin or
preset your project's config names (an ESLint or Prettier plugin, markdownlint-cli2's
`customRules`, a `vitest.config.ts`) looks for it in your project and doesn't find it. A frontend
with its own `package.json` and lock file has its own pnpm setup already.

For those, use a host task. zox prepares nothing for it: its commands run with what is already on
the machine, from the directory `cwd` names:

=== "pyproject.toml"

    ```toml
    --8<-- "examples/pyproject/host-task.toml"
    ```

=== "zox.toml"

    ```toml
    --8<-- "examples/host-task.toml"
    ```

A host task needs no uv, unless it depends on a Python task, and zox never checks that its
programs exist: a missing one fails the task with exit code 127.
