"""No production credentials or user profiles are used."""
import json
import os
from pathlib import Path
import shutil
import tempfile
import unittest
from unittest.mock import patch

import release


class ReleaseTests(unittest.TestCase):
    def test_versions_increase_together(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for name in release.VERSION_FILES:
                (root / name).parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(release.ROOT / name, root / name)
            initial = release.versions(root)
            with self.assertRaises(ValueError):
                release.versions(root, initial)
            for value in ("01.0.1", "1.0", "1.1000.0", "1.0.1000", "2.1.1-beta", "2100.1.0"):
                with self.assertRaises(ValueError):
                    release.code(value)
            self.assertEqual([release.code(v) for v in ("1.0.0", "1.0.1", "1.1.0", "2.0.0")],
                             [1000000, 1000001, 1001000, 2000000])
            release.versions(root, "2100.0.0")
            self.assertEqual(release.versions(root), "2100.0.0")
            self.assertEqual(json.loads((root / "package.json").read_text("utf8"))["version"], "2100.0.0")

    def test_repositories(self):
        for remote in ("demo/PureCloud", "https://github.com/demo/PureCloud.git",
                       "git@github.com:demo/PureCloud.git"):
            self.assertEqual(release.repository(remote), "demo/PureCloud")
        for invalid in ("", ".demo/foo", "https://me@github.com/demo/repo", "git@other:demo/repo",
                        "a/../b", "demo/repo#fragment", "demo/repo?query", "demo/repo/other"):
            with self.assertRaises(ValueError):
                release.repository(invalid)

    @patch.dict(os.environ, {"GITHUB_ACTIONS": "true", "GITHUB_REPOSITORY": "demo/PureCloud",
                             "PURECLOUD_PUBLIC_REPO": ""})
    def test_two_downloads(self):
        result = release.plan("1.0.1", release.release_repo())
        self.assertEqual(result["urls"], [
            "https://github.com/demo/PureCloud/releases/download/v1.0.1/PureCloud-1.0.1-win64.zip",
            "https://github.com/demo/PureCloud/releases/download/v1.0.1/PureCloud-1.0.1-arm64.apk",
        ])


if __name__ == "__main__":
    unittest.main()
