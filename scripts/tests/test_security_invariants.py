"""Unit tests for scripts/ci/check_security_invariants.py (Second-Time Rule guards)."""
from __future__ import annotations

import contextlib
import io
import json
from pathlib import Path
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts/ci"))

import check_security_invariants as guard  # noqa: E402


def _write_tree(root: Path, files: dict[str, str]) -> None:
    for rel_path, content in files.items():
        target = root / rel_path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(content, encoding="utf-8")


class Str01RedirectPolicyGuardTests(unittest.TestCase):
    def test_allows_policy_none_and_shared_wrapper(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_tree(
                root,
                {
                    "crates/duduclaw-gateway/src/client.rs": (
                        "pub fn ok() {\n"
                        "    let _ = reqwest::Client::builder()\n"
                        "        .redirect(reqwest::redirect::Policy::none());\n"
                        "}\n"
                    ),
                    "crates/duduclaw-core/src/safe_redirect.rs": (
                        "pub fn shared() -> reqwest::redirect::Policy {\n"
                        "    reqwest::redirect::Policy::custom(|a| a.stop())\n"
                        "}\n"
                    ),
                },
            )
            self.assertEqual(guard.check_str_01(root), [])

    def test_blocks_direct_custom_limited_and_aliased_imports(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_tree(
                root,
                {
                    "crates/duduclaw-gateway/src/bad_direct.rs": (
                        "pub fn f() {\n"
                        "    let _a = reqwest::redirect::Policy::custom(|a| a.follow());\n"
                        "    let _b = reqwest::redirect::Policy::limited(5);\n"
                        "}\n"
                    ),
                    "crates/duduclaw-gateway/src/bad_alias.rs": (
                        "use reqwest::redirect::Policy as RedirectPolicy;\n"
                        "pub fn g() {\n"
                        "    let _c = RedirectPolicy::custom(|a| a.follow());\n"
                        "    let _d = RedirectPolicy::limited(3);\n"
                        "}\n"
                    ),
                },
            )
            violations = guard.check_str_01(root)
            self.assertEqual(
                [(v.path, v.line) for v in violations],
                [
                    ("crates/duduclaw-gateway/src/bad_alias.rs", 3),
                    ("crates/duduclaw-gateway/src/bad_alias.rs", 4),
                    ("crates/duduclaw-gateway/src/bad_direct.rs", 2),
                    ("crates/duduclaw-gateway/src/bad_direct.rs", 3),
                ],
            )
            self.assertTrue(all(v.rule == "STR-01" for v in violations))

    def test_ignores_comments_literals_and_test_only_code(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_tree(
                root,
                {
                    "crates/duduclaw-gateway/src/safe.rs": (
                        "// reqwest::redirect::Policy::custom(|a| a.follow())\n"
                        'const DOC: &str = "reqwest::redirect::Policy::limited(5)";\n'
                        'const RAW: &str = r#"reqwest::redirect::Policy::custom(|a| a.follow())"#;\n'
                        "\n"
                        "#[cfg(test)]\n"
                        "mod tests {\n"
                        "    fn fixture() {\n"
                        "        let _ = reqwest::redirect::Policy::custom(|a| a.stop());\n"
                        "        let _ = reqwest::redirect::Policy::limited(2);\n"
                        "    }\n"
                        "}\n"
                    ),
                    "crates/duduclaw-gateway/tests/integration.rs": (
                        "fn test_redirect() {\n"
                        "    let _ = reqwest::redirect::Policy::limited(5);\n"
                        "}\n"
                    ),
                    "crates/duduclaw-gateway/src/foo_tests.rs": (
                        "fn helper() {\n"
                        "    let _ = reqwest::redirect::Policy::custom(|a| a.stop());\n"
                        "}\n"
                    ),
                },
            )
            self.assertEqual(guard.check_str_01(root), [])

    def test_ignores_unrelated_non_reqwest_policy_type(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_tree(
                root,
                {
                    "crates/duduclaw-core/src/retry.rs": (
                        "pub struct Policy;\n"
                        "impl Policy { pub fn limited(_n: usize) -> Self { Self } }\n"
                        "pub fn make() -> Policy { Policy::limited(3) }\n"
                    ),
                },
            )
            self.assertEqual(guard.check_str_01(root), [])


class Str02OwnerConsistencyGuardTests(unittest.TestCase):
    def test_blocks_direct_created_by_user_id_reads(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_tree(
                root,
                {
                    "crates/duduclaw-gateway/src/dept_grants/rules.rs": (
                        "pub fn validate(row: &Row) -> Result<(), &'static str> {\n"
                        "    let owner = row.created_by_user_id.as_deref().ok_or(\"denied\")?;\n"
                        "    let _ = owner;\n"
                        "    Ok(())\n"
                        "}\n"
                    ),
                    "crates/duduclaw-gateway/src/handlers/autopilot_department_rpc.rs": (
                        "pub fn list(row: &Row) {\n"
                        "    check(row.created_by_user_id.as_deref());\n"
                        "}\n"
                    ),
                },
            )
            violations = guard.check_str_02(root)
            self.assertEqual(
                [(v.path, v.line) for v in violations],
                [
                    ("crates/duduclaw-gateway/src/dept_grants/rules.rs", 2),
                    ("crates/duduclaw-gateway/src/handlers/autopilot_department_rpc.rs", 2),
                ],
            )
            self.assertTrue(all(v.rule == "STR-02" for v in violations))

    def test_allows_task_owner_updated_fallback_joint_none_and_store_layer(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_tree(
                root,
                {
                    "crates/duduclaw-gateway/src/autopilot_approval.rs": (
                        "pub fn task_owner(rule: &Row) -> Option<&str> {\n"
                        "    rule.updated_by_user_id.as_deref().or(rule.created_by_user_id.as_deref())\n"
                        "}\n"
                        "pub fn rule_revision_hash(rule: &Row) {\n"
                        '    body["created_by_user_id"] = json!(rule.created_by_user_id);\n'
                        '    body["updated_by_user_id"] = json!(rule.updated_by_user_id);\n'
                        "}\n"
                    ),
                    "crates/duduclaw-gateway/src/autopilot_engine/runs.rs": (
                        "pub fn legacy_ok(rule: &Row) -> bool {\n"
                        "    rule.created_by_user_id.is_none() && rule.updated_by_user_id.is_none()\n"
                        "}\n"
                    ),
                    "crates/duduclaw-gateway/src/autopilot_store.rs": (
                        "pub fn insert(row: &Row) {\n"
                        "    bind(&row.created_by_user_id);\n"
                        "}\n"
                    ),
                    "crates/duduclaw-gateway/src/dept_grants/rules.rs": (
                        "pub fn ok(rule: &Row) -> Option<&str> {\n"
                        "    // rule.created_by_user_id in comment\n"
                        "    crate::autopilot_approval::task_owner(rule)\n"
                        "}\n"
                        "#[cfg(test)]\n"
                        "mod tests {\n"
                        "    fn t(rule: &Row) { let _ = rule.created_by_user_id.as_deref(); }\n"
                        "}\n"
                    ),
                },
            )
            self.assertEqual(guard.check_str_02(root), [])


class Str05LocalPathLeakGuardTests(unittest.TestCase):
    def test_allows_synthetic_allowlisted_usernames(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_tree(
                root,
                {
                    "crates/duduclaw-core/src/sample.rs": (
                        'const P1: &str = "/Users/alice/.duduclaw/config.toml";\n'
                        'const P2: &str = "/Users/Bob/Documents/report.pdf";\n'
                        'const P3: &str = "/Users/amy/project";\n'
                        'const P4: &str = "/Users/prod/service";\n'
                        'const P5: &str = "/Users/user/work";\n'
                        'const P6: &str = "/Users/u/tmp";\n'
                        'const P7: &str = "/Users/x/Downloads";\n'
                        'const P8: &str = "/Users/example/data";\n'
                        'const P9: &str = "/Users/test/repo";\n'
                    ),
                    "docs/guides/example.md": "Use `/Users/YOU/.duduclaw/keys/sa.json`.\n",
                    "web/src/i18n/en.json": '{"hint": "/Users/alex/.duduclaw/keys/sa.json"}\n',
                },
            )
            self.assertEqual(guard.check_str_05(root), [])

    def test_blocks_developer_home_path_and_private_project_names(self) -> None:
        users_prefix = "/" + "Users/"
        private_proj = "xianwen" + "-online"
        private_wt = "commercial" + "-wt-v180-linux"
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_tree(
                root,
                {
                    "crates/duduclaw-cli/src/leak.rs": (
                        f'const A: &str = "{users_prefix}devperson/Project/DuDuClaw";\n'
                    ),
                    "crates/duduclaw-core/src/proj.rs": (
                        f'const B: &str = "mkdir -p /Users/alice/Project/{private_proj}/.claude";\n'
                    ),
                    "docs/architecture/notes.md": (
                        f"GS=/Users/alice/Project/{private_wt}/scripts/gssh.sh\n"
                    ),
                    "scripts/helper.py": f'HOME = "{users_prefix}johndoe/workspace"\n',
                    "web/src/sample.ts": f'export const p = "{users_prefix}realdev/secret";\n',
                },
            )
            violations = guard.check_str_05(root)
            self.assertEqual(
                [(v.path, v.line) for v in violations],
                [
                    ("crates/duduclaw-cli/src/leak.rs", 1),
                    ("crates/duduclaw-core/src/proj.rs", 1),
                    ("docs/architecture/notes.md", 1),
                    ("scripts/helper.py", 1),
                    ("web/src/sample.ts", 1),
                ],
            )
            self.assertTrue(all(v.rule == "STR-05" for v in violations))

    def test_ignores_paths_outside_public_l1_trees(self) -> None:
        users_prefix = "/" + "Users/"
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_tree(
                root,
                {
                    "wiki/internal.md": f"{users_prefix}devperson/Project/private\n",
                },
            )
            self.assertEqual(guard.check_str_05(root), [])

    def test_guard_script_and_tests_do_not_self_trigger_str05(self) -> None:
        for rel_path in (
            "scripts/ci/check_security_invariants.py",
            "scripts/tests/test_security_invariants.py",
        ):
            text = (ROOT / rel_path).read_text(encoding="utf-8")
            self.assertEqual(guard.check_str_05_text(text, rel_path), [])


class Str06CommentGuardTests(unittest.TestCase):
    def test_blocks_security_rationalizations_and_stale_untracked_todos(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_tree(
                root,
                {
                    "Cargo.toml": '[workspace.package]\nversion = "1.89.0"\n',
                    "crates/duduclaw-gateway/src/web_fetch.rs": (
                        "pub fn fetch() {\n"
                        "    // Full DNS re-pinning on redirect requires rebuilding,\n"
                        "    // which is not practical. The IP check provides\n"
                        "    // reasonable protection against internal ranges.\n"
                        "}\n"
                    ),
                    "crates/duduclaw-cli/src/mcp_dispatch.rs": (
                        "pub fn dispatch() {\n"
                        "    // TODO(v1.83): resolve effective_agent from principal\n"
                        "}\n"
                    ),
                },
            )
            violations = guard.check_str_06(root)
            self.assertEqual(
                [(v.path, v.line) for v in violations],
                [
                    ("crates/duduclaw-cli/src/mcp_dispatch.rs", 2),
                    ("crates/duduclaw-gateway/src/web_fetch.rs", 3),
                    ("crates/duduclaw-gateway/src/web_fetch.rs", 4),
                ],
            )
            self.assertTrue(all(v.rule == "STR-06" for v in violations))

    def test_allows_non_security_doc_comments_future_todos_and_tracked_todos(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_tree(
                root,
                {
                    "Cargo.toml": '[workspace.package]\nversion = "1.89.0"\n',
                    "crates/duduclaw-gateway/src/emitter.rs": (
                        "/// Intended for call sites where threading the emitter\n"
                        "/// through the call chain is not practical.\n"
                        "pub fn global() {}\n"
                    ),
                    "crates/duduclaw-cli/src/ok_todos.rs": (
                        "// TODO(v1.90): future milestone cleanup\n"
                        "// TODO(v1.83, #594): tracked by GitHub issue\n"
                        "// TODO(v1.83): tracked by RM-247\n"
                        'const LITERAL: &str = "reasonable protection TODO(v1.80)";\n'
                    ),
                },
            )
            self.assertEqual(guard.check_str_06(root), [])

    def test_fails_closed_when_workspace_version_cannot_be_read(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_tree(root, {"crates/duduclaw-core/src/lib.rs": "pub fn ok() {}\n"})
            violations = guard.check_str_06(root)
            self.assertEqual(len(violations), 1)
            self.assertEqual(violations[0].rule, "STR-06")
            self.assertEqual(violations[0].path, "Cargo.toml")

    def test_detects_nested_block_comment_rationalization(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_tree(
                root,
                {
                    "Cargo.toml": '[workspace.package]\nversion = "1.89.0"\n',
                    "crates/duduclaw-gateway/src/block.rs": (
                        "/* outer /* nested */ comment:\n"
                        "   DNS re-pinning is not practical here.\n"
                        "*/\n"
                        "pub fn f() {}\n"
                    ),
                },
            )
            violations = guard.check_str_06(root)
            self.assertEqual([(v.path, v.line) for v in violations], [("crates/duduclaw-gateway/src/block.rs", 2)])


class CliBehaviorTests(unittest.TestCase):
    def test_cli_exit_codes_rule_selection_and_json_output(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_tree(
                root,
                {
                    "Cargo.toml": '[workspace.package]\nversion = "1.89.0"\n',
                    "crates/duduclaw-gateway/src/web_fetch.rs": (
                        "pub fn bad() {\n"
                        "    let _ = reqwest::redirect::Policy::limited(5);\n"
                        "}\n"
                    ),
                },
            )

            # Selecting only STR-05 should pass (exit 0).
            stdout = io.StringIO()
            stderr = io.StringIO()
            with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
                rc = guard.main(["--root", str(root), "--str-05"])
            self.assertEqual(rc, 0)
            self.assertIn("Security invariants OK", stdout.getvalue())
            self.assertEqual(stderr.getvalue(), "")

            # Selecting STR-01 with --json should fail (exit 1) and report exact location.
            stdout = io.StringIO()
            stderr = io.StringIO()
            with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
                rc = guard.main(["--root", str(root), "--str-01", "--json"])
            self.assertEqual(rc, 1)
            payload = json.loads(stdout.getvalue())
            self.assertEqual(payload["violation_count"], 1)
            self.assertEqual(payload["counts_by_rule"], {"STR-01": 1})
            self.assertEqual(
                payload["violations"][0]["path"],
                "crates/duduclaw-gateway/src/web_fetch.rs",
            )
            self.assertEqual(payload["violations"][0]["line"], 2)


if __name__ == "__main__":
    unittest.main()
