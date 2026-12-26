"""Acceptance claims for the exact-name artifact runner; run on demand."""

import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import tomllib
import unittest
from unittest.mock import patch

sys.dont_write_bytecode = True
SPEC = importlib.util.spec_from_file_location("runner", Path(__file__).with_name("test-binary.py"))
runner = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(runner)


class RunnerClaims(unittest.TestCase):
    def test_missing_exact_name_refuses_before_running(self):
        """Claim: a renamed witness fails; rejects substring or absent-name acceptance."""
        rows = [{"target": "cli", "test": "area::witness"}]
        with self.assertRaisesRegex(ValueError, "missing exact witnesses"):
            runner.validate(rows, {"cli": {"area::witness_renamed"}})

    def test_duplicate_or_empty_list_refuses(self):
        """Claim: selection is explicit and unique; rejects an empty or duplicated gate."""
        row = "I5\tcli\tarea::witness\tReject an unauthorized effect\n"
        for body in ["", row + row]:
            with self.assertRaises(ValueError):
                runner.witnesses(io.StringIO("invariant\ttarget\ttest\tclaim\n" + body))

    def test_exact_dispatch_preserves_failure_and_selected_artifact(self):
        """Claim: exact dispatch propagates failure using ARC_TEST_BIN; rejects false green."""
        env = {"ARC_TEST_BIN": "/selected/arc"}
        with patch.object(runner.subprocess, "run", return_value=subprocess.CompletedProcess([], 7, "test result: ok. 1 passed; 0 failed; 0 ignored;")) as run:
            result = runner.run_one("/harness", "area::witness", env)
        self.assertFalse(result[2])
        self.assertEqual(run.call_args.args[0], ["/harness", "--exact", "area::witness", "--nocapture"])
        self.assertIs(run.call_args.kwargs["env"], env)

    def test_sandbox_propagates_script_failure_and_removes_scratch(self):
        """The script uses the selected debug binary, standalone compiler and private scratch."""
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "target").mkdir()
            (root / "tests/cli").mkdir(parents=True)
            (root / "tests/cli/gate_pair.py").write_text("""
import os, sys
from pathlib import Path
assert sys.argv[1:] == ["/selected/arc", "/toolchain/bin/rustc"]
assert not any(name.startswith("GIT_") for name in os.environ)
scratch = Path(os.environ["TMPDIR"])
assert scratch.parent == Path(__file__).parents[2] / "target" and not any(scratch.iterdir())
(scratch / "marker").touch()
sys.exit(7)
""")
            binaries = {"arc": runner.Artifact("/selected/arc", True)}
            with patch.object(runner, "ROOT", root), patch.object(runner.os, "chdir"), \
                    patch.object(sys, "argv", ["runner", "sandbox"]), \
                    patch.dict(os.environ, {"GIT_TRACE": "1"}), \
                    patch.object(runner, "artifacts", return_value=binaries), \
                    patch.object(runner.subprocess, "check_output", return_value="/toolchain\n"):
                self.assertEqual(runner.main(), 7)
            self.assertFalse(any((root / "target").iterdir()))

    def test_sandbox_refuses_without_debug_assertions_before_launch(self):
        """Host load must never stand in for the fixture's debug-only load override."""
        binaries = {"arc": runner.Artifact("/selected/arc", False)}
        with patch.object(sys, "argv", ["runner", "sandbox"]), patch.dict(os.environ), \
                patch.object(runner.os, "chdir"), \
                patch.object(runner, "artifacts", return_value=binaries), \
                patch.object(runner.subprocess, "call") as launch:
            with self.assertRaisesRegex(ValueError, "debug assertions"):
                runner.main()
            launch.assert_not_called()

    def test_zero_or_ignored_execution_refuses(self):
        """Claim: success requires one executed witness; rejects empty or ignored runs."""
        for output in ["0 passed; 0 failed; 0 ignored;", "0 passed; 0 failed; 1 ignored;"]:
            with patch.object(runner.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, output)):
                self.assertFalse(runner.run_one("/harness", "area::witness", {})[2])

    def test_artifact_path_comes_from_cargo_receipt(self):
        """Claim: the release check uses Cargo's executable; rejects a guessed stale path."""
        selected = str(runner.ROOT / "target/selected/release/arc")
        receipt = {"reason": "compiler-artifact", "target": {"name": "arc"},
                   "profile": {"test": False, "debug_assertions": False},
                   "executable": selected}
        build = subprocess.CompletedProcess([], 0, json.dumps(receipt))
        with patch.object(runner.subprocess, "run", return_value=build):
            self.assertEqual(runner.cargo_artifacts(["cargo"])["arc"],
                             runner.Artifact(selected, False))

    def test_foreign_artifact_refuses_before_inventory(self):
        """A successful Cargo exit cannot authorize an executable outside this target."""
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch).resolve()
            other = root / "other"
            other.touch()
            (root / "target").mkdir()
            alias = root / "target/cli"
            alias.symlink_to(other)
            for path in [other, alias]:
                receipt = {"reason": "compiler-artifact", "target": {"name": "cli"},
                           "profile": {"test": True, "debug_assertions": True},
                           "executable": str(path)}
                build = subprocess.CompletedProcess([], 0, json.dumps(receipt))
                with patch.object(runner, "ROOT", root), patch.object(runner.subprocess, "run", return_value=build):
                    with self.assertRaisesRegex(ValueError, "outside"):
                        runner.cargo_artifacts(["cargo"])

    def test_linked_target_refuses_before_cargo(self):
        """A local target name must not alias another checkout's build."""
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch).resolve()
            (root / "other").mkdir()
            for name in ["target", "target/debug", "target/debug/deps", "target/release"]:
                link = root / name
                link.parent.mkdir(parents=True, exist_ok=True)
                link.symlink_to(root / "other")
                with patch.object(runner, "ROOT", root), patch.object(runner.subprocess, "run") as run:
                    with self.assertRaisesRegex(ValueError, "symbolic link"):
                        if name == "target/release":
                            runner.cargo_artifacts(["cargo", "build", "--release"])
                        else:
                            runner.artifacts()
                    run.assert_not_called()
                link.unlink()

    def test_checkout_owns_harness_inventory_and_selected_executable(self):
        """Cargo can return fresh receipts for older sources in a different checkout."""
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch).resolve()
            (root / "rust-toolchain.toml").write_bytes((runner.ROOT / "rust-toolchain.toml").read_bytes())
            shared = root / "left/target"
            wrapper = root / "wrapper"
            wrapper.write_text('#!/bin/sh\necho "$@" >> "$WRAPPER_LOG"\nexec "$@"\n')
            wrapper.chmod(0o700)
            log = root / "calls"
            directories = ("CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR", "CARGO_BUILD_BUILD_DIR")
            base = {key: value for key, value in os.environ.items() if key not in directories}
            base.update(CARGO_HOME=str(root / "cargo"), CARGO_NET_OFFLINE="true",
                        RUSTC_WRAPPER=str(wrapper), WRAPPER_LOG=str(log))

            def run(*args, cwd=None):
                result = subprocess.run(args, cwd=cwd or checkout, env=env, capture_output=True, text=True)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                return result.stdout

            for name in ["left", "environment", "config"]:
                checkout = root / name
                for folder in ["src", "tests", ".arc", ".cargo"]:
                    (checkout / folder).mkdir(parents=True)
                script = checkout / ".arc/test-binary.py"
                script.write_bytes(Path(runner.__file__).read_bytes())
                (checkout / "Cargo.toml").write_text(
                    '[package]\nname="arc-ledger"\nversion="1.0.0"\nedition="2021"\n'
                    '[[bin]]\nname="arc"\npath="src/main.rs"\n')
                (checkout / "src/main.rs").write_text(f'fn main() {{ println!("{name}"); }}\n')
                (checkout / "tests/cli.rs").write_text(f"""
fn check(profile: &str) {{
    let exe = std::env::var("ARC_TEST_BIN").unwrap();
    assert_eq!(exe, format!("{{}}/target/{{profile}}/arc", env!("CARGO_MANIFEST_DIR")));
    let output = std::process::Command::new(exe).output().unwrap();
    assert_eq!(output.stdout, b"{name}\\n");
}}
mod sample {{ #[test] fn {name}() {{ super::check("debug"); }} }}
mod release {{ #[test] fn {name}() {{ super::check("release"); }} }}
""")
                for source in ["src/main.rs", "tests/cli.rs"]:
                    os.utime(checkout / source, (1, 1))
                env = base.copy()
                if name == "environment":
                    env.update(dict.fromkeys(directories, str(shared)))
                if name == "config":
                    (checkout / ".cargo/config.toml").write_text(
                        '[build]\ntarget-dir="../left/target"\nbuild-dir="../left/target"\n')
                run("cargo", "generate-lockfile")
                area = [sys.executable, "-B", script, "area", "cli", "sample"]
                if name == "config":
                    run(sys.executable, "-B", script, "prepare", cwd=root)
                else:
                    self.assertIn(f"test sample::{name} ... ok", run(*area))
                self.assertIn("--crate-name cli", log.read_text())
                log.write_text("")
                self.assertIn(f"test sample::{name} ... ok", run(*area))
                self.assertNotIn("--crate-name cli ", log.read_text())
                self.assertNotIn("--crate-name arc ", log.read_text())
                self.assertIn(f"test release::{name} ... ok", run(sys.executable, "-B", script, "release"))

    def test_gate_reuses_only_unchanged_build_inputs(self):
        """The same checkout can alternate between a prepared gate and ordinary Git builds."""
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch).resolve()
            repo = root / "checkout"
            for folder in ["src", "tests", ".arc"]:
                (repo / folder).mkdir(parents=True)
            for path in ["build.rs", "src/child_command.rs", ".arc/test-binary.py",
                         ".arc/worktrees.toml", "rust-toolchain.toml"]:
                (repo / path).write_bytes((runner.ROOT / path).read_bytes())
            env = os.environ.copy()
            runner.clear_git_environment(env)
            env.pop("ARC_GATE_BUILD", None)
            env.update(CARGO_TARGET_DIR=str(repo / "target"), CARGO_BUILD_BUILD_DIR=str(repo / "target"),
                       CARGO_HOME=str(root / "cargo"), CARGO_NET_OFFLINE="true",
                       GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1",
                       GIT_AUTHOR_NAME="Fixture", GIT_AUTHOR_EMAIL="test@example.org",
                       GIT_COMMITTER_NAME="Fixture", GIT_COMMITTER_EMAIL="test@example.org",
                       ARC_WORKTREE_PATH=str(repo))

            def run(*args, cwd=repo, **extra):
                result = subprocess.run(args, cwd=cwd, env=env | extra, capture_output=True, text=True)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                return result.stdout.strip()

            (repo / "Cargo.toml").write_text(
                '[package]\nname="arc-ledger"\nversion="1.0.0"\nedition="2021"\n'
                '[[bin]]\nname="arc"\npath="src/main.rs"\n[package.metadata.fixture]\n'
                'agent-tapes-core = { version = "1", rev = "pin" }\n')
            (repo / "src/main.rs").write_text(
                'fn main() { println!("first {} {} {}", env!("ARC_BUILD_COMMIT"), '
                'env!("ARC_BUILD_DIRTY"), env!("ARC_TAPES_READER")); }\n')
            tests = repo / "tests/cli.rs"
            tests.write_text('mod sample { #[test] fn one() {} }\n')
            inventory = repo / ".arc/invariants.tsv"
            inventory.write_text("invariant\ttarget\ttest\tclaim\nI1\tcli\tsample::one\tclaim\n")
            run("git", "init")
            run("cargo", "generate-lockfile")
            run("git", "add", ".")
            run("git", "commit", "-m", "test: initial source")

            hooks = tomllib.loads((repo / ".arc/worktrees.toml").read_text())
            prepare = ["sh", "-c", hooks["prepare"]["command"]]
            command = [sys.executable, "-B", ".arc/test-binary.py"]
            debug = repo / "target/debug"
            binary = debug / "arc"

            def identities():
                files = [p for p in (debug / "deps").iterdir() if p.is_file() and os.access(p, os.X_OK)]
                self.assertEqual(len(files), 3)
                return {path: runner.identity(path) for path in [binary, *files]}

            run(*prepare, cwd=root)
            initial = identities()
            (repo / "doc").write_text("unrelated")
            run("git", "add", "doc")
            run("git", "commit", "-m", "docs: change only metadata")
            run(*prepare, cwd=root)
            self.assertEqual(identities(), initial)
            self.assertEqual(run(binary), "first unknown unknown agent-tapes-core 1 pin")
            run("sh", "-c", hooks["slots"]["warm"])
            self.assertIn("sample::one: pass", run(*command, "invariants"))
            report = root / "private.json"
            run(*command, "invariants", "--checks", report)
            self.assertEqual(json.loads(report.read_bytes())["checks"][0]["outcome"], "pass")
            self.assertEqual(identities(), initial)

            source = repo / "src/main.rs"
            source.write_text(source.read_text().replace("first", "second"))
            tests.write_text(tests.read_text().replace("one", "two"))
            inventory.write_text(inventory.read_text().replace("one", "two"))
            run("git", "commit", "-am", "test: change binary and witness")
            run(*prepare, cwd=root)
            self.assertIn("sample::two: pass", run(*command, "invariants"))
            self.assertEqual(run(binary), "second unknown unknown agent-tapes-core 1 pin")
            head = run("git", "rev-parse", "HEAD")
            ordinary = f"second {head} clean agent-tapes-core 1 pin"
            run("cargo", "build", "--locked")
            self.assertEqual(run(binary), ordinary)
            run(*prepare, cwd=root)
            self.assertEqual(run(binary), "second unknown unknown agent-tapes-core 1 pin")
            run(*command, "area", "cli", "sample", ARC_GATE_BUILD="1")
            self.assertEqual(run(binary), ordinary)
            run("cargo", "build", "--locked", "--release", ARC_GATE_BUILD="1")
            self.assertEqual(run(repo / "target/release/arc"), ordinary)

            run(*prepare, cwd=root)
            manifest = repo / "Cargo.toml"
            manifest.write_text(manifest.read_text().replace('"pin"', '"next"'))
            run(*prepare, cwd=root)
            self.assertEqual(run(binary), "second unknown unknown agent-tapes-core 1 next")

    def test_selection_names_the_build_the_executable_and_its_profile(self):
        """Claim: a selection's receipt names the build by Cargo's own executable, the selected
        executable by resolved path and identity, and its debug assertions; rejects a receipt that
        a later build, another file at another path, or a release executable's profile would match."""
        here = Path(__file__).resolve()
        built = runner.os.stat(here)
        identity = f"{built.st_dev}:{built.st_ino}:{built.st_mtime_ns}:{built.st_size}"
        selected = runner.selection(runner.Artifact(str(here), False), runner.Artifact(str(here), True))
        self.assertEqual(selected, {
            "ARC_TEST_BIN": str(here),
            "ARC_TEST_BIN_RECEIPT": f"build={identity} executable={identity}:{here} "
                                    "debug-assertions=false"})
        other = here.with_name("test-binary.py")
        self.assertNotEqual(runner.selection(runner.Artifact(str(other), False),
                                             runner.Artifact(str(here), True))["ARC_TEST_BIN_RECEIPT"],
                            selected["ARC_TEST_BIN_RECEIPT"])

    def test_harness_environment_drops_child_switches_and_demands_confinement(self):
        """Claim: the harnesses never inherit a child-mode switch through the runner, and are told
        to refuse running unconfined; rejects an exported switch reaching a witness and a gate run
        that proceeds without kernel confinement."""
        env = runner.harness_environment({"PATH": "/bin", "ARC_TEST_CHILD_FIXTURE_ISOLATION": "1:2"},
                                         {"ARC_TEST_BIN": "/selected/arc"})
        self.assertEqual(env, {"PATH": "/bin", "ARC_TEST_BIN": "/selected/arc",
                               "ARC_TEST_CONFINEMENT": "required"})

    def test_failed_build_shows_compiler_messages_and_refuses(self):
        """Claim: a build failure prints rustc's message and refuses; rejects a silent or green failed build."""
        message = {"reason": "compiler-message", "message": {"rendered": "error[E0425]: missing\n"}}
        build = subprocess.CompletedProcess([], 101, json.dumps(message))
        shown = io.StringIO()
        with patch.object(runner.subprocess, "run", return_value=build), patch.object(sys, "stderr", shown):
            with self.assertRaisesRegex(ValueError, "the build failed"):
                runner.cargo_artifacts(["cargo"])
        self.assertIn("error[E0425]: missing", shown.getvalue())

    def test_inherited_git_variables_leave_before_cargo_starts(self):
        """Claim: Cargo, its build scripts and the harnesses start with no inherited GIT_ variable;
        rejects a build phase steered by a trace target, template or selector from the caller."""
        seen = []
        def run(command, **kwargs):
            seen.append(sorted(name for name in runner.os.environ if name.startswith("GIT_")))
            return subprocess.CompletedProcess(command, 101, "")
        inherited = {"GIT_TRACE2_EVENT": "/elsewhere/trace", "GIT_TEMPLATE_DIR": "/elsewhere/template"}
        with patch.object(runner.subprocess, "run", side_effect=run), \
                patch.object(sys, "argv", ["runner", "invariants"]), patch.dict(runner.os.environ, inherited):
            with self.assertRaisesRegex(ValueError, "the build failed"):
                runner.main()
        self.assertEqual(seen, [[]])

    def test_inherited_git_selection_refuses_before_building(self):
        """Claim: the runner started inside a Git operation refuses and names the variable;
        rejects a run whose fixtures would write the repository GIT_DIR or GIT_WORK_TREE names."""
        for name in ["GIT_DIR", "GIT_WORK_TREE"]:
            with patch.object(runner.subprocess, "run") as run, patch.object(sys, "argv", ["runner", "invariants"]), \
                    patch.dict(runner.os.environ, {name: "/elsewhere"}):
                with self.assertRaisesRegex(ValueError, f"^{name} is set"):
                    runner.main()
            run.assert_not_called()

    def test_only_an_explicit_request_collects_private_scoped_checks(self):
        """The optional collector cannot replace dispatch or write normal gate timings."""
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            (root / ".arc").mkdir()
            (root / ".arc/invariants.tsv").write_text(
                "invariant\ttarget\ttest\tclaim\nI1\tcli\tarea::witness\tclaim\n")
            harness = root / "harness"
            harness.write_text("""#!/usr/bin/env python3
import os, sys
assert sys.argv[1:] == ["--exact", "area::witness", "--nocapture"]
assert os.environ["ARC_TEST_CONFINEMENT"] == "required"
assert os.environ["ARC_TEST_BIN_RECEIPT"].startswith("build=")
assert not any(k.startswith("ARC_TEST_CHILD_") for k in os.environ)
print("raw-log-canary")
print("thread 'area::witness' (123) panicked at tests/file.rs:12:5:")
print("assertion `left == right` failed")
print("  left: 16")
print(" right: 13")
print("test area::witness ... FAILED")
print("test result: FAILED. 0 passed; 1 failed; 0 ignored;")
sys.exit(101)
""")
            harness.chmod(0o700)
            artifacts = {name: runner.Artifact(str(harness), True) for name in ["arc", "unit", "cli"]}
            path = root / "private.json"
            env = {"PATH": os.environ["PATH"], "ARC_TEST_CHILD_FAKE": "1", "RUST_TEST_THREADS": "2"}
            with patch.object(runner, "ROOT", root), patch.object(runner.os, "chdir"), \
                    patch.dict(os.environ, env, clear=True), patch.object(runner, "artifacts", return_value=artifacts), \
                    patch.object(runner, "inventory", return_value={"area::witness"}), \
                    patch.object(runner.subprocess, "check_output", return_value="a" * 40), \
                    patch.object(sys, "stderr", io.StringIO()), patch.object(sys, "stdout", io.StringIO()) as out:
                with patch.object(sys, "argv", ["runner", "invariants"]):
                    self.assertEqual(runner.main(), 1)
                    self.assertFalse(path.exists())
                    timings = root / "target/invariant-timings.tsv"
                    before = timings.read_bytes()
                    self.assertIn(b"I1:cli:area::witness", before)
                out.seek(0)
                out.truncate()
                with patch.object(sys, "argv", ["runner", "invariants", "--checks", str(path)]):
                    self.assertEqual(runner.main(), 1)
                    self.assertEqual(timings.read_bytes(), before)
                    self.assertEqual(path.stat().st_mode & 0o777, 0o600)
                    data = path.read_bytes()
                    self.assertEqual(out.getvalue(), "arc-checks/1 " + hashlib.sha256(data).hexdigest() + "\n")
                    self.assertNotIn(b"raw-log-canary", data)
                    m = json.loads(data)
                    self.assertEqual((m["workers"], m["order"], m["inventory_count"]), (2, "isolated", 1))
                    row, = m["checks"]
                    self.assertEqual((row["target"], row["name"], row["exit_code"], row["outcome"]),
                                     ("cli", "area::witness", 101, "fail"))
                    self.assertEqual(row["diagnostic"]["actual"], "16")
                    with self.assertRaisesRegex(ValueError, "new file"):
                        runner.main()
                    self.assertEqual(path.read_bytes(), data)

    def test_pre_dispatch_failure_keeps_the_phase_and_does_not_invent_test_failures(self):
        rows = [{"target": "cli", "test": "area::absent"}]
        here = runner.Artifact(str(Path(__file__)), True)
        with tempfile.TemporaryDirectory() as scratch, patch.object(sys, "stdout", io.StringIO()), \
                patch.object(runner.subprocess, "check_output", return_value="a" * 40), \
                patch.object(runner, "observe_check") as dispatch:
            for phase in ["build", "setup"]:
                path = Path(scratch) / phase
                error = subprocess.CalledProcessError(101, ["cargo"]) if phase == "build" else None
                with patch.object(runner, "artifacts", side_effect=error,
                                  return_value={"cli": here, "unit": here, "arc": here}), \
                        patch.object(runner, "inventory", return_value=set()):
                    self.assertEqual(runner.write_checks(path, rows), 1)
                manifest = json.loads(path.read_bytes())
                self.assertEqual(manifest["interruption"]["phase"], phase)
                self.assertEqual(manifest["interruption"]["exit_code"], 101 if phase == "build" else None)
                self.assertEqual(manifest["checks"][0]["outcome"], "unexecuted")
                self.assertFalse(manifest["complete"])
            dispatch.assert_not_called()

    def test_diagnostics_preserve_values_and_strip_only_the_checkout_location(self):
        def failure(root, name="area::test", actual="16"):
            return (f"thread '{name}' (512) panicked at {root}/src/check.rs:12:13:\n"
                    f"assertion `left == right` failed\n  left: {actual}\n right: 13\n\n")
        def parse(root, output):
            with patch.object(runner, "ROOT", Path(root)):
                return runner.diagnostic("area::test", output)
        first = parse("/scratch/a", failure("/scratch/a"))
        self.assertEqual(first["location"], "src/check.rs:12:13")
        self.assertEqual(first, parse("/scratch/b", failure("/scratch/b")))
        self.assertNotEqual(first, parse("/scratch/a", failure("/scratch/another")))
        self.assertNotEqual(first, parse("/scratch/a", failure("/scratch/a", actual="17")))
        self.assertEqual(parse("/scratch/a", failure("/scratch/a", actual="/scratch/a"))["actual"], "/scratch/a")
        for output in [failure("/x", name="other"), failure("/x") * 2,
                       failure("/x").split(" right:")[0], failure("/x", actual="1" * 4097)]:
            self.assertIsNone(parse("/x", output))

    def test_observer_never_infers_success_from_zero_ignored_or_incomplete_output(self):
        for code, data, outcome in [
            (0, b"test result: ok. 0 passed; 0 failed; 0 ignored;", "zero"),
            (0, b"test exact ... ignored\ntest result: ok. 0 passed; 0 failed; 1 ignored;", "ignored"),
            (0, b"test other ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored;", "parser"),
            (0, b"test exact ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored;", "pass"),
            (-9, b"interrupted", "aborted"),
            (101, b"x" * 65537, "parser"),
            (101, b"\xff", "parser"),
        ]:
            with patch.object(runner.subprocess, "Popen") as popen:
                child = popen.return_value.__enter__.return_value
                child.stdout = io.BytesIO(data)
                child.returncode = code
                check = runner.observe_check({"target": "cli", "test": "exact"},
                                             {"cli": runner.Artifact("/test", True)}, {})
            self.assertEqual(check["outcome"], outcome)
            self.assertEqual(check["observed_sha256"], hashlib.sha256(data).hexdigest())
            self.assertEqual(check["truncated"], len(data) > 65536)
            self.assertEqual(check["signal"], 9 if code < 0 else None)


if __name__ == "__main__":
    unittest.main()
