# Changelog

This page lists the changes in each release of zox, newest first.

## 0.1.0 (2026-12-17)

The first release.

- Tasks in the `[tool.zox]` table of `pyproject.toml`, or in `zox.toml`, with matrices, options,
  conditions and dependencies.
- Environments built by uv, from `uv.lock` by default, kept in zox's cache outside your project.
- Parallel runs from a shared pool of CPUs, with a live display in a terminal and plain lines in CI.
- A log for every task, and a `report.json` for every run.
- `zox graph`, which prints the plan as JSON or as a Graphviz graph.
- `zox cache list` and `zox cache clean`.
- Linux and macOS.
