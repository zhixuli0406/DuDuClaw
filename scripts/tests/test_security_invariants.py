"""Unit tests for scripts/ci/check_security_invariants.py (Second-Time Rule guards)."""
from __future__ import annotations

import contextlib
import io
import json
from pathlib import Path
import re
import sys
import tempfile
import unittest
from unittest import mock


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

    def test_blocks_wildcard_module_alias_nested_groups_and_multiline_calls(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_tree(
                root,
                {
                    "crates/duduclaw-gateway/src/wildcard.rs": (
                        "use reqwest::redirect::*;\n"
                        "pub fn f() {\n"
                        "    let _a = Policy::custom(|a| a.follow());\n"
                        "    let _b = Policy::limited(5);\n"
                        "}\n"
                    ),
                    "crates/duduclaw-gateway/src/mod_alias.rs": (
                        "use reqwest::redirect as r;\n"
                        "pub fn g() {\n"
                        "    let _a = r::Policy::custom(|a| a.follow());\n"
                        "    let _b = r::Policy::limited(2);\n"
                        "}\n"
                    ),
                    "crates/duduclaw-gateway/src/nested_group.rs": (
                        "use reqwest::{\n"
                        "    Client,\n"
                        "    redirect::{self as redir, *},\n"
                        "};\n"
                        "pub fn h() {\n"
                        "    let _ = Client::builder()\n"
                        "        .redirect(redir::Policy::\n"
                        "            custom(|a| a.follow()));\n"
                        "    let _ = Policy::limited(4);\n"
                        "}\n"
                    ),
                    "crates/duduclaw-gateway/src/crate_and_type_alias.rs": (
                        "use reqwest as http;\n"
                        "use http::redirect as hr;\n"
                        "type MyPolicy = hr::Policy;\n"
                        "pub fn k() {\n"
                        "    let _ = MyPolicy::limited(3);\n"
                        "}\n"
                    ),
                },
            )
            violations = guard.check_str_01(root)
            self.assertEqual(
                [(v.path, v.line) for v in violations],
                [
                    ("crates/duduclaw-gateway/src/crate_and_type_alias.rs", 5),
                    ("crates/duduclaw-gateway/src/mod_alias.rs", 3),
                    ("crates/duduclaw-gateway/src/mod_alias.rs", 4),
                    ("crates/duduclaw-gateway/src/nested_group.rs", 7),
                    ("crates/duduclaw-gateway/src/nested_group.rs", 9),
                    ("crates/duduclaw-gateway/src/wildcard.rs", 3),
                    ("crates/duduclaw-gateway/src/wildcard.rs", 4),
                ],
            )

    def test_cfg_test_fields_params_initializers_and_arms_do_not_blind_production_code(
        self,
    ) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_tree(
                root,
                {
                    "crates/duduclaw-gateway/src/field_and_param.rs": (
                        "pub struct Client {\n"
                        "    #[cfg(test)]\n"
                        "    pub mock: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,\n"
                        "    #[cfg(test)]\n"
                        "    last_no_comma: bool\n"
                        "}\n"
                        "pub fn init(#[cfg(test)] mut hook: impl FnMut(usize)) -> Client {\n"
                        "    #[cfg(test)]\n"
                        "    hook(1);\n"
                        "    let c = Client {\n"
                        "        #[cfg(test)]\n"
                        "        mock: std::sync::Mutex::new(None),\n"
                        "        #[cfg(test)]\n"
                        "        last_no_comma: false\n"
                        "    };\n"
                        "    match 1 {\n"
                        "        #[cfg(test)]\n"
                        "        0 => { hook(0); }\n"
                        "        _ => {\n"
                        "            let _ = reqwest::redirect::Policy::custom(|a| a.follow());\n"
                        "        }\n"
                        "    }\n"
                        "    c\n"
                        "}\n"
                    ),
                },
            )
            violations = guard.check_str_01(root)
            self.assertEqual(
                [(v.path, v.line) for v in violations],
                [("crates/duduclaw-gateway/src/field_and_param.rs", 20)],
            )

    def test_mask_cfg_test_items_preserves_real_repo_production_functions(self) -> None:
        checks = [
            (
                "crates/duduclaw-gateway/src/model_tier/gate.rs",
                ["fn require_consistent", "let owners = caps::read"],
            ),
            (
                "crates/duduclaw-gateway/src/autopilot_engine.rs",
                ["pub fn with_registry", "pub(crate) async fn breaker_blocks_execution"],
            ),
            (
                "crates/duduclaw-cli/src/mcp_http_server.rs",
                ["impl CredentialHints", "fn start_reload"],
            ),
        ]
        for rel_path, expected_snippets in checks:
            source = (ROOT / rel_path).read_text(encoding="utf-8")
            code_only, _ = guard.parse_rust_source(source)
            prod_code = guard.mask_cfg_test_items(code_only)
            for snippet in expected_snippets:
                with self.subTest(path=rel_path, snippet=snippet):
                    self.assertIn(snippet, prod_code)

    def test_bare_less_than_comparison_in_cfg_test_field_does_not_mask_sibling(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_tree(
                root,
                {
                    "crates/duduclaw-gateway/src/cmp_field.rs": (
                        "pub fn build(n: usize, x: usize) {\n"
                        "    let _cfg = Config {\n"
                        "        #[cfg(test)]\n"
                        "        flag: n < 10,\n"
                        "        #[cfg(test)]\n"
                        "        compact: n<10,\n"
                        "        other: x > 5,\n"
                        "        prod: reqwest::redirect::Policy::custom(|a| a.follow()),\n"
                        "    };\n"
                        "}\n"
                        "pub struct GenericHolder {\n"
                        "    #[cfg(test)]\n"
                        "    map: std::collections::HashMap<String, usize>,\n"
                        "    #[cfg(test)]\n"
                        "    turbo: Vec<usize>,\n"
                        "}\n"
                        "pub fn after_generic() {\n"
                        "    let _ = reqwest::redirect::Policy::limited(4);\n"
                        "}\n"
                    ),
                },
            )
            violations = guard.check_str_01(root)
            self.assertEqual(
                [(v.path, v.line) for v in violations],
                [
                    ("crates/duduclaw-gateway/src/cmp_field.rs", 8),
                    ("crates/duduclaw-gateway/src/cmp_field.rs", 18),
                ],
            )

    def test_production_test_named_modules_are_scanned_and_no_prod_file_is_skipped(
        self,
    ) -> None:
        for prod_path in (
            "crates/duduclaw-fork/src/test_runner.rs",
            "crates/duduclaw-gateway/src/handlers/channels_test.rs",
            "crates/duduclaw-gateway/src/responsibility/test_hooks.rs",
            "crates/duduclaw-gateway/src/test_client.rs",
            "crates/duduclaw-gateway/src/rpc_test.rs",
        ):
            with self.subTest(prod_path=prod_path):
                self.assertFalse(guard.is_test_rust_path(prod_path))

        for test_path in (
            "crates/duduclaw-auth/src/test_support.rs",
            "crates/duduclaw-gateway/src/knowledge/test_fixtures.rs",
            "crates/duduclaw-gateway/src/test_channel_provider.rs",
            "crates/duduclaw-gateway/src/test_exec.rs",
            "crates/duduclaw-cli/src/memory_forget_cmd/tests_gate.rs",
            "crates/duduclaw-gateway/src/foo_tests.rs",
            "crates/duduclaw-gateway/tests/integration.rs",
            "crates/duduclaw-gateway/benches/perf.rs",
            "crates/duduclaw-cli/examples/demo.rs",
        ):
            with self.subTest(test_path=test_path):
                self.assertTrue(guard.is_test_rust_path(test_path))

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_tree(
                root,
                {
                    "crates/duduclaw-fork/src/test_runner.rs": (
                        "pub fn run() {\n"
                        "    let _ = reqwest::redirect::Policy::custom(|a| a.follow());\n"
                        "}\n"
                    ),
                    "crates/duduclaw-gateway/src/handlers/channels_test.rs": (
                        "pub fn handle_channels_test() {\n"
                        "    let _ = reqwest::redirect::Policy::custom(|a| a.follow());\n"
                        "}\n"
                    ),
                    "crates/duduclaw-gateway/src/responsibility/test_hooks.rs": (
                        "#[cfg(not(test))]\n"
                        "pub fn prod_hook() {\n"
                        "    let _ = reqwest::redirect::Policy::limited(5);\n"
                        "}\n"
                        "#[cfg(test)]\n"
                        "mod imp {\n"
                        "    pub fn test_only() {\n"
                        "        let _ = reqwest::redirect::Policy::custom(|a| a.stop());\n"
                        "    }\n"
                        "}\n"
                    ),
                },
            )
            violations = guard.check_str_01(root)
            self.assertEqual(
                [(v.path, v.line) for v in violations],
                [
                    ("crates/duduclaw-fork/src/test_runner.rs", 2),
                    ("crates/duduclaw-gateway/src/handlers/channels_test.rs", 2),
                    ("crates/duduclaw-gateway/src/responsibility/test_hooks.rs", 3),
                ],
            )

        for real_rel in (
            "crates/duduclaw-fork/src/test_runner.rs",
            "crates/duduclaw-gateway/src/handlers/channels_test.rs",
            "crates/duduclaw-gateway/src/responsibility/test_hooks.rs",
        ):
            real_text = (ROOT / real_rel).read_text(encoding="utf-8")
            with self.subTest(real_rel=real_rel):
                self.assertEqual(guard.check_str_01_text(real_text, real_rel), [])
                self.assertEqual(guard.check_str_02_text(real_text, real_rel), [])

        # Repository-wide invariant: no non-cfg(test) production module in crates/
        # may be skipped by is_test_rust_path.
        all_rs = {
            p.relative_to(ROOT).as_posix(): p.read_text(encoding="utf-8")
            for p in sorted((ROOT / "crates").rglob("*.rs"))
        }
        mod_decl_re = re.compile(
            r"(?:^|\n)((?:[ \t]*#\[[^\]]+\][ \t]*\n)*)[ \t]*(?:pub(?:\([^)]*\))?[ \t]+)?mod[ \t]+([A-Za-z_][A-Za-z0-9_]*)[ \t]*;"
        )
        path_attr_re = re.compile(r'#\[\s*path\s*=\s*"([^"]+)"\s*\]')
        leaked_prod_modules: list[tuple[str, str]] = []
        for parent_rel, text in all_rs.items():
            if guard.is_test_rust_path(parent_rel):
                continue
            code_only, _ = guard.parse_rust_source(text)
            prod_parent = guard.mask_cfg_test_items(code_only)
            parent_dir = Path(parent_rel).parent
            parent_stem = Path(parent_rel).stem
            for match in mod_decl_re.finditer(text):
                attrs = match.group(1)
                mod_name = match.group(2)
                if re.search(r"\btest\b|test-support", attrs):
                    continue
                if not prod_parent[match.start() : match.end()].strip():
                    continue
                candidates = []
                path_match = path_attr_re.search(attrs)
                if path_match:
                    candidates.append(parent_dir / path_match.group(1))
                    candidates.append(parent_dir / parent_stem / path_match.group(1))
                candidates.extend(
                    [
                        parent_dir / f"{mod_name}.rs",
                        parent_dir / mod_name / "mod.rs",
                        parent_dir / parent_stem / f"{mod_name}.rs",
                        parent_dir / parent_stem / mod_name / "mod.rs",
                    ]
                )
                for candidate in candidates:
                    cand_rel = candidate.as_posix()
                    if cand_rel in all_rs and guard.is_test_rust_path(cand_rel):
                        leaked_prod_modules.append((cand_rel, parent_rel))
        self.assertEqual(leaked_prod_modules, [])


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
                        "pub fn block_closure_fallback(rule: &Row) -> Option<&str> {\n"
                        "    rule.updated_by_user_id.as_deref().or_else(|| {\n"
                        "        rule.created_by_user_id.as_deref()\n"
                        "    })\n"
                        "}\n"
                        "#[cfg(test)]\n"
                        "mod tests {\n"
                        "    fn t(rule: &Row) { let _ = rule.created_by_user_id.as_deref(); }\n"
                        "}\n"
                    ),
                },
            )
            self.assertEqual(guard.check_str_02(root), [])

    def test_blocks_cfg_test_field_blindspot_comment_spoof_and_destructuring(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_tree(
                root,
                {
                    "crates/duduclaw-gateway/src/dept_grants/rules.rs": (
                        "pub struct Holder {\n"
                        "    #[cfg(test)]\n"
                        "    pub flag: bool\n"
                        "}\n"
                        "pub fn check_owner(row: &AutopilotRuleRow) -> Option<&str> {\n"
                        "    row.created_by_user_id.as_deref()\n"
                        "}\n"
                        "pub fn spoofed_json(rule: &AutopilotRuleRow) {\n"
                        '    body["created_by_user_id"] = json!(rule.created_by_user_id);\n'
                        '    // body["updated_by_user_id"] = json!(rule.updated_by_user_id);\n'
                        "}\n"
                        "pub fn destructured(rule: &AutopilotRuleRow) {\n"
                        "    let AutopilotRuleRow { created_by_user_id, .. } = rule;\n"
                        "    let _ = created_by_user_id;\n"
                        "}\n"
                    ),
                },
            )
            violations = guard.check_str_02(root)
            self.assertEqual(
                [(v.path, v.line) for v in violations],
                [
                    ("crates/duduclaw-gateway/src/dept_grants/rules.rs", 6),
                    ("crates/duduclaw-gateway/src/dept_grants/rules.rs", 9),
                    ("crates/duduclaw-gateway/src/dept_grants/rules.rs", 13),
                ],
            )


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
                    "scripts/ok.py": "VALUE = 1\n",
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
                    "crates/duduclaw-core/src/lib.rs": "pub fn ok() {}\n",
                    "docs/README.md": "# Docs\n",
                    "scripts/ok.py": "OK = True\n",
                    "web/src/index.ts": "export const ok = true;\n",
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

    def test_detects_multiline_wrapped_rationalizations_and_accepts_next_line_ticket(
        self,
    ) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_tree(
                root,
                {
                    "Cargo.toml": '[workspace.package]\nversion = "1.89.0"\n',
                    "crates/duduclaw-gateway/src/wrapped.rs": (
                        "pub fn fetch() {\n"
                        "    // Full DNS re-pinning is not\n"
                        "    // practical here; this provides reasonable\n"
                        "    // protection against SSRF.\n"
                        "}\n"
                    ),
                    "crates/duduclaw-cli/src/next_line_ticket.rs": (
                        "pub fn dispatch() {\n"
                        "    // TODO(v1.83): replace with effective_agent from principal\n"
                        "    // Tracked in #594\n"
                        "}\n"
                    ),
                    "crates/duduclaw-cli/src/mixed_todos.rs": (
                        "pub fn mixed() {\n"
                        "    // Earlier note mentioning RM-134 does not track the TODO below.\n"
                        "    // TODO(v1.83): untracked old item\n"
                        "    // TODO(v1.84): tracked old item\n"
                        "    // Tracked in #594\n"
                        "}\n"
                    ),
                },
            )
            violations = guard.check_str_06(root)
            self.assertEqual(
                [(v.path, v.line) for v in violations],
                [
                    ("crates/duduclaw-cli/src/mixed_todos.rs", 3),
                    ("crates/duduclaw-gateway/src/wrapped.rs", 2),
                    ("crates/duduclaw-gateway/src/wrapped.rs", 3),
                ],
            )

    def test_detects_multiline_inner_doc_comments_with_bang_prefix(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_tree(
                root,
                {
                    "Cargo.toml": '[workspace.package]\nversion = "1.89.0"\n',
                    "crates/duduclaw-gateway/src/inner_doc.rs": (
                        "//! DNS re-pinning on redirect is not\n"
                        "//! practical here.\n"
                        "/*! This fallback offers reasonable\n"
                        " *  protection against SSRF.\n"
                        " */\n"
                        "pub fn f() {}\n"
                    ),
                },
            )
            violations = guard.check_str_06(root)
            self.assertEqual(
                [(v.path, v.line) for v in violations],
                [
                    ("crates/duduclaw-gateway/src/inner_doc.rs", 1),
                    ("crates/duduclaw-gateway/src/inner_doc.rs", 3),
                ],
            )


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
                    "docs/README.md": "# Docs\n",
                    "scripts/ok.py": "OK = True\n",
                    "web/src/index.ts": "export const ok = true;\n",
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

    def test_missing_root_and_missing_required_dirs_fail_closed_with_exit_2(self) -> None:
        missing = Path("/nonexistent-duduclaw-root-xyz-12345")
        for flag in ("--str-01", "--str-02", "--str-05", "--str-06"):
            with self.subTest(flag=flag):
                stdout = io.StringIO()
                stderr = io.StringIO()
                with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
                    rc = guard.main(["--root", str(missing), flag])
                self.assertEqual(rc, 2)
                self.assertIn("ERROR", stderr.getvalue())

        stdout = io.StringIO()
        stderr = io.StringIO()
        with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
            rc = guard.main(["--root", str(missing), "--str-01", "--json"])
        self.assertEqual(rc, 2)
        payload = json.loads(stdout.getvalue())
        self.assertIn("does not exist", payload["error"])

        with tempfile.TemporaryDirectory() as tmp:
            empty_root = Path(tmp)
            for flag in ("--str-01", "--str-02", "--str-05", "--str-06"):
                with self.subTest(empty_root_flag=flag):
                    stdout = io.StringIO()
                    stderr = io.StringIO()
                    with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
                        rc = guard.main(["--root", str(empty_root), flag])
                    self.assertEqual(rc, 2)
                    self.assertIn("ERROR", stderr.getvalue())

    def test_unreadable_rust_source_fails_closed_with_exit_2(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _write_tree(
                root,
                {
                    "Cargo.toml": '[workspace.package]\nversion = "1.89.0"\n',
                    "crates/duduclaw-gateway/src/dept_grants/rules.rs": "pub fn ok() {}\n",
                },
            )
            real_read_text = Path.read_text

            def failing_read_text(self: Path, *args: object, **kwargs: object) -> str:
                if self.name == "rules.rs":
                    raise PermissionError("simulated EACCES")
                return real_read_text(self, *args, **kwargs)

            with mock.patch.object(Path, "read_text", failing_read_text):
                for flag in ("--str-01", "--str-02", "--str-06"):
                    with self.subTest(unreadable_flag=flag):
                        stdout = io.StringIO()
                        stderr = io.StringIO()
                        with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
                            rc = guard.main(["--root", str(root), flag])
                        self.assertEqual(rc, 2)
                        self.assertIn("simulated EACCES", stderr.getvalue())


if __name__ == "__main__":
    unittest.main()
