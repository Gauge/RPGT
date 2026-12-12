"""Exercise the Cargo runner with recorded libtest summaries and real wait statuses."""

import os
from pathlib import Path
import subprocess
import tempfile
import unittest


GATE = Path(__file__).with_name("windows-gate.sh")
# Excerpt from the GUI suite under Wine 11.23, with the middle rows omitted.
PASS = (
    b"\nrunning 152 tests\r\n"
    b"test gui::activity_drawer::tests::row_context_menu_copies_the_event ... ok\r\n"
    b"test gui::jobs::auto_fix_tests::headless_autofix_child ... "
    b"ignored, runs inside a child with an isolated app home\r\n\r\n"
    b"test result: ok. 149 passed; 0 failed; 3 ignored; 0 measured; "
    b"0 filtered out; finished in 49.18s\r\n"
)
FAIL = (
    b"test result: FAILED. 148 passed; 1 failed; 3 ignored; 0 measured; "
    b"0 filtered out; finished in 49.18s\r\n"
)


class WineRunnerTest(unittest.TestCase):
    def run_wine(self, sample, termination):
        with tempfile.TemporaryDirectory() as tmp:
            wine = Path(tmp, "wine")
            wine.write_text(
                "#!/bin/sh\ncat \"$SAMPLE\"\n" + termination + "\n",
                encoding="utf-8",
            )
            wine.chmod(0o755)
            output = Path(tmp, "output")
            output.write_bytes(sample)
            return subprocess.run(
                [GATE, "--wine-test-runner", "rpgt_core-fixture.exe"],
                env={
                    **os.environ,
                    "PATH": f"{tmp}:{os.environ['PATH']}",
                    "SAMPLE": str(output),
                },
                capture_output=True,
                check=False,
            )

    def test_complete_summary_after_sigkill_is_accepted(self):
        result = self.run_wine(PASS, "kill -KILL $$")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(b"rpgt_core-fixture.exe", result.stdout)
        self.assertIn(b"152 tests announced, 149 passed, 3 ignored", result.stdout)

    def test_other_failures_stay_failures(self):
        for label, sample, termination in [
            ("crash before summary", PASS.split(b"test result:")[0], "kill -KILL $$"),
            ("failed summary", PASS.split(b"test result:")[0] + FAIL, "kill -KILL $$"),
            ("last summary failed", PASS + FAIL, "kill -KILL $$"),
            ("missing announcement", PASS.replace(b"running 152 tests\r\n", b""), "kill -KILL $$"),
            ("incomplete count", PASS.replace(b"running 152", b"running 153"), "kill -KILL $$"),
            ("new run without summary", PASS + b"running 1 test\n", "kill -KILL $$"),
            ("normal nonzero exit", PASS, "exit 101"),
            ("normal exit 137", PASS, "exit 137"),
            ("different signal", PASS, "kill -TERM $$"),
        ]:
            with self.subTest(label=label):
                result = self.run_wine(sample, termination)
                self.assertNotEqual(result.returncode, 0, result.stdout)

    def test_normal_success_stays_success(self):
        result = self.run_wine(PASS, "exit 0")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, PASS)


if __name__ == "__main__":
    unittest.main()
