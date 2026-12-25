"""Regression tests for the CI gate, using synthetic guard scripts."""

from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


class GovernanceGateTests(unittest.TestCase):
    def setUp(self):
        repo = Path(__file__).resolve().parents[1]
        scratch = (repo / ".tmp").resolve()
        if not scratch.is_relative_to(repo):
            self.fail("Synthetic CI fixture must stay within the PureCloud checkout")
        scratch.mkdir(exist_ok=True)
        directory = tempfile.TemporaryDirectory(prefix="ci-governance-", dir=scratch)
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.manifest = self.root / "PureCloud/src-tauri/Cargo.toml"
        self.manifest.parent.mkdir(parents=True)
        self.manifest.write_text("[package]", encoding="utf-8")
        lock = self.root / "contracts/test_integrity_lock.json"
        lock.parent.mkdir()
        lock.write_text("{}", encoding="utf-8")
        (self.root / "scripts").mkdir()
        self.runner = repo / "scripts/check_ci_governance.py"

    def run_gate(self, slop_result=0, quality_result=0):
        for name, result in (
            ("slop_guard", slop_result),
            ("test_quality_guard", quality_result),
        ):
            (self.root / "scripts" / f"{name}.py").write_text(
                "from pathlib import Path\n"
                "import sys\n"
                f"assert sys.argv[1:] == ['--root', {str(self.root.resolve())!r}, '--project', 'cloud']\n"
                f"print({name!r})\n"
                f"raise SystemExit({result})\n",
                encoding="utf-8",
            )
        return subprocess.run(
            [sys.executable, "-X", "utf8", "-B", str(self.runner), str(self.root)],
            text=True,
            encoding="utf-8",
            capture_output=True,
            check=False,
        )

    def test_runs_both_checks_against_the_nested_checkout(self):
        result = self.run_gate()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("slop_guard\n", result.stdout)
        self.assertIn("test_quality_guard\n", result.stdout)

    def test_propagates_first_guard_failure(self):
        result = self.run_gate(slop_result=7)
        self.assertEqual(result.returncode, 7, result.stdout)
        self.assertNotIn("test_quality_guard", result.stdout)

    def test_propagates_second_guard_failure(self):
        result = self.run_gate(quality_result=9)
        self.assertEqual(result.returncode, 9, result.stdout)
        self.assertIn("test_quality_guard\n", result.stdout)

    def test_missing_purecloud_checkout_is_an_error(self):
        self.manifest.unlink()
        result = self.run_gate()
        self.assertEqual(result.returncode, 1)
        self.assertIn("Cargo.toml", result.stderr)
        self.assertEqual(result.stdout, "")


if __name__ == "__main__":
    unittest.main()
