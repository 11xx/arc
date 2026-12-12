#!/usr/bin/env python3
"""Paired, offline Arc startup measurements. See tests/README.md."""

import argparse
from collections import Counter
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import re
import selectors
import shutil
import signal
import statistics
import subprocess
import sys
import tempfile
import time

HOME = Path("/work/home")
REPO = HOME / "repo"
TREE = HOME / "w0"
SEED = Path("/work/seed")
TRACE = Path("/work/git.jsonl")
SESSION = "019f0000-0000-7000-8000-000000000010"
SIDES = ("base", "candidate")
COMMANDS = {
    "env": ["env"],
    "text": ["catchup"],
    "text0": ["catchup", "--sessions", "0"],
    "json": ["catchup", "--json"],
    "json0": ["catchup", "--json", "--sessions", "0"],
    "explicit": ["resume", "open-0", "--json"],
    "inferred": ["resume", "--json"],
    "startup": ["resume", "--startup", "--json"],
    "backlog": ["workspace", "backlog", "--json"],
    "report": ["workspace", "report", "--json"],
}
CHAINS = {"chain": ("env", "text", "inferred"),
          "chain0": ("env", "json0", "explicit")}
CLOCK = time.perf_counter_ns


def ms(start):
    return (CLOCK() - start) / 1e6


def emit(kind, **fields):
    print(json.dumps(dict(kind=kind, **fields), allow_nan=False), flush=True)


def digest(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def setup(*args, cwd=REPO):
    return subprocess.run(args, cwd=cwd, input=b"Inspect the fixture.\n",
                          capture_output=True, check=True, timeout=120).stdout.decode()


def prepare(opts):
    for key in ("HOME", "TMPDIR", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME",
                "XDG_STATE_HOME", "XDG_RUNTIME_DIR"):
        Path(os.environ[key]).mkdir(exist_ok=True)
    REPO.mkdir()
    setup("git", "config", "--global", "user.name", "Benchmark Author")
    setup("git", "config", "--global", "user.email", "benchmark@arc.local")
    setup("git", "config", "--global", "gc.auto", "0")
    setup("git", "init", "-q", "--template=", "-b", "master")
    setup("git", "commit", "-q", "--allow-empty", "-m", "seed")
    for i in range(opts.changes - opts.worktrees):
        slug = f"history-{i}"
        setup("/base", "begin", slug, "--no-worktree")
        setup("/base", "close", slug, "--abandoned")
        setup("git", "switch", "-q", "master")
    for i in range(opts.worktrees):
        tree = HOME / f"w{i}"
        slug = f"open-{i}"
        opened = setup("/base", "begin", slug, "--worktree", tree)
        if not opts.controls:
            setup("/base", "brief", slug, "--body", "Inspect the sample change.")
        (tree / "file").write_text(f"{i}\n")
        setup("git", "add", "file", cwd=tree)
        setup("git", "commit", "-q", "-m", "test: prepare sample", cwd=tree)
        setup("/base", "snapshot", slug, cwd=tree)
        if i == 0:
            subject = re.search(r"^change: (open-0-[a-z0-9]+)$", opened, re.M)[1]
    opts.head = setup("git", "rev-parse", "HEAD", cwd=TREE).strip()
    (TREE / "dirty").touch()
    for i in range(opts.todos):
        setup("/base", "journal", "todo", f"item-{i}", "--body-file", "-")
    for i in range(1, opts.projects):
        project = HOME / f"project-{i}"
        project.mkdir()
        setup("git", "init", "-q", "--template=", "-b", "master", cwd=project)
        setup("git", "commit", "-q", "--allow-empty", "-m", "seed", cwd=project)
        setup("/base", "journal", "todo", "pending", "--body-file", "-", cwd=project)
    if opts.intake_ms is not None:
        config = HOME / ".local/ai/arc/config.toml"
        script = f"""sleep {opts.intake_ms / 1000}; echo '{{"total":7}}'"""
        config.write_text('[intake.sample]\nargv = ["sh", "-c", ' + json.dumps(script) + ']\n')
    if opts.recordings:
        records = HOME / ".claude/projects/-fixture"
        records.mkdir(parents=True)
        (HOME / "other").mkdir()
        for i in range(opts.recordings):
            session = f"11111111-2222-3333-4444-{i:012}"
            entry = dict(type="user", sessionId=session, timestamp="2026-01-01T00:00:00Z",
                         cwd=str(REPO if i < opts.relevant else HOME / "other"),
                         message=dict(role="user", content="work"))
            (records / f"{session}.jsonl").write_text(json.dumps(entry) + "\n")
    HOME.rename(SEED)
    return subject


def restore():
    if HOME.exists():
        shutil.rmtree(HOME)
    shutil.copytree(SEED, HOME, symlinks=True)


def guard(one, other, added=0):
    names = Counter(one["git"])
    names["status"] += added
    if one["direct_git"] != other["direct_git"]:
        return "direct-change"
    return "ok" if names == Counter(other["git"]) else "descendant-change"


def attribution(lines, events, command):
    records = [json.loads(line) for line in lines if b'"arc-perf/1"' in line]
    if len(records) != 1:
        raise ValueError("missing or duplicate Arc trace")
    record, = records
    if (record["schema"] != "arc-perf/1" or record["exit_code"] != 0
            or record["outcome"] != "exited" or record["command"] != command):
        raise ValueError("wrong Arc trace")
    children = record["children"]
    sites = children["git_by_site"]
    direct = sum(sites.values())
    if direct != sum(v["runs"] for k, v in children["by_kind"].items()
                     if k == "git" or k.startswith("git ")):
        raise ValueError("inconsistent direct counts")
    seen = {k: Counter() for k in ("start", "cmd_name", "exit")}
    names, ranges = Counter(), set()
    for line in events:
        e = json.loads(line)
        event = e["event"]
        if event in seen:
            seen[event][e["sid"]] += 1
        if event == "cmd_name":
            names[e["name"]] += 1
        if event == "start":
            ranges.update(arg for arg in e["argv"] if re.fullmatch(r"[0-9a-f]{40,64}\.{2,3}[0-9a-f]{40,64}", arg))
    if ((not direct and command != "env") or names.total() < direct
            or any(v != seen["start"] for v in seen.values())
            or any(n != 1 for n in seen["start"].values())):
        raise ValueError("incomplete Git trace")
    return dict(build=record["build"], direct_git=direct, git=names, sites=sites,
                direct_children=children["runs"], unique_argv_ranges=len(ranges),
                counts=record["counts"], ledger=record["ledger"], phases=record["phases"])


def classify(name, code, out, err, subject, opts):
    """Reject incomplete reads even if both copies return the same prefix."""
    if code == 2 and name == "startup" and b"unexpected argument '--startup'" in err and not out:
        return "unsupported"
    if code:
        return "partial" if code == 16 else "command-failed"
    if err:
        return "diagnostic"
    text = out.decode()
    if name == "env":
        valid = f"export ARC_HARNESS='codex' ARC_SESSION='{SESSION}'" in text and "unset ARC_MODEL" in text
    elif name in ("text", "text0"):
        valid = (subject in text and "→ lead" in text and "pending transition (" in text
                 and (opts.intake_ms is None or "intake: sample: 7 open items" in text))
    else:
        data = json.loads(text)
        if name in ("json", "json0"):
            j = data["journal"]
            valid = (any(r["change_id"] == subject and r["next_actor"] == "lead"
                         for r in data["ledger"]["needs-review"])
                     and not data["session_discovery_errors"] and not data["filed_error"]
                     and not j["project_journal_error"] and not j["global_memory_error"]
                     and (opts.intake_ms is None or data["intake"][0]["open"] == 7))
        elif name in ("report", "backlog"):
            c = data["collection"]
            valid = c["failed"] == 0 and c["selected"] == opts.projects and subject in text
        elif name == "startup":
            valid = valid_startup(data, subject, opts.head) and len(out) <= 8192
        else:
            s = data["status"]
            valid = (s["change_id"] == subject and s["state"] == "open"
                     and s["current_head"] == opts.head and s["worktree_dirty"] is True
                     and s["head_matches_latest_patchset"] is True
                     and s["claim"] is None and s["next_action"] == "declare_debt"
                     and s["blockers"] == ["no-valid-approval"] and s["ready_to_integrate"] is False)
    return "ok" if valid else "partial"


def valid_startup(data, subject, head):
    return (data["schema"] == "arc-startup/1" and data["change_id"] == subject
            and data["selection"] == "checkout" and data["safe_read"] == "log"
            and data["head"] == head and data["snapshot"]["head"] == head
            and data["claim"] is None and data["checkout"]["confirmed"] is True
            and data["checkout"]["dirty"] is True and data["snapshot"]["matches_head"] is True
            and data["brief"]["version"] == 1 and data["status"]["action"] == "declare_debt"
            and data["status"]["blockers"] == ["no-valid-approval"]
            and data["status"]["approval_at_head"] is False and data["incomplete"] is False)


def normalized(name, out):
    if name == "env":
        return re.sub(rb"^# arc build: .*\n", b"", out, count=1)
    if name in ("text", "text0"):
        out = re.sub(rb"(-todo\.md) \(\d+[smhd] old\)", rb"\1 (age)", out)
        return re.sub(rb"(?m)^(worktree root: .*, )\S+ free$", rb"\1<free> free", out)
    value = json.loads(out)
    if name in ("report", "backlog"):
        for key in ("started_at", "finished_at"):
            value["observation"].pop(key)
    if name in ("json", "json0"):
        for item in value["journal"]["open"]:
            if isinstance(item["age_seconds"], int):
                item["age_seconds"] = "age"
        value["worktrees"]["measurement"]["filesystem"].pop("free_bytes")
    return value


def timeout(*_):
    raise TimeoutError


def invoke(args, env, action_ready):
    """Drain both pipes, then read Linux accounting before reaping the zombie."""
    buffers = [bytearray(), bytearray()]
    first = action = None
    start = CLOCK()
    with subprocess.Popen(args, env=env, cwd=TREE, stdin=subprocess.DEVNULL, start_new_session=True,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child, \
            selectors.DefaultSelector() as sel:
        signal.alarm(120)
        try:
            sel.register(child.stdout, selectors.EVENT_READ, 0)
            sel.register(child.stderr, selectors.EVENT_READ, 1)
            while sel.get_map():
                for key, _ in sel.select():
                    chunk = os.read(key.fd, 65536)
                    if not chunk:
                        sel.unregister(key.fd)
                    elif key.data == 0 and first is None:
                        first = ms(start)
                    buffers[key.data].extend(chunk)
                    if (action_ready and action is None and key.data == 0
                            and chunk.rstrip().endswith(b"}") and action_ready(buffers[0])):
                        action = ms(start)
            os.waitid(os.P_PID, child.pid, os.WEXITED | os.WNOWAIT)
            elapsed = ms(start)
            io = dict(line.split(": ") for line in Path(f"/proc/{child.pid}/io").read_text().splitlines())
            _, status, usage = os.wait4(child.pid, 0)
            child.returncode = os.waitstatus_to_exitcode(status)
        except TimeoutError:
            os.killpg(child.pid, signal.SIGKILL)
            raise
        finally:
            signal.alarm(0)
    out, err = map(bytes, buffers)
    metrics = dict(wall_ms=elapsed, first_byte_ms=first, cpu_ms=1000 * (usage.ru_utime + usage.ru_stime),
                   peak_kib=usage.ru_maxrss, rchar=int(io["rchar"]), read_bytes=int(io["read_bytes"]),
                   stdout_bytes=len(out), stderr_bytes=len(err), exit=child.returncode)
    return metrics, out, err, action


def sample(side, name, subject, opts, *, reference=None, traced=False, inject=False, bootstrapped=False):
    env = os.environ.copy()
    if traced:
        TRACE.unlink(missing_ok=True)
        env.update(ARC_TRACE="1", GIT_TRACE2_EVENT=str(TRACE))
    if inject:
        env["PATH"] = "/work/bin:/usr/bin"
    # Only the two validated synthetic exports are propagated. Never eval a response.
    if bootstrapped:
        env.update(ARC_HARNESS="codex", ARC_SESSION=SESSION)
    args = COMMANDS[name]

    def action_ready(buf):
        try:
            return (classify(name, 0, buf, b"", subject, opts) == "ok"
                    and (reference is None or normalized(name, buf) == reference[0]))
        except (ValueError, KeyError, IndexError, TypeError):
            return False

    actionable = name in ("explicit", "inferred", "startup")
    start = CLOCK()
    try:
        row, out, err, action = invoke(["/" + side, *args], env, action_ready if actionable else None)
    except TimeoutError:
        return {"result": "timeout"}, None
    if traced:
        lines = err.splitlines(keepends=True)
        err = b"".join(line for line in lines if b'"arc-perf/1"' not in line)
    try:
        row["result"] = classify(name, row["exit"], out, err, subject, opts)
        if row["result"] != "ok":
            return ({"result": row["result"], "exit": row["exit"]} if traced else row), None
        answer = normalized(name, out), err
        if reference is not None and reference != answer:
            row["result"] = "mismatch"
            return row, None
        row["usable_ms"] = ms(start)
        if actionable:
            row["action_ms"] = action if action is not None else row["usable_ms"]
    except (ValueError, KeyError, IndexError, TypeError):
        row["result"] = "partial"
        return row, None
    if traced:
        command = " ".join(args[:2]) if args[0] == "workspace" else args[0]
        try:
            with TRACE.open("rb") if TRACE.exists() else open(os.devnull, "rb") as events:
                trace = attribution(lines, events, command)
            if name in ("text", "json") and opts.recordings:
                counts = trace["counts"]
                if (counts["session_candidates"], counts.get("session_rows", 0)) != (
                        opts.recordings, opts.relevant):
                    raise ValueError("wrong discovery scope")
        except (ValueError, KeyError, TypeError):
            return {"result": "invalid-trace"}, None
        return {"result": "ok", **trace}, answer
    return row, answer


def summarize(rows):
    summary = {}
    for key in ("wall_ms", "first_byte_ms", "usable_ms", "action_ms", "cpu_ms",
                "peak_kib", "rchar", "read_bytes", "stdout_bytes", "stderr_bytes"):
        xs = sorted(row[key] for row in rows if row.get(key) is not None)
        if xs:
            summary[key] = dict(median=statistics.median(xs), p95=xs[math.ceil(.95 * len(xs)) - 1],
                                maximum=xs[-1])
    return summary


def run_cell(name, subject, opts):
    steps = CHAINS.get(name, (name,))
    references, supported = {}, []
    failed = False
    for side in SIDES:
        restore()
        for step in steps:
            row, answer = sample(side, step, subject, opts, reference=references.get(step), traced=True,
                                 bootstrapped=name in CHAINS and step != "env")
            emit("trace", side=side, cell=name, step=step, **row)
            if row["result"] != "ok":
                failed |= row["result"] != "unsupported"
                break
            references[step] = answer
        else:
            supported.append(side)
    if not failed and supported == ["base"]:
        emit("summary", cell=name, result="lost-support", valid_pairs=0)
        return False
    if failed or not supported:
        emit("summary", cell=name, result="invalid-reference" if failed else "unsupported", valid_pairs=0)
        return not failed

    valid = {side: [] for side in supported}
    failures = Counter()
    for pair in range(-opts.warmups - 1, opts.pairs):
        phase = "first" if pair < -opts.warmups else "warmup" if pair < 0 else "measurement"
        paired = {}
        for side in (supported[::-1] if pair % 2 else supported):
            start = CLOCK()
            restore()
            restore_ms = ms(start)
            start = CLOCK()
            parts = {}
            for step in steps:
                step_start = ms(start)
                row, _ = sample(side, step, subject, opts, reference=references[step],
                                bootstrapped=name in CHAINS and step != "env")
                parts[step] = row
                if row["result"] != "ok":
                    failures[row["result"]] += 1
                    break
            if len(steps) > 1:
                elapsed = ms(start)
                row = dict(result=row["result"], steps=parts, wall_ms=elapsed)
                if row["result"] == "ok":
                    row.update(usable_ms=elapsed, action_ms=step_start + parts[steps[-1]]["action_ms"],
                               first_byte_ms=parts[steps[0]]["first_byte_ms"],
                               peak_kib=max(v["peak_kib"] for v in parts.values()))
                    for key in ("cpu_ms", "stdout_bytes", "stderr_bytes", "rchar", "read_bytes"):
                        row[key] = sum(v[key] for v in parts.values())
            emit("sample", side=side, cell=name, pair=pair, phase=phase, restore_ms=restore_ms,
                 load=os.getloadavg(), **row)
            if row["result"] == "ok":
                paired[side] = row
        if pair >= 0 and len(paired) == len(supported):
            for side, row in paired.items():
                valid[side].append(row)
    complete = len(supported) == 2
    emit("summary", cell=name, failures=failures, result="failed" if failures else
         "ok" if complete else "unpaired", valid_pairs=len(valid["base"]) if complete else 0,
         metrics={side: summarize(rows) for side, rows in valid.items()})
    return not failures


def controls(opts):
    """Repeat one checkout inside a single Git batch, hiding its extra answer."""
    wrapper = Path("/work/bin/git")
    wrapper.parent.mkdir()
    wrapper.write_text("""#!/bin/bash
set -o pipefail
case " $* " in
  *" for-each-repo --config=arc.listing-worktree "*)
    /usr/bin/git -c arc.listing-worktree=/work/home/w0 "$@" | awk '/^# branch.oid / {n++} n>1'
    ;;
  *) exec /usr/bin/git "$@";;
esac
""")
    wrapper.chmod(0o700)
    before = {}
    # Match the no-brief open-change fixture. Brief drift has separate Git work.
    for count in (1, 4):
        opts.changes = opts.worktrees = count
        subject = prepare(opts)
        for side in (("base",) if opts.matched else SIDES):
            if not check_batches(side, subject, opts, count, before):
                return False
        shutil.rmtree(SEED)
        shutil.rmtree(HOME)
    return True


def check_batches(side, subject, opts, count, before):
    for name in ("text", "json"):
        restore()
        clean, answer = sample(side, name, subject, opts, traced=True)
        restore()
        hidden, _ = sample(side, name, subject, opts, traced=True, reference=answer, inject=True)
        if clean["result"] != "ok" or hidden["result"] != "ok":
            emit("control", side=side, result="invalid-reference", clean=clean, hidden=hidden)
            return False
        duplicate = guard(clean, hidden)
        scale = guard(before[side, name], clean, 3) if count == 4 else None
        emit("control", side=side, cell=name, worktrees=count, duplicate=duplicate, scale=scale,
             clean=clean, hidden=hidden)
        if (clean["git"]["status"] != count or duplicate != "descendant-change" or guard(clean, hidden, 1) != "ok"
                or scale not in (None, "ok")):
            return False
        before[side, name] = clean
    return True


def measure():
    signal.signal(signal.SIGALRM, timeout)
    opts = argparse.Namespace(**json.load(sys.stdin))
    emit("run", options=vars(opts), load=os.getloadavg(), cores=os.cpu_count(),
         kernel=platform.release(), python=platform.python_version(),
         git=setup("git", "--version", cwd="/work").strip(),
         sha256={side: digest(Path("/") / side) for side in SIDES},
         unsupported=["settled-rss", "watch", "concurrent-entrants", "journal-only",
                      "independent-journal-events", "group-selection", "host-delivery",
                      "installation", "restart", "cold-disk", "ranges-on-stdin"])
    try:
        ok = run(opts)
    except (subprocess.SubprocessError, OSError) as error:
        emit("failure", cause=type(error).__name__, exit=getattr(error, "returncode", None))
        ok = False
    emit("end", result="ok" if ok else "failed", load=os.getloadavg())
    return 0 if ok else 1


def run(opts):
    if opts.controls:
        return controls(opts)
    start = CLOCK()
    subject = prepare(opts)
    emit("preparation", wall_ms=ms(start), head=opts.head,
         subject_hash=hashlib.sha256(subject.encode()).hexdigest())
    ok = True
    for name in opts.cells:
        ok &= run_cell(name, subject, opts)
    return ok


def outside_git(path):
    path = path.resolve()
    if any((p / ".git").exists() or (p / "HEAD").is_file() and (p / "objects").is_dir()
           for p in (path, *path.parents)):
        raise ValueError("scratch and results must be outside repositories")
    return path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base", type=Path, required=True)
    parser.add_argument("--candidate", type=Path, help="default: an independent copy of the base")
    parser.add_argument("--scratch", required=True, type=Path)
    parser.add_argument("--output", type=Path, required=True, help="new JSONL file outside Git")
    parser.add_argument("--cells", nargs="+", choices=[*COMMANDS, *CHAINS],
                        default=["chain", "chain0", "explicit", "inferred", "startup"])
    parser.add_argument("--controls", action="store_true")
    parser.add_argument("--sandbox", action="store_true")
    parser.add_argument("--load", choices=["idle", "contended", "uncertain"], default="uncertain")
    for flag, default in (("pairs", 30), ("warmups", 5), ("worktrees", 1), ("changes", None),
                          ("recordings", 0), ("relevant", 0), ("projects", 1), ("todos", 1),
                          ("intake-ms", None)):
        parser.add_argument("--" + flag, type=int, default=default)
    opts = parser.parse_args()
    base, candidate, scratch, output = (vars(opts).pop(k) for k in ("base", "candidate", "scratch", "output"))
    opts.changes = opts.worktrees if opts.changes is None else opts.changes
    if (min(opts.pairs, opts.worktrees, opts.projects, opts.todos) < 1 or opts.warmups < 0
            or opts.changes < opts.worktrees or not 0 <= opts.relevant <= opts.recordings
            or (opts.intake_ms or 0) < 0 or len(set(opts.cells)) != len(opts.cells)):
        parser.error("invalid scale or repeated cell")
    opts.primary = opts.pairs >= 30 and opts.warmups >= 5 and not opts.controls
    opts.matched = candidate is None
    os.umask(0o077)
    try:
        scratch = outside_git(scratch)
        output = outside_git(output)
    except ValueError as e:
        parser.error(str(e))
    scratch.mkdir(parents=True, exist_ok=True)
    if output.exists():
        parser.error("output already exists; reruns require a new destination")
    with output.open("x") as result, tempfile.TemporaryDirectory(dir=scratch) as tmp:
        root = Path(tmp)
        (root / "work").mkdir()
        cmd = ["/usr/bin/bwrap", "--unshare-all", "--die-with-parent", "--clearenv",
               "--ro-bind", "/usr", "/usr", "--symlink", "usr/bin", "/bin",
               "--symlink", "usr/lib", "/lib", "--symlink", "usr/lib", "/lib64",
               "--proc", "/proc", "--dev", "/dev", "--bind", root / "work", "/work",
               "--ro-bind", Path(__file__).resolve(), "/driver.py", "--chdir", "/work"]
        for side, binary in zip(SIDES, (base, candidate or root / "base")):
            shutil.copyfile(binary, root / side)
            (root / side).chmod(0o500)
            cmd.extend(["--ro-bind", root / side, "/" + side])
        env = dict(HOME=HOME, TMPDIR=HOME / "tmp", PATH="/usr/bin", LANG="C.UTF-8",
                   ARC_ACTOR="bench", CODEX_THREAD_ID=SESSION, GIT_CONFIG_GLOBAL=HOME / ".gitconfig",
                   GIT_CONFIG_NOSYSTEM="1", GIT_CEILING_DIRECTORIES=HOME, GIT_TERMINAL_PROMPT="0",
                   GIT_AUTHOR_DATE="2026-01-01T00:00:00Z", GIT_COMMITTER_DATE="2026-01-01T00:00:00Z")
        for key in ("CONFIG_HOME", "DATA_HOME", "CACHE_HOME", "STATE_HOME", "RUNTIME_DIR"):
            env["XDG_" + key] = HOME / key
        if opts.sandbox:
            env["ARC_SANDBOX"] = HOME
        for key, value in env.items():
            cmd.extend(["--setenv", key, value])
        cmd.extend(["/usr/bin/python3", "-I", "-c",
                    'import runpy; raise SystemExit(runpy.run_path("/driver.py")["measure"]())'])
        return subprocess.run(cmd, env={}, input=json.dumps(vars(opts)).encode(), stdout=result).returncode


if __name__ == "__main__":
    sys.exit(main())
