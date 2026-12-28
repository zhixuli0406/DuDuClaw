"""Exercise exact PyPI readback, including an immutable mismatching artifact."""

import hashlib
import importlib.util
import io
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

SPEC = importlib.util.spec_from_file_location(
    "verify_pypi_release", Path(__file__).resolve().parents[1] / "verify_pypi_release.py"
)
VERIFY = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(VERIFY)
VERSION = "1.89.0"
BODY = b"checked wheel bytes"
SHA = hashlib.sha256(BODY).hexdigest()
URL = "https://files.pythonhosted.org/fixture"
WHEEL = f"duduclaw-{VERSION}-py3-none-any.whl"
SDIST = f"duduclaw-{VERSION}.tar.gz"


class Response(io.BytesIO):
    def geturl(self):
        return URL


class PypiReadbackTests(unittest.TestCase):
    def metadata(self, *rows):
        return {"info": {"name": "duduclaw", "version": VERSION}, "urls": list(rows)}

    def row(self, **changes):
        return dict({"filename": WHEEL, "size": len(BODY), "digests": {"sha256": SHA},
                     "url": URL, "yanked": False}, **changes)

    def test_local_requires_both_files(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / WHEEL).write_bytes(BODY)
            with self.assertRaises(ValueError):
                VERIFY.local_distributions(VERSION, root)
            (root / SDIST).write_bytes(BODY)
            self.assertEqual(VERIFY.local_distributions(VERSION, root), {
                WHEEL: (len(BODY), SHA), SDIST: (len(BODY), SHA),
            })

    def test_missing_and_identical_are_distinguishable(self):
        expected = {WHEEL: (len(BODY), SHA), SDIST: (len(BODY), SHA)}
        self.assertEqual(VERIFY.matching_files(VERSION, expected, None), {})
        self.assertEqual(VERIFY.matching_files(VERSION, expected, self.metadata(self.row())), {WHEEL: URL})

    def test_existing_wrong_hash_yanked_duplicate_and_unexpected_files_fail(self):
        expected = {WHEEL: (len(BODY), SHA)}
        cases = (
            [self.row(digests={"sha256": "0" * 64})], [self.row(yanked=True)],
            [self.row(), self.row()], [self.row(filename="unexpected.whl")],
            [self.row(url="https://example.test/fixture")],
        )
        for rows in cases:
            with self.subTest(rows=rows), self.assertRaises(ValueError):
                VERIFY.matching_files(VERSION, expected, self.metadata(*rows))

    def test_download_must_match_size_and_sha256(self):
        with patch.object(VERIFY, "urlopen", return_value=Response(BODY)):
            VERIFY.verify_download(URL, len(BODY), SHA)
        for bad_bytes in (BODY[:-1], BODY + b"extra", b"x" * len(BODY)):
            with self.subTest(body=bad_bytes), patch.object(VERIFY, "urlopen", return_value=Response(bad_bytes)):
                with self.assertRaises(ValueError):
                    VERIFY.verify_download(URL, len(BODY), SHA)

    def test_upload_success_cannot_hide_a_missing_archive(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for name in (WHEEL, SDIST):
                (root / name).write_bytes(BODY)
            with (patch("sys.argv", ["verify", VERSION, directory, "after"]),
                  patch.object(VERIFY, "wait_for_distributions", return_value={WHEEL: URL}),
                  patch("sys.stderr", new=io.StringIO())):
                self.assertEqual(VERIFY.main(), 1)

    def test_after_waits_for_propagation_and_stops_at_300_seconds(self):
        expected = {WHEEL: (len(BODY), SHA)}
        for ready_at in (280, None):
            with self.subTest(ready_at=ready_at):
                now = 0

                def advance(seconds):
                    nonlocal now
                    self.assertEqual(seconds, 10)
                    now += seconds

                def registry(version, timeout):
                    self.assertEqual(version, VERSION)
                    self.assertLessEqual(timeout, min(15, 300 - now))
                    return self.metadata(self.row()) if now == ready_at else None

                with (patch.object(VERIFY.time, "monotonic", side_effect=lambda: now),
                      patch.object(VERIFY.time, "sleep", side_effect=advance),
                      patch.object(VERIFY, "registry_metadata", side_effect=registry)):
                    result = VERIFY.wait_for_distributions(VERSION, expected)
                self.assertEqual(now, ready_at if ready_at is not None else 300)
                self.assertEqual(result, {WHEEL: URL} if ready_at is not None else {})

    def test_after_does_not_retry_a_wrong_hash_or_size(self):
        for changes in ({"digests": {"sha256": "0" * 64}}, {"size": len(BODY) + 1}):
            with (self.subTest(changes=changes),
                  patch.object(VERIFY, "registry_metadata",
                               return_value=self.metadata(self.row(**changes))) as lookup,
                  patch.object(VERIFY.time, "sleep") as sleep,
                  self.assertRaisesRegex(ValueError, "differs")):
                VERIFY.wait_for_distributions(VERSION, {WHEEL: (len(BODY), SHA)})
            lookup.assert_called_once()
            sleep.assert_not_called()
