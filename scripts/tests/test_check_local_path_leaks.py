from __future__ import annotations

import ast
import contextlib
import importlib.util
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest


SCRIPT_PATH = Path(__file__).resolve().parents[1] / "check_local_path_leaks.py"
REPO_ROOT = Path(__file__).resolve().parents[2]

_SPEC = importlib.util.spec_from_file_location("check_local_path_leaks", SCRIPT_PATH)
assert _SPEC is not None and _SPEC.loader is not None
guard = importlib.util.module_from_spec(_SPEC)
sys.modules["check_local_path_leaks"] = guard
_SPEC.loader.exec_module(guard)

SINGLE_BS = "\\"
DOUBLE_BS = "\\\\"
UNC_PREFIX = "\\\\?\\"


def _macos_path(user: str, suffix: str = "Project/app") -> str:
    if not suffix:
        return "/".join(["", "Users", user])
    return "/".join(["", "Users", user, suffix])


def _linux_path(user: str, suffix: str = "work/app") -> str:
    if not suffix:
        return "/".join(["", "home", user])
    return "/".join(["", "home", user, suffix])


def _win_path(
    user: str,
    sep: str = SINGLE_BS,
    drive: str = "C:",
    users_dir: str = "Users",
    suffix: str = "Documents",
) -> str:
    if not suffix:
        return f"{drive}{sep}{users_dir}{sep}{user}"
    return f"{drive}{sep}{users_dir}{sep}{user}{sep}{suffix}{sep}file.txt"


def _encoded_path(user: str, suffix: str = "Project") -> str:
    if not suffix:
        return f"-Users-{user}"
    return f"-Users-{user}-{suffix}"


def _volume_path(vol: str, suffix: str = "cache/out") -> str:
    if not suffix:
        return "/".join(["", "Volumes", vol])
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

        win_raw = _win_path(user_c, sep=SINGLE_BS)
        win_json = _win_path(user_c, sep=DOUBLE_BS)
        win_fwd = _win_path(user_c, sep="/", drive="d:", users_dir="users")
        win_unc = UNC_PREFIX + win_raw

        self.write(
            "docs/sample.md",
            "\n".join(
                [
                    f"GS={_macos_path(user_a, 'repo/gssh.sh')}",
                    f"uri=file://{_macos_path(user_a, 'notes.md')}",
                    f"remote=`{_linux_path(user_b, 'wt/run.sh')}`",
                    f"win_raw={win_raw}",
                    f'win_json="{win_json}"',
                    f"win_fwd={win_fwd}",
                    f"win_unc={win_unc}",
                    f"session=/private/tmp/tool-501/{_encoded_path(user_d, 'DuDuClaw')}/log",
                    f"cache={_volume_path(vol_a, 'cargo-target')}",
                    f"cold={_volume_path(vol_b, 'releases')}",
                    f"bare={_volume_path(vol_a, '')}",
                ]
            )
            + "\n",
        )

        code, out, err = self.run_cli("--paths", "docs/sample.md")
        self.assertEqual(code, 1, out + err)
        self.assertEqual(err, "")
        for rule_id in ("LPL-01", "LPL-02", "LPL-03", "LPL-04", "LPL-05"):
            self.assertIn(rule_id, out)
        self.assertIn("<redacted>", out)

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
        # B3 contract: no unsalted fingerprint field in JSON or text output.
        for item in payload["violations"]:
            self.assertNotIn("fingerprint", item)
        self.assertNotIn("fingerprint", out_json)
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

    def test_same_line_multi_path_preview_zero_leak_and_linear_performance(self) -> None:
        user_a = "zqvreal"
        user_b = "kwmreal"
        vol_a = "Build"
        self.write(
            "docs/multi.md",
            "\n".join(
                [
                    f"cp {_macos_path(user_a, 'a')} {_macos_path(user_b, 'secretsub')}",
                    f"rsync {_volume_path(vol_a, 'x')} {_macos_path(user_a, 'secretsub')}",
                    f"echo {user_a} && mv {_macos_path(user_a, 'a')} {_linux_path(user_b, 'secretsub')}",
                ]
            )
            + "\n",
        )

        code, out, err = self.run_cli("--paths", "docs/multi.md")
        self.assertEqual(code, 1, out + err)
        self.assertEqual(err, "")
        for leaked in (user_a, user_b, vol_a, "secretsub"):
            self.assertNotIn(leaked, out)

        code_json, out_json, _ = self.run_cli("--paths", "docs/multi.md", "--json")
        self.assertEqual(code_json, 1)
        payload = json.loads(out_json)
        self.assertEqual(payload["active_count"], 6)
        for leaked in (user_a, user_b, vol_a, "secretsub"):
            self.assertNotIn(leaked, out_json)

        # S4 contract: 220KB single line with 20,000 repeated matches must run in
        # linear O(n) time (< 1.0s; target < 50-200ms) with zero leaked tokens.
        token = ":" + _macos_path("qqdev", "") + "/"
        long_line = token * 20000
        self.assertGreater(len(long_line), 220000)
        start = time.monotonic()
        violations = guard.scan_line("docs/long.txt", 1, long_line)
        elapsed = time.monotonic() - start
        self.assertEqual(len(violations), 20000)
        self.assertLess(elapsed, 1.0, f"Linear scan too slow: {elapsed:.3f}s")
        self.assertNotIn("qqdev", violations[0].redacted_preview)
        self.assertNotIn("qqdev", violations[-1].redacted_preview)

    def test_no_trailing_slash_paths_and_dudu_not_allowlisted(self) -> None:
        user_a = "jdoe"
        user_b = "mchen"
        user_c = "rpatel"
        user_d = "klee"
        bare_win = _win_path(user_c, sep=SINGLE_BS, suffix="")
        dudu_win = _win_path("dudu", sep=SINGLE_BS, suffix="work")

        self.write(
            "docs/bare.md",
            "\n".join(
                [
                    f"HOME={_macos_path(user_a, '')}",
                    f"cd {_linux_path(user_b, '')}",
                    f"PROFILE={bare_win}",
                    f"ENC={_encoded_path(user_d, '')}",
                    f"bold **{_macos_path(user_a, '')}**",
                    f"pipe|{_linux_path(user_b, '')}|end",
                    f"win_acct={dudu_win}",
                ]
            )
            + "\n",
        )

        code, out, err = self.run_cli("--paths", "docs/bare.md", "--json")
        self.assertEqual(code, 1, out + err)
        self.assertEqual(err, "")
        payload = json.loads(out)
        self.assertEqual(payload["active_count"], 7)
        self.assertEqual(
            payload["by_rule"],
            {"LPL-01": 2, "LPL-02": 2, "LPL-03": 2, "LPL-04": 1},
        )
        for leaked in (user_a, user_b, user_c, user_d, "dudu"):
            self.assertNotIn(leaked, out)

    def test_symlink_outside_repo_not_read_and_never_leaks_absolute_path(self) -> None:
        outside_tmp = tempfile.TemporaryDirectory()
        self.addCleanup(outside_tmp.cleanup)
        outside_user = "zqvreal"
        outside_dir = Path(outside_tmp.name) / "Users" / outside_user / "proj"
        outside_dir.mkdir(parents=True, exist_ok=True)
        outside_file = outside_dir / "leak.md"
        outside_file.write_text(f"secret={_macos_path(outside_user, 'secret')}\n", encoding="utf-8")

        (self.root / "docs").mkdir(parents=True, exist_ok=True)
        link_path = self.root / "docs" / "link.md"
        os.symlink(outside_file, link_path)
        self.write("docs/clean.md", f"ok={_macos_path('alice', 'demo')}\n")

        # Directory scan skips external symlink without reading or leaking target path.
        code, out, err = self.run_cli("--paths", "docs")
        self.assertEqual(code, 0, out + err)
        self.assertNotIn(outside_user, out)
        self.assertNotIn(outside_user, err)
        self.assertNotIn(str(outside_tmp.name), out)
        self.assertNotIn(str(outside_tmp.name), err)

        # Explicit --paths pointing at external symlink fails closed without leaking resolved path.
        code_exp, out_exp, err_exp = self.run_cli("--paths", "docs/link.md", "--json")
        self.assertEqual(code_exp, 1, out_exp + err_exp)
        self.assertNotIn(outside_user, out_exp)
        self.assertNotIn(outside_user, err_exp)
        self.assertNotIn(str(outside_tmp.name), out_exp)
        self.assertNotIn(str(outside_tmp.name), err_exp)
        payload = json.loads(out_exp)
        self.assertEqual(payload["error_count"], 1)
        self.assertEqual(payload["errors"][0]["path"], "docs/link.md")

        # Explicit --paths pointing directly outside repo fails closed and redacts path.
        code_abs, out_abs, err_abs = self.run_cli("--paths", str(outside_file), "--json")
        self.assertEqual(code_abs, 1, out_abs + err_abs)
        self.assertNotIn(outside_user, out_abs)
        self.assertNotIn(outside_user, err_abs)
        self.assertNotIn(str(outside_tmp.name), out_abs)
        self.assertNotIn(str(outside_tmp.name), err_abs)

    def test_non_utf8_text_is_scanned_and_unreadable_file_fails_closed(self) -> None:
        # Latin-1 byte 0xE9 must NOT cause a text file to be silently skipped.
        secret_user = "jdoe"
        latin1_payload = b"caf\xe9 " + _macos_path(secret_user, "repo").encode("ascii") + b"\n"
        self.write_bytes("docs/latin1.txt", latin1_payload)

        code, out, err = self.run_cli("--paths", "docs/latin1.txt")
        self.assertEqual(code, 1, out + err)
        self.assertIn("LPL-01", out)
        self.assertNotIn(secret_user, out)

        # UTF-16 BOM text file must also be scanned rather than skipped as binary.
        utf16_payload = f"path={_linux_path('mchen', 'repo')}\n".encode("utf-16")
        self.write_bytes("docs/utf16.txt", utf16_payload)
        code_u16, out_u16, _ = self.run_cli("--paths", "docs/utf16.txt")
        self.assertEqual(code_u16, 1, out_u16)
        self.assertIn("LPL-02", out_u16)
        self.assertNotIn("mchen", out_u16)

        # Unreadable text file (chmod 000) must fail closed without leaking absolute path.
        if hasattr(os, "geteuid") and os.geteuid() != 0:
            locked = self.write("docs/locked.txt", "hello\n")
            os.chmod(locked, 0)
            self.addCleanup(lambda: os.chmod(locked, 0o600) if locked.exists() else None)

            code_err, out_err, err_err = self.run_cli("--paths", "docs/locked.txt", "--json")
            self.assertEqual(code_err, 1, out_err + err_err)
            payload = json.loads(out_err)
            self.assertEqual(payload["error_count"], 1)
            self.assertEqual(payload["errors"][0]["path"], "docs/locked.txt")
            self.assertNotIn(str(self.root), out_err)
            self.assertNotIn(str(self.root), err_err)

    def test_allows_synthetic_users_placeholders_urls_and_generic_volumes(self) -> None:
        win_bob = _win_path("bob", sep=SINGLE_BS)
        win_op = _win_path("operator", sep=DOUBLE_BS)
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
                    "linux_dot=/home/.duduclaw/config.toml",
                    "linux_bare_file=/home/config.toml.bak.20260815T090000Z",
                    "linux_bare_json=/home/k.json",
                    f"win_bob={win_bob}",
                    f"win_op={win_op}",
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

        code, out, err = self.run_cli(
            "--paths", "crates", "--write-baseline", str(baseline_file)
        )
        self.assertEqual(code, 1, out + err)
        baseline_raw = baseline_file.read_text(encoding="utf-8")
        self.assertNotIn(secret_user, baseline_raw)
        self.assertNotIn("fingerprint", baseline_raw)

        code, out, err = self.run_cli(
            "--paths", "crates", "--baseline", str(baseline_file), "--json"
        )
        self.assertEqual(code, 0, out + err)
        data = json.loads(out)
        self.assertEqual(data["active_count"], 0)
        self.assertEqual(data["baselined_count"], 1)
        self.assertEqual(data["stale_baseline_count"], 0)

        self.write("crates/demo/other.rs", f'let q = "{_linux_path("mchen", "repo")}";\n')
        code, out, err = self.run_cli(
            "--paths", "crates", "--baseline", str(baseline_file)
        )
        self.assertEqual(code, 1, out + err)
        self.assertIn("1 active violation", out)
        self.assertNotIn("mchen", out)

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
        self.assertNotIn(str(self.root), err)

        bad_baseline = self.write("bad-baseline.json", "{not valid json")
        self.write("docs/ok.md", "hello\n")
        code, _, err = self.run_cli("--paths", "docs/ok.md", "--baseline", str(bad_baseline))
        self.assertEqual(code, 1)
        self.assertIn("invalid baseline file", err)
        self.assertNotIn(str(self.root), err)

        code, _, err = self.run_cli("--paths", "docs/ok.md", "--baseline", str(self.root / "missing.json"))
        self.assertEqual(code, 1)
        self.assertIn("invalid baseline file", err)
        self.assertNotIn(str(self.root), err)

    def test_summary_only_mode(self) -> None:
        self.write("docs/bad.md", f"x={_macos_path('jdoe', 'a')}\n")
        code, out, err = self.run_cli("--paths", "docs/bad.md", "--summary-only")
        self.assertEqual(code, 1, out + err)
        self.assertIn("LPL-01=1", out)
        self.assertNotIn("docs/bad.md:1", out)
        self.assertNotIn("jdoe", out)

    def test_scripts_are_pure_ascii_and_py39_parseable(self) -> None:
        for path in (SCRIPT_PATH, Path(__file__).resolve()):
            with self.subTest(path=path.name):
                raw = path.read_bytes()
                non_ascii = [b for b in raw if b >= 0x80]
                self.assertEqual(non_ascii, [], f"Non-ASCII bytes found in {path.name}")
                ast.parse(raw.decode("ascii"), filename=str(path), feature_version=(3, 9))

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
