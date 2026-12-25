import contextlib
import importlib.util
import io
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


SCRIPT_PATH = Path(__file__).resolve().parents[1] / "check_local_path_leaks.py"
REPO_ROOT = Path(__file__).resolve().parents[2]

_SPEC = importlib.util.spec_from_file_location("check_local_path_leaks", SCRIPT_PATH)
assert _SPEC is not None and _SPEC.loader is not None
guard = importlib.util.module_from_spec(_SPEC)
sys.modules["check_local_path_leaks"] = guard
_SPEC.loader.exec_module(guard)


def _macos_path(user: str, suffix: str = "Project/app") -> str:
    return "/".join(["", "Users", user, suffix])


def _linux_path(user: str, suffix: str = "work/app") -> str:
    return "/".join(["", "home", user, suffix])


def _win_path(user: str, sep: str = "\\", drive: str = "C:", users_dir: str = "Users") -> str:
    return f"{drive}{sep}{users_dir}{sep}{user}{sep}Documents{sep}file.txt"


def _encoded_path(user: str, suffix: str = "Project") -> str:
    return f"-Users-{user}-{suffix}"


def _volume_path(vol: str, suffix: str = "cache/out") -> str:
    return "/".join(["", "Volumes", vol, suffix])


class LocalPathLeakGuardTest(unittest.TestCase):
    def setUp(self) -> None:
        self.temp = tempfile.TemporaryDirectory(dir=Path(__file__).parent)
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name).resolve()

    def write(self, rel_path: str, content: str) -> Path:
        path = self.root / rel_path
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content, encoding="utf-8")
        return path

    def write_bytes(self, rel_path: str, data: bytes) -> Path:
        path = self.root / rel_path
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
        return path

    def run_cli(self, *extra_args: str) -> tuple[int, str, str]:
        stdout_buf = io.StringIO()
        stderr_buf = io.StringIO()
        args = ["--repo-root", str(self.root), *extra_args]
        with contextlib.redirect_stdout(stdout_buf), contextlib.redirect_stderr(stderr_buf):
            code = guard.main(args)
        return code, stdout_buf.getvalue(), stderr_buf.getvalue()

    def test_detects_macos_linux_windows_encoded_and_private_volume_leaks(self) -> None:
        user_a = "jdoe"
        user_b = "mchen"
        user_c = "rpatel"
        user_d = "klee"
        vol_a = "Build"
        vol_b = "Archive"

        self.write(
            "docs/sample.md",
            "\n".join(
                [
                    f"GS={_macos_path(user_a, 'repo/gssh.sh')}",
                    f"uri=file://{_macos_path(user_a, 'notes.md')}",
                    f"remote=`{_linux_path(user_b, 'wt/run.sh')}`",
                    f"win_raw={_win_path(user_c, sep='\\')}",
                    f'win_json="{_win_path(user_c, sep="\\\\")}"',
                    f"win_fwd={_win_path(user_c, sep='/', drive='d:', users_dir='users')}",
                    f"win_unc=\\\\?\\{_win_path(user_c, sep='\\')}",
                    f"session=/private/tmp/tool-501/{_encoded_path(user_d, 'DuDuClaw')}/log",
                    f"cache={_volume_path(vol_a, 'cargo-target')}",
                    f"cold={_volume_path(vol_b, 'releases')}",
                    "bare=" + "/".join(["", "Volumes", vol_a]),
                ]
            )
            + "\n",
        )

        code, out, err = self.run_cli("--paths", "docs/sample.md")
        self.assertEqual(code, 1, out + err)
        self.assertEqual(err, "")
        self.assertIn("LPL-01", out)
        self.assertIn("LPL-02", out)
        self.assertIn("LPL-03", out)
        self.assertIn("LPL-04", out)
        self.assertIn("LPL-05", out)
        self.assertIn("<REDACTED>", out)
        self.assertIn("<REDACTED_VOLUME>", out)

        # Redaction contract: raw usernames, private volume names, and trailing
        # sensitive subpaths must never appear in stdout or stderr.
        for leaked in (
            user_a,
            user_b,
            user_c,
            user_d,
            vol_a,
            vol_b,
            "gssh.sh",
            "cargo-target",
            "releases",
        ):
            self.assertNotIn(leaked, out)
            self.assertNotIn(leaked, err)

        code_json, out_json, err_json = self.run_cli("--paths", "docs/sample.md", "--json")
        self.assertEqual(code_json, 1, out_json + err_json)
        self.assertEqual(err_json, "")
        payload = json.loads(out_json)
        self.assertEqual(payload["status"], "failed")
        self.assertEqual(payload["active_count"], 11)
        self.assertEqual(
            payload["by_rule"],
            {"LPL-01": 2, "LPL-02": 1, "LPL-03": 4, "LPL-04": 1, "LPL-05": 3},
        )
        for leaked in (
            user_a,
            user_b,
            user_c,
            user_d,
            vol_a,
            vol_b,
            "gssh.sh",
            "cargo-target",
            "releases",
        ):
            self.assertNotIn(leaked, out_json)

    def test_allows_synthetic_users_placeholders_urls_and_generic_volumes(self) -> None:
        self.write(
            "docs/clean.md",
            "\n".join(
                [
                    f"mac_alice={_macos_path('alice', 'work')}",
                    f"mac_upper={_macos_path('Alice', 'work')}",
                    f"mac_you={_macos_path('YOU', 'work')}",
                    f"linux_example={_linux_path('example', 'app')}",
                    f"linux_ops={_linux_path('ops-alice', 'app')}",
                    f"linux_service={_linux_path('duduclaw', 'state')}",
                    f"linux_dot=/home/.duduclaw/config.toml",
                    f"win_bob={_win_path('bob')}",
                    f"win_op={_win_path('operator', sep='\\\\')}",
                    f"enc_x={_encoded_path('x', 'repo')}",
                    "placeholder_angle=/Users/<user>/repo",
                    "placeholder_brace=/Users/{user}/repo",
                    "placeholder_fmt=/Users/{}/repo",
                    "placeholder_env=/home/$USER/repo",
                    "placeholder_env2=/home/${USER}/repo",
                    "placeholder_win=C:\\Users\\%USERNAME%\\repo",
                    "url_github=https://github.com/org/repo/Users/jdoe/file.rs",
                    "url_http=http://localhost:8080/home/mchen/index.html",
                    "nested_tmp=/private/tmp/sandbox/home/mchen/config.toml",
                    "cli_flag=--Users-jdoe-mode=1",
                    "generic_vol=/Volumes/NAS/team",
                    "generic_usb=/Volumes/USB/data",
                ]
            )
            + "\n",
        )

        code, out, err = self.run_cli("--paths", "docs/clean.md")
        self.assertEqual(code, 0, out + err)
        self.assertEqual(err, "")
        self.assertIn("0 active violations", out)

    def test_skips_ignored_dirs_lockfiles_and_binaries(self) -> None:
        secret_user = "jdoe"
        leak_line = f"path={_macos_path(secret_user, 'secret')}\n"
        self.write("crates/target/generated.rs", leak_line)
        self.write("web/src/node_modules/pkg/index.js", leak_line)
        self.write("crates/Cargo.lock", leak_line)
        self.write("web/src/package-lock.json", leak_line)
        self.write_bytes("docs/image.png", b"\x89PNG\r\n\x1a\n" + leak_line.encode("utf-8"))
        self.write_bytes("docs/blob.dat", b"abc\x00" + leak_line.encode("utf-8"))
        self.write("docs/ok.md", f"example={_macos_path('alice', 'demo')}\n")

        code, out, err = self.run_cli()
        self.assertEqual(code, 0, out + err)
        self.assertIn("0 active violations", out)

    def test_baseline_write_apply_and_strict_mode(self) -> None:
        secret_user = "jdoe"
        target = self.write("crates/demo/lib.rs", f'let p = "{_macos_path(secret_user, "repo")}";\n')
        baseline_file = self.root / "baseline.json"

        # Generate baseline while leak exists.
        code, out, err = self.run_cli(
            "--paths", "crates", "--write-baseline", str(baseline_file)
        )
        self.assertEqual(code, 1, out + err)
        baseline_raw = baseline_file.read_text(encoding="utf-8")
        self.assertNotIn(secret_user, baseline_raw)

        # Re-running with baseline passes (0 active, 1 baselined).
        code, out, err = self.run_cli(
            "--paths", "crates", "--baseline", str(baseline_file), "--json"
        )
        self.assertEqual(code, 0, out + err)
        data = json.loads(out)
        self.assertEqual(data["active_count"], 0)
        self.assertEqual(data["baselined_count"], 1)
        self.assertEqual(data["stale_baseline_count"], 0)

        # Adding a second unbaselined leak must fail.
        self.write("crates/demo/other.rs", f'let q = "{_linux_path("mchen", "repo")}";\n')
        code, out, err = self.run_cli(
            "--paths", "crates", "--baseline", str(baseline_file)
        )
        self.assertEqual(code, 1, out + err)
        self.assertIn("1 active violation", out)
        self.assertNotIn("mchen", out)

        # Fixing both leaks makes baseline stale: non-strict passes, --strict fails.
        target.write_text(f'let p = "{_macos_path("alice", "repo")}";\n', encoding="utf-8")
        (self.root / "crates/demo/other.rs").unlink()

        code, out, err = self.run_cli(
            "--paths", "crates", "--baseline", str(baseline_file)
        )
        self.assertEqual(code, 0, out + err)

        code_strict, out_strict, err_strict = self.run_cli(
            "--paths", "crates", "--baseline", str(baseline_file), "--strict"
        )
        self.assertEqual(code_strict, 1, out_strict + err_strict)
        self.assertIn("stale_baseline=1", out_strict)

    def test_fail_closed_on_missing_path_or_invalid_baseline(self) -> None:
        code, _, err = self.run_cli("--paths", "docs/does-not-exist.md")
        self.assertEqual(code, 1)
        self.assertIn("target path(s) not found", err)

        bad_baseline = self.write("bad-baseline.json", "{not valid json")
        self.write("docs/ok.md", "hello\n")
        code, _, err = self.run_cli("--paths", "docs/ok.md", "--baseline", str(bad_baseline))
        self.assertEqual(code, 1)
        self.assertIn("invalid baseline file", err)

        code, _, err = self.run_cli("--paths", "docs/ok.md", "--baseline", str(self.root / "missing.json"))
        self.assertEqual(code, 1)
        self.assertIn("invalid baseline file", err)

    def test_summary_only_mode(self) -> None:
        self.write("docs/bad.md", f"x={_macos_path('jdoe', 'a')}\n")
        code, out, err = self.run_cli("--paths", "docs/bad.md", "--summary-only")
        self.assertEqual(code, 1, out + err)
        self.assertIn("LPL-01=1", out)
        self.assertNotIn("docs/bad.md:1", out)
        self.assertNotIn("jdoe", out)

    def test_scripts_are_pure_ascii(self) -> None:
        for path in (SCRIPT_PATH, Path(__file__).resolve()):
            with self.subTest(path=path.name):
                raw = path.read_bytes()
                non_ascii = [b for b in raw if b >= 0x80]
                self.assertEqual(non_ascii, [], f"Non-ASCII bytes found in {path.name}")

    def test_real_repo_docs_and_guard_scripts_are_clean(self) -> None:
        result = subprocess.run(
            [
                sys.executable,
                str(SCRIPT_PATH),
                "--repo-root",
                str(REPO_ROOT),
                "--paths",
                "docs/architecture",
                "docs/rfc",
                "scripts/check_local_path_leaks.py",
                "scripts/tests/test_check_local_path_leaks.py",
            ],
            capture_output=True,
            text=True,
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("0 active violations", result.stdout)


if __name__ == "__main__":
    unittest.main()
