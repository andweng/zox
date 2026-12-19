# Run in CI

This page shows how to run zox in GitHub Actions and GitLab CI/CD, and what to expect from its
output, its report and its exit code there.

## GitHub Actions

This workflow installs uv, runs every default task, and keeps the run's report:

```yaml
name: checks
on: [push, pull_request]

jobs:
  zox:
    runs-on: ubuntu-latest
    env:
      FORCE_COLOR: "1"
    steps:
      - uses: actions/checkout@v7
      - uses: astral-sh/setup-uv@v10
      - run: uvx zox
      - uses: actions/upload-artifact@v7
        if: always()
        with:
          name: zox-report
          path: .zox/logs/*/report.json
```

There's no step to install Python: uv installs each version your tasks ask for.

## GitLab CI/CD

This job runs in one of [uv's images](https://docs.astral.sh/uv/guides/integration/docker/#available-images),
runs every default task, and keeps the run's report:

```yaml
zox:
  image: ghcr.io/astral-sh/uv:trixie-slim
  variables:
    FORCE_COLOR: "1"
    UV_CACHE_DIR: .uv-cache
    UV_LINK_MODE: copy
  cache:
    key:
      files: [uv.lock]
    paths: [.uv-cache]
  script:
    - uvx zox
  after_script:
    - uv cache prune --ci
  artifacts:
    when: always
    paths:
      - .zox/logs/*/report.json
```

- The image has uv and a shell, which GitLab Runner needs, but no Python: as on GitHub, uv installs
  each version your tasks ask for. The distroless `ghcr.io/astral-sh/uv` image has no shell, so it
  can't run a job.
- GitLab caches only paths inside the project, so `UV_CACHE_DIR` puts uv's cache there.
  `uv cache prune --ci` keeps the wheels uv built and drops the ones it downloaded, which are quicker
  to download again than to restore.
- The project sits on a mount of its own, so uv can't hard-link files from its cache into zox's
  environments. `UV_LINK_MODE: copy` makes uv copy them, without a warning in every task's log.

## Node tasks

[Node tasks](node-tools.md) need pnpm 12.30 or later. On GitHub, add pnpm's setup action before
zox runs:

```yaml
      - uses: astral-sh/setup-uv@v10
      - uses: pnpm/setup@731dfb6463bbd11c11fd0ee11fe00ed0e36d48a1 # v3.2.0
        with:
          version: 12.30.1
      - run: uvx zox
```

uv's image for GitLab has no `curl`, so this job installs it, then pnpm's executable from pnpm's
releases:

```yaml
zox:
  image: ghcr.io/astral-sh/uv:trixie-slim
  variables:
    FORCE_COLOR: "1"
    UV_CACHE_DIR: .uv-cache
    UV_LINK_MODE: copy
    PNPM_VERSION: "12.30.1"
    pnpm_config_store_dir: $CI_PROJECT_DIR/.pnpm-store
    pnpm_config_package_import_method: copy
  cache:
    key:
      files: [uv.lock]
    paths: [.uv-cache, .pnpm-store]
  before_script:
    - apt-get update -qq && apt-get install -qq -y --no-install-recommends curl ca-certificates
    - mkdir -p /opt/pnpm
    - curl -fsSL "https://github.com/pnpm/pnpm/releases/download/v$PNPM_VERSION/pnpm-linux-x64.tar.gz" | tar -xz -C /opt/pnpm
    - export PATH="/opt/pnpm:$PATH"
  script:
    - uvx zox
  after_script:
    - uv cache prune --ci
  artifacts:
    when: always
    paths:
      - .zox/logs/*/report.json
```

- pnpm needs no Node: it downloads the Node each task asks for into its store. On an ARM runner,
  download `pnpm-linux-arm64.tar.gz`.
- `pnpm_config_store_dir` puts pnpm's store in the project, where GitLab can cache it, as
  `UV_CACHE_DIR` does for uv. `pnpm_config_package_import_method: copy` is the counterpart of
  `UV_LINK_MODE: copy`. With the store restored, the next run downloads neither Node nor any
  package.

## Pin zox's version

`uvx zox` runs the newest release of zox. To keep a new release from changing what CI does, pin it:

```sh
uvx zox@0.2.0
```

## The output

GitHub Actions and GitLab CI/CD both set `CI`, and with it zox prints plain lines instead of the live display. Each line
starts with the ID of the task that printed it, in brackets. Tasks run in parallel, so their
lines interleave. The table at the end lists every task's outcome, and each failed task's log
file.

zox doesn't wrap a task's output in collapsible sections, GitHub's `::group::` or GitLab's
`section_start`, on purpose: a section holds consecutive lines, and lines from parallel tasks
aren't consecutive.

## Color

GitHub's and GitLab's log viewers show colors, but zox only colors output it sends to a terminal.
Set `FORCE_COLOR` to a non-empty value, as both examples above do, and zox colors its output. It also
sets `FORCE_COLOR`, `CLICOLOR_FORCE` and `PY_COLORS` for each task, so tools such as pytest color
theirs.

## Stop at the first failure

By default, zox runs every task it can, even after one fails, so a single CI run reports every
failure. To save CI minutes instead, pass `--fail-fast`: zox cancels the running tasks and starts
no more after the first failure.

```sh
zox --fail-fast
```

## Keep the report

Each run writes `report.json` into a directory of its own under `.zox/logs/`, with every task's
outcome, exit code, timings and log path. Upload it with a glob, `.zox/logs/*/report.json`, since
the directory's name changes with every run. Add `if: always()` to GitHub's upload step, or
`when: always` to GitLab's `artifacts`, so the report is kept when zox fails too. [Files and environment variables](../reference/files.md#reportjson) describes
every field.

## Exit codes

| Code | Meaning |
| --- | --- |
| `0` | Every task passed. |
| `1` | At least one task failed, was blocked or was cancelled. |
| `2` | zox hit an error of its own, such as a mistake in the config, a missing `uv.lock`, or no pnpm for a Node task. |
| `128` + N | A signal stopped the run: `130` for SIGINT, `143` for SIGTERM. |
| `0xC000013A` | On Windows, Ctrl+C or Ctrl+Break stopped the run; cmd and PowerShell show `-1073741510`. |

Any code but `0` fails the step. A mistake in the config fails it before any task starts, since
zox checks the whole plan first. [Exit codes](../reference/files.md#exit-codes) has the details.
