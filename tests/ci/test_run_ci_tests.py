from __future__ import annotations

import subprocess
import sys
import tempfile
import textwrap
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[2] / ".github" / "scripts" / "run_ci_tests.py"


class TestRunCiTests(unittest.TestCase):
    def run_suite(self, **modules: str) -> subprocess.CompletedProcess[str]:
        with tempfile.TemporaryDirectory() as tmp:
            for name, body in modules.items():
                (Path(tmp) / f"{name}.py").write_text("import os, unittest\n" + textwrap.dedent(body), encoding="utf-8")
            return subprocess.run([sys.executable, str(SCRIPT), tmp, "2"], capture_output=True, text=True, timeout=60)

    def case(self, body: str) -> str:
        return "class T(unittest.TestCase):\n" + textwrap.indent(textwrap.dedent(body), "    ")

    def test_every_test_of_every_module_runs_once(self) -> None:
        body = self.case("""\
            def test_a(self): pass
            def test_b(self): pass
            """)
        r = self.run_suite(test_one=body, test_two=body)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        for name in ("test_one.T.test_a", "test_one.T.test_b", "test_two.T.test_a", "test_two.T.test_b"):
            self.assertEqual(r.stdout.count(f"({name}) ... ok"), 1, r.stdout)
        self.assertIn("Ran 4 of 4 tests", r.stdout)

    def test_any_kind_of_failure_fails_the_run(self) -> None:
        passing = self.case("def test_ok(self): pass\n")
        for kind, body in {
            "failure": self.case("def test_x(self): self.fail('broken widget')\n"),
            "error": self.case("def test_x(self): raise RuntimeError('broken widget')\n"),
            "subtest": self.case("""\
                def test_x(self):
                    for i in range(2):
                        with self.subTest(i=i):
                            self.assertEqual(i, 0, 'broken widget')
                """),
            "setUpClass": self.case("""\
                @classmethod
                def setUpClass(cls): raise RuntimeError('broken widget')
                def test_x(self): pass
                """),
            "tearDown": self.case("""\
                def tearDown(self): raise RuntimeError('broken widget')
                def test_x(self): pass
                """),
            "import": "raise RuntimeError('broken widget')\n",
        }.items():
            with self.subTest(kind=kind):
                r = self.run_suite(test_bad=body, test_good=passing)
                self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
                self.assertIn("broken widget", r.stdout)
                self.assertIn("(test_good.T.test_ok) ... ok", r.stdout)
                self.assertIn("1 failed", r.stdout)

    def test_an_unexpected_success_fails_the_run(self) -> None:
        r = self.run_suite(test_bad=self.case("@unittest.expectedFailure\ndef test_x(self): pass\n"))
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertIn("unexpected success", r.stdout)

    def test_a_test_that_kills_its_process_fails_the_run(self) -> None:
        r = self.run_suite(test_bad=self.case("def test_x(self): os._exit(0)\n"))
        self.assertNotEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_a_skipped_test_is_reported_and_passes(self) -> None:
        r = self.run_suite(test_skip=self.case("@unittest.skip('needs a widget')\ndef test_x(self): pass\n"))
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("skipped ['needs a widget']", r.stdout)
        self.assertIn("0 failed, 1 skipped", r.stdout)

    def test_a_directory_without_tests_fails(self) -> None:
        r = self.run_suite(helper="")
        self.assertEqual(r.returncode, 1, r.stdout)
        self.assertIn("no tests found", r.stderr)


if __name__ == "__main__":
    unittest.main()
