# Benchmarks

`dataeval.py` compares zox with tox (with tox-uv) and nox (with nox-uv) on
[dataeval](https://github.com/aria-ml/dataeval), a public Python ML library. It
clones dataeval at a fixed commit and applies `dataeval-zox.patch`, the
`zox.toml` port of dataeval's `noxfile.py`. It then runs every tool with one
pinned uv. `tox.toml` is the same sessions written for tox.

You need Linux with at least 8 CPUs, uv, git and a release build of zox:

```sh
cargo build --release
uv run benchmarks/dataeval.py setup
uv run benchmarks/dataeval.py run --reps 3
uv run benchmarks/dataeval.py report
```

`run` appends one line per run to `results/DATE.jsonl`, and ends by checking
that every tool built the same environments. `report` writes the tables and
charts that the docs' "Why zox" page shows. To rerun one scenario, pass
`--only`, for example `run --only memory`. Each scenario is described at the
top of `dataeval.py`.
