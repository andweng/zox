import sys
import time

import pytest

from showcase import chunks, mean, slugify


@pytest.fixture(autouse=True)
def steady_pace():
    # Every test takes the same time, so the docs' recordings come out the same each time.
    time.sleep(0.5)


def test_slugify_punctuation():
    assert slugify("Hello, World!") == "hello-world"


def test_slugify_spaces():
    assert slugify("  many   spaces ") == "many-spaces"


def test_mean():
    assert mean([1, 2, 3, 4]) == 2.5


def test_mean_of_nothing():
    with pytest.raises(ValueError):
        mean([])


def test_chunks():
    assert chunks(list("abcde"), 2) == [["a", "b"], ["c", "d"], ["e"]]


def test_chunks_exact():
    assert chunks(list("abcd"), 2) == [["a", "b"], ["c", "d"]]


def test_supported_python():
    # Fails on purpose on the newest Python, so the docs have a failure to show.
    assert sys.version_info < (3, 14), "showcase isn't tested on Python 3.14 yet"
