# Use zox on Windows

zox runs on Windows 10 and 11, on x64 and ARM64, from cmd, PowerShell and Git Bash. This page
covers what's different there.

## Your shell

zox runs each command's program itself, not through a shell, so a task does the same thing from
any shell. What changes is what you see:

| Where zox runs | What it shows |
| --- | --- |
| cmd or PowerShell, in Windows Terminal or the classic console | The live display, in color. |
| Git Bash | The live display, or plain lines: see [Git Bash](#git-bash). |
| With its output redirected, or in CI | Plain lines. |

## Stop a run

Your tasks share zox's console, so the keys you press reach them as well as zox.

- **The first Ctrl+C** reaches every running task, and zox starts no more. Each task gets five
  seconds to exit on its own, as Python does by raising `KeyboardInterrupt`; then zox ends what's
  left. The end table and `report.json` are still written.
- **A second Ctrl+C** ends every task at once.
- **Ctrl+Break** counts as Ctrl+C.
- **`--fail-fast`** ends the running tasks at once, since no Ctrl+C reached them.
- **Closing the window** ends zox and every task, without a report.
- **Ctrl+Z** does nothing: Windows can't pause a program.

After a Ctrl+C, zox exits with code `0xC000013A`, which cmd's `%ERRORLEVEL%` and PowerShell's
`$LASTEXITCODE` show as `-1073741510`. It's the code a console program gets when Ctrl+C ends it,
so a script that ran zox sees that it was stopped.

Each command runs in a job of its own, so whatever a task starts ends with it, even if zox itself
is killed.

## Git Bash

Git Bash shows the live display only when it gives the programs it runs a console, through its
pseudo console support. Without it, zox's output is a pipe: zox prints plain lines, and Ctrl+C is
up to Git Bash, which can end zox at once, without `report.json`. If zox prints plain lines in Git
Bash, turn on its pseudo console support, or run zox from cmd or PowerShell.

Git Bash also rewrites arguments that look like Unix paths, such as `/data`, into Windows paths
before zox sees them. To pass one through unchanged, set `MSYS_NO_PATHCONV=1` for that command:

```sh
MSYS_NO_PATHCONV=1 zox run test -- /data
```

## Write `python`

An environment that uv builds on Windows has `python.exe`, but no `python3.exe`. Write `python` in
your commands: it works on every platform. For a command that only works on some platforms, give
it a condition:

=== "pyproject.toml"

    ```toml
    --8<-- "examples/pyproject/platform-commands.toml"
    ```

=== "zox.toml"

    ```toml
    --8<-- "examples/platform-commands.toml"
    ```

[Conditions](../reference/configuration.md#conditions) lists the values `host.os` takes.

## Long paths

Windows limits a path to 260 characters unless long paths are enabled, and a package with deeply
nested files can pass that limit inside zox's cache. If an environment fails to build with an
error about a path that's too long, enable long paths: pick "Disable path length limit" at the end
of the Python installer, or set the registry value `LongPathsEnabled` to `1` under
`HKEY_LOCAL_MACHINE\SYSTEM\CurrentControlSet\Control\FileSystem`. Or set `ZOX_CACHE_DIR` to a
short path, such as `C:\zox`.

## The cache

zox keeps what it builds in `%LOCALAPPDATA%\zox`, outside your project, unless `ZOX_CACHE_DIR` says
otherwise. [The cache directory](../reference/files.md#the-cache-directory) describes what's in it.
Windows won't remove a file that a program has open, so `zox cache clean` fails on an entry while
a program, such as an editor's Python, still uses one of its environments.
