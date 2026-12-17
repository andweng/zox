import signal
import time

import pytest


def pytest_configure(config):
    # Treat SIGTERM like Ctrl+C, so cleanup still runs when a task runner stops the suite.
    signal.signal(signal.SIGTERM, signal.default_int_handler)


@pytest.fixture(scope="session", autouse=True)
def scratch_data():
    yield
    # Cleaning up takes a moment, as it does in many real suites. The docs' stop clip shows zox
    # waiting for it after Ctrl+C.
    time.sleep(1.5)
