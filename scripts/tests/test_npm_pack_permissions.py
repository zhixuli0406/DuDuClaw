import importlib.util
import io
from pathlib import Path
import tarfile
import tempfile
import unittest


script = Path(__file__).resolve().parents[1] / "release_asset_guards.py"
spec = importlib.util.spec_from_file_location("release_asset_guards", script)
guard = importlib.util.module_from_spec(spec)
spec.loader.exec_module(guard)


class NpmPackPermissionsTests(unittest.TestCase):
    def write_payload(self, directory, mode):
        content = b"#!/usr/bin/env node\n"
        staging = directory / "staging"
        cli = staging / "bin" / "duduclaw"
        cli.parent.mkdir(parents=True)
        cli.write_bytes(content)
        cli.chmod(0o755)
        archive = directory / "package.tgz"
        with tarfile.open(archive, "w:gz") as package:
            member = tarfile.TarInfo("package/bin/duduclaw")
            member.mode = mode
            member.size = len(content)
            package.addfile(member, io.BytesIO(content))
        return archive, staging

    def test_preserves_staged_execute_permissions(self):
        with tempfile.TemporaryDirectory() as tmp:
            archive, staging = self.write_payload(Path(tmp), 0o755)
            guard.verify_npm_pack(archive, staging)

    def test_rejects_identical_bytes_without_execute_permissions(self):
        with tempfile.TemporaryDirectory() as tmp:
            archive, staging = self.write_payload(Path(tmp), 0o644)
            with self.assertRaisesRegex(ValueError, "missing executable permissions"):
                guard.verify_npm_pack(archive, staging)


if __name__ == "__main__":
    unittest.main()
