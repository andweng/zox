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
      - uses: astral-sh/setup-uv@v10.4.2
      - run: uvx zox
      - uses: actions/upload-artifact@v7
        if: always()
        with:
          name: zox-report
          path: .zox/logs/*/report.json
          include-hidden-files: true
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

## Tools for host tasks

uv installs every Python your tasks ask for, but nothing a [host task](host-tasks.md) runs. Install
those tools in the job, at versions you pin, so an update to the runner's image can't change them.
On GitHub, pin Node with its setup action:

```yaml
      - uses: astral-sh/setup-uv@v10.4.2
      - uses: actions/setup-node@v7
        with:
          node-version: "26.15.1"
      - run: uvx zox
```

GitHub's runners come with a Node of their own, which moves as GitHub updates them. An exact
`node-version` keeps it still.

uv's image for GitLab has no Node, and Debian's `nodejs` package is Node 20, which reached its end
of life in April 2026. This job installs Node from nodejs.org instead, and checks the download
against the release's checksum:

```yaml
zox:
  image: ghcr.io/astral-sh/uv:trixie-slim
  variables:
    FORCE_COLOR: "1"
    UV_CACHE_DIR: .uv-cache
    UV_LINK_MODE: copy
    NODE_VERSION: "26.15.1"
    NODE_SHA256: "1866b4e5a0116e006cdffd40c32980429760613406df18fa5e8900efd0a662cd"
  cache:
    key:
      files: [uv.lock]
    paths: [.uv-cache]
  before_script:
    - apt-get update -qq && apt-get install -qq -y --no-install-recommends curl ca-certificates libatomic1
    - curl -fsSLo node.tar.gz "https://nodejs.org/dist/v$NODE_VERSION/node-v$NODE_VERSION-linux-x64.tar.gz"
    - echo "$NODE_SHA256  node.tar.gz" | sha256sum -c -
    - tar -xzf node.tar.gz -C /usr/local --strip-components=1 --no-same-owner && rm node.tar.gz
  script:
    - uvx zox
  after_script:
    - uv cache prune --ci
  artifacts:
    when: always
    paths:
      - .zox/logs/*/report.json
```

- `NODE_SHA256` is the line for `node-v26.15.1-linux-x64.tar.gz` in the release's
  [SHASUMS256.txt](https://nodejs.org/dist/v26.15.1/SHASUMS256.txt). Change it with
  `NODE_VERSION`. On an ARM runner, download `linux-arm64` and use its line.
- Node needs `libatomic1`, which the slim image doesn't have.

## Pin zox's version

`uvx zox` runs the newest release of zox. To keep a new release from changing what CI does, pin it:

```sh
uvx zox@0.4.0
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
the directory's name changes with every run. GitHub's upload action skips hidden directories such
as `.zox` unless you set `include-hidden-files: true`. Add `if: always()` to GitHub's upload step, or
`when: always` to GitLab's `artifacts`, so the report is kept when zox fails too. [Files and environment variables](../reference/files.md#reportjson) describes
every field.

## Exit codes

| Code | Meaning |
| --- | --- |
| `0` | Every task passed. |
| `1` | At least one task failed, was blocked or was cancelled. |
| `2` | zox hit an error of its own, such as a mistake in the config or a missing `uv.lock`. |
| `128` + N | A signal stopped the run: `130` for SIGINT, `143` for SIGTERM. |
| `0xC000013A` | On Windows, Ctrl+C or Ctrl+Break stopped the run; cmd and PowerShell show `-1073741510`. |

Any code but `0` fails the step. A mistake in the config fails it before any task starts, since
zox checks the whole plan first. [Exit codes](../reference/files.md#exit-codes) has the details.
