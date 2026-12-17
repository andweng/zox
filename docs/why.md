# Why zox

This page compares zox with tox and nox, the tools most Python projects use for the same job. It
shows what zox does differently, measurements on a real project, and where tox and nox are ahead.

## At a glance

| | zox | tox | nox |
| --- | --- | --- | --- |
| Config | TOML, in `pyproject.toml` or `zox.toml`, plus scripts | INI or TOML | Python, in `noxfile.py` |
| The run's plan | `zox graph` prints one plan for the whole run | `tox config` shows each environment's resolved config | `nox -l` lists the sessions |
| Selecting tasks | By matrix key and value: `-m python=3.12` | By environment name, label or factor | By session name, Python, keyword or tag |
| Parallel runs | By default, from a shared pool of CPUs that each task reserves from | With `tox p` | With `-j`, for sessions that allow it |
| uv | Built in, installing from `uv.lock` by default | Through the tox-uv plugin | Built in; installing from `uv.lock` takes `uv sync` in a session, or a plugin |
| While it runs | A live display of the running tasks and their output, then a table of results | Each environment's output in turn; with `tox p`, a spinner, then the output of environments that failed | Each session's output in turn; with `-j`, each session's output when it finishes |
| Platforms | Linux and macOS | Linux, macOS and Windows | Linux, macOS and Windows |

**The plan.** zox prints one plan for the whole run you select: every task with its matrix values,
the order dependencies impose, and each task's commands and environment. That plan is exactly what
`zox run` executes, and each run saves it with its logs. tox shows resolved config one environment
at a time, with `tox config`, and nox lists its sessions, with `nox -l`.

## Measurements

These measurements use [dataeval](https://github.com/aria-ml/dataeval), a public Python machine
learning library, at commit `710f5612`. Its nox sessions are ported to zox and to tox, and each
tool runs them with the same pinned uv. The sessions build 12 environments: `lint`, `check`,
`deps` and `doctest` on one Python version each, and `test` and `type` on four.

Each table gives the median and the range of three runs. The machine is noisy: the same run can
vary by 30–40% from one batch to the next, so compare tools within a table, not across dates. The
harness that produced them is in the repo, in
[`benchmarks/`](https://github.com/andweng/zox/tree/main/benchmarks), and each table ends with the
command that reruns it.

### Cold and warm runs

In these runs, every task runs the same trivial command, which prints its Python version and a hash
of its installed packages. So they time each tool's provisioning and scheduling, not dataeval's
tests. A run counts only if all three tools built identical environments. A cold run starts with no
environments, though uv's cache stays warm, so no run times a download. A warm run starts with every
environment built.

#### Cold, serial

--8<-- "snippets/benchmarks/cold-serial.md"

#### Cold, parallel

--8<-- "snippets/benchmarks/cold-parallel.md"

#### Warm, serial

--8<-- "snippets/benchmarks/warm-serial.md"

#### Warm, parallel

--8<-- "snippets/benchmarks/warm-parallel.md"

Building environments is uv's work, and all three tools use the same uv, so cold runs take about
the same time. With every environment built, zox finishes sooner, serial or parallel.

### Memory on 8 CPUs

Each tool runs dataeval's real sessions, with their real tests, in parallel, limited to 8 CPUs with
`taskset`. The table gives the run's time and the peak memory (PSS) of the tool's whole process
tree, sampled twice a second.

--8<-- "snippets/benchmarks/memory.md"

zox starts a task only when the CPUs it reserves are free, so on 8 CPUs it runs fewer
memory-hungry tasks at once. tox and nox start sessions without counting the CPUs each one uses,
so more of them run at once, competing for the same 8 CPUs. zox took a few percent longer and
used about half the memory. The zox port also sizes each task's thread pools to the CPUs it
reserves, which `tox.toml` and the noxfile don't. The table's second zox row is a run without
those settings, and it peaked at the same memory.

### Stopping

Each tool gets SIGTERM, as `docker stop` and Kubernetes send, 5 seconds after its `test`
session starts pytest with four workers. The table gives how long the tool took to exit, and how
many of the processes it had started were still alive 2 and 30 seconds later.

--8<-- "snippets/benchmarks/stop.md"

zox stops every process it started before it exits. tox's last processes were gone within 30
seconds. nox exited at once and left all of its processes running.

## Where tox and nox are ahead

- **Windows.** zox runs on Linux and macOS only. tox and nox run on Windows too.
- **Plugins.** tox has a plugin system and many plugins to choose from, and a noxfile can do
  anything Python can. zox has no plugins: what its config can't say goes in a script that a task
  runs.
- **Maturity.** tox dates from 2010 and nox from 2016, and both have years of releases and wide
  use behind them. zox is new.
- **Other environments.** nox can also build conda environments. zox builds only uv
  environments.
