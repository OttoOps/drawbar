#!/usr/bin/env python3
"""Run every unittest under a directory, one process per CPU.

usage: run_ci_tests.py [directory] [jobs]
"""

from __future__ import annotations

import multiprocessing
import os
import sys
import time
import unittest
from collections.abc import Iterator
from concurrent.futures import ProcessPoolExecutor, as_completed
from dataclasses import dataclass
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]


@dataclass(frozen=True)
class Outcome:
    name: str
    seconds: float
    failures: list[str]
    skips: list[str]


def flatten(suite: unittest.TestSuite) -> Iterator[unittest.TestCase]:
    for item in suite:
        if isinstance(item, unittest.TestSuite):
            yield from flatten(item)
        else:
            yield item


def run_one(index: int) -> Outcome:
    test = TESTS[index]
    result = unittest.TestResult()
    began = time.monotonic()
    unittest.TestSuite([test]).run(result)
    failures = [f"{case}\n{trace}" for case, trace in result.failures + result.errors]
    failures += [f"{case}\nunexpected success" for case in result.unexpectedSuccesses]
    if result.testsRun != 1 and not result.skipped and not failures:
        failures.append(f"{test}\nran {result.testsRun} times instead of once")
    return Outcome(str(test), time.monotonic() - began, failures, [reason for _, reason in result.skipped])


TESTS: list[unittest.TestCase] = []


def main(argv: list[str]) -> int:
    directory = Path(argv[1]) if len(argv) > 1 else ROOT / "tests" / "ci"
    jobs = int(argv[2]) if len(argv) > 2 else os.cpu_count() or 1
    TESTS.extend(flatten(unittest.defaultTestLoader.discover(str(directory))))
    if not TESTS:
        print(f"no tests found in {directory}", file=sys.stderr)
        return 1
    began = time.monotonic()
    outcomes: list[Outcome] = []
    with ProcessPoolExecutor(jobs, mp_context=multiprocessing.get_context("fork")) as pool:
        for done in as_completed([pool.submit(run_one, i) for i in range(len(TESTS))]):
            outcome = done.result()
            outcomes.append(outcome)
            status = "FAIL" if outcome.failures else f"skipped {outcome.skips}" if outcome.skips else "ok"
            print(f"{outcome.seconds:6.1f}s {outcome.name} ... {status}", flush=True)
    failed = [o for o in outcomes if o.failures]
    for outcome in failed:
        print("=" * 70, *outcome.failures, sep="\n")
    skipped = sum(bool(o.skips) for o in outcomes)
    print(f"\nRan {len(outcomes)} of {len(TESTS)} tests in {time.monotonic() - began:.1f}s on {jobs} processes: "
          f"{len(failed)} failed, {skipped} skipped")
    return 1 if failed or len(outcomes) != len(TESTS) else 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
