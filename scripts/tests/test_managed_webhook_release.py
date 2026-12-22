"""Check the production webhook credential chain without invoking any build."""
from pathlib import Path
import re
import runpy
import shlex
import tomllib
import unittest


ROOT = Path(__file__).resolve().parents[2]
FEATURE = "duduclaw-gateway/managed-webhook-keychain"


def manifest(name):
    return tomllib.loads((ROOT / "crates" / f"duduclaw-{name}" / "Cargo.toml").read_text())


def workflow(name):
    return (ROOT / ".github/workflows" / f"{name}.yml").read_text()


class ManagedWebhookReleaseTests(unittest.TestCase):
    def check_features(self, command):
        args = shlex.split(command) if isinstance(command, str) else command
        value = args[args.index("--features") + 1]
        self.assertIn(FEATURE, value.split(","))
        for flag in args:
            for item in flag.split(","):
                self.assertNotIn(item, {"duduclaw-core/keychain", "duduclaw-security/keychain"})
        return value

    def test_release_and_sidecars(self):
        lines = [line for name in ("release", "desktop-release")
                 for line in workflow(name).splitlines() if " build --release " in line
                 and "-p duduclaw-cli" in line]
        self.assertEqual(len(lines), 3)
        for line in lines:
            self.check_features(line)
            self.assertIn(line.strip(), workflow("release-cache-warm"))
        self.assertNotIn("secrets", workflow("release-cache-warm").lower())
        self.assertIn("WINDOWS_FEATURES: " + self.check_features(lines[0]),
                      workflow("binary-size-report"))

    def test_linux_packaging_and_pinned_service_recipe(self):
        packager = runpy.run_path(str(ROOT / "scripts/package-linux-release.py"))
        self.assertEqual(set(packager["TARGETS"]), {
            "x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"})
        for target in packager["TARGETS"]:
            for protected, tool in [(False, "cross"), (True, "cargo")]:
                argv = packager["build_command"](target, tool, protected)
                self.assertIn("--locked", argv)
                self.assertIn("--no-default-features", argv)
                self.assertIn("LINUX_FEATURES: " + self.check_features(argv),
                              workflow("binary-size-report"))
        diagnostics = [line for line in workflow("linux-release-smoke").splitlines()
                       if "cross rustc " in line and "--print link-args" in line]
        self.assertEqual(len(diagnostics), 2)
        for line in diagnostics:
            self.check_features(line)
        self.assertIn("scripts/package-linux-release.py --target", workflow("release"))
        self.assertIn("$RECIPE_COMMIT:container/Dockerfile.server", workflow("docker-image"))
        recipe = (ROOT / "container/Dockerfile.server").read_text().replace("\\\n", " ")
        command, = re.findall(r"cargo build --release [^\n]+", recipe)
        self.assertIn("--no-default-features", command)
        self.assertIn("duduclaw-gateway/dashboard", self.check_features(command).split(","))

    def test_native_backend_feature_chain(self):
        self.assertEqual(manifest("gateway")["features"][FEATURE.split("/")[1]],
                         ["duduclaw-security/managed-webhook-keychain"])
        security = manifest("security")["features"]
        self.assertEqual(security["managed-webhook-keychain"], ["duduclaw-core/keychain-backend"])
        self.assertEqual(security["keychain"], ["duduclaw-core/keychain"])
        core = manifest("core")
        self.assertEqual(core["features"]["keychain-backend"], ["dep:keyring"])
        self.assertEqual(core["features"]["keychain"], ["keychain-backend"])
        self.assertNotIn("keychain", core["features"]["default"])
        self.assertNotIn("keychain", security["default"])
        for os, expected in [("macos", {"apple-native"}), ("windows", {"windows-native"}),
                             ("linux", {"sync-secret-service", "vendored"})]:
            keyring = core["target"][f'cfg(target_os = "{os}")']["dependencies"]["keyring"]
            self.assertTrue(expected.issubset(keyring["features"]))
        packages = tomllib.loads((ROOT / "Cargo.lock").read_text())["package"]
        dbus, = [p for p in packages if p["name"] == "libdbus-sys"]
        self.assertIn("cc", dbus["dependencies"])


if __name__ == "__main__":
    unittest.main()
