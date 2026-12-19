# Concepts

This page explains how zox works: what it plans, how it builds environments, how it schedules
tasks and what it prints. It also defines the terms the rest of these docs use.

## The plan comes first

A **run** is one `zox run`, or a bare `zox`. Before a run starts anything, zox works out its
**plan**: every task it will run, with its matrix values and options, its commands, its
environment, and the order it runs in. Every placeholder is filled in and every condition decided.

Then zox checks the plan. An unknown key, a bad option value, a dependency cycle or a missing
`uv.lock` stops zox at this point, before any task starts, with an error that says where the
problem is.

`zox graph` prints the plan without running it, as JSON, or as a graph with `--format dot`. Each
run also saves its plan as `plan.json` in its log directory, so you can always see what a run did.
Here is a project with a linter, a type checker, tests on three Python versions, and docs that wait
for doctests:

=== "pyproject.toml"

    ```toml
    --8<-- "examples/pyproject/showcase.toml"
    ```

=== "zox.toml"

    ```toml
    --8<-- "examples/showcase.toml"
    ```

And its plan:

```mermaid
--8<-- "snippets/plans/showcase-plan.mmd"
```

The `zox-wheel` tasks build the wheel that each `test` task installs, once per Python version.

## Tasks, families and task IDs

A **task** is a list of commands that run in order, in one environment. A **family** is a
`[tasks.NAME]` table in your config. A family with a **matrix** has one task for every combination
of its matrix values; a family without one has a single task.

Each task has a **task ID**: the family name, followed by its matrix values in brackets, sorted by
key, as in `test[python=3.13]`. On the command line, a family name selects every task in the
family, and a task ID selects one task.

An **option** is a named argument a task takes on the command line, such as `--workers 8`. A
**condition** keeps or drops part of a task depending on an option, a matrix value, an environment
variable or the host. [Options and conditions](how-to/options.md) shows both.

In a terminal, zox may show a long task ID shortened to fit a third of the terminal's width,
keeping each one distinct from the others. Output to a pipe or a CI log, `zox list`, `zox graph` and
`report.json` always use the whole ID.

## Environments

An **environment** is the virtual environment a Python task's commands run in. Each task has its
own, which uv builds from what the task asks for: its Python, its dependency groups, extras and
packages, and your project, if the task sets `package`. Environments live in
[zox's cache](reference/files.md#the-cache-directory), outside your project, so tools that walk
your project never walk them.

On every run, zox has uv bring each environment in line with what the task asks for, from
`uv.lock` by default. A change to the lock file or the config takes effect on the next run, and an
environment that is already right costs only uv's quick check. If a task's Python changes, zox
builds its environment from scratch.

A task's `runtime` says what zox prepares for it. A Python task, the default, gets the virtual
environment above. A Node task gets Node and the npm tools it pins, which pnpm installs into the
same cache, and which stay the same until a pin changes. A host task gets nothing: its commands
run with what is already on the machine, for tools zox doesn't install, such as `cargo`, or a
frontend that has its own `package.json`. [Run Node tools](how-to/node-tools.md) shows both.

zox caches environments, never results: every run runs the commands of every task it selects.
`report.json` records an environment ID for each task, and tasks with the same ID ran in identical
environments.

## Scheduling

zox runs tasks in parallel, from a pool of CPUs. The pool holds as many CPUs as zox may use, which
respects `taskset` and container CPU limits.

- **Each task reserves CPUs.** A task reserves `cpus` from the pool, 1 by default, and starts only
  when they are free. zox starts tasks in plan order, and passes the number to the task's commands
  as `{cpus}`, so a test runner can start as many workers as the task reserved. `--parallel N`
  also caps how many tasks run at once.
- **Dependencies come first.** A task starts after every task it depends on has passed, including
  the wheel build it installs. If a dependency fails, the tasks that wait on it are reported as
  blocked, and never start.
- **Interactive tasks run alone,** with your terminal to themselves.

Every command runs in a process group of its own, so zox can stop a command and everything it
started.

- **The first Ctrl+C** stops the run. zox starts no more tasks, sends SIGTERM to every running
  command, and gives each five seconds to exit before it kills it. The display says `stopping`, and
  the end table and `report.json` are still written. `--fail-fast` stops a run the same way after
  the first failure.
- **A second Ctrl+C** skips the rest of the five seconds and kills every running command at once.
- **SIGTERM and SIGHUP** count as Ctrl+C: the first of any of these signals stops the run, and a
  second kills.

zox then exits by the signal it received, so a script that ran it stops as it would for the task
itself.

On Windows, commands share zox's console instead, so Ctrl+C reaches every task directly. Each
task gets five seconds to exit, a second Ctrl+C ends them all at once, and `--fail-fast` ends them
at once. Every command runs in a job of its own, so whatever it starts ends with it. zox then exits
with the code a console program gets from Ctrl+C. [Use zox on Windows](how-to/windows.md) has
the details.

## Output

In a terminal, zox shows a live display: a row for each running task with the last lines of its
output, a summary of the run so far, and at the end, a table with every task's outcome and time.
When a task fails, its output appears above the table. Here is a run stopped with Ctrl+C:

<figure class="clip" markdown>
  <video loop muted playsinline controls poster="../media/stop.png" aria-describedby="stop-clip">
    <source src="media/stop.webm" type="video/webm">
    <source src="media/stop.mp4" type="video/mp4">
  </video>
  <figcaption id="stop-clip">Ctrl+C during a test run. The wheel builds have passed, the test tasks wind down, and the end table marks them cancelled.</figcaption>
</figure>

When its output isn't a terminal, or `CI` is set, zox prints plain lines instead, each starting
with the ID of the task that printed it. `--verbose` prints them in a terminal too. Either way,
every task's whole output also goes to its log file in `.zox/logs/`, and `report.json` there
records how the run went. [Run in CI](how-to/ci.md) covers CI, and
[Files and environment variables](reference/files.md) covers the files.

## Why TOML and scripts, not Python

A noxfile is a Python program, so nothing knows what it will do until it runs. zox's config is
data, so zox knows the whole plan before it starts: it can show it, check it and schedule it, and
the plan it shows is the one that runs.

Options and conditions cover the choices configs usually make: CI-only flags, extras for each
device, defaults for `{posargs}`. Anything more is real logic, and belongs in a script that a task
runs, in Python or whatever language suits it. That script runs in the task's environment, and
you can run it on its own.
