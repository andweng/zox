# Test your installed package

This page shows how to make your tests import the package your users install, rather than the
files in your checkout, and why that catches bugs a checkout hides.

## Choose what each task installs

zox installs your project into a task's environment only when the task sets `package`:

=== "pyproject.toml"

    ```toml
    --8<-- "examples/pyproject/package-modes.toml"
    ```

=== "zox.toml"

    ```toml
    --8<-- "examples/package-modes.toml"
    ```

| `package` | The task gets |
| --- | --- |
| `none`, the default | Neither your project nor its dependencies. Right for tools such as ruff, which only read your files. |
| `editable` | Your checkout, installed in editable mode, so the task sees every edit without a rebuild. |
| `wheel` | A wheel built from your checkout, installed like any other package. |
| `sdist` | An sdist built from your checkout, then a wheel built from that sdist. |

## Why test the wheel

Tests that run against your checkout import your source files directly. A build can leave files
out: a module the build config doesn't include, or a data file it never lists. Those tests pass
anyway, and your users get the broken package.

A `wheel` task installs what a user would install, so a missing file fails its tests. An `sdist`
task goes one step further: a wheel built from the sdist has only what the sdist kept, so a file
the sdist leaves out fails its tests too.

To make sure those tests import the installed copy:

- zox drops an inherited `PYTHONPATH` from `wheel` and `sdist` tasks, so it can't put your
  checkout first.
- These modes assume a `src/` layout. When the package sits at the top of the project, in the
  directory the tests run from, Python can import it from there before the installed copy.

`editable` suits tasks that read your source themselves, such as doctests over `src/` or a docs
build: they see each edit as soon as you save it.

## Wheels are built once per Python

Every `wheel` task on one Python version installs the same wheel, which zox builds once per run,
before the tasks that need it. The builds are tasks in the plan, in a family named `zox-wheel`
that zox reserves for them. Here is the plan of a project whose `test` task runs on three Python
versions, from `zox graph --format dot`:

```mermaid
--8<-- "snippets/plans/showcase-plan.mmd"
```

The builds also appear in the table at the end of a run, so a build that fails shows up as a task
of its own, and the tests that needed it are reported as blocked.
