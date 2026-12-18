<p align="center"><img src="https://raw.githubusercontent.com/andweng/zox/main/docs/media/logo.png" alt="A Z made of two socks, one blue and one orange, both smiling" width="160"></p>

# zox

A uv-native Python task runner that resolves its plan before running anything.

![zox runs lint and a test matrix on three Python versions at once](https://raw.githubusercontent.com/andweng/zox/main/docs/media/home.gif)

zox (say it like *socks*) runs your project's checks. Describe them as tasks in
`pyproject.toml`:

```toml
[tool.zox.tasks.lint]
groups = ["dev"]
commands = [["ruff", "check", "."]]

[tool.zox.tasks.test]
package = "wheel"
groups = ["dev"]
matrix = { python = ["3.12", "3.13", "3.14"] }
commands = [["pytest", "{posargs}"]]
```

Then run them all at once, each in an environment uv builds from your `uv.lock`:

```sh
zox
```

zox works out its whole plan before it starts anything, so a mistake in your config stops it
before any task runs, and `zox graph` shows exactly what a run will do.

## Install

```sh
uv tool install zox
```

To try zox on for size without installing it, run `uvx zox`. zox runs on Linux, macOS and
Windows, and needs [uv](https://docs.astral.sh/uv/) 0.8.0 or later.

## Documentation

[zox.sh](https://zox.sh/) has a tutorial, guides for moving from tox or nox, and the full
reference.
