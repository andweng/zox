# Run in CI

This page shows how to run zox in GitHub Actions and GitLab CI/CD, where its results show up
there, and what to expect from its output and its exit code.

## GitHub Actions

Run this in your project:

```sh
zox ci github
```

It writes `.github/workflows/zox.yml`, which runs every default task on each pull request and each
push to `main` or `master`. Commit it, push it, and open a pull request to try it:

```yaml
--8<-- "snippets/ci/github.yml"
```

- There's no step to install Python: uv installs each version your tasks ask for.
- The two actions are pinned to a commit, and Dependabot or Renovate can update them. zox is pinned
  to the version that wrote the file, so a new release never changes what CI does; raise it when you
  choose to.
- `exec` lets zox hear about a cancelled job, so it can stop your tasks and still
  [report them](#on-github).

The file is yours from then on: zox never changes a workflow that exists.

## GitLab CI/CD

Run this in your project:

```sh
zox ci gitlab
```

It writes `.gitlab-ci.yml`, which runs every default task on each merge request and each push to
the default branch:

```yaml
--8<-- "snippets/ci/gitlab.yml"
```

- The job runs in one of
  [uv's images](https://docs.astral.sh/uv/guides/integration/docker/#available-images). It has no
  Python, since uv installs each version your tasks ask for, and no git, so the job installs it for
  versions taken from git tags and `git+https` dependencies.
- The distroless `ghcr.io/astral-sh/uv` image has no shell, which GitLab Runner needs, so it can't
  run a job.
- The job caches nothing. [Cache uv's downloads on GitLab](#cache-uvs-downloads-on-gitlab) says when
  a cache helps, and what it needs.

If you already have a `.gitlab-ci.yml`, zox leaves it alone and prints the `zox` job for you to add.
Give the job a `stage:` if your pipeline sets its own `stages`, and the `rules:` your other jobs use
if they have some to run for merge requests.

## Tools for host tasks

uv installs every Python your tasks ask for, but nothing a [host task](host-tasks.md) runs. `zox ci`
names the programs your host tasks start in a comment, where the lines that install them go. It
goes by the tasks the job will run, on Linux with `CI` set, which may not be the ones a bare `zox`
runs on your machine. Pin each program to a version, so an update to the runner's image can't change
it.

On GitHub, a setup action installs Node, before the step that runs zox:

```yaml
      - uses: actions/setup-node@v7
        with:
          node-version: "26.15.1"
```

GitHub's runners come with a Node of their own, which moves as GitHub updates them. An exact
`node-version` keeps it still.

uv's image for GitLab has no Node, and Debian's `nodejs` package is Node 20, which reached its end
of life in April 2026. These lines install Node from nodejs.org instead, and check the download
against the release's checksum. Put them in place of the job's `variables` and `before_script`:

```yaml
  variables:
    FORCE_COLOR: "1"
    NODE_VERSION: "26.15.1"
    NODE_SHA256: "1866b4e5a0116e006cdffd40c32980429760613406df18fa5e8900efd0a662cd"
  before_script:
    - apt-get update -qq && apt-get install -qq -y --no-install-recommends git ca-certificates curl libatomic1
    - curl -fsSLo node.tar.gz "https://nodejs.org/dist/v$NODE_VERSION/node-v$NODE_VERSION-linux-x64.tar.gz"
    - echo "$NODE_SHA256  node.tar.gz" | sha256sum -c -
    - tar -xzf node.tar.gz -C /usr/local --strip-components=1 --no-same-owner && rm node.tar.gz
```

- `NODE_SHA256` is the line for `node-v26.15.1-linux-x64.tar.gz` in the release's
  [SHASUMS256.txt](https://nodejs.org/dist/v26.15.1/SHASUMS256.txt). Change it with
  `NODE_VERSION`. On an ARM runner, download `linux-arm64` and use its line.
- Node needs `libatomic1`, which the slim image doesn't have.

## See the results

zox reports each run where the CI host shows it, with nothing to set up. A pipeline you wrote
yourself gets the same reports.

### On GitHub

A run adds a table to its page, with every task in the plan. Under it is the end of each failed
task's log, folded away:

| Task | Result | Time |
| --- | --- | --- |
| `lint` | ✓ passed | 0:02 |
| `test[python=3.12]` | ✗ failed (exit 1) | 0:31 |
| `test[python=3.13]` | ✓ passed | 0:33 |
| `docs` | ⊘ blocked by `test[python=3.12]` | |

- In a workflow of your own, run zox as `exec uvx zox`, as the last command of its step. When a job
  is cancelled or times out, GitHub signals only the step's shell, and `exec` puts zox in its place.
- GitHub masks your secrets in the table as it does in the log. If a step hides zox's output, as
  `uvx zox > out.txt` does, the end of a failed task's log still shows on the run's page.
- The end of a task's log starts below its last line longer than 64 KiB, since a
  [split line](#the-output) could show part of a secret.
- To run zox without the table, empty the variable that asks for it, ahead of `exec`:
  `GITHUB_STEP_SUMMARY= exec uvx zox`.

### On GitLab

Each run writes a `junit.xml`, which the `reports:` lines in the job hand to GitLab. The pipeline's
**Tests** tab then lists every task, and a merge request shows which ones fail. It holds no output:
that stays in the job's log, where GitLab masks your secrets.

Run zox once per job. After two runs of the same task, as in `uvx zox || uvx zox`, GitLab shows it
as both failed and passed.

## A project in a subfolder

`zox ci` writes a pipeline only for a project at the root of its repository. For one in a folder such
as `packages/api`, start from the files above. On GitHub, set the folder on the step that runs zox:

```yaml
      - run: exec uvx zox
        working-directory: packages/api
```

On GitLab, change to the folder first, and give the reports' paths from the root:

```yaml
  script:
    - cd packages/api
    - uvx zox
  artifacts:
    when: always
    paths:
      - packages/api/.zox/logs/*/report.json
    reports:
      junit: packages/api/.zox/logs/*/junit.xml
```

## Cache uv's downloads on GitLab

A cache mostly helps a project that compiles its dependencies: `uv cache prune --ci` keeps the
wheels uv built, and drops the ones it downloaded, which are quicker to download again than to
restore. Add these lines to the job:

```yaml
  variables:
    FORCE_COLOR: "1"
    UV_CACHE_DIR: .uv-cache
    UV_LINK_MODE: copy
  cache:
    key:
      files: [uv.lock]
    paths: [.uv-cache]
  after_script:
    - uv cache prune --ci
```

- Add `.uv-cache/` to `.gitignore` too. GitLab caches only paths inside the project, and there
  hatchling would pack uv's cache into your source distribution, which breaks a task with
  `package = "sdist"`. It leaves out what git ignores.
- The project sits on a mount of its own, so uv can't hard-link files from this cache into zox's
  environments. `UV_LINK_MODE: copy` makes uv copy them, without a warning in every task's log.

## The output

GitHub Actions and GitLab CI/CD both set `CI`, and with it zox prints plain lines instead of the
live display. Each line starts with the ID of the task that printed it, in brackets. Tasks run in
parallel, so their lines interleave. The table at the end lists every task's outcome, and each failed task's log
file.

A line longer than 64 KiB is left out, with a note in its place. zox writes it to the task's log file
in pieces, and a CI host can't mask a secret that is cut in two.

zox doesn't wrap a task's output in collapsible sections, GitHub's `::group::` or GitLab's
`section_start`, on purpose: a section holds consecutive lines, and lines from parallel tasks
aren't consecutive.

## Color

GitHub's and GitLab's log viewers show colors, but zox only colors output it sends to a terminal.
Set `FORCE_COLOR` to a non-empty value, as both files above do, and zox colors its output. It also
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

Each run also writes `report.json`, for scripts: every task's outcome, exit code, timings and log
path. The GitLab job keeps it as an artifact. On GitHub, upload it in a step after the one that runs
zox:

```yaml
      - uses: actions/upload-artifact@v7
        if: always()
        with:
          name: zox-report
          path: .zox/logs/*/report.json
          include-hidden-files: true
```

- The path is a glob, since the run's directory has a new name each time.
- `if: always()`, like `when: always` on GitLab, keeps the report when zox fails too.
- GitHub's upload action skips hidden directories such as `.zox` unless you set
  `include-hidden-files: true`.

[Files and environment variables](../reference/files.md#reportjson) describes every field.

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
