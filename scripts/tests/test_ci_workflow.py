"""Protect full CI coverage when reducing obsolete runs and build overhead."""

from pathlib import Path
import json
import re
import shlex
import unittest
import os
import subprocess
import tempfile
import tomllib

import yaml


ROOT = Path(__file__).resolve().parents[2]
E2E_FILTERS = (
    "three_page_pilot_",
    "workflow::security_race_tests",
    "workflow::resume_tests",
    "workflow::f1b_e2e_tests",
    "workflow::f5a_e2e_tests",
)


class CiWorkflowTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        # BaseLoader preserves GitHub's `on` key instead of YAML 1.1's boolean.
        cls.workflow = yaml.load(
            (ROOT / ".github/workflows/ci.yml").read_text(), Loader=yaml.BaseLoader
        )
        cls.jobs = cls.workflow["jobs"]

    def commands(self, job):
        return [
            shlex.split(re.sub(r"\$\{\{.*?\}\}", "", line))
            for step in self.jobs[job]["steps"]
            for line in step.get("run", "").splitlines()
            if line.strip().startswith("cargo ")
        ]

    def test_ci_permissions_are_read_only(self):
        self.assertEqual(self.workflow["permissions"], {"contents": "read"})
        for job in self.jobs.values():
            self.assertNotIn("permissions", job)

    def test_linux_release_smoke_trigger_and_safety_contract(self):
        text = (ROOT / ".github/workflows/linux-release-smoke.yml").read_text()
        smoke = yaml.load(text, Loader=yaml.BaseLoader)
        self.assertEqual(set(smoke["on"]), {"pull_request", "workflow_dispatch"})
        self.assertEqual(smoke["on"]["pull_request"], {"paths": [
            ".github/workflows/release.yml", ".github/workflows/linux-release-smoke.yml",
            "Cross.toml", ".cargo/**", "Cargo.lock", "Cargo.toml", "crates/*/Cargo.toml",
            "scripts/check_glibc.py", "scripts/package-linux-release.py",
            "scripts/linux/duduclaw-exports.map",
            "crates/duduclaw-cli/assets/native-protected-launcher.sh",
            "crates/duduclaw-cli/src/service/**", "crates/duduclaw-core/src/root_key*.rs",
        ]})
        self.assertEqual(smoke["permissions"], {"contents": "read"})
        self.assertNotRegex(text, r"(?i)secrets\s*(?:\.|\[|\}\})")
        self.assertEqual(set(smoke["jobs"]), {"build"})
        job = smoke["jobs"]["build"]
        self.assertNotIn("permissions", job)
        self.assertNotIn("env", smoke)
        self.assertNotIn("env", job)
        self.assertEqual(job["runs-on"], "ubuntu-latest")
        self.assertEqual(job["strategy"], {"fail-fast": "false", "matrix": {"target": [
            "x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu",
        ]}})
        upload = next(s for s in job["steps"]
                      if s.get("uses", "").startswith("actions/upload-artifact@"))
        self.assertEqual(upload["with"], {
            "name": "duduclaw-${{ matrix.target }}-smoke",
            "path": "target/${{ matrix.target }}/release/duduclaw",
            "if-no-files-found": "error", "retention-days": "3",
        })
        start = next(s for s in job["steps"] if s.get("name", "").startswith("Start x86_64"))
        self.assertEqual(start["if"], "matrix.target == 'x86_64-unknown-linux-gnu'")
        self.assertEqual(start["run"], 'docker run --rm -v "$PWD/target/x86_64-unknown-linux-gnu/release:/b:ro" ubuntu:22.04 /b/duduclaw --version')

    def test_linux_release_dynamic_export_diagnostics_and_x64_guard(self):
        text = (ROOT / ".github/workflows/linux-release-smoke.yml").read_text()
        steps = yaml.load(text, Loader=yaml.BaseLoader)["jobs"]["build"]["steps"]
        self.assertIn("# TEMP RM-230 diagnostics", text)
        diagnostics = next(s for s in steps if s.get("name") == "Diagnose Linux dynamic exports")
        self.assertNotIn("if", diagnostics)  # Both targets in the matrix.
        self.assertEqual(diagnostics["continue-on-error"], "true")
        for needle in ("cross --version", "cross rustc --locked --release --target ${{ matrix.target }}",
                       "-- --print link-args", "docker image ls", "readelf --dyn-syms -W",
                       "-rdynamic", "-Wl,-E", "--export-dynamic", "--dynamic-list"):
            self.assertIn(needle, diagnostics["run"])
        rustc_lines = [line.strip() for line in diagnostics["run"].splitlines()
                       if "cross rustc " in line and "--print link-args" in line]
        self.assertEqual(len(rustc_lines), 2)
        rustc_line = rustc_lines[0]
        command = shlex.split(rustc_line.replace("${{ matrix.target }}", "TARGET"))
        self.assertEqual(command[:command.index("2>&1")], [
            "cross", "rustc", "--locked", "--release", "--target", "TARGET",
            "-p", "duduclaw-cli", "--bin", "duduclaw", "--no-default-features", "--features",
            "duduclaw-gateway/dashboard,duduclaw-cli/dashboard,duduclaw-gateway/vendored-openssl,duduclaw-gateway/managed-webhook-keychain",
            "--", "--print", "link-args",
        ])
        self.assertEqual(command.count("-p"), 1)
        version_script_line = rustc_lines[1]
        self.assertIn('CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-C link-arg=-Wl,--version-script=scripts/linux/duduclaw-exports.map"',
                      version_script_line)
        self.assertIn("--target x86_64-unknown-linux-gnu", version_script_line)
        self.assertIn("grep -E -- '--version-script'", diagnostics["run"])
        self.assertEqual(diagnostics["run"].count("readelf --dyn-syms -W"), 3)
        self.assertEqual(diagnostics["env"]["CROSS_DEBUG"], "1")
        guard = next(s for s in steps if s.get("name") == "Guard x86_64 dynamic symbol count")
        self.assertNotIn("continue-on-error", guard)
        self.assertEqual(guard["if"], "matrix.target == 'x86_64-unknown-linux-gnu'")
        self.assertIn("set -euo pipefail", guard["run"])
        self.assertIn("readelf --dyn-syms -W target/x86_64-unknown-linux-gnu/release/duduclaw | wc -l", guard["run"])
        self.assertIn('test "$count" -lt 2000', guard["run"])
        build = next(s for s in steps if "--build-only" in s.get("run", ""))
        start = next(s for s in steps if s.get("name", "").startswith("Start x86_64"))
        upload = next(s for s in steps if s.get("uses", "").startswith("actions/upload-artifact@"))
        self.assertLess(steps.index(build), steps.index(guard))
        self.assertLess(steps.index(guard), steps.index(start))
        self.assertLess(steps.index(start), steps.index(upload))
        self.assertLess(steps.index(upload), steps.index(diagnostics))

    def test_cross_forwards_x64_target_rustflags_with_default_images(self):
        config = tomllib.loads((ROOT / "Cross.toml").read_text())
        self.assertEqual(config, {"build": {"env": {"passthrough": [
            "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS",
        ]}}})

    def test_linux_release_smoke_matches_release_build_steps(self):
        def build_job(name):
            return yaml.load((ROOT / f".github/workflows/{name}.yml").read_text(),
                             Loader=yaml.BaseLoader)["jobs"]["build"]

        release = build_job("release")
        smoke = build_job("linux-release-smoke")
        # Compare full ordered steps: action pins/options, commands, features,
        # conditions, and environment must all follow the shipping Linux path.
        prefixes = ("actions/setup-node@", "dtolnay/rust-toolchain@", "Swatinem/rust-cache@")
        names = {"Add swap (Linux)", "Install cross (Linux)", "Build frontend",
                 "Package Linux binaries and check glibc baseline"}
        commands = ("python3 scripts/package-linux-release.py ", "cross build --release")
        def linux_steps(job):
            return [s for s in job["steps"]
                    if s.get("uses", "").startswith(prefixes)
                    or s.get("name") in names
                    or s.get("run", "").startswith(commands)]

        expected = linux_steps(release)
        # swap, setup-node, rust-toolchain, rust-cache, install cross, frontend,
        # packager --build-only, packager --skip-build (glibc baseline check).
        self.assertEqual(len(expected), 8)
        runs = [s.get("run", "") for s in expected]
        self.assertIn("python3 scripts/package-linux-release.py --target ${{ matrix.target }} --build-only", runs)
        package_step = next(run for run in runs if run.startswith(
            "python3 scripts/package-linux-release.py --target ${{ matrix.target }} "
            "--skip-build --output-dir ."))
        # The shared packager step stays unprivileged: no offline signing key
        # or bootstrap metadata (the packager also refuses keys under CI).
        self.assertFalse(any("--signing-key" in run or "--bootstrap-root" in run for run in runs))
        smoke_common = [step for step in linux_steps(smoke)
                        if step.get("name") != "Check Linux archive size budget"]
        self.assertEqual(smoke_common, expected)
        budget_step = next(s for s in smoke["steps"]
                           if s.get("name") == "Check Linux archive size budget")
        self.assertIn("check_update_archive_size.py --binary", budget_step["run"])
        cache = next(s for s in smoke["steps"]
                     if s.get("uses", "").startswith("Swatinem/rust-cache@"))
        self.assertEqual(cache["with"]["save-if"], "false")
        # An exact step allowlist also prevents publishing/signing or hidden
        # cache writers from being introduced into this unprivileged PR build.
        extra_names = {"Diagnose Linux dynamic exports", "Guard x86_64 dynamic symbol count",
                       "Start x86_64 binary on Ubuntu 22.04 (glibc 2.35)"}
        expected_with_budget = expected + [budget_step]
        self.assertEqual([s for s in smoke["steps"][1:-2]
                          if s.get("name") not in extra_names], expected_with_budget)
        for prefix in ("actions/checkout@", "actions/upload-artifact@"):
            def action(job):
                return next(s["uses"] for s in job["steps"]
                            if s.get("uses", "").startswith(prefix))
            self.assertEqual(action(smoke), action(release))
        checkout = next(s["uses"] for s in release["steps"]
                        if s.get("uses", "").startswith("actions/checkout@"))
        self.assertEqual(smoke["steps"][0], {"uses": checkout})

    def test_latest_runs_do_not_cancel_other_prs_or_main(self):
        concurrency = self.workflow["concurrency"]
        group = concurrency["group"]
        for context in ("github.workflow", "github.event_name",
                        "github.event.pull_request.number", "github.ref"):
            self.assertIn(context, group)
        self.assertNotIn("github.run_id", group)
        self.assertEqual(concurrency["cancel-in-progress"],
                         "${{ github.event_name == 'pull_request' }}")
        for event in ("push", "pull_request"):
            trigger = self.workflow["on"][event]
            self.assertEqual(trigger["branches"], ["main"])
            self.assertFalse({"paths", "paths-ignore"} & trigger.keys())
        self.assertIn("workflow_dispatch", self.workflow["on"])

    def test_required_jobs_run_even_if_settle_fails(self):
        for job, name in (("rust",
                           "Rust ${{ matrix.os }}${{ matrix.os != 'ubuntu-latest' && "
                           "format(' (shard {0}/{1})', matrix.shard, matrix.shards) || '' }}"),
                          ("dashboard", "Dashboard"), ("python", "Python"),
                          ("security", "Security Audit")):
            with self.subTest(job=job):
                self.assertEqual(self.jobs[job]["name"], name)
                self.assertIn(self.jobs[job]["needs"], ("settle", ["settle"]))
                # A status function avoids GitHub's implicit success() guard.
                expected = ("${{ !cancelled() && needs.settle.outputs.dashboard != 'skip' }}"
                            if job == "dashboard" else "${{ !cancelled() }}")
                self.assertEqual(self.jobs[job]["if"], expected)

    def test_distributor_checks_webhook_and_release_guards_on_every_pr(self):
        step, = [s for s in self.jobs["python"]["steps"]
                 if s.get("name") == "Test distributor release tooling"]
        self.assertNotIn("if", step)
        self.assertNotIn("continue-on-error", step)
        for pattern in (
            "test_release_workflow_guards.py",
            "test_managed_webhook_release.py",
            "test_npm_pack_permissions.py",
        ):
            command = f"python3 -m unittest discover -s scripts/tests -p '{pattern}' -v"
            self.assertEqual(step["run"].splitlines().count(command), 1)

    def test_python_install_passes_minimum_versions_to_pip(self):
        step = next(step for step in self.jobs["python"]["steps"]
                    if step.get("name") == "Install dev dependencies")
        fake_pip = """pip() { printf '%s\n' "$@"; }"""
        with tempfile.TemporaryDirectory() as folder:
            result = subprocess.run(
                ["bash", "-e", "-c", fake_pip + "\n" + step["run"]],
                cwd=folder, capture_output=True, text=True, check=True,
            )
            self.assertCountEqual(result.stdout.splitlines(), [
                "install", "pytest==8.3.4", "pytest-asyncio==0.24.0",
                "ruff==0.8.6", "pyyaml>=6.0", "httpx>=0.27", "anthropic>=0.40",
            ])
            self.assertEqual(list(Path(folder).iterdir()), [])

    def test_python_checks_embedded_paths_on_every_pr(self):
        steps = self.jobs["python"]["steps"]
        commands = (
            "python3 -m unittest discover -s scripts/tests -p 'test_check_embedded_paths.py' -v",
            "python3 scripts/check_embedded_paths.py . container/Dockerfile.server --web-stage frontend-builder",
            "python3 scripts/check_embedded_paths.py . container/Dockerfile.edition-smoke --stage builder",
        )
        for command in commands:
            with self.subTest(command=command):
                step = next(s for s in steps if command in s.get("run", "").splitlines())
                self.assertNotIn("if", step)

    def test_prs_run_linux_and_main_nightly_manual_run_all_platforms(self):
        matrix = self.jobs["rust"]["strategy"]["matrix"]["include"]
        expression = re.fullmatch(
            r"\$\{\{ fromJSON\(github.event_name == 'pull_request' && '(.*?)' \|\| '(.*?)'\) \}\}",
            matrix,
        )
        self.assertIsNotNone(expression, "matrix must distinguish PRs from full platform runs")
        self.assertEqual(json.loads(expression[1]), [{"os": "ubuntu-latest", "shard": 1}])
        for event in ("push", "schedule", "workflow_dispatch"):
            with self.subTest(event=event):
                self.assertIn(event, self.workflow["on"])
                self.assertEqual(json.loads(expression[2]),
                                 [{"os": "ubuntu-latest", "shard": 1}] + [
                                     {"os": os_name, "shard": shard, "shards": shards}
                                     for os_name, shards in (("windows-latest", 3),)
                                     for shard in range(1, shards + 1)
                                 ])
        native_matrix = json.loads(expression[2])
        for os_name, shards in (("windows-latest", 3),):
            with self.subTest(os=os_name):
                entries = [entry for entry in native_matrix if entry["os"] == os_name]
                self.assertEqual(len(entries), shards)
                self.assertEqual([entry["shard"] for entry in entries], list(range(1, shards + 1)))
                self.assertTrue(all(entry["shards"] == shards for entry in entries))
        self.assertEqual(self.workflow["on"]["schedule"], [{"cron": "0 18 * * *"}])

    def test_every_native_shard_partitions_both_nextest_suites(self):
        suites = [s for s in self.jobs["rust"]["steps"]
                  if s.get("id") in {"nextest_workspace", "nextest_gateway"}]
        self.assertEqual(len(suites), 2)
        partition = ("${{ matrix.os != 'ubuntu-latest' && "
                     "format('--partition hash:{0}/{1}', matrix.shard, matrix.shards) || '' }}")
        for step in suites:
            with self.subTest(suite=step["id"]):
                self.assertTrue(step["run"].endswith(" " + partition))
                self.assertEqual(step["run"].count("--partition"), 1)
                self.assertNotIn("matrix.shard", step["if"])
                self.assertNotIn("continue-on-error", step)

    def test_macos_builds_archive_each_suite_once_with_native_checks(self):
        full = "needs.settle.outputs.rust_mode != 'skip' && needs.settle.outputs.rust_mode != 'check'"
        source_steps = {s.get("name"): s for s in self.jobs["rust"]["steps"] if "name" in s}
        moved = {
            "workspace": ["Verify edition ceiling in release artifacts with assertions",
                          "Test cli with app-compat feature (OS-only surface)", "Test workspace doctests"],
            "gateway": ["Check gateway with OpenTelemetry feature", "Test gateway doctests"],
        }
        for suite in ("workspace", "gateway"):
            job_id = f"rust-macos-build-{suite}"
            job = self.jobs[job_id]
            with self.subTest(suite=suite):
                self.assertEqual(job["needs"], "settle")
                self.assertEqual(job["if"], "${{ !cancelled() && github.event_name != 'pull_request' }}")
                self.assertEqual(job["runs-on"], "macos-latest")
                self.assertEqual(job["name"], f"Rust macos-latest (build {suite})")
                self.assertEqual(job["timeout-minutes"], "360")
                self.assertEqual(job["env"]["NEXTEST_PROFILE"], "ci-native")
                self.assertNotIn("rust_mode", job["if"])
                self.assertEqual(next(s for s in job["steps"] if s.get("name") ==
                                      "Skip Rust for documentation and web-only changes")["if"],
                                 "${{ needs.settle.outputs.rust_mode == 'skip' }}")
                if suite == "gateway":
                    self.assertEqual(job["env"]["CARGO_BUILD_JOBS"], "2")
                steps = job["steps"]
                by_name = {s.get("name"): s for s in steps if "name" in s}
                for prefix in ("actions/checkout@", "dtolnay/rust-toolchain@", "Swatinem/rust-cache@"):
                    source = next(s for s in self.jobs["rust"]["steps"] if s.get("uses", "").startswith(prefix))
                    actual = next(s for s in steps if s.get("uses", "").startswith(prefix))
                    expected = json.loads(json.dumps(source).replace("ci-${{ matrix.os }}", "ci-macos-latest"))
                    self.assertEqual(actual, expected)
                for name in ("Install nextest", "Stub dashboard assets for compile",
                             "Skip Rust for documentation and web-only changes"):
                    self.assertEqual(by_name[name], source_steps[name])
                if suite == "workspace":
                    self.assertEqual(by_name["Check release version bump"], source_steps["Check release version bump"])
                commands = self.commands(job_id)
                archives = [c for c in commands if c[:3] == ["cargo", "nextest", "archive"]]
                args = (["--workspace", "--exclude", "duduclaw-bridge", "--exclude", "duduclaw-dashboard",
                         "--exclude", "duduclaw-gateway"] if suite == "workspace" else
                        ["-p", "duduclaw-gateway", "--no-default-features"])
                self.assertEqual(archives, [["cargo", "nextest", "archive", "--locked", *args,
                                            "--archive-file", f"nextest-macos-{suite}.tar.zst"]])
                self.assertFalse(any(c[:2] == ["cargo", "build"] for c in commands))
                archive = by_name[f"Archive nextest {suite}"]
                self.assertEqual(archive["if"], "${{ " + full + " }}")
                upload = by_name[f"Upload nextest {suite} archive"]
                self.assertEqual(upload["if"], archive["if"])
                self.assertEqual(upload["uses"], source_steps["Upload nextest JUnit reports"]["uses"])
                self.assertEqual(upload["with"], {
                    "name": f"nextest-macos-{suite}", "path": f"nextest-macos-{suite}.tar.zst",
                    "retention-days": "3", "compression-level": "0", "if-no-files-found": "error",
                })
                for name in moved[suite]:
                    expected = dict(source_steps[name])
                    expected["if"] = expected["if"].replace(" && (matrix.shard == 1)", "").replace(
                        f"steps.nextest_{suite}", f"steps.archive_{suite}")
                    self.assertEqual(by_name[name], expected)
                self.assertNotIn("continue-on-error", job)
                for step in steps:
                    self.assertNotIn("continue-on-error", step)

    def test_macos_shards_only_run_archives_after_both_successful_builds(self):
        job = self.jobs["rust-macos"]
        self.assertEqual(job["needs"], ["settle", "rust-macos-build-workspace", "rust-macos-build-gateway"])
        self.assertEqual(job["if"], "${{ !cancelled() && github.event_name != 'pull_request' && "
                         "needs.rust-macos-build-workspace.result == 'success' && "
                         "needs.rust-macos-build-gateway.result == 'success' }}")
        self.assertEqual(job["name"], "Rust macos-latest (shard ${{ matrix.shard }}/6)")
        self.assertEqual(job["runs-on"], "macos-latest")
        self.assertEqual(job["strategy"], {"fail-fast": "false", "matrix": {
            "shard": ["1", "2", "3", "4", "5", "6"], "shards": ["6"],
        }})
        self.assertEqual(job["timeout-minutes"], "90")
        self.assertEqual(job["env"], {"NEXTEST_PROFILE": "ci-native"})
        steps = job["steps"]
        full = "needs.settle.outputs.rust_mode != 'skip' && needs.settle.outputs.rust_mode != 'check'"
        self.assertEqual(steps[0]["name"], "Skip Rust for documentation and web-only changes")
        self.assertEqual(steps[0]["if"], "${{ needs.settle.outputs.rust_mode == 'skip' }}")
        self.assertEqual(steps[1]["name"], "Skip Rust tests for version-bump-only changes")
        self.assertEqual(steps[1]["if"], "${{ needs.settle.outputs.rust_mode == 'check' }}")
        self.assertIn("build jobs ran cargo check", steps[1]["run"])
        self.assertTrue(steps[2]["uses"].startswith("actions/checkout@"))
        self.assertEqual(steps[2]["if"], "${{ " + full + " }}")
        self.assertEqual(steps[3]["uses"], "dtolnay/rust-toolchain@stable")
        self.assertEqual(steps[3]["if"], "${{ " + full + " }}")
        self.assertEqual(steps[4]["with"], {"tool": "nextest@0.9.150"})
        self.assertEqual(steps[4]["if"], "${{ " + full + " }}")
        downloads = [s for s in steps if s.get("uses", "").startswith("actions/download-artifact@")]
        self.assertEqual([s["with"]["name"] for s in downloads], ["nextest-macos-workspace", "nextest-macos-gateway"])
        for download in downloads:
            self.assertRegex(download["uses"], r"@[a-f0-9]{40}$")
            self.assertEqual(download["if"], "${{ " + full + " }}")
        commands = self.commands("rust-macos")
        self.assertEqual(len(commands), 2)
        source_gateway = next(s for s in self.jobs["rust"]["steps"] if s.get("id") == "nextest_gateway")
        for suite, command in zip(("workspace", "gateway"), commands):
            expected = ["cargo", "nextest", "run", "--archive-file", f"nextest-macos-{suite}.tar.zst",
                        "--workspace-remap", ".", "--extract-to", "$GITHUB_WORKSPACE", "--extract-overwrite",
                        "--no-fail-fast", "--partition", "hash:/"]
            if suite == "gateway":
                expected += ["-E", shlex.split(source_gateway["run"])[shlex.split(source_gateway["run"]).index("-E") + 1]]
            self.assertEqual(command, expected)
            run = next(s for s in steps if s.get("id") == f"nextest_{suite}")
            self.assertEqual(run["if"], "${{ " + full + " }}")
            self.assertIn("hash:${{ matrix.shard }}/${{ matrix.shards }}", run["run"])
            summary = steps[steps.index(run) + 1]
            self.assertEqual(summary["if"], "${{ always() && " + full + " }}")
            self.assertEqual(summary["run"], f'python3 scripts/ci_nextest_summary.py "target/nextest/$NEXTEST_PROFILE/junit.xml" "target/nextest/reports/{suite}.xml"')
        upload = steps[-1]
        self.assertEqual(upload["if"], "${{ always() && " + full + " }}")
        self.assertEqual(upload["with"]["name"], "nextest-macos-latest-shard${{ matrix.shard }}")
        self.assertEqual(upload["with"]["path"], "target/nextest/reports/*.xml")
        for step in steps[2:]:
            if step.get("name", "").startswith("Summarize") or step.get("name", "").startswith("Upload"):
                self.assertEqual(step["if"], "${{ always() && " + full + " }}")
            else:
                self.assertEqual(step["if"], "${{ " + full + " }}")
        for step in steps:
            self.assertNotIn("continue-on-error", step)
            self.assertNotIn("rust-cache@", step.get("uses", ""))

    def test_ci_and_tag_docker_cache_write_policy(self):
        rust_caches = [
            step
            for job in self.jobs.values()
            for step in job.get("steps", [])
            if step.get("uses", "").startswith("Swatinem/rust-cache@")
        ]
        self.assertEqual(len(rust_caches), 4)
        self.assertEqual(rust_caches[0]["with"], {
            "shared-key": "ci-${{ matrix.os }}",
            "save-if": "${{ github.ref == 'refs/heads/main' }}",
        })
        self.assertEqual(rust_caches[-1]["with"], {
            "shared-key": "ci-ubuntu-latest", "save-if": "false",
        })

        docker_path = ROOT / ".github/workflows/docker-image.yml"
        docker_text = docker_path.read_text()
        docker = yaml.load(docker_text, Loader=yaml.BaseLoader)
        build = next(
            step for step in docker["jobs"]["build"]["steps"]
            if step.get("uses", "").startswith("docker/build-push-action@")
        )
        self.assertNotIn("cache-from", build.get("with", {}))
        self.assertNotIn("cache-to", build.get("with", {}))
        self.assertIn(
            "# Tag refs cannot share GHA caches, and main writes no Docker cache scope.",
            docker_text,
        )

    def test_windows_native_cases_remain_serial_and_cannot_silently_match_zero(self):
        # These exact cases previously ran in release-readiness.yml. The
        # workspace suite also covers duduclaw-fork, but explicit invocations
        # keep the named Windows acceptance cases visible and serialized.
        step = next(s for s in self.jobs["rust"]["steps"]
                    if s.get("name") == "Run every required Windows case on the native host")
        self.assertIn("runner.os == 'Windows'", step["if"])
        self.assertEqual(step["shell"], "pwsh")
        for case in (
            "publication::windows::tests::protected_owner_mutex_and_private_recovery_directory_are_validated",
            "publication::windows::tests::namespace_squatter_with_broad_acl_is_rejected",
            "test_runner::tests::windows::passing_command_exit_zero",
            "test_runner::tests::windows::failing_command_nonzero",
            "test_runner::tests::windows::runs_in_workspace_cwd",
            "test_runner::tests::windows::timeout_kills_and_marks",
            "test_runner::tests::windows::timeout_kills_child_and_grandchild",
        ):
            self.assertIn("'" + case + "'", step["run"])
        self.assertIn("cargo test --locked -p duduclaw-fork --lib $test -- --exact --nocapture --test-threads=1", step["run"])
        self.assertIn("$LASTEXITCODE", step["run"])
        self.assertIn("1 passed; 0 failed; 0 ignored;", step["run"])
        self.assertFalse((ROOT / ".github/workflows/release-readiness.yml").exists())

    def test_release_rust_caches_are_pinned_and_target_specific(self):
        cache = next(s["uses"] for s in self.jobs["rust"]["steps"]
                     if s.get("uses", "").startswith("Swatinem/rust-cache@"))
        warm = yaml.load(
            (ROOT / ".github/workflows/release-cache-warm.yml").read_text(),
            Loader=yaml.BaseLoader,
        )
        for name in ("release", "desktop-release"):
            workflow = yaml.load(
                (ROOT / f".github/workflows/{name}.yml").read_text(), Loader=yaml.BaseLoader
            )
            steps = workflow["jobs"]["build"]["steps"]
            configured = next(s for s in steps if s.get("uses") == cache)
            warmed = warm["jobs"][name]
            warm_cache = next(s for s in warmed["steps"] if s.get("uses") == cache)
            key_prefix = "release-cross-glibc231" if name == "release" else name
            self.assertEqual(configured["with"]["shared-key"], key_prefix + "-${{ matrix.target }}")
            self.assertEqual(configured["with"]["save-if"], "false")
            self.assertNotIn("key", configured["with"])
            warm_options = dict(warm_cache["with"])
            expected_save = ("${{ github.ref == 'refs/heads/main' && runner.os == 'macOS' }}"
                             if name == "desktop-release"
                             else "${{ github.ref == 'refs/heads/main' }}")
            self.assertEqual(warm_options.pop("save-if"), expected_save)
            self.assertEqual(warm_options,
                             {k: v for k, v in configured["with"].items() if k != "save-if"})
            self.assertEqual(warmed["runs-on"], workflow["jobs"]["build"]["runs-on"])
            self.assertEqual(
                [(m["os"], m["target"]) for m in warmed["strategy"]["matrix"]["include"]],
                [(m["os"], m["target"]) for m in workflow["jobs"]["build"]["strategy"]["matrix"]["include"]],
            )
            # Compare toolchain/setup and all explicit compiler environment inputs
            # at the cache step, before step-local signing/build variables exist.
            def cache_setup(document, job):
                setup = []
                env = dict(document.get("env", {}), **job.get("env", {}))
                for step in job["steps"]:
                    if step.get("uses") == cache:
                        return setup, env
                    if step.get("uses", "").startswith(("dtolnay/rust-toolchain@", "actions/setup-node@")):
                        setup.append((step["uses"], step.get("with", {})))
                    self.assertNotIn("GITHUB_ENV", step.get("run", ""))
                self.fail("cache step missing")
            self.assertEqual(cache_setup(warm, warmed), cache_setup(workflow, workflow["jobs"]["build"]))
            warm_steps = warmed["steps"]
            for step in steps:
                if step.get("run", "").startswith(("cargo build --release", "cross build --release")):
                    self.assertIn(step, warm_steps)
            if name == "desktop-release":
                for step_name in ("Install cross for Linux sidecar", "Build & stage gateway sidecar"):
                    self.assertIn(next(s for s in steps if s.get("name") == step_name), warm_steps)
                self.assertIn("src-tauri -> target", configured["with"]["workspaces"])
                self.assertNotIn("rebuild_v1750_desktop", str(workflow))
                shell_build = next(s for s in warm_steps if s.get("name") == "Build desktop Rust (no bundles)")
                self.assertEqual(shell_build["working-directory"], "src-tauri")
                self.assertEqual(shell_build["run"], "cargo tauri build --no-bundle --target ${{ matrix.target }}")
            else:
                for step_name in ("Install cross (Linux)", "Build frontend"):
                    self.assertIn(next(s for s in steps if s.get("name") == step_name), warm_steps)

    def test_desktop_windows_draft_asset_and_updater_urls(self):
        workflow = yaml.load(
            (ROOT / ".github/workflows/desktop-release.yml").read_text(), Loader=yaml.BaseLoader
        )
        windows = next(step["run"] for step in workflow["jobs"]["build"]["steps"]
                       if step.get("name") == "Verify the uploaded Windows installer and updater metadata")
        self.assertIn("$_.name -ceq $installer.Name", windows)
        self.assertIn("$uploaded[0].digest -cne $digest", windows)
        self.assertIn('$downloadPrefix = "https://github.com/$env:GITHUB_REPOSITORY/releases/download/"', windows)
        self.assertIn('$expectedUrl = "$downloadPrefix$env:RELEASE_TAG/$($installer.Name)"', windows)
        self.assertIn("$assetUrl = $uploaded[0].browser_download_url", windows)
        self.assertIn("if ($assetUrl -cne $expectedUrl -and $assetUrl -cnotmatch $draftUrlPattern) {", windows)

        # Evaluate the workflow's regex with fixture values. Python 3.12 spells .NET's strict \z as \Z.
        pattern, = re.findall(r'^\$draftUrlPattern = "([^"]+)"$', windows, re.MULTILINE)
        prefix = "https://github.com/zhixuli0406/DuDuClaw/releases/download/"
        installer = "DuDuClaw_1.89.0_x64_en-US.msi"
        expected_url = f"{prefix}desktop-v1.89.0/{installer}"
        draft_url = f"{prefix}untagged-0123abcdef/{installer}"
        pattern = pattern.replace("$([regex]::Escape($downloadPrefix))", re.escape(prefix))
        pattern = pattern.replace("$([regex]::Escape($installer.Name))", re.escape(installer))
        draft_pattern = re.compile(pattern.replace(r"\z", r"\Z"))
        for url, accepted in (
            (draft_url, True),
            (expected_url, True),
            (expected_url.replace("desktop-v1.89.0", "desktop-v1.88.0"), False),
            (draft_url.replace("DuDuClaw/", "other-repo/"), False),
            (draft_url.replace("github.com/", "github.com.example/"), False),
            (draft_url.replace("https://", "http://"), False),
            (draft_url.replace("0123abcdef", "0123abcdef/extra"), False),
            (draft_url.replace(".msi", "Xmsi"), False),
            (draft_url + "?download=1", False),
            (draft_url + "\n", False),
        ):
            with self.subTest(url=url):
                self.assertEqual(url == expected_url or draft_pattern.search(url) is not None, accepted)

        self.assertIn("foreach ($platform in 'windows-x86_64', 'windows-x86_64-msi')", windows)
        self.assertIn("$entry.signature.Trim() -cne $signature.Trim() -or $entry.url -cne $expectedUrl", windows)
        self.assertRegex(windows, r"(?m)^\s+url = \$expectedUrl$")
        self.assertNotIn("$entry.url -cne $uploaded[0].browser_download_url", windows)
        publish = workflow["jobs"]["publish"]["steps"][-1]["run"]
        self.assertIn(".url == $windows[0].url", publish)

    def test_desktop_release_mutations_require_the_existing_signed_tag(self):
        workflow = yaml.load(
            (ROOT / ".github/workflows/desktop-release.yml").read_text(), Loader=yaml.BaseLoader
        )
        draft = workflow["jobs"]["release-draft"]["steps"][0]
        publish = workflow["jobs"]["publish"]["steps"][-1]
        verify = 'bash -euo pipefail -c "$VERIFY_RELEASE_TAG"'
        self.assertEqual(draft["env"]["VERIFY_RELEASE_TAG"], publish["env"]["VERIFY_RELEASE_TAG"])
        self.assertIn(verify + "\ncase ", draft["run"])
        self.assertIn("\nverify_draft\n" + verify + '\ngh api "$endpoint" --method PATCH ', publish["run"])
        for step, method in ((draft, "POST"), (publish, "PATCH")):
            self.assertEqual(step["run"].count("--method " + method), 1)
            self.assertNotIn("target_commitish", step["run"])
            self.assertIn(".draft == true and .tag_name == $tag and .body == $marker", step["run"])

        # Exercise the draft job and the final publish checks against an offline API.
        publish_script = publish["run"]
        verify_draft = publish_script[publish_script.index("verify_draft() {"):publish_script.index("inventory() {")]
        publish_tail = verify_draft + "verify_draft\n" + publish_script.rsplit("\nverify_draft\n", 1)[1]
        api = r"""
gh() {
  printf '%s\n' "$*" >> "$API_TRACE"
  case "$*" in
    *" --method POST "*) printf '%s\n' "$DRAFT_JSON" ;;
    *" --method PATCH "*) printf '{"draft":false,"tag_name":"%s"}\n' "$RELEASE_TAG" ;;
    *"/git/ref/tags/"*) [[ -n "$REF_JSON" ]] && printf '%s\n' "$REF_JSON" ;;
    *"/git/tags/"*) jq -ec --arg key "$2" '.[$key]' <<<"$TAG_JSON" ;;
    *"/releases?per_page=100") printf '[[]]\n' ;;
    *"/releases/42") printf '%s\n' "$DRAFT_JSON" ;;
    *) return 99 ;;
  esac
}
export -f gh
"""
        release_tag = "desktop-v1.89.0"
        commit = "a" * 40
        annotation = "b" * 40
        repo = "zhixuli0406/DuDuClaw"
        tag_ref = f"refs/tags/{release_tag}"
        marker = f"Desktop release candidate {commit} (workflow run 123)."
        draft_json = dict(id=42, draft=True, tag_name=release_tag, body=marker, target_commitish="main")
        for name, object_type, sha, tag_object, diagnostic in (
            ("lightweight", "commit", commit, None, ""),
            ("annotated", "tag", annotation, {"type": "commit", "sha": commit}, ""),
            ("missing ref", "", "", None, "GET /git/ref/tags/"),
            ("moved ref", "commit", "c" * 40, None, "does not resolve"),
            ("malformed SHA", "commit", commit + "\n", None, "Invalid Git object SHA"),
            ("tree", "tree", commit, None, "Unexpected Git object type"),
            ("missing annotation", "tag", annotation, None, "GET /git/tags/"),
            ("moved annotation", "tag", annotation, {"type": "commit", "sha": "c" * 40}, "does not resolve"),
        ):
            ref_json = {"ref": tag_ref, "object": {"type": object_type, "sha": sha}}
            tags = {f"repos/{repo}/git/tags/{annotation}": {"sha": annotation, "object": tag_object}} if tag_object else {}
            for method, script, step in (("POST", draft["run"], draft), ("PATCH", publish_tail, publish)):
                with self.subTest(case=name, method=method), tempfile.TemporaryDirectory() as directory:
                    trace = Path(directory) / "trace"
                    output = Path(directory) / "output"
                    env = dict(os.environ, GITHUB_REPOSITORY=repo, RELEASE_TAG=release_tag,
                               RELEASE_COMMIT=commit, GITHUB_RUN_ID="123", API_TRACE=str(trace),
                               GITHUB_OUTPUT=str(output), VERIFY_RELEASE_TAG=step["env"]["VERIFY_RELEASE_TAG"],
                               REF_JSON=json.dumps(ref_json) if object_type else "", TAG_JSON=json.dumps(tags),
                               DRAFT_JSON=json.dumps(draft_json),
                               endpoint=f"repos/{repo}/releases/42", marker=marker)
                    result = subprocess.run(["bash", "-euo", "pipefail", "-c", api + script],
                                            env=env, capture_output=True, text=True, timeout=15)
                    requests = trace.read_text().splitlines()
                    mutations = [request for request in requests if f"--method {method}" in request]
                    if diagnostic:
                        self.assertNotEqual(result.returncode, 0)
                        self.assertIn(diagnostic, result.stderr)
                        self.assertFalse(mutations)
                    else:
                        self.assertEqual(result.returncode, 0, result.stderr)
                        self.assertEqual(mutations, requests[-1:])
                        self.assertIn(f"api repos/{repo}/git/ref/tags/{release_tag}", requests[:-1])
                        if object_type == "tag":
                            self.assertEqual(requests[-2], f"api repos/{repo}/git/tags/{annotation}")
                        if method == "POST":
                            self.assertEqual(output.read_text(), "id=42\n")

    def test_desktop_publish_pins_minisign_before_extracting_it(self):
        text = (ROOT / ".github/workflows/desktop-release.yml").read_text()
        self.assertNotRegex(text, r"apt(?:-get)?[^\n]*install[^\n]*\bminisign\b")
        workflow = yaml.load(text, Loader=yaml.BaseLoader)
        steps = workflow["jobs"]["publish"]["steps"]
        prepare = next(step["run"] for step in steps if step.get("name") == "Prepare Linux installer readers")
        checks = (
            "https://github.com/jedisct1/minisign/releases/download/0.12/minisign-0.12-linux.tar.gz",
            '9a599b48ba6eb7b1e80f12f36b94ceca7c00b7a5173c95c3efc88d9822957e73 "$archive"',
            "sha256sum --check --strict", 'tar -xzf "$archive"', "x86_64/minisign", '"$GITHUB_PATH"',
        )
        offsets = [prepare.index(check) for check in checks]
        self.assertEqual(offsets, sorted(offsets))

    def test_desktop_publish_recovery_preserves_the_normal_job_graph(self):
        workflow = yaml.load(
            (ROOT / ".github/workflows/desktop-release.yml").read_text(), Loader=yaml.BaseLoader
        )
        inputs = workflow["on"]["workflow_dispatch"]["inputs"]
        self.assertEqual((inputs["publish_only"]["type"], inputs["publish_only"]["default"]), ("boolean", "false"))
        self.assertEqual((inputs["source_run_id"]["type"], inputs["source_run_id"]["default"]), ("string", ""))
        jobs = workflow["jobs"]
        recovery = "github.event_name == 'workflow_dispatch' && inputs.publish_only == true"
        self.assertNotIn("if", jobs["delivery-gate"])
        for name in ("build-source", "release-draft", "build"):
            self.assertEqual(jobs[name]["if"], "${{ !(" + recovery + ") }}")
        publish = jobs["publish"]
        self.assertEqual(set(publish["needs"]), {"delivery-gate", "build", "build-source", "release-draft"})
        self.assertIn("!cancelled() && needs.delivery-gate.result == 'success'", publish["if"])
        self.assertIn("((" + recovery + ") ||", publish["if"])
        for dependency in ("build", "build-source", "release-draft"):
            self.assertIn(f"needs.{dependency}.result == 'success'", publish["if"])
        self.assertEqual(publish["permissions"], {"actions": "read", "contents": "write"})
        steps = publish["steps"]
        normal_receipt = next(step for step in steps if step.get("name") == "Read verified Windows desktop receipt")
        self.assertEqual(normal_receipt["if"], "!(" + recovery + ")")
        self.assertEqual(normal_receipt["with"], {"name": "windows-desktop-receipt", "path": "verified-windows"})
        self.assertEqual(next(step for step in steps if step.get("id") == "recovery")["if"], recovery)
        final = steps[-1]
        self.assertNotIn("if", final)
        self.assertIn("steps.recovery.outputs.release_id || needs.release-draft.outputs.id", final["env"]["RELEASE_ID"])
        self.assertIn("steps.recovery.outputs.run_id || github.run_id", final["env"]["DRAFT_RUN_ID"])
        self.assertIn("workflow run $DRAFT_RUN_ID", final["run"])
        self.assertEqual(jobs["updater-manifest"]["needs"], "publish")

    def test_desktop_publish_recovery_rejects_untrusted_source_runs(self):
        workflow = yaml.load(
            (ROOT / ".github/workflows/desktop-release.yml").read_text(), Loader=yaml.BaseLoader
        )
        jobs = workflow["jobs"]
        step = next(step for step in jobs["publish"]["steps"] if step.get("id") == "recovery")
        tag = "desktop-v1.89.0"
        commit, source_sha, current_sha = "a" * 40, "b" * 40, "c" * 40
        root = "repos/owner/repo"
        run = f"{root}/actions/runs/123"
        source = dict(id=123, workflow_id=42, path=".github/workflows/desktop-release.yml",
                      repository={"full_name": "owner/repo"}, head_repository={"full_name": "owner/repo"},
                      event="workflow_dispatch", head_branch="main", head_sha=source_sha,
                      status="completed", run_attempt=2)
        job_names = ["delivery-gate / validate", "build-source", "release-draft"] + [
            f"build ({entry['os']}, {entry['target']})"
            for entry in jobs["build"]["strategy"]["matrix"]["include"]
        ]
        successful = [dict(name=name, status="completed", conclusion="success") for name in job_names]
        release = dict(id=456, tag_name=tag, draft=True,
                       body=f"Desktop release candidate {commit} (workflow run 123).")
        artifact = dict(name="windows-desktop-receipt", expired=False, workflow_run=dict(id=123, head_sha=source_sha))
        ancestry = f"{root}/compare/{source_sha}...{current_sha}"
        jobs_path = f"{run}/attempts/2/jobs?per_page=100"
        releases = f"{root}/releases?per_page=100"
        artifacts = f"{run}/artifacts?per_page=100&name=windows-desktop-receipt"
        routes = {
            f"{root}/actions/workflows/desktop-release.yml": dict(id=42, path=source["path"]),
            run: source,
            ancestry: {"status": "ahead", "merge_base_commit": {"sha": source_sha}},
            jobs_path: [{"jobs": successful[:3]}, {"jobs": successful[3:]}],
            releases: [[release]],
            artifacts: [{"artifacts": [artifact]}],
        }
        receipt = dict(release_id="456", tag=tag)
        mock = r"""
gh() {
  printf '%s\n' "$*" >> "$TRACE"
  case "$1" in
    api) jq -ec --arg route "${!#}" '.[$route]' <<<"$API_RESPONSES" ;;
    run)
      [[ "$*" == "run download 123 -R owner/repo -n windows-desktop-receipt -D verified-windows" ]]
      mkdir verified-windows
      printf '%s\n' "$RECEIPT" > verified-windows/windows-desktop-receipt.json
      ;;
    *) return 99 ;;
  esac
}
"""
        for name, env_changes, api_changes, receipt_data, expected in (
            ("dispatch", {}, {}, receipt, True),
            ("tag push", {}, {run: dict(source, event="push", head_branch=tag, head_sha=commit),
                              f"{root}/compare/{commit}...{current_sha}":
                                  {"status": "ahead", "merge_base_commit": {"sha": commit}},
                              artifacts: [{"artifacts": [dict(artifact, workflow_run=dict(id=123, head_sha=commit))]}]},
             receipt, True),
            ("unprotected", {"REF_PROTECTED": "false"}, {}, receipt, False),
            ("wrong ref", {"WORKFLOW_REF": "refs/tags/" + tag}, {}, receipt, False),
            ("wrong event", {"GITHUB_EVENT_NAME": "push"}, {}, receipt, False),
            ("missing tag", {"RELEASE_TAG": ""}, {}, receipt, False),
            ("invalid run", {"SOURCE_RUN_ID": "../123"}, {}, receipt, False),
            ("wrong workflow", {}, {run: dict(source, workflow_id=99)}, receipt, False),
            ("fork", {}, {run: dict(source, head_repository={"full_name": "other/repo"})}, receipt, False),
            ("running", {}, {run: dict(source, status="in_progress")}, receipt, False),
            ("wrong source branch", {}, {run: dict(source, head_branch="feature")}, receipt, False),
            ("wrong pushed tag", {}, {run: dict(source, event="push", head_branch="desktop-v1.88.0")}, receipt, False),
            ("untrusted commit", {}, {ancestry: dict(routes[ancestry], status="diverged")}, receipt, False),
            ("missing build", {}, {jobs_path: [{"jobs": successful[:-1]}]}, receipt, False),
            ("failed build", {}, {jobs_path: [{"jobs": successful[:-1] +
                                               [dict(successful[-1], conclusion="failure")]}]}, receipt, False),
            ("duplicate job", {}, {jobs_path: [{"jobs": successful + successful[:1]}]}, receipt, False),
            ("wrong marker", {}, {releases: [[dict(release, body="another run")]]}, receipt, False),
            ("published", {}, {releases: [[dict(release, draft=False)]]}, receipt, False),
            ("duplicate tag", {}, {releases: [[release, release]]}, receipt, False),
            ("expired artifact", {}, {artifacts: [{"artifacts": [dict(artifact, expired=True)]}]}, receipt, False),
            ("wrong receipt tag", {}, {}, dict(receipt, tag="desktop-v1.88.0"), False),
            ("wrong receipt release", {}, {}, dict(receipt, release_id="789"), False),
        ):
            with self.subTest(case=name), tempfile.TemporaryDirectory() as directory:
                output = Path(directory) / "output"
                trace = Path(directory) / "trace"
                env = dict(os.environ, GITHUB_REPOSITORY="owner/repo", GITHUB_EVENT_NAME="workflow_dispatch",
                           WORKFLOW_REF="refs/heads/main", REF_PROTECTED="true", GITHUB_RUN_ID="999",
                           RELEASE_TAG=tag, RELEASE_COMMIT=commit, SOURCE_RUN_ID="123",
                           GITHUB_SHA=current_sha, GITHUB_OUTPUT=str(output), TRACE=str(trace),
                           API_RESPONSES=json.dumps(routes | api_changes), RECEIPT=json.dumps(receipt_data))
                env.update(env_changes)
                result = subprocess.run(["bash", "-c", mock + step["run"]], cwd=directory,
                                        env=env, capture_output=True, text=True, timeout=15)
                self.assertEqual(result.returncode == 0, expected, result.stderr)
                self.assertEqual(output.exists(), expected)
                if expected:
                    self.assertEqual(output.read_text(), "release_id=456\nrun_id=123\n")
                elif name not in {"wrong receipt tag", "wrong receipt release"} and trace.exists():
                    self.assertNotIn("run download", trace.read_text())

    def test_release_toolchain_pin_is_desktop_only(self):
        workflows = {
            name: yaml.load((ROOT / f".github/workflows/{name}.yml").read_text(),
                            Loader=yaml.BaseLoader)
            for name in ("release", "linux-release-smoke", "desktop-release", "release-cache-warm")
        }

        def toolchain(name, job):
            steps = [s for s in workflows[name]["jobs"][job]["steps"]
                     if s.get("uses", "").startswith("dtolnay/rust-toolchain@")]
            self.assertEqual(len(steps), 1)
            self.assertEqual(steps[0]["uses"], "dtolnay/rust-toolchain@stable")
            return steps[0]

        desktop = toolchain("desktop-release", "build")
        warmed = toolchain("release-cache-warm", "desktop-release")
        self.assertEqual(desktop["with"]["toolchain"], "1.99.1")
        self.assertEqual(warmed["with"]["toolchain"], "1.99.1")
        self.assertEqual(desktop, warmed)
        for name, job in (("release", "build"), ("linux-release-smoke", "build"),
                          ("release-cache-warm", "release")):
            with self.subTest(workflow=name, job=job):
                self.assertNotIn("toolchain", toolchain(name, job).get("with", {}))

    def test_release_linux_swap_immediately_follows_checkout_and_precedes_builds(self):
        for name, job in (("release", "build"), ("linux-release-smoke", "build"),
                          ("release-cache-warm", "release"),
                          ("release-cache-warm", "desktop-release"),
                          ("desktop-release", "build")):
            with self.subTest(workflow=name, job=job):
                workflow = yaml.load((ROOT / f".github/workflows/{name}.yml").read_text(),
                                     Loader=yaml.BaseLoader)
                steps = workflow["jobs"][job]["steps"]
                swaps = [i for i, s in enumerate(steps) if s.get("name") == "Add swap (Linux)"]
                self.assertEqual(len(swaps), 1)
                index = swaps[0]
                self.assertGreater(index, 0)
                self.assertTrue(steps[index - 1].get("uses", "").startswith("actions/checkout@"))
                swap = steps[index]
                self.assertIn("runner.os == 'Linux'", swap["if"])
                for needle in ("swapoff -a", "16G", "/mnt/duduclaw-swap", "mkswap", "swapon", "free -h"):
                    self.assertIn(needle, swap["run"])
                # Keep the allocation and fallback commands identical to CI.
                ci_swap = next(s for s in self.jobs["rust"]["steps"]
                               if s.get("name") == "Add swap (Linux)")
                self.assertEqual(swap["run"], ci_swap["run"])
                for position, step in enumerate(steps):
                    if any(needle in step.get("run", "")
                           for needle in ("cargo ", "cross ", "package-linux-release.py")):
                        self.assertLess(index, position)

    def test_release_cache_warming_is_main_only_read_only_and_secretless(self):
        path = ROOT / ".github/workflows/release-cache-warm.yml"
        self.assertTrue(path.is_file())
        body = path.read_text()
        warm = yaml.load(body, Loader=yaml.BaseLoader)
        self.assertEqual(set(warm["on"]), {"push", "schedule", "workflow_dispatch"})
        self.assertEqual(warm["on"]["push"]["branches"], ["main"])
        self.assertEqual(set(warm["on"]["push"]["paths"]), {
            "Cargo.lock", "Cargo.toml", "crates/**/Cargo.toml",
            "src-tauri/Cargo.lock", "src-tauri/Cargo.toml", "rust-toolchain*",
        })
        self.assertEqual(warm["on"]["schedule"], [{"cron": "0 18 * * 0"}])
        self.assertEqual(warm["permissions"], {"contents": "read"})
        self.assertNotIn("secrets", body.lower())
        self.assertEqual(set(warm["jobs"]), {"decide", "release", "desktop-release"})
        for job in warm["jobs"].values():
            if job is warm["jobs"]["decide"]:
                self.assertEqual(job["if"], "github.ref == 'refs/heads/main'")
            else:
                self.assertEqual(job["needs"], "decide")
                self.assertEqual(job["if"], "${{ !cancelled() && github.ref == 'refs/heads/main' && needs.decide.outputs.run != 'false' }}")
            self.assertNotIn("permissions", job)
            checkout = next(s for s in job["steps"] if s.get("uses", "").startswith("actions/checkout@"))
            self.assertEqual(checkout["with"]["persist-credentials"], "false")
            for step in job["steps"]:
                self.assertNotIn("cargo test", step.get("run", ""))
                self.assertNotIn("continue-on-error", step)
                self.assertNotIn("tauri-apps/tauri-action", step.get("uses", ""))

    def test_build_profiles_keep_debug_assertions(self):
        env = self.workflow["env"]
        for profile in ("DEV", "TEST"):
            self.assertEqual(env[f"CARGO_PROFILE_{profile}_DEBUG"], "0")
        self.assertFalse(any("ASSERTIONS" in key or "OPT_LEVEL" in key
                             for key in env))

    def test_execution_guards_preserve_blocking_coverage(self):
        full = "needs.settle.outputs.rust_mode != 'skip' && needs.settle.outputs.rust_mode != 'check'"
        active = "needs.settle.outputs.rust_mode != 'skip'"
        setup = {
            "Add swap (Linux)",
            "Bound Cargo build concurrency (Linux)",
            "Install Linux system deps (xcap screen-capture → wayland/xcb/gbm)",
            "Stub dashboard assets for compile",
        }
        platform = {
            "Add swap (Linux)": "runner.os == 'Linux'",
            "Bound Cargo build concurrency (Linux)": "runner.os == 'Linux'",
            "Install Linux system deps (xcap screen-capture → wayland/xcb/gbm)": "runner.os == 'Linux'",
            "Run every required Windows case on the native host": "runner.os == 'Windows'",
            "Test workflow stdio checkpoints (CLI, workflow-test-checkpoints)": "matrix.os == 'ubuntu-latest'",
            "Test workflow end to end (pilot, races, resume, F1b, F5-A) against the built CLI": "matrix.os == 'ubuntu-latest'",
        }
        self.assertEqual(self.jobs["rust"]["strategy"]["fail-fast"], "false")
        for job in ("rust", "dashboard", "python", "security"):
            self.assertNotIn("continue-on-error", self.jobs[job])
            for step in self.jobs[job]["steps"]:
                name = step.get("name", "")
                uses = step.get("uses", "")
                expected = None
                if job == "rust":
                    gate = active if name in setup or uses.startswith((
                        "actions/checkout@", "dtolnay/rust-toolchain@", "Swatinem/rust-cache@"
                    )) else full
                    if name == "Skip Rust for documentation and web-only changes":
                        gate = "needs.settle.outputs.rust_mode == 'skip'"
                    elif name == "Check release version bump":
                        gate = "needs.settle.outputs.rust_mode == 'check'"
                        self.assertEqual(step["run"], "cargo check --locked --workspace --exclude duduclaw-bridge --exclude duduclaw-dashboard")
                    elif name == "Test cli with app-compat feature (OS-only surface)":
                        gate += " && needs.settle.outputs.app_compat != 'false'"
                    if name in ("Test workspace doctests", "Test gateway doctests"):
                        suite = name.split()[1]
                        gate = "!cancelled() && " + gate + (
                            f" && (steps.nextest_{suite}.outcome == 'success'"
                            f" || steps.nextest_{suite}.outcome == 'failure')")
                    if name in platform:
                        gate += " && (" + platform[name] + ")"
                    if name in {
                        "Verify edition ceiling in release artifacts with assertions",
                        "Check gateway with OpenTelemetry feature",
                        "Test cli with app-compat feature (OS-only surface)",
                        "Test workspace doctests",
                        "Test gateway doctests",
                        "Run every required Windows case on the native host",
                    }:
                        gate += " && (matrix.shard == 1)"
                    if name.startswith(("Summarize nextest", "Upload nextest")):
                        gate = "always() && " + gate
                    expected = "${{ " + gate + " }}"
                with self.subTest(job=job, step=name or uses):
                    self.assertEqual(step.get("if"), expected)
                    self.assertNotIn("continue-on-error", step)
                    self.assertNotIn("clippy", step.get("run", ""))
        # Empty/unknown outputs satisfy both negative comparisons and run full CI.
        for mode in ("", "full", "unexpected"):
            self.assertTrue(mode != "skip" and mode != "check")
        for command in self.commands("rust"):
            self.assertIn("--locked", command)

    def test_linux_swap_precedes_builds_and_gateway_caps_jobs(self):
        steps = self.jobs["rust"]["steps"]
        names = [s.get("name") for s in steps]
        swap = steps[names.index("Add swap (Linux)")]
        self.assertIn("runner.os == 'Linux'", swap["if"])
        for needle in ("swapoff -a", "16G", "/mnt/duduclaw-swap", "mkswap", "swapon", "free -h"):
            self.assertIn(needle, swap["run"])
        cap = steps[names.index("Bound Cargo build concurrency (Linux)")]
        self.assertEqual(cap["if"], swap["if"])
        self.assertEqual(cap["shell"], "bash")
        self.assertEqual(cap["run"], """printf '%s\\n' 'CARGO_BUILD_JOBS=2' >> "$GITHUB_ENV" """.strip())
        index = steps.index(swap)
        self.assertTrue(steps[index - 1].get("uses", "").startswith("actions/checkout@"))
        self.assertGreater(steps.index(cap), index)
        for later in ("Check release version bump", "Build core crates (no dashboard)",
                      "Build gateway (no dashboard)", "Test (no dashboard)", "Test gateway"):
            self.assertLess(steps.index(cap), names.index(later))
        for step in steps[:index]:
            self.assertNotIn("cargo ", step.get("run", ""))
        gateway = steps[names.index("Test gateway")]
        self.assertEqual(gateway["env"], {"CARGO_BUILD_JOBS": "2"})

    def test_settle_only_delays_pr_runs(self):
        settle = self.jobs["settle"]
        self.assertNotIn("if", settle)
        delay = next(s for s in settle["steps"] if "sleep" in s.get("run", ""))
        self.assertEqual(delay["if"], "github.event_name == 'pull_request'")
        self.assertEqual(shlex.split(delay["run"]), ["sleep", "60"])

    def test_default_and_optional_feature_coverage_remains(self):
        commands = self.commands("rust")
        workspace = next(c for c in commands if c[:3] == ["cargo", "nextest", "run"]
                         and "--workspace" in c)
        exclusions = [workspace[i + 1] for i, arg in enumerate(workspace) if arg == "--exclude"]
        self.assertEqual(exclusions, ["duduclaw-bridge", "duduclaw-dashboard", "duduclaw-gateway"])
        self.assertNotIn("--no-default-features", workspace)
        self.assertIn("--no-fail-fast", workspace)
        for selector in ("--lib", "--tests", "--bins", "--doc", "-E", "--filter-expr"):
            self.assertNotIn(selector, workspace)
        for package, feature, target in (
            ("duduclaw-core", "app-compat", "test"),
            ("duduclaw-cli", "app-compat", "test"),
            ("duduclaw-gateway", "otel", "check"),
            ("duduclaw-cli", "workflow-test-checkpoints", "test"),
        ):
            with self.subTest(feature=feature, package=package):
                self.assertTrue(any(c[:2] == ["cargo", target]
                                    and package in c and feature in c for c in commands))
        gateway = next(c for c in commands if c[:3] == ["cargo", "nextest", "run"]
                       and "-p" in c and "duduclaw-gateway" in c)
        self.assertEqual(gateway[3:], ["--locked", "--no-fail-fast", "-p", "duduclaw-gateway",
            "--no-default-features", "-E", "not (test(three_page_pilot_) or test(security_race_tests) or test(/^workflow::resume_tests::/) or test(f1b_e2e_tests) or test(f5a_e2e_tests))"])
        docs = [c for c in commands if c[:2] == ["cargo", "test"] and "--doc" in c]
        self.assertEqual(len(docs), 2)
        self.assertEqual(docs[0], ["cargo", "test", "--locked", "--doc", "--no-fail-fast"] + workspace[5:])
        self.assertEqual(docs[1][:8], ["cargo", "test", "--locked", "--doc", "--no-fail-fast",
                                     "-p", "duduclaw-gateway", "--no-default-features"])
        self.assertEqual(docs[1][8:], ["--"] + [arg for name in E2E_FILTERS
                         for arg in ("--skip", name.removeprefix("workflow::"))])

    def test_windows_process_tree_tests_reserve_all_cpus(self):
        config = tomllib.loads((ROOT / ".config/nextest.toml").read_text())
        self.assertEqual(config["profile"]["ci"]["overrides"], [{
            "filter": "package(duduclaw-fork) & test(/^test_runner::tests::windows::/)",
            "threads-required": "num-cpus",
        }])
        # Nextest follows the profile chain when resolving per-test overrides.
        self.assertEqual(config["profile"]["ci-native"]["inherits"], "ci")

    def test_nextest_profiles_and_reports(self):
        config = tomllib.loads((ROOT / ".config/nextest.toml").read_text())
        self.assertEqual({key: value for key, value in config["profile"]["ci"].items()
                          if key != "overrides"}, {
            "retries": 0, "fail-fast": False,
            "slow-timeout": {"period": "60s", "terminate-after": 10},
            "final-status-level": "flaky", "junit": {"path": "junit.xml"},
        })
        self.assertEqual(config["profile"]["ci-native"], {"inherits": "ci", "retries": 1})
        self.assertEqual(self.jobs["rust"]["env"]["NEXTEST_PROFILE"],
            "${{ (github.event_name == 'pull_request' || matrix.os == 'ubuntu-latest') && 'ci' || 'ci-native' }}")
        steps = self.jobs["rust"]["steps"]
        install = next(s for s in steps if s.get("name") == "Install nextest")
        self.assertEqual(install["uses"], "taiki-e/install-action@1919c4a95903d2c33e4a221102edca87309fc14b")
        self.assertEqual(install["with"]["tool"], "nextest@0.9.150")
        for suite, name in (("workspace", "Test (no dashboard)"), ("gateway", "Test gateway")):
            index = next(i for i, step in enumerate(steps) if step.get("name") == name)
            self.assertEqual(steps[index]["id"], f"nextest_{suite}")
            summary = steps[index + 1]
            self.assertIn("always()", summary["if"])
            self.assertIn('"target/nextest/$NEXTEST_PROFILE/junit.xml"', summary["run"])
            self.assertIn(f'"target/nextest/reports/{suite}.xml"', summary["run"])
        artifact = steps[-1]
        self.assertEqual(artifact["uses"], "actions/upload-artifact@cf430e030ddbb5b0abf93d22962f4752f3646cd9")
        self.assertIn("always()", artifact["if"])
        self.assertEqual(artifact["with"]["name"],
                         "nextest-${{ matrix.os }}-shard${{ matrix.shard }}")
        self.assertEqual(artifact["with"]["path"], "target/nextest/reports/*.xml")
        self.assertEqual(artifact["with"]["retention-days"], "7")
        self.assertIn("-p 'test_ci*.py'", str(self.jobs["python"]))

    def test_classifier_uses_base_and_publishes_only_successful_outputs(self):
        settle = self.jobs["settle"]
        checkout = settle["steps"][1]
        self.assertEqual(checkout["with"], {"fetch-depth": "0", "persist-credentials": "false"})
        step = settle["steps"][2]
        self.assertEqual(step["env"], {"BASE_SHA": "${{ github.event.pull_request.base.sha }}",
                                        "HEAD_SHA": "${{ github.event.pull_request.head.sha }}"})
        self.assertNotIn("${{", step["run"])
        self.assertIn('git show "$BASE_SHA:scripts/ci_classify.py"', step["run"])
        self.assertIn('python3 -I "$RUNNER_TEMP/ci_classify.py"', step["run"])
        self.assertEqual(step["continue-on-error"], "true")
        self.assertEqual(set(settle["outputs"]), {"rust_mode", "dashboard", "app_compat"})
        for key in settle["outputs"]:
            self.assertEqual(settle["outputs"][key], "${{ steps.classify.outputs." + key + " }}")
        # Execute the actual workflow shell for non-PR and first-rollout failure cases.
        for event in ("push", "schedule", "workflow_dispatch", "pull_request"):
            with self.subTest(event=event), tempfile.TemporaryDirectory() as directory:
                output = Path(directory) / "output"
                output.touch()
                env = dict(os.environ, GITHUB_EVENT_NAME=event, BASE_SHA="0" * 40,
                           HEAD_SHA="1" * 40, RUNNER_TEMP=directory, GITHUB_OUTPUT=str(output))
                subprocess.run(["bash", "-e", "-c", step["run"]], cwd=ROOT,
                               env=env, check=True, capture_output=True)
                expected = ("" if event == "pull_request" else
                            "rust_mode=full\ndashboard=run\napp_compat=true\n")
                self.assertEqual(output.read_text(), expected)

    def test_classifier_failure_cannot_publish_partial_skip_outputs(self):
        shell = self.jobs["settle"]["steps"][2]["run"]
        with tempfile.TemporaryDirectory() as directory:
            repo = Path(directory)
            def git(*args):
                return subprocess.check_output(["git", *args], cwd=repo, text=True).strip()
            git("init", "-q")
            git("config", "user.name", "CI test")
            git("config", "user.email", "ci@example.invalid")
            git("config", "commit.gpgsign", "false")
            script = repo / "scripts/ci_classify.py"
            script.parent.mkdir()
            script.write_text('import os\nfrom pathlib import Path\n'
                              'Path(os.environ["GITHUB_OUTPUT"]).write_text("rust_mode=skip\\n")\n'
                              'raise RuntimeError("classification failed")\n')
            git("add", ".")
            git("commit", "-qm", "base classifier")
            base = git("rev-parse", "HEAD")
            script.write_text('raise AssertionError("must not execute head script")\n')
            git("add", ".")
            git("commit", "-qm", "untrusted head")
            output = repo / "output"
            output.touch()
            env = dict(os.environ, GITHUB_EVENT_NAME="pull_request", BASE_SHA=base,
                       HEAD_SHA=git("rev-parse", "HEAD"), RUNNER_TEMP=directory,
                       GITHUB_OUTPUT=str(output))
            result = subprocess.run(["bash", "-e", "-c", shell], cwd=repo,
                                    env=env, capture_output=True, text=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("classification failed", result.stderr)
            self.assertNotIn("must not execute head script", result.stderr)
            self.assertEqual(output.read_text(), "")

    def binary_size_workflow(self):
        return yaml.load((ROOT / ".github/workflows/binary-size-report.yml").read_text(),
                         Loader=yaml.BaseLoader)

    def test_binary_size_dispatch_matrix(self):
        workflow = self.binary_size_workflow()
        self.assertEqual(set(workflow["on"]), {"workflow_dispatch"})
        inputs = workflow["on"]["workflow_dispatch"]["inputs"]
        self.assertEqual(set(inputs), {"variants"})
        default = "win-fat1,win-thin16,win-fat1-z,win-thin16-z,linux-x64-bloat"
        self.assertEqual(inputs["variants"]["default"], default)
        setup = workflow["jobs"]["setup"]
        step = setup["steps"][0]
        self.assertEqual(step["env"], {"VARIANTS": "${{ inputs.variants }}"})
        self.assertNotIn("${{", step["run"])
        for value, valid in ((default, True), ("linux-x64-release,win-fat1,win-fat1", True),
                             ("", False), ("unknown", False), ("win-fat1,", False),
                             ("$(echo injected)", False)):
            with self.subTest(value=value), tempfile.TemporaryDirectory() as directory:
                output = Path(directory) / "output"
                result = subprocess.run(["python3", "-c", step["run"]],
                                        env=dict(os.environ, VARIANTS=value, GITHUB_OUTPUT=str(output)),
                                        capture_output=True, text=True)
                self.assertEqual(result.returncode == 0, valid, result.stderr)
                if not valid:
                    self.assertFalse(output.exists())
                    continue
                matrix = json.loads(output.read_text().removeprefix("matrix="))
                rows = matrix["include"]
                self.assertEqual([r["variant"] for r in rows], list(dict.fromkeys(value.split(","))))
                for row in rows:
                    windows = row["variant"].startswith("win-")
                    self.assertEqual(row["os"], "windows-latest" if windows else "ubuntu-latest")
                    self.assertEqual(row["target"], "x86_64-pc-windows-msvc" if windows
                                     else "x86_64-unknown-linux-gnu")
                    fat = row["variant"] in {"win-fat1", "win-fat1-z"}
                    self.assertEqual((row["lto"], row["codegen_units"]),
                                     ("fat", "1") if fat else ("thin", "16"))
        job = workflow["jobs"]["measure"]
        self.assertEqual(job["needs"], "setup")
        self.assertEqual(job["strategy"]["matrix"], "${{ fromJSON(needs.setup.outputs.matrix) }}")
        self.assertEqual(job["strategy"]["fail-fast"], "false")
        self.assertEqual(job["runs-on"], "${{ matrix.os }}")

    def test_binary_size_action_pins_and_read_only_cache(self):
        workflow = self.binary_size_workflow()
        self.assertEqual(workflow["permissions"], {"contents": "read"})
        for job in workflow["jobs"].values():
            self.assertNotIn("permissions", job)
            for step in job["steps"]:
                if uses := step.get("uses"):
                    self.assertRegex(uses, r"^[\w-]+/[\w-]+@[a-f0-9]{40}$")
        steps = workflow["jobs"]["measure"]["steps"]
        install = next(s for s in steps if s.get("name") == "Install cargo-bloat")
        self.assertEqual(install["uses"], "taiki-e/install-action@1919c4a95903d2c33e4a221102edca87309fc14b")
        self.assertEqual(install["with"]["tool"], "cargo-bloat@0.12.1")
        release = yaml.load((ROOT / ".github/workflows/release.yml").read_text(), Loader=yaml.BaseLoader)
        for prefix in ("actions/setup-node@", "Swatinem/rust-cache@"):
            source = next(s for s in release["jobs"]["build"]["steps"]
                          if s.get("uses", "").startswith(prefix))
            actual = next(s for s in steps if s.get("uses", "").startswith(prefix))
            self.assertEqual(actual, source)
        frontend = next(s for s in steps if s.get("name") == "Build frontend")
        self.assertEqual(frontend["run"], "cd web && npm ci --legacy-peer-deps && npm run build")

    def test_binary_size_features_and_build_modes(self):
        job = self.binary_size_workflow()["jobs"]["measure"]
        steps = job["steps"]
        native = next(s for s in steps if s.get("name") == "Build and analyze native binary")
        release = yaml.load((ROOT / ".github/workflows/release.yml").read_text(), Loader=yaml.BaseLoader)
        command = next(s["run"] for s in release["jobs"]["build"]["steps"]
                       if s.get("name", "").startswith("Build binary (macOS/Windows"))
        self.assertEqual(native["env"]["WINDOWS_FEATURES"], shlex.split(command)[-1])
        import importlib.util
        spec = importlib.util.spec_from_file_location("linux_packager", ROOT / "scripts/package-linux-release.py")
        packager = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(packager)
        args = packager.build_command("x86_64-unknown-linux-gnu", "cross")
        self.assertEqual(native["env"]["LINUX_FEATURES"], args[args.index("--features") + 1])
        for fragment in ('["--crates", "-n", "80"]', '["-n", "200"]',
                         '["cargo", "bloat", *args, *flags]', '["-p", "duduclaw-cli", "--features",',
                         '["--no-default-features", "--features",',
                         'subprocess.run(["cargo", "build", *args], check=True)'):
            self.assertIn(fragment, native["run"])
        self.assertEqual(job["env"]["CARGO_PROFILE_RELEASE_STRIP"],
                         "${{ matrix.variant == 'linux-x64-release' && 'symbols' || 'none' }}")
        self.assertEqual(job["env"]["CARGO_PROFILE_RELEASE_LTO"], "${{ matrix.lto }}")
        self.assertEqual(job["env"]["CARGO_PROFILE_RELEASE_CODEGEN_UNITS"], "${{ matrix.codegen_units }}")
        cross = next(s for s in steps if s.get("name") == "Build Linux release with cross")
        self.assertEqual(cross["run"], "python3 scripts/package-linux-release.py --target ${{ matrix.target }} --build-only")
        self.assertEqual(cross["env"], {"PKG_CONFIG_ALLOW_CROSS": "1"})
        symbols = next(s for s in steps if s.get("name") == "Measure stripped Linux release symbols")
        self.assertIn('strip --strip-all "target/$TARGET/release/duduclaw"', symbols["run"])
        self.assertIn('readelf --dyn-syms -W "target/$TARGET/release/duduclaw" | wc -l', symbols["run"])

    def test_binary_size_z_overrides_only_append_in_run(self):
        steps = self.binary_size_workflow()["jobs"]["measure"]["steps"]
        override = next(s for s in steps if s.get("name") == "Append opt-level overrides for this run only")
        self.assertEqual(override["if"], "matrix.variant == 'win-fat1-z' || matrix.variant == 'win-thin16-z'")
        self.assertEqual(override["shell"], "python {0}")
        self.assertNotIn("profile.release.package.duduclaw-gateway", (ROOT / "Cargo.toml").read_text())
        with tempfile.TemporaryDirectory() as directory:
            manifest = Path(directory) / "Cargo.toml"
            original = (ROOT / "Cargo.toml").read_text()
            manifest.write_text(original)
            subprocess.run(["python3", "-c", override["run"]], cwd=directory, check=True)
            self.assertTrue(manifest.read_text().startswith(original))
            profile = tomllib.loads(manifest.read_text())["profile"]["release"]
            for package in ("duduclaw-gateway", "duduclaw-cli"):
                self.assertEqual(profile["package"][package], {"opt-level": "z"})
        scripts = "\n".join(s.get("run", "") for s in steps)
        self.assertNotIn("git commit", scripts)
        self.assertNotIn("git push", scripts)

    def test_binary_size_artifacts_and_summary(self):
        steps = self.binary_size_workflow()["jobs"]["measure"]["steps"]
        uploads = [s for s in steps if s.get("uses", "").startswith("actions/upload-artifact@")]
        self.assertEqual(len(uploads), 2)
        self.assertEqual(uploads[0]["with"], {
            "name": "size-report-${{ matrix.variant }}", "path": "size-report/",
            "if-no-files-found": "error", "retention-days": "14"})
        self.assertEqual(uploads[1]["if"], "runner.os == 'Windows'")
        self.assertEqual(uploads[1]["with"]["path"], "target/${{ matrix.target }}/release/duduclaw.exe")
        self.assertEqual(uploads[1]["with"]["retention-days"], "3")
        summary = next(s for s in steps if s.get("name") == "Write size and full report summary")
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            binary = root / "target/test-target/release/duduclaw.exe"
            binary.parent.mkdir(parents=True)
            binary.write_bytes(b"test binary")
            report = root / "size-report"
            report.mkdir()
            for name in ("bloat-crates.txt", "bloat-fns.txt", "bloat-status.json", "dyn-syms-lines.txt"):
                (report / name).write_text("test evidence")
            output = root / "summary"
            subprocess.run(["python3", "-c", summary["run"]], cwd=root, check=True,
                           env=dict(os.environ, VARIANT="win-fat1", TARGET="test-target", RUNNER_OS="Windows",
                                    GITHUB_SHA="a" * 40, GITHUB_STEP_SUMMARY=str(output)))
            data = json.loads((report / "size.json").read_text())
            self.assertEqual(data["bytes"], 11)
            self.assertEqual(data["MiB"], 11 / 1024 / 1024)
            self.assertEqual(data["distance_to_200_MiB_bytes"], 200 * 1024 * 1024 - 11)
            for path in report.iterdir():
                self.assertIn(path.name, output.read_text())
                self.assertIn(path.read_text(), output.read_text())

    def test_release_action_pins_and_cache_write_limits(self):
        for name in ("release", "desktop-release", "docker-image", "computer-use-image", "release-cache-warm", "linux-release-smoke"):
            text = (ROOT / f".github/workflows/{name}.yml").read_text()
            workflow = yaml.load(text, Loader=yaml.BaseLoader)
            for job in workflow["jobs"].values():
                for step in job.get("steps", []):
                    if uses := step.get("uses"):
                        if uses != "dtolnay/rust-toolchain@stable":
                            self.assertRegex(uses, r"^[\w-]+/[\w-]+@[a-f0-9]{40}$")
            if name in {"desktop-release", "release-cache-warm"}:
                installs = [shlex.split(line) for job in workflow["jobs"].values()
                            for step in job.get("steps", [])
                            for line in step.get("run", "").splitlines()
                            if line.strip().startswith("cargo install tauri-cli")]
                self.assertEqual(installs, [["cargo", "install", "tauri-cli", "--version",
                                             "=2.12.4", "--locked"]])
            if name == "release":
                self.assertEqual(workflow["jobs"]["build"]["strategy"]["fail-fast"], "false")
            if name == "computer-use-image":
                builds = [step for step in workflow["jobs"]["build"]["steps"]
                          if step.get("uses", "").startswith("docker/build-push-action@")]
                self.assertEqual(len(builds), 2)
                for step in builds:
                    self.assertEqual(step["with"]["cache-from"], "type=gha,scope=computer-use-${{ matrix.arch }}")
                    self.assertIn("github.ref == 'refs/heads/main'", step["with"]["cache-to"])
                    self.assertTrue(step["with"]["cache-to"].endswith("|| '' }}"))
        install = next(s for s in self.jobs["security"]["steps"]
                       if s.get("name") == "Install cargo-audit")
        self.assertEqual(install["uses"], "taiki-e/install-action@1919c4a95903d2c33e4a221102edca87309fc14b")
        self.assertEqual(install["with"]["tool"], "cargo-audit@0.22.2")

    def test_serial_e2e_uses_restored_production_cli(self):
        step = next(s for s in self.jobs["rust"]["steps"]
                    if "DUDUCLAW_P1_PILOT_EVIDENCE_DIR" in s.get("env", {}))
        self.assertIn("matrix.os == 'ubuntu-latest'", step["if"])
        lines = [shlex.split(line) for line in step["run"].splitlines()
                 if line.strip().startswith("cargo ")]
        self.assertEqual(lines[0][:2], ["cargo", "build"])
        self.assertIn("duduclaw-cli", lines[0])
        self.assertNotIn("--features", lines[0])
        self.assertNotIn("--no-default-features", lines[0])
        self.assertEqual(len(lines[1:]), len(E2E_FILTERS))
        for command, test_filter in zip(lines[1:], E2E_FILTERS):
            self.assertIn(test_filter, command)
            self.assertIn("--lib", command)
            self.assertIn("--no-fail-fast", command)
            self.assertIn("--test-threads=1", command)

    def test_dashboard_and_security_still_execute_real_checks(self):
        dashboard = "\n".join(s.get("run", "")
                              for s in self.jobs["dashboard"]["steps"])
        for command in ("npx tsc --noEmit", "npm test", "npm run build",
                        "duduclaw-gateway/dashboard", "duduclaw-cli/dashboard"):
            self.assertIn(command, dashboard)
        security = "\n".join(s.get("run", "")
                             for s in self.jobs["security"]["steps"])
        for command in ("cargo audit", "npm", "verify_security_vendor.py",
                        "src-tauri/Cargo.lock", "variant_str_iter"):
            self.assertIn(command, security)

    def test_dashboard_embedding_excludes_vulnerable_zstd_stack(self):
        workspace = (ROOT / "Cargo.toml").read_text()
        rust_embed_lines = (
            line for line in workspace.splitlines()
            if line.startswith("rust-embed =")
        )
        for rust_embed_line in rust_embed_lines:
            self.assertNotIn("compression", rust_embed_line)

        lock = (ROOT / "Cargo.lock").read_text()
        for package in (
            "include-flate",
            "include-flate-codegen",
            "include-flate-compress",
            "zstd",
            "zstd-safe",
            "zstd-sys",
        ):
            with self.subTest(package=package):
                self.assertNotIn(f'name = "{package}"', lock)

    def test_default_gateway_port_is_consistent_across_shipping_surfaces(self):
        expected = {
            "crates/duduclaw-core/src/config.rs":
                "pub const DEFAULT_GATEWAY_PORT: u16 = 18889;",
            "crates/duduclaw-cli/src/lib.rs":
                ".default(duduclaw_core::DEFAULT_GATEWAY_PORT)",
            "src-tauri/src/lifecycle.rs": "pub const DEFAULT_PORT: u16 = 18889;",
            "config/duduclaw.example.toml": "port = 18889",
            "container/Dockerfile.server": "EXPOSE 18789 18889",
            "container/Dockerfile.edition-smoke": "EXPOSE 18789 18889",
            "container/docker-compose.quickstart.yml": '"18889:18889"',
            "web/vite.config.ts": "http://127.0.0.1:18889",
            "clients/vscode/package.json": "http://127.0.0.1:18889",
            "clients/vscode/src/config.ts":
                "body.service === 'duduclaw-gateway'",
            "clients/obsidian/duduclaw/src/main.ts":
                "body.service === 'duduclaw-gateway'",
            "clients/streamdeck/src/plugin.ts":
                "body.service === 'duduclaw-gateway'",
            "clients/chrome/options.js": "http://127.0.0.1:18889",
            "clients/chrome/sw.js": "await setImplicitGateway(selected, accessToken);",
            "distribution/demo-sandbox/home-seed/config.toml": "port = 18889",
            "crates/duduclaw-gateway/src/handlers/system_status.rs":
                '"localhost:18889"',
            "README.md": "http://localhost:18889",
            "README.zh-TW.md": "http://localhost:18889",
            "README.ja.md": "http://localhost:18889",
        }
        for relative, needle in expected.items():
            with self.subTest(path=relative):
                self.assertIn(needle, (ROOT / relative).read_text())

        for relative in expected:
            if relative in {
                "crates/duduclaw-core/src/config.rs",
                "src-tauri/src/lifecycle.rs",
                "clients/vscode/src/config.ts",
                "clients/obsidian/duduclaw/src/main.ts",
                "clients/streamdeck/src/plugin.ts",
                "clients/chrome/sw.js",
                "container/Dockerfile.server",
                "container/Dockerfile.edition-smoke",
            }:
                continue
            with self.subTest(no_legacy_default=relative):
                self.assertNotIn("18789", (ROOT / relative).read_text())

        for relative in (
            "docker-compose.yml",
            "docker-compose.quickstart.yml",
            "container/docker-compose.quickstart.yml",
            "distribution/nas/docker-compose.yml",
        ):
            with self.subTest(config_precedence=relative):
                self.assertNotIn("DUDUCLAW_PORT=", (ROOT / relative).read_text())

        for relative in (
            "docker-compose.yml",
            "docker-compose.quickstart.yml",
            "distribution/nas/docker-compose.yml",
        ):
            text = (ROOT / relative).read_text()
            with self.subTest(persisted_platform=relative):
                self.assertIn('"18789:18789"', text)
                self.assertIn("DUDUCLAW_INITIAL_PORT=18789", text)
                self.assertIn("localhost:18789/healthz", text)

        self.assertNotIn(
            "DUDUCLAW_INITIAL_PORT",
            (ROOT / "container/docker-compose.quickstart.yml").read_text(),
        )

        vscode_config = (ROOT / "clients/vscode/src/config.ts").read_text()
        self.assertIn("const selected = gatewayUrl();", vscode_config)
        identity_guard = vscode_config.split(
            "export async function ensureGatewayIdentity", 1
        )[1].split("/** Workspace-scoped", 1)[0]
        self.assertNotIn("explicitGatewayUrl()", identity_guard)

        streamdeck = (ROOT / "clients/streamdeck/src/plugin.ts").read_text()
        self.assertIn(": NEW_GATEWAY;", streamdeck)

        obsidian = (
            ROOT / "clients/obsidian/duduclaw/src/main.ts"
        ).read_text()
        self.assertIn("async updateGatewayUrl", obsidian)
        self.assertIn("view.resetConnection();", obsidian)
        self.assertIn("this.settings.accessToken = '';", obsidian)
        self.assertIn("this.wsGateway !== this.plugin.gatewayBase()", obsidian)

        chrome_worker = (ROOT / "clients/chrome/sw.js").read_text()
        implicit_gateway = chrome_worker.split(
            "async function setImplicitGateway(gatewayUrl, expectedAccess)", 1
        )[1].split("\n}", 1)[0]
        self.assertRegex(
            implicit_gateway,
            r"navigator\.locks\.request\('duduclaw-chrome-config', async \(\) => \{\s*"
            r"const current = await chrome\.storage\.local\.get\(\['gatewayUrl', 'accessToken', 'sessionIdentity'\]\);\s*"
            r"if \(current\.gatewayUrl \|\| current\.sessionIdentity \|\| current\.accessToken !== expectedAccess\) return;\s*"
            r"await chrome\.storage\.local\.set\(\{ gatewayUrl, gatewayMigrationPending: !gatewayUrl \}\);",
        )

        chrome_sidepanel = (ROOT / "clients/chrome/sidepanel.js").read_text()
        self.assertIn("function resetConnections", chrome_sidepanel)
        self.assertIn("rpcPending.clear();", chrome_sidepanel)
        self.assertIn(
            "const CONFIG_KEYS = ['gatewayUrl', 'accessToken', 'refreshToken', 'sessionIdentity'];",
            chrome_sidepanel,
        )
        config_listener = chrome_sidepanel.split(
            "chrome.storage.local.onChanged.addListener(async (ch) => {", 1
        )[1]
        self.assertIn("if (CONFIG_KEYS.some((key) => ch[key]))", config_listener)

        self.assertIn(
            "port: 18789",
            (ROOT / "distribution/umbrel/duduclaw/umbrel-app.yml").read_text(),
        )

    def test_windows_jobs_expand_runner_variables_in_bash(self):
        # pwsh does not expand $GITHUB_* / $RUNNER_*. A step that runs on Windows
        # and references those bash forms must use bash, unless its `if` keeps
        # it off Windows.
        bash_var = re.compile(r"(?<![:\w])\$\{?(GITHUB_|RUNNER_)[A-Z_]+")
        non_windows_if = (
            "runner.os == 'Linux'",
            "runner.os == 'macOS'",
            "matrix.os == 'ubuntu-latest'",
            "matrix.os == 'macos-latest'",
        )

        def yaml_strings(value):
            if isinstance(value, str):
                yield value
            elif isinstance(value, dict):
                for item in value.values():
                    yield from yaml_strings(item)
            elif isinstance(value, list):
                for item in value:
                    yield from yaml_strings(item)

        offenders = []
        for path in sorted((ROOT / ".github/workflows").glob("*.yml")):
            workflow = yaml.load(path.read_text(), Loader=yaml.BaseLoader)
            workflow_shell = ((workflow.get("defaults") or {}).get("run") or {}).get("shell") or ""
            for job_name, job in (workflow.get("jobs") or {}).items():
                if not isinstance(job, dict):
                    continue
                haystack = "\n".join((
                    *yaml_strings(job.get("runs-on")),
                    *yaml_strings((job.get("strategy") or {}).get("matrix")),
                ))
                if "windows" not in haystack.lower():
                    continue
                job_shell = ((job.get("defaults") or {}).get("run") or {}).get("shell") or workflow_shell
                for step in job.get("steps") or []:
                    run = step.get("run") or ""
                    if not bash_var.search(run):
                        continue
                    shell = step.get("shell") or job_shell or ""
                    if "bash" in shell:
                        continue
                    condition = step.get("if") or ""
                    if any(token in condition for token in non_windows_if) and "windows" not in condition.lower():
                        continue
                    step_name = step.get("name") or run.splitlines()[0][:80]
                    offenders.append(f"{path.name}: job {job_name}: step {step_name}")
        self.assertEqual(
            offenders,
            [],
            "bash-style runner variables on a Windows job without bash: " + "; ".join(offenders),
        )


if __name__ == "__main__":
    unittest.main()
