<div class="hero" markdown>

![A Z made of two socks, one blue and one orange, both smiling](media/logo.png){ .hero-logo }

<div markdown>

# zox

A uv-native Python task runner that resolves its plan before running anything.

</div>
</div>

<figure class="clip" markdown>
  <video loop muted playsinline controls poster="media/home.png" aria-describedby="home-clip">
    <source src="media/home.webm" type="video/webm">
    <source src="media/home.mp4" type="video/mp4">
  </video>
  <figcaption id="home-clip">Lint and a three-version test matrix, all at once. One test fails (on purpose), its output appears, and a table of results wraps up the run.</figcaption>
</figure>

zox (say it like *socks*) runs your project's checks: linters, type checkers, and test suites on
every Python version you support. You write them down as tasks in TOML, and zox runs them side by
side, each in an environment that uv builds for it.

- **The plan comes first.** Before anything starts, zox expands every matrix and fills in every
  command and environment. A typo in your config stops zox before a single task runs, and
  `zox graph` shows you the whole plan without running it.
- **uv-native, and reproducible by default.** zox builds each task's environment with uv, from
  your `uv.lock` and the dependency groups the task names, with no plugin to install. Every
  machine that runs the task gets the versions your lock file pins.
- **Easy on your machine.** Tasks share one pool of CPUs, so a big run doesn't swamp your
  machine: on a real project's test suite, zox used half the memory tox and nox did
  ([measurements](why.md#measurements)). And stopping a run stops every process it started, so
  nothing goes missing in the wash.

## A first look

These tasks run ruff, and pytest on three Python versions:

=== "pyproject.toml"

    ```toml
    --8<-- "examples/pyproject/hello.toml"
    ```

=== "zox.toml"

    ```toml
    --8<-- "examples/hello.toml"
    ```

Run them all:

```sh
zox
```

## Install

```sh
uv tool install zox
```

To try zox on for size without installing it, run `uvx zox@latest init` in a uv project: it
writes tasks for the tools in your dependency groups. [`zox ci`](how-to/ci.md) then writes a
GitHub or GitLab pipeline that runs them. zox runs on Linux, macOS and Windows, and needs
[uv](https://docs.astral.sh/uv/) 0.8.0 or later.

## Where next

- [Getting started](getting-started.md) takes you from an empty directory to a passing run of
  your own tasks in about five minutes.
- [Coming from tox](how-to/from-tox.md) and [Coming from nox](how-to/from-nox.md) map what you
  know to zox.
- [Concepts](concepts.md) explains how zox plans, schedules and stops a run.
- [Why zox](why.md) compares zox with tox and nox, with measurements.
