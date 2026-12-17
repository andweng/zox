"""Small text and number helpers, for zox's docs to run their examples on."""

import re


def slugify(text: str) -> str:
    """Lowercase `text` and join its words with hyphens.

    >>> slugify("Hello, World!")
    'hello-world'
    """
    return "-".join(re.findall(r"[a-z0-9]+", text.lower()))


def mean(values: list[float]) -> float:
    """The arithmetic mean of `values`.

    >>> mean([1, 2, 3, 4])
    2.5
    """
    if not values:
        raise ValueError("mean of no values")
    return sum(values) / len(values)


def chunks(items: list[str], size: int) -> list[list[str]]:
    """Split `items` into lists of at most `size` items.

    >>> chunks(["a", "b", "c"], 2)
    [['a', 'b'], ['c']]
    """
    return [items[i : i + size] for i in range(0, len(items), size)]
