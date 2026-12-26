#!/usr/bin/env python3
"""Run invariant witnesses, area suites or publication checks.

Cargo builds both final and intermediate artifacts in this checkout's target
directory, overriding shared directory settings. The harnesses receive a
receipt naming the selected executable and its build. Preparation and
invariants share a development build with unknown Git revision and state.
Area, sandbox and release runs use ordinary build metadata.
The checked-in list is the complete integration selection.
"""

import argparse
import collections
import concurrent.futures
import csv
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parent.parent
PROFILE = "dev"
Artifact = collections.namedtuple("Artifact", "path debug_assertions")


def refuse_inside_git_operation(environ):
    """Git exports these to commands it runs, and a fixture Git started under
    one writes the repository it names."""
    for name in ("GIT_DIR", "GIT_WORK_TREE"):
        if name in environ:
            raise ValueError(f"{name} is set: the tests would reach the repository it names. "
                             "Run them outside any Git operation, with GIT_DIR and GIT_WORK_TREE unset.")


def clear_git_environment(environ):
    """Every inherited GIT_ variable leaves before Cargo starts: a build script
    running Git, or a harness, would otherwise be steered by a trace target,
    template or selector the caller's environment named."""
    for name in [name for name in environ if name.startswith("GIT_")]:
        del environ[name]


def checkout_command(command):
    """Cargo can report a fresh build for another checkout of the same package.
    The final executable and the harnesses use independently configurable roots.
    Both paths are relative to ROOT, including during slot preparation."""
    target = ROOT / "target"
    output = target / ("release" if "--release" in command else "debug")
    for path in (target, output, output / "deps", output / ".fingerprint",
                 output / "build", output / "incremental", output / "arc"):
        if path.is_symlink():
            raise ValueError(f"refusing symbolic link in checkout build: {path}")
    return [*command, "--target-dir", "target", "--config", 'build.build-dir="target"']


def cargo_environment(*, gate):
    """Scope the metadata switch to the Cargo process building gate artifacts."""
    env = os.environ.copy()
    if gate:
        env["ARC_GATE_BUILD"] = "1"
    return env


def cargo_artifacts(command, quiet=False, *, gate=False):
    command = checkout_command(command)
    build = subprocess.run(command, env=cargo_environment(gate=gate), stdout=subprocess.PIPE, text=True,
                           stderr=subprocess.DEVNULL if quiet else None)
    found = {}
    for line in build.stdout.splitlines():
        receipt = json.loads(line)
        if receipt.get("reason") == "compiler-message" and not quiet:
            print(receipt["message"].get("rendered", ""), file=sys.stderr, end="")
        if receipt.get("reason") != "compiler-artifact" or not receipt.get("executable"):
            continue
        target = receipt["target"]
        key = target["name"]
        if key == "arc" and receipt["profile"]["test"]:
            key = "unit"
        if key in found:
            raise ValueError(f"ambiguous Cargo artifact: {key}")
        executable = Path(receipt["executable"]).resolve()
        if not executable.is_relative_to(ROOT / "target"):
            raise ValueError(f"Cargo artifact outside this checkout's target: {executable}")
        found[key] = Artifact(str(executable), receipt["profile"]["debug_assertions"])
    if build.returncode != 0:
        if quiet:
            raise subprocess.CalledProcessError(build.returncode, command)
        raise ValueError(f"cargo exited {build.returncode}; the build failed")
    return found


def test_command(profile=PROFILE):
    return ["cargo", "test", "--locked", "--profile", profile, "--no-run"]


def artifacts(profile=PROFILE, quiet=False, *, gate=False):
    found = cargo_artifacts([*test_command(profile), "--message-format=json"], quiet=quiet, gate=gate)
    if not {"arc", "unit", "cli"} <= found.keys():
        raise ValueError("Cargo did not identify the CLI and both test harnesses")
    return found


def identity(path):
    status = os.stat(path)
    return f"{status.st_dev}:{status.st_ino}:{status.st_mtime_ns}:{status.st_size}"


def selection(executable, cargo_arc):
    """The environment selecting `executable` for the fixtures of the harnesses
    built beside `cargo_arc`. The receipt names that build by the identity of
    Cargo's own arc executable and the executable by its resolved path and
    identity, which the harness compares with what it finds, so a receipt
    vouches for one file of one build."""
    resolved = str(Path(executable.path).resolve())
    assertions = "true" if executable.debug_assertions else "false"
    return {"ARC_TEST_BIN": executable.path,
            "ARC_TEST_BIN_RECEIPT": f"build={identity(cargo_arc.path)} "
                                    f"executable={identity(resolved)}:{resolved} "
                                    f"debug-assertions={assertions}"}


def harness_environment(environ, selected):
    """What the harnesses run under: the caller's environment without any
    child-mode switch, which only a parent harness may set, the selection, and
    a demand that the harness confine its writes or refuse to run."""
    env = {name: value for name, value in environ.items() if not name.startswith("ARC_TEST_CHILD_")}
    env.update(selected)
    env["ARC_TEST_CONFINEMENT"] = "required"
    return env


def inventory(binary, env, quiet=False):
    output = subprocess.check_output([binary, "--list", "--format=terse"], env=env, text=True,
                                     stderr=subprocess.DEVNULL if quiet else None)
    return {line.removesuffix(": test") for line in output.splitlines() if line.endswith(": test")}


def witnesses(file):
    rows = list(csv.DictReader(file, delimiter="\t"))
    seen = set()
    for row in rows:
        key = row["target"], row["test"]
        if (row["target"] not in {"unit", "cli"} or key in seen
                or not row["claim"] or not row["invariant"]):
            raise ValueError(f"invalid or duplicate witness: {key}")
        seen.add(key)
    if not rows:
        raise ValueError("the invariant list is empty")
    return rows


def validate(rows, inventories):
    missing = [f'{r["target"]}:{r["test"]}' for r in rows
               if r["test"] not in inventories[r["target"]]]
    if missing:
        raise ValueError("missing exact witnesses: " + ", ".join(missing))


def run_one(binary, name, env):
    start = time.monotonic_ns()
    result = subprocess.run([binary, "--exact", name, "--nocapture"], env=env,
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    passed = result.returncode == 0 and "test result: ok. 1 passed; 0 failed; 0 ignored;" in result.stdout
    return name, (time.monotonic_ns() - start) // 1_000_000, passed, result.stdout


def worker_count(env):
    cpus = len(os.sched_getaffinity(0)) if hasattr(os, "sched_getaffinity") else (os.cpu_count() or 1)
    return int(env.get("RUST_TEST_THREADS", min(64, cpus * 4)))


def run_invariants(rows, binaries, env):
    inventories = {target: inventory(binaries[target].path, env) for target in {"unit", "cli"}}
    validate(rows, inventories)
    workers = worker_count(env)
    with concurrent.futures.ThreadPoolExecutor(max_workers=workers) as pool:
        results = list(pool.map(lambda row: run_one(binaries[row["target"]].path, row["test"], env), rows))
    timings = ["arc-check-timings/1"]
    for index, (row, (name, ms, passed, output)) in enumerate(zip(rows, results), 1):
        label = row["invariant"] + ":" + row["target"] + ":" + name
        if len(label.encode()) > 128:
            label = row["invariant"] + ":" + str(index)
        timings.append(f'{label}\t{ms}\t{"pass" if passed else "fail"}')
        print(f'{row["invariant"]} {name}: {"pass" if passed else "FAIL"} ({ms}ms)')
        if not passed:
            print(output, file=sys.stderr)
    report = ROOT / "target/invariant-timings.tsv"
    report.parent.mkdir(exist_ok=True)
    report.write_text("\n".join(timings) + "\n")
    return 0 if all(r[2] for r in results) else 1


def diagnostic(name, output):
    """Accept a single complete Rust assertion scoped to this exact witness."""
    import re
    if output.count("panicked at ") != 1:
        return None
    match = re.search(
        rf"^thread '{re.escape(name)}'(?: \(\d+\))? panicked at (.+:\d+:\d+):\n"
        r"(assertion `left (?:==|!=) right` failed[^\n]*)\n"
        r"  left: (.+)\n right: (.+)\n"
        r"(?=note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace\n|\n|test )",
        output, re.MULTILINE)
    if not match or any(len(value.encode()) > 4096 for value in match.groups()):
        return None
    location, assertion, actual, expected = match.groups()
    return dict(kind="assertion", location=location.removeprefix(str(ROOT) + "/"),
                assertion=assertion, actual=actual, expected=expected)


def observe_check(row, binaries, env):
    """Hash the entire byte stream, retaining at most 64 KiB for recognition."""
    import hashlib
    import re
    target, name = row["target"], row["test"]
    digest = hashlib.sha256()
    prefix = bytearray()
    total = 0
    with subprocess.Popen([binaries[target].path, "--exact", name, "--nocapture"], env=env,
                          stdout=subprocess.PIPE, stderr=subprocess.STDOUT) as child:
        for block in iter(lambda: child.stdout.read(65536), b""):
            digest.update(block)
            total += len(block)
            prefix.extend(block[:65536 - len(prefix)])
    code = child.returncode
    truncated = total > len(prefix)
    check = dict(target=target, name=name, requested=True, observed_sha256=digest.hexdigest(),
                 exit_code=code if code >= 0 else None, signal=-code if code < 0 else None,
                 truncated=truncated, outcome="aborted" if code < 0 else "parser")
    if truncated or code < 0:
        return check
    try:
        output = prefix.decode()
    except UnicodeDecodeError:
        return check
    if output.count("test result: ") != 1:
        return check
    summary = re.search(r"^test result: (ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored;",
                        output, re.MULTILINE)
    if not summary:
        return check
    outcome = {("ok", "1", "0", "0"): "pass", ("FAILED", "0", "1", "0"): "fail",
               ("ok", "0", "0", "1"): "ignored", ("ok", "0", "0", "0"): "zero"}.get(summary.groups())
    if outcome == "zero":
        check["outcome"] = outcome
    elif outcome and (outcome == "fail") == (code != 0):
        marker = {"pass": "ok", "fail": "FAILED", "ignored": "ignored"}[outcome]
        observed = re.findall(r"^test (\S+) \.\.\. (ok|FAILED|ignored)(?:, .*)?$", output, re.MULTILINE)
        if observed == [(name, marker)]:
            check["outcome"] = outcome
            if outcome == "fail":
                check["diagnostic"] = diagnostic(name, output)
    return check


def write_checks(path, rows):
    """A private file and its single stdout line form one explicit observation."""
    import hashlib
    if os.path.lexists(path):
        raise ValueError("private checks require a new file")
    if len(rows) > 512:
        raise ValueError("check inventory exceeds 512 rows")
    tree = subprocess.check_output(["git", "rev-parse", "HEAD^{tree}"], text=True).strip()
    workers = worker_count(os.environ)
    interruption = None
    phase = "build"
    try:
        binaries = artifacts(quiet=True, gate=True)
        phase = "setup"
        env = harness_environment(os.environ, selection(binaries["arc"], binaries["arc"]))
        inventories = {target: inventory(binaries[target].path, env, quiet=True) for target in {"unit", "cli"}}
        validate(rows, inventories)
    except (ValueError, subprocess.CalledProcessError, OSError) as error:
        code = getattr(error, "returncode", None)
        interruption = dict(phase=phase, exit_code=code if code is not None and code >= 0 else None,
                            signal=-code if code is not None and code < 0 else None)
        checks = [dict(target=r["target"], name=r["test"], requested=True,
                       outcome="unexecuted", truncated=False) for r in rows]
    else:
        with concurrent.futures.ThreadPoolExecutor(max_workers=workers) as pool:
            checks = list(pool.map(lambda row: observe_check(row, binaries, env), rows))
    manifest = dict(schema="arc-checks/1", tested_tree=tree, captured_ms=time.time_ns() // 1_000_000,
                    runner="sha256:" + hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
                    profile=PROFILE, scope="invariants", workers=workers, order="isolated",
                    complete=interruption is None, inventory_count=len(rows), checks=checks,
                    interruption=interruption)
    data = json.dumps(manifest, separators=(",", ":")).encode()
    if len(data) > 1 << 20:
        raise ValueError("check manifest exceeds 1 MiB")
    try:
        with os.fdopen(os.open(path, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600), "wb") as file:
            file.write(data)
    except OSError:
        raise ValueError("cannot write private checks") from None
    print("arc-checks/1", hashlib.sha256(data).hexdigest())
    return 0 if all(c["outcome"] == "pass" for c in checks) else 1


def run_sandbox(arc):
    """The pair fixture needs the debug-only load override and runs rustc without rustup's environment."""
    if not arc.debug_assertions:
        raise ValueError("the pair sandbox check requires an arc built with debug assertions")
    sysroot = subprocess.check_output(["rustc", "--print", "sysroot"], text=True).strip()
    with tempfile.TemporaryDirectory(dir=ROOT / "target") as scratch:
        return subprocess.call([sys.executable, "-I", ROOT / "tests/cli/gate_pair.py",
                                arc.path, Path(sysroot) / "bin/rustc"],
                               env=dict(os.environ, TMPDIR=scratch))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="mode", required=True)
    invariants = sub.add_parser("invariants")
    invariants.add_argument("--checks", type=Path, metavar="FILE",
                            help="collect private arc-checks/1 evidence in a new file and emit only its digest line")
    area = sub.add_parser("area")
    area.add_argument("target", choices=["unit", "cli"])
    area.add_argument("module", help="exact module path, for example gate_raises or store::tests")
    sub.add_parser("sandbox", help="exercise pair isolation outside the gate write domain")
    sub.add_parser("release")
    sub.add_parser("prepare", help="build the invariant artifacts without running tests")
    args = parser.parse_args()
    refuse_inside_git_operation(os.environ)
    clear_git_environment(os.environ)
    os.environ.pop("ARC_GATE_BUILD", None)
    os.chdir(ROOT)
    if args.mode == "prepare":
        # Keep the preparation lease descriptors open in Cargo.
        os.execvpe("cargo", checkout_command(test_command()), cargo_environment(gate=True))
    if args.mode == "invariants" and args.checks is not None:
        with (ROOT / ".arc/invariants.tsv").open() as file:
            return write_checks(args.checks, witnesses(file))
    binaries = artifacts(gate=args.mode == "invariants")
    if args.mode == "sandbox":
        return run_sandbox(binaries["arc"])
    env = harness_environment(os.environ, selection(binaries["arc"], binaries["arc"]))
    if args.mode == "invariants":
        with (ROOT / ".arc/invariants.tsv").open() as file:
            return run_invariants(witnesses(file), binaries, env)
    if args.mode == "release":
        release = cargo_artifacts(["cargo", "build", "--locked", "--release", "--bin", "arc",
                                   "--message-format=json"])
        env.update(selection(release["arc"], binaries["arc"]))
        args.target, args.module = "cli", "release"
    harness = binaries[args.target].path
    names = sorted(name for name in inventory(harness, env) if name.rpartition("::")[0] == args.module)
    if not names:
        raise ValueError(f"no tests in exact module {args.module}")
    return subprocess.call([harness, "--exact", *names], env=env)


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (ValueError, subprocess.CalledProcessError) as error:
        print(error, file=sys.stderr)
        sys.exit(1)
