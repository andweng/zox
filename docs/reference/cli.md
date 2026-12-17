# Command line

This page lists every zox command and flag.

`zox` on its own is `zox run`. With no targets, it runs every task whose `default` is true.

A command's own flags go before the first target, and a target's options go after that target:

```sh
zox run --fail-fast docs --device cu126
```

`TARGET --help` lists the options a target takes, and [Configuration](configuration.md#options)
explains how a task declares them. Everything after `--` is passed to the selected
tasks, wherever their commands use `{posargs}`:

```sh
zox run test -- -k smoke
```

`zox --help` and `zox COMMAND --help` print the same help in the terminal, and `zox --version`
prints the version.

--8<-- "snippets/cli.md"
