# Run in CI

This page shows how to run zox in GitHub Actions, and what to expect from its output, its report
and its exit code there.

## A workflow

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

## The output

GitHub Actions sets `CI`, and with it zox prints plain lines instead of the live display. Each line
starts with the ID of the task that printed it, in brackets. Tasks run in parallel, so their
lines interleave. The table at the end lists every task's outcome, and each failed task's log
file.

zox doesn't wrap a task's output in `::group::` markers, on purpose: a group holds consecutive
lines, and lines from parallel tasks aren't consecutive.

## Color

GitHub's log viewer shows colors, but zox only colors output it sends to a terminal. Set
`FORCE_COLOR` to a non-empty value, as the workflow above does, and zox colors its output. It also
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
the directory's name changes with every run. Add `if: always()` to the upload step, so it runs
when zox fails too. [Files and environment variables](../reference/files.md#reportjson) describes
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
