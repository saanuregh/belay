"""Runs every test class of the `test*.py` files in its own process, several at once: the tests mostly
wait for belay's polling. Prints each class's output whole."""

import os
import subprocess
import sys
import unittest
from concurrent.futures import ThreadPoolExecutor


def classes(suite):
    for test in suite:
        if isinstance(test, unittest.TestSuite):
            yield from classes(test)
        else:
            yield f"{type(test).__module__}.{type(test).__qualname__}"


def run(name):
    ran = subprocess.run(
        [sys.executable, "-m", "unittest", "-v", "--durations", "3", name],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        check=False,
    )
    print(ran.stdout, flush=True)
    return name if ran.returncode else None


names = sorted(set(classes(unittest.defaultTestLoader.discover("."))))
with ThreadPoolExecutor(min(8, os.cpu_count() or 1)) as pool:
    failed = [name for name in pool.map(run, names) if name]
print(f"{len(names)} test classes ran; failed: {', '.join(failed) or 'none'}")
sys.exit(bool(failed))
