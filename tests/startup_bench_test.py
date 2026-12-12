"""Offline controls for the startup benchmark. No host Arc invocation."""

from contextlib import redirect_stderr
from io import StringIO
import json
import os
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

import startup_bench as bench


class Controls(unittest.TestCase):
    def test_hidden_duplicate(self):
        one = dict(direct_git=1, git={"status": 1, "for-each-repo": 1})
        four = dict(direct_git=1, git={"status": 4, "for-each-repo": 1})
        self.assertEqual(bench.guard(one, four, 3), "ok")
        four["git"]["status"] += 1
        self.assertEqual(bench.guard(one, four, 3), "descendant-change")
        four["direct_git"] += 1
        self.assertEqual(bench.guard(one, four, 3), "direct-change")

    def test_incomplete_traces(self):
        record = json.dumps(dict(schema="arc-perf/1", command="catchup", exit_code=0, outcome="exited",
                                 children=dict(git_by_site={"src/a.rs:1": 1},
                                               by_kind={"git status": {"runs": 1}}))).encode()
        start = json.dumps(dict(event="start", sid="a", argv=[]))
        for arcs, events in [([], []), ([record], []), ([record], [start]), ([record] * 2, [])]:
            with self.assertRaises(ValueError):
                bench.attribution(arcs, events, "catchup")

    def test_only_the_usage_refusal_is_unsupported(self):
        usage = b"error: unexpected argument '--startup' found"
        for code, out, err, expected in [
            (2, b"", usage, "unsupported"), (1, b"", usage, "command-failed"),
            (2, b"", b"other", "command-failed"), (16, b"{}", b"", "partial"),
            (0, b"{}", b"warning", "diagnostic"), (0, b"banner", b"", "partial"),
            (0, b'{"schema":"arc-startup/1","change_id":"a"}', b"", "partial"),
        ]:
            with patch.object(bench, "invoke", return_value=({"exit": code}, out, err, None)):
                row, _ = bench.sample("candidate", "startup", "a", SimpleNamespace(head="abc"))
                self.assertEqual(row["result"], expected)
                self.assertNotIn("action_ms", row)

    def test_action_requires_the_selected_checkout_and_authoritative_status(self):
        data = dict(schema="arc-startup/1", change_id="a", selection="checkout", safe_read="log", head="abc",
                    claim=None, checkout=dict(dirty=True, confirmed=True),
                    snapshot=dict(matches_head=True, head="abc"), brief=dict(version=1),
                    status=dict(action="declare_debt", approval_at_head=False, blockers=["no-valid-approval"]),
                    incomplete=False)
        for edits in ({}, {"change_id": "b"}, {"head": "def"}, {"safe_read": "take"}, {"incomplete": True},
                      {"status": {"action": "integrate"}}, {"extra": "x" * 8192}):
            out = json.dumps(data | edits).encode()
            with patch.object(bench, "invoke", return_value=({"exit": 0}, out, b"", 17)):
                row, _ = bench.sample("candidate", "startup", "a", SimpleNamespace(head="abc"))
                self.assertEqual(row.get("action_ms"), None if edits else 17)

    def test_no_banner_or_exit_clock_for_action(self):
        # The child waits for the reader before sending the rest of the document.
        with tempfile.TemporaryDirectory() as tmp, patch.object(bench, "TREE", Path(tmp)):
            os.mkfifo(Path(tmp, "ack"))

            def ready(buf):
                if buf == b'{"banner":{}':
                    Path(tmp, "ack").write_bytes(b"ok")
                return buf == b'{"banner":{}}'

            command = """import os
os.write(1, b'{"banner":{}')
with open("ack", "rb") as ack:
    ack.read()
os.write(1, b'}')
"""
            row, out, _, action = bench.invoke([sys.executable, "-I", "-c", command], {}, ready)
            self.assertEqual((row["exit"], out), (0, b'{"banner":{}}'))
            self.assertLess(row["first_byte_ms"], action)
            self.assertLess(action, row["wall_ms"])

    def test_alternation_and_unmatched_failure(self):
        seen = []

        def fake(side, *args, traced=False, **kwargs):
            if traced:
                return {"result": "ok"}, None
            seen.append(side)
            if len(seen) == 7:
                return {"result": "command-failed"}, None
            return {"result": "ok", "wall_ms": len(seen)}, None

        with (patch.object(bench, "sample", fake), patch.object(bench, "restore"),
              patch.object(bench, "emit") as emit):
            self.assertFalse(bench.run_cell("explicit", "a", SimpleNamespace(pairs=2, warmups=1)))
            self.assertEqual(seen, ["base", "candidate", "candidate", "base"] * 2)
            summary = emit.call_args.kwargs
            self.assertEqual(summary["valid_pairs"], 1)
            self.assertEqual(summary["metrics"]["base"]["wall_ms"]["median"], 5)
            self.assertEqual(summary["failures"], {"command-failed": 1})

    def test_unpaired_startup(self):
        def fake(side, *args, **kwargs):
            return {"result": "unsupported" if side == "base" else "ok"}, None

        with (patch.object(bench, "sample", fake), patch.object(bench, "restore"),
              patch.object(bench, "emit") as emit):
            self.assertTrue(bench.run_cell("startup", "a", SimpleNamespace(pairs=1, warmups=0)))
            self.assertEqual(emit.call_args.kwargs["result"], "unpaired")
            self.assertEqual(emit.call_args.kwargs["valid_pairs"], 0)

    def test_trace_failure_cannot_yield_a_time(self):
        def fake(*args, **kwargs):
            self.assertTrue(kwargs["traced"])
            return {"result": "invalid-trace"}, None

        with (patch.object(bench, "sample", fake), patch.object(bench, "restore"),
              patch.object(bench, "emit") as emit):
            self.assertFalse(bench.run_cell("explicit", "a", SimpleNamespace(pairs=2, warmups=1)))
            self.assertEqual(emit.call_args.kwargs["valid_pairs"], 0)

    def test_repository_and_rerun_refusal(self):
        with tempfile.TemporaryDirectory() as tmp:
            dest = Path(tmp, "results")
            dest.write_text("prior")
            alias = Path(tmp, "link")
            alias.symlink_to(Path(__file__).resolve().parent)
            for output in (dest, alias / "metrics"):
                args = ["bench", "--base", "/unused", "--scratch", tmp, "--output", str(output)]
                with (patch.object(sys, "argv", args), redirect_stderr(StringIO()),
                      self.assertRaises(SystemExit) as result):
                    bench.main()
                self.assertEqual(result.exception.code, 2)
            self.assertEqual(dest.read_text(), "prior")


if __name__ == "__main__":
    unittest.main()
