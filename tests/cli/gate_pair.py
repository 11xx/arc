"""Exercise namespace-backed paired controls outside an inherited Landlock domain.

Run with the absolute paths to a local arc executable and a standalone rustc.
The caller chooses an empty scratch parent via TMPDIR.
"""
import fcntl
from hashlib import sha256
import json
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time

ARC, RUSTC = map(lambda path: str(Path(path).resolve()), sys.argv[1:])
BEFORE = "gitio::listing::tests::batched_identities_read_raw_objects_and_distinguish_base_from_target"
STORE = ["store::tests::an_aggregate_read_derives_the_privilege_scope_once",
         "store::tests::one_read_reuses_repository_events_and_a_fresh_read_reports_damage"]
HARNESS = """
use std::sync::atomic::{AtomicBool, Ordering};
static LISTED: AtomicBool = AtomicBool::new(false);
mod gitio { pub mod listing { pub mod tests {
    #[test] fn batched_identities_read_raw_objects_and_distinguish_base_from_target() {
        crate::LISTED.store(true, crate::Ordering::SeqCst);
    }
}}}
mod store { pub mod tests {
    #[test] fn an_aggregate_read_derives_the_privilege_scope_once() {
        assert_eq!(!crate::LISTED.load(crate::Ordering::SeqCst) as u8, 1);
    }
    #[test] fn one_read_reuses_repository_events_and_a_fresh_read_reports_damage() {
        assert!(!crate::LISTED.load(crate::Ordering::SeqCst));
    }
}}
"""


WRITER = """
import hashlib, json, os, time
name = "suite::sample"
row = dict(target="unit", name=name, requested=True, outcome="fail", exit_code=101,
           observed_sha256="1"*64, truncated=False, diagnostic=dict(kind="assertion",
           location="fixture:12:2", assertion="sensitive", expected="13", actual="16"))
body = json.dumps(dict(schema="arc-checks/1", tested_tree=os.environ["ARC_DIAGNOSTIC_TREE"],
    captured_ms=int(time.time()*1000), runner="sha256:" + "2"*64, scope="sample",
    workers=1, profile="dev", order="isolated", complete=True, inventory_count=1,
    checks=[row])).encode()
with open("/tmp/checks.json", "xb") as stream:
    stream.write(body)
print("arc-checks/1", hashlib.sha256(body).hexdigest())
raise SystemExit(101)
"""


def call(*args, cwd=None):
    return subprocess.check_output(args, cwd=cwd or root, env=env, text=True).strip()


def commit(path, message):
    call("git", "add", ".", cwd=path)
    call("git", "commit", "-qm", message, cwd=path)


def project(command, extra="", prep=None, lock=False, toolchain=False):
    global root, work, home, env
    case = Path(tempfile.mkdtemp(dir=scratch))
    root, home, work = case / "repo", case / "home", case / "home/work"
    root.mkdir()
    home.mkdir()
    (case / "tmp").mkdir()
    env = dict(HOME=str(home), PATH="/usr/bin", ARC_SANDBOX=str(home), ARC_ACTOR="tester",
               ARC_TEST_FIXTURE_IDENTITY="1", ARC_HARNESS="test", ARC_SESSION="fixture", GIT_CONFIG_NOSYSTEM="1",
               GIT_CONFIG_GLOBAL="/dev/null", XDG_CONFIG_HOME=str(home), XDG_CACHE_HOME=str(home),
               XDG_DATA_HOME=str(home), TMPDIR=str(case / "tmp"), CANARY="outside")
    call("git", "init", "-q", "-b", "master", "--template=")
    call("git", "config", "user.name", "Tester")
    call("git", "config", "user.email", "tester@example.invalid")
    (root / ".git/arc-test-fixture").touch()
    (root / ".arc").mkdir()
    if lock:
        extra += "\nexclusive='paired'\nadmission='100ms'\n"
    (root / ".arc/gates.toml").write_text(
        f"[confine]\nwrites=[]\n[gates.fixture]\ncommand={json.dumps(command)}\n{extra}\n")
    if command == "./runner":
        (root / "fixture.rs").write_text(HARNESS)
        call(RUSTC, "--test", "fixture.rs", "-C", "debuginfo=0", "-o", "runner")
    if "writer.py" in command:
        (root / "writer.py").write_text(WRITER)
    if prep:
        prep = 'if test "$ARC_WORKTREE_PATH" = /src; then ' + prep + "; fi"
        (root / ".arc/worktrees.toml").write_text(f"[prepare]\ncommand={json.dumps(prep)}\n")
    commit(root, "test: base")
    call(ARC, "begin", "trial", "--worktree", str(work))
    (work / "only-head").write_text("head")
    if toolchain:
        (work / "rust-toolchain.toml").write_text("different")
    commit(work, "test: head")
    call(ARC, "snapshot", "trial", cwd=work)


def snapshot():
    return {p: sha256(p.read_bytes()).digest() for parent in [root, work]
            for p in parent.rglob("*") if p.is_file()}


def run(*options, stop=None, interrupt=False, move=False, inherited=()):
    args = [ARC, "gates", "pair", "trial", "--gate", "fixture", "--json", *options]
    before = snapshot()
    preview = json.loads(call(*args, "--preview"))
    assert preview["attempts"] == [] and snapshot() == before
    child = subprocess.Popen([*args, "--execute", preview["token"]], cwd=root, env=env,
                             stdout=subprocess.PIPE, stderr=subprocess.PIPE, pass_fds=inherited)
    try:
        if interrupt or move:
            # Watch only descendants of this fixture invocation.
            def descendants(pid):
                try:
                    children = Path(f"/proc/{pid}/task/{pid}/children").read_text().split()
                    for pid in children:
                        yield pid
                        yield from descendants(pid)
                except (FileNotFoundError, ProcessLookupError):
                    return
            sleepers = []
            end = time.monotonic() + 10
            while child.poll() is None and time.monotonic() < end:
                sleepers = []
                for pid in descendants(child.pid):
                    try:
                        if Path(f"/proc/{pid}/comm").read_text().strip() == "sleep":
                            sleepers.append(pid)
                    except (FileNotFoundError, ProcessLookupError):
                        pass
                if sleepers:
                    break
                time.sleep(.02)
            assert sleepers, "fixture never reached its blocking command"
            if interrupt:
                child.send_signal(signal.SIGTERM)
            if move:
                call("git", "commit", "-qm", "test: drift", "--allow-empty")
        out, err = child.communicate(timeout=35)
    finally:
        if child.poll() is None:
            child.terminate()
            child.communicate(timeout=35)
    result = json.loads(out)
    print(options, result["elapsed_ms"], len(out), result["stop"],
          [a["status"] for a in result["attempts"]], result["reasons"], flush=True)
    assert child.returncode == (-signal.SIGTERM if interrupt else int(stop is not None)), (result, err)
    assert result["stop"] == stop, result
    assert not list(home.rglob("gate-pair-*"))
    if not move:
        assert snapshot() == before
    if interrupt:
        for pid in sleepers:
            stat = Path(f"/proc/{pid}/stat")
            try:
                assert stat.read_text().split()[2] == "Z"
            except (FileNotFoundError, ProcessLookupError):
                pass
        lock = home / ".local/ai/arc/exclusive" / (sha256(b"paired").hexdigest()+".lock")
        with lock.open() as held:
            fcntl.flock(held, fcntl.LOCK_EX | fcntl.LOCK_NB)
    return result


with tempfile.TemporaryDirectory() as scratch:
    project("./runner", "environment='printf fixed'")
    for name in STORE:
        result = run("--check", "unit:"+name, "--after", BEFORE)
        assert result["order_sensitive"] == [0, 1], result
        assert [a["status"] for a in result["attempts"]] == ["observed", "pass", "fail"]*2
        assert result["attempts"][2]["order"] == [BEFORE, name]
    group = run("--check", "unit:"+STORE[0], "--check", "unit:"+STORE[1], "--after", BEFORE)
    assert group["order_sensitive"] == [0, 1] and group["comparison"] == "unresolved"
    assert group["attempts"][2]["order"] == [BEFORE, *STORE]
    assert group["attempts"][2]["outcomes"] == ["pass", "fail", "fail"]
    run("--check", "unit:missing", stop="selection or order mismatch")
    project("test ! -d .git && test -z \"$CANARY\" && ! touch /src/created && "
            "test ! -f /tmp/shared && touch /tmp/shared && test ! -f only-head",
            "environment='printf fixed'")
    assert run()["comparison"] == "new-failure-candidate"
    project("true", "environment='if test -f only-head; then echo B; else echo A; fi'", toolchain=True)
    assert run()["reasons"] == ["toolchain-or-lockfile-mismatch", "environment-mismatch"]
    project("python3 writer.py", "environment='printf fixed'")
    report = run("--checks")
    assert report["checks"]["attribution"] == "diagnostic"
    assert report["checks"]["base"]["event_id"] is None
    assert report["checks"]["pairs"][0]["outcome"] == "matching-failure-symptom"
    assert "sensitive" not in str(report["checks"])
    # Admission can also expire inside a gate wrapper. No manifest or
    # second launch can establish an outcome for the skipped check.
    project("exit 75", "environment='printf fixed'")
    for options in [(), ("--checks",)]:
        denied = run(*options, stop="not-admitted")
        assert [a["status"] for a in denied["attempts"]] == [
            "observed", "not-admitted", "skipped", "skipped"]
        assert denied["attempts"][1]["exit_code"] == 75
        assert denied["comparison"] == "unresolved"
    project("test ! -f only-head || exit 75", "environment='printf fixed'")
    denied = run(stop="not-admitted")
    assert [a["status"] for a in denied["attempts"]] == [
        "observed", "pass", "observed", "not-admitted"]
    assert denied["comparison"] == "unresolved"
    project("echo extra; python3 writer.py")
    run("--checks", stop="digest-mismatch")
    project("test -f /tmp/build/prepared", prep="touch prepared")
    assert [a["status"] for a in run()["attempts"]] == ["pass", "pass"]
    project("true", prep="exit 7")
    run(stop="preparation failed")
    project("true", "environment='true'")
    run(stop="environment probe failed")
    project("dd if=/dev/zero of=/tmp/a bs=1M count=5 && dd if=/dev/zero of=/tmp/b bs=1M count=5")
    assert [a["status"] for a in run()["attempts"]] == ["fail", "fail"]
    with tempfile.TemporaryFile(dir=scratch) as stream:
        project(f"python3 -c 'import os; os.fstat({stream.fileno()})'")
        assert [a["status"] for a in run(inherited=(stream.fileno(),))["attempts"]] == ["fail", "fail"]
    project("yes")
    capped = run(stop="output cap")
    assert capped["attempts"][0]["truncated"] and capped["attempts"][0]["observed_bytes"] <= 65536
    project("printf partial; sleep 8", "timeout='1s'")
    assert run(stop="launch timeout")["attempts"][0]["observed_bytes"] == 7
    project("sleep 1")
    assert run(stop="input drift", move=True)["attempts"][1]["status"] == "skipped"
    project("true", prep="printf preparing; setsid sleep 25 & wait", lock=True)
    stopped = run(stop="interrupted", interrupt=True)
    assert stopped["attempts"][0]["phase"] == "preparation"
    assert stopped["attempts"][0]["setup_bytes"] and stopped["attempts"][1]["status"] == "skipped"
