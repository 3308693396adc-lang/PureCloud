import hashlib
from io import BytesIO
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from release import plan
import verify_public_release as verify


class ReleaseFiles(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.folder = Path(tmp.name)
        self.meta = plan("1.0.0", "Demo/PureCloud")
        sums = []
        for name in verify.expected(self.meta):
            content = name.encode()
            (self.folder / name).write_bytes(content)
            sums.append(f"{hashlib.sha256(content).hexdigest()}  {name}\n")
        (self.folder / "SHA256SUMS.txt").write_text("".join(sums), encoding="ascii")
        self.files = verify.verify_folder(self.folder, self.meta)
        self.latest = dict(tag_name="v1.0.0", draft=False, prerelease=False, assets=[
            dict(name=n, size=s, state="uploaded") for n, (s, _) in self.files.items()
        ])

    def test_excludes_extra_files_and_detects_changes(self):
        extra = self.folder / "debug.log"
        extra.write_bytes(b"test")
        with self.assertRaises(ValueError):
            verify.verify_folder(self.folder, self.meta)
        extra.unlink()
        (self.folder / self.meta["assets"][0]).write_bytes(b"changed")
        with self.assertRaises(ValueError):
            verify.verify_folder(self.folder, self.meta)

    def test_wrong_release_or_incomplete_assets(self):
        for change in (dict(draft=True), dict(prerelease=True), dict(tag_name="v1.1.0"),
                       dict(assets=self.latest["assets"][:-1])):
            with self.assertRaises(ValueError):
                verify.verify_latest({**self.latest, **change}, self.meta, self.files)

    def test_downloads_match_pinned_release_and_hashes(self):
        def get(url):
            if url.endswith("/releases/latest"):
                stream = BytesIO(json.dumps(self.latest).encode())
            else:
                self.assertTrue(url.startswith("https://github.com/Demo/PureCloud/releases/download/v1.0.0/"))
                stream = BytesIO((self.folder / url.split("/")[-1]).read_bytes())
            stream.geturl = lambda: url
            return stream

        with patch.object(verify, "get", get), patch("builtins.print"):
            verify.verify_public(self.meta, self.files)
            (self.folder / "SHA256SUMS.txt").write_bytes(b"x" * self.files["SHA256SUMS.txt"][0])
            with self.assertRaises(ValueError):
                verify.verify_public(self.meta, self.files)
