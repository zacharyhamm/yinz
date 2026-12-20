import importlib.util
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("guard", Path(__file__).with_name("check_worker_native.py"))
guard = importlib.util.module_from_spec(spec)
spec.loader.exec_module(guard)
BUILD = "cargo --locked --offline x build -- --locked --offline".split()


class Preflight(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.addCleanup(os.chdir, os.getcwd())
        os.chdir(directory.name)
        self.schemas = []
        for name, package in [("client_server", "yinz-ipc"), ("nested_session", "yinz-host-protocol")]:
            schema = Path(f"yinz-ipc/src/{name}_contract/test.proto")
            output = Path(f"{package}/assets/prost_{'ipc' if package == 'yinz-ipc' else name}/generated_{name}_api.rs")
            for path in (schema, output):
                path.parent.mkdir(parents=True)
                path.touch()
            self.schemas.append(schema)
        self.metadata = self.enterContext(patch.object(subprocess, "run"))
        self.launch = self.enterContext(patch.object(os, "execvp"))

    def test_stale_and_invalid(self):
        for path in self.schemas:
            os.utime(path, (2000000000, 2000000000))
            with self.assertRaises(SystemExit):
                guard.main(["--exec-xtask", *BUILD])
            path.unlink()
            with self.assertRaises(SystemExit):
                guard.main(["--exec-xtask", *BUILD])
            path.touch()
            os.utime(path, (1, 1))
        self.launch.assert_not_called()

    def test_failure(self):
        for args in ([], BUILD[:5], BUILD + ["--release"], [*BUILD[:4], "test", *BUILD[5:]]):
            with self.assertRaises(SystemExit):
                guard.main(["--exec-xtask", *args])
        self.metadata.assert_not_called()
        self.metadata.side_effect = subprocess.CalledProcessError(1, "cargo")
        with self.assertRaises(subprocess.CalledProcessError):
            guard.main(["--exec-xtask", *BUILD])
        self.launch.assert_not_called()

    def test_builtin_worker_fixture(self):
        prefix = [*BUILD[:4], "test", *BUILD[5:], "-p", "yinz"]
        name = "test(=builtin_packaging::fixture_tests::fixture_workers_keep_state_and_reply_through_the_parent_event)"
        options = "--user-config-file none --run-ignored default -j 1 --no-tests fail --retries 0".split()
        for target, selector in [("--bins", name), ("--bin", "test(worker)"), ("--bin", name + " | all()")]:
            with self.assertRaises(SystemExit):
                guard.main(["--exec-xtask", *prefix, target, "yinz", "-E", selector, *options])
        self.metadata.assert_not_called()
        self.launch.assert_not_called()
        args = [*prefix, "--bin", "yinz", "-E", name, *options]
        guard.main(["--exec-xtask", *args])
        self.metadata.assert_called_once()
        self.launch.assert_called_once_with("cargo", args)

    def test_actor_targets(self):
        suffix = "-E test(=example) --user-config-file none --run-ignored default -j 1 --no-tests fail --retries 0".split()
        protocol = ["test", *BUILD[5:], "-p", "yinz-plugin-protocol", "--lib",
                    "--features", "process-supervisor,test-support"]
        integration = ["integration-test", *BUILD[5:], "--test"]
        peer = [*protocol[:-3], "--test", "v1_conformance", *protocol[-2:]]
        authoring = ["test", *BUILD[5:], "-p", "yinz-plugin-authoring", "--lib"]
        for target in (protocol, peer, authoring,
                       *([*integration, t] for t in ("steel_plugins", "steel_scenarios", "cli", "plugins"))):
            args = [*BUILD[:4], *target, *suffix]
            guard.main(["--exec-xtask", *args])
            self.launch.assert_called_once_with("cargo", args)
            self.launch.reset_mock()
            with self.assertRaises(SystemExit):
                guard.main(["--exec-xtask", *BUILD[:4], *target])
        for target in ([*peer[:-3], "other", *peer[-2:]], [*peer[:-1], "test-support"],
                       [*authoring[:-1], "--bins"], protocol[:-2], [*protocol[:-1], "test-support"],
                       [*protocol[:-3], "--tests"], [*integration, "unknown"]):
            with self.assertRaises(SystemExit):
                guard.main(["--exec-xtask", *BUILD[:4], *target, *suffix])
        self.launch.assert_not_called()

    def test_launch(self):
        guard.main(["--freshness-only"])
        self.metadata.assert_not_called()
        self.launch.assert_not_called()
        suffix = "-E test(=example) --user-config-file none --run-ignored default -j 1 --no-tests fail --retries 0".split()
        for args in (BUILD, [*BUILD[:4], "test", *BUILD[5:], "-p", "yinz-steel", "--lib", *suffix],
                     [*BUILD[:4], "integration-test", *BUILD[5:], "--test", "plugin_testing", *suffix]):
            guard.main(["--exec-xtask", *args])
            self.metadata.assert_called_once_with(
                ["cargo", "metadata", "--locked", "--offline", "--format-version", "1"],
                check=True, stdout=subprocess.DEVNULL)
            self.launch.assert_called_once_with("cargo", args)
            self.metadata.reset_mock()
            self.launch.reset_mock()


if __name__ == "__main__":
    unittest.main()
