//! `catchup` reads what it renders once: each journal's event log is read
//! and parsed once, each open change's status report is built once, and the
//! Git processes it runs do not grow with the number of changes. Counts come from the file `ARC_TEST_LEDGER_READS`
//! names, which arc writes as it exits.

use super::common::*;
use serde_json::Value;

/// A ledger of `count` integrated changes, each with an owed `nothing-read`
/// debt whose patchset touched its own file, its worktree removed and its
/// branch kept, and a journal item filed for each, beside two open changes
/// with a snapshotted worktree each.
fn ledger(count: usize) -> Repo {
    let repo = Repo::new();
    for index in 0..2 {
        change_with_patchset(&repo, &format!("open-{index}"));
    }
    for index in 0..count {
        let slug = format!("owed-{index}");
        change_with_patchset(&repo, &slug);
        repo.arc(&repo.root)
            .args([
                "debt",
                &slug,
                "--reason",
                "no reviewer reachable",
                "--kind",
                "nothing-read",
            ])
            .assert()
            .success();
        repo.arc(&repo.root)
            .args(["integrate", &slug])
            .assert()
            .success();
        let worktree = repo.home.join(".worktrees").join(format!("repo-{slug}"));
        git(
            &repo.root,
            &["worktree", "remove", worktree.to_str().unwrap()],
        );
        repo.arc(&repo.root)
            .args(["journal", "todo", &format!("follow-up-{index}")])
            .write_stdin(format!("Follow up on change {index}.\n"))
            .args(["--body-file", "-"])
            .assert()
            .success();
    }
    repo
}

/// Run `arc catchup` with `args` and return its read counts and output.
pub(crate) fn counted(repo: &Repo, args: &[&str]) -> (Value, String) {
    let counts = repo.home.join("catchup-reads.json");
    let output = stdout(
        repo.arc(&repo.root)
            .env("ARC_TEST_LEDGER_READS", &counts)
            .arg("catchup")
            .args(args),
    );
    let counts: Value = serde_json::from_slice(&fs::read(&counts).unwrap()).unwrap();
    (counts, output)
}

/// Claim: `catchup`, in text and JSON, reads and parses the project
/// journal's event log once however many sections consult it. Rejects
/// orientation, the filed report and recent sessions each projecting the
/// journal again.
#[test]
fn catchup_projects_the_journal_once() {
    let repo = ledger(3);
    for args in [&[][..], &["--json"][..]] {
        let (counts, output) = counted(&repo, args);
        assert_eq!(
            counts["most_projections_per_journal"], 1,
            "catchup {args:?}: {counts}"
        );
        assert!(output.contains("follow-up-2"), "{output}");
    }
}

/// Claim: the Git processes `catchup` runs, in text and JSON, are the same
/// for a ledger of three owed debts and open changes as for one of six.
/// Rejects a Git process per change, such as a diff per debt to find the
/// paths it touched. Both output modes read the same pair of fixture ledgers
/// in separate processes.
#[test]
fn catchup_git_processes_do_not_grow_with_the_ledger() {
    let (small_repo, large_repo) = (ledger(3), ledger(6));
    for args in [&[][..], &["--json"][..]] {
        let processes = |repo: &Repo| {
            let (counts, output) = counted(repo, args);
            if args.is_empty() {
                assert!(output.contains("owed-0.txt"), "{output}");
            }
            counts["git_processes"].as_u64().unwrap()
        };
        let (small, large) = (processes(&small_repo), processes(&large_repo));
        assert_eq!(
            small, large,
            "catchup {args:?}: {small} Git processes for 3 changes, {large} for 6"
        );
    }
}

/// Claim: `catchup`, in text and JSON, builds one status report per open
/// change. Rejects the text view building a listed change's report again to
/// print its review subject.
#[test]
fn catchup_builds_each_open_change_status_once() {
    let repo = ledger(3);
    for args in [&[][..], &["--json"][..]] {
        let (counts, output) = counted(&repo, args);
        assert_eq!(counts["status_reports"], 2, "catchup {args:?}: {counts}");
        assert!(output.contains("open-1"), "{output}");
    }
}

/// Claim: every owed debt over the same commit range names that range's
/// touched paths in `catchup`, both in the debt summary and beneath an open
/// change touching them. Rejects the first debt taking the range's paths and
/// leaving the next with its surfaces unknown and unmatched.
#[test]
fn catchup_names_the_surfaces_of_every_debt_over_one_range() {
    let repo = Repo::new();
    let (_, first, head) = change_with_patchset(&repo, "first");
    stdout(repo.arc(&repo.root).args(["begin", "second"]));
    let second = repo.home.join(".worktrees/repo-second");
    git(&second, &["reset", "--hard", &head]);
    stdout(repo.arc(&second).args(["snapshot", "second"]));
    git(&repo.root, &["merge", "--ff-only", &head]);
    for (slug, worktree) in [("first", &first), ("second", &second)] {
        repo.arc(&repo.root)
            .args([
                "debt",
                slug,
                "--reason",
                "no reviewer reachable",
                "--kind",
                "nothing-read",
            ])
            .assert()
            .success();
        repo.arc(worktree)
            .args(["close", slug, "--assert-integrated", &head])
            .assert()
            .success();
    }
    stdout(repo.arc(&repo.root).args(["begin", "touching"]));
    let touching = repo.home.join(".worktrees/repo-touching");
    repo.commit(&touching, "first.txt", "edited\n", "test: edit first");
    stdout(repo.arc(&touching).args(["snapshot", "touching"]));

    let output = stdout(repo.arc(&repo.root).arg("catchup"));
    let summary = output
        .lines()
        .find(|line| line.starts_with("debt-owed (2):"))
        .unwrap_or_else(|| panic!("no debt summary: {output}"));
    assert!(summary.contains("surfaces (1): first.txt;"), "{summary}");
    assert!(!summary.contains("unknown for"), "{summary}");
    for slug in ["first", "second"] {
        let line = output
            .lines()
            .find(|line| line.starts_with(&format!("    debt {slug}-")))
            .unwrap_or_else(|| panic!("{slug} not beneath touching: {output}"));
        assert!(line.contains("surfaces: first.txt;"), "{line}");
    }
}

/// Claim: `catchup`, in text and JSON, reduces each change at most once
/// however many changes the ledger holds. Rejects the journal queue's
/// inventory reducing every change again beside the ledger sections'
/// shared states.
#[test]
fn catchup_reduces_each_change_once_however_many_changes() {
    let repo = ledger(1);
    for extra in [0, 3] {
        for index in 0..extra {
            begin_without_checkout(&repo, &format!("more-{index}"), &[]);
        }
        let held = super::landing_reads::changes_held(&repo);
        for args in [&["catchup"][..], &["catchup", "--json"][..]] {
            let (record, _, code) = super::landing_reads::traced(&repo, &repo.root, args);
            assert_eq!(code, Some(0), "arc {args:?}: {record}");
            let reduced = record["counts"]["changes_reduced"].as_u64().unwrap();
            assert!(
                reduced <= held,
                "arc {args:?} reduced {reduced} changes of {held}: {record}"
            );
        }
    }
}

/// The change event files the ledger holds.
fn change_events_held(repo: &Repo) -> u64 {
    fs::read_dir(repo.root.join(".git/arc/changes"))
        .unwrap()
        .map(|change| {
            fs::read_dir(change.unwrap().path().join("events"))
                .map(|events| events.count() as u64)
                .unwrap_or(0)
        })
        .sum()
}

/// Claim: `catchup`, in text and JSON, types each change event at most once
/// however many changes the ledger holds: recent sessions take each change's
/// writers from the read that reduced it. The writers still rank: the
/// ledger's session is listed. Rejects recent sessions decoding every
/// change's events again after the ledger sections reduced them.
#[test]
fn catchup_types_each_change_event_once_however_many_changes() {
    let repo = ledger(1);
    for extra in [0, 3] {
        for index in 0..extra {
            begin_without_checkout(&repo, &format!("more-{index}"), &[]);
        }
        let held = change_events_held(&repo);
        for args in [&["catchup"][..], &["catchup", "--json"][..]] {
            let (record, _, code) = super::landing_reads::traced(&repo, &repo.root, args);
            assert_eq!(code, Some(0), "arc {args:?}: {record}");
            let typed = record["ledger"]["change"]["typed"].as_u64().unwrap();
            assert!(
                typed <= held,
                "arc {args:?} typed {typed} change events of {held}: {record}"
            );
        }
        let output = stdout(repo.arc(&repo.root).args(["catchup", "--json"]));
        let catchup: Value = serde_json::from_str(&output).unwrap();
        assert!(
            catchup["recent_sessions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["harness"] == "test" && row["session"] == "session-a"),
            "{}",
            catchup["recent_sessions"]
        );
    }
}

/// Write a Claude and a Codex recording of session `index`, each made in the
/// repository's checkout.
fn record_sessions(repo: &Repo, index: usize) {
    let claude = repo.home.join(".claude/projects/-fixture");
    fs::create_dir_all(&claude).unwrap();
    let id = format!("11111111-2222-3333-4444-{index:012}");
    let row = serde_json::json!({"type":"user", "sessionId":id, "cwd":repo.root, "timestamp":"2026-01-01T00:00:00Z", "message":{"role":"user", "content":"work"}});
    fs::write(claude.join(format!("{id}.jsonl")), format!("{row}\n")).unwrap();
    let codex = repo.home.join(".codex/sessions/2026/01/01");
    fs::create_dir_all(&codex).unwrap();
    let id = format!("019f0000-0000-7000-8000-{index:012}");
    let meta = serde_json::json!({"type":"session_meta", "timestamp":"2026-01-01T00:00:00Z", "payload":{"id":id, "cwd":repo.root}});
    fs::write(
        codex.join(format!("rollout-2026-01-01T00-00-00-{id}.jsonl")),
        format!("{meta}\n"),
    )
    .unwrap();
}

/// Claim: `catchup`, in text and JSON, builds one project scope and one set
/// of tapes backends for session discovery, however many backends hold
/// recordings and however many recordings they hold. Rejects each backend's
/// listing building its own scope, with the Git processes that resolve it,
/// and its own backend set.
#[test]
fn catchup_discovers_sessions_through_one_scope_and_backend_set() {
    let repo = Repo::new();
    for recorded in [1, 3] {
        for index in 0..recorded {
            record_sessions(&repo, index);
        }
        for args in [&[][..], &["--json"][..]] {
            let counts = repo.home.join("catchup-reads.json");
            let output = stdout(
                repo.arc(&repo.root)
                    .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
                    .env("CODEX_HOME", repo.home.join(".codex"))
                    .env("ARC_TEST_LEDGER_READS", &counts)
                    .arg("catchup")
                    .args(args),
            );
            let counts: Value = serde_json::from_slice(&fs::read(&counts).unwrap()).unwrap();
            for harness in ["claude", "codex"] {
                assert!(output.contains(harness), "catchup {args:?}: {output}");
            }
            assert_eq!(
                (
                    &counts["tapes"]["discovery_scopes"],
                    &counts["tapes"]["discovery_backend_sets"]
                ),
                (&Value::from(1), &Value::from(1)),
                "catchup {args:?} with {recorded} recordings per harness: {counts}"
            );
        }
    }
}

/// Claim: the `ARC_TRACE` record of `catchup` counts the recordings session
/// discovery's backends scanned apart from the project's rows they kept, and
/// times each backend's listing. Rejects a record that counts a recording
/// made outside the project as kept, or leaves listing time unattributed.
#[test]
fn catchup_trace_separates_scanned_recordings_from_kept_rows() {
    let repo = Repo::new();
    for index in 0..2 {
        record_sessions(&repo, index);
    }
    let elsewhere = repo.home.join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    let id = "99999999-2222-3333-4444-555555555555";
    let row = serde_json::json!({"type":"user", "sessionId":id, "cwd":elsewhere, "timestamp":"2026-01-01T00:00:00Z", "message":{"role":"user", "content":"other"}});
    fs::write(
        repo.home
            .join(format!(".claude/projects/-fixture/{id}.jsonl")),
        format!("{row}\n"),
    )
    .unwrap();
    let output = repo
        .arc(&repo.root)
        .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
        .env("CODEX_HOME", repo.home.join(".codex"))
        .env("ARC_TRACE", "1")
        .args(["catchup", "--json"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    let record: Value = stderr
        .lines()
        .find(|line| line.contains("\"arc-perf/1\""))
        .map(|line| serde_json::from_str(line).unwrap())
        .unwrap_or_else(|| panic!("catchup writes a trace record: {stderr}"));
    assert_eq!(record["counts"]["session_candidates"], 5, "{record}");
    assert_eq!(record["counts"]["session_rows"], 4, "{record}");
    assert_eq!(record["phases"]["listing"]["calls"], 2, "{record}");
}

/// Claim: `arc catchup` surfaces compact non-authoritative advisory T3 delegate
/// status counts and a fixed `tapes exchange --delegates` drill-down command
/// when `--sessions` is non-zero and a T3 projection holds delegates for a shown
/// session, skips T3 reads completely when `--sessions 0`, and omits cleanly
/// when no T3 store exists or the store is corrupt/schema-mismatched.
#[test]
fn catchup_surfaces_advisory_t3_delegates_for_shown_sessions_and_skips_when_sessions_zero() {
    let repo = Repo::new();
    record_sessions(&repo, 0);
    let codex_session = "019f0000-0000-7000-8000-000000000000";
    let env_id = "33333333-2222-4333-8444-555555555555";
    let thread_id = "t3-catchup-lead-1";
    let expected_cmd = format!("tapes exchange --delegates t3-thread://v2/{env_id}/{thread_id}");

    // 1. Without a T3 store, `t3_delegates` is omitted and zero T3 reads occur.
    let no_db = repo
        .arc(&repo.root)
        .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
        .env("CODEX_HOME", repo.home.join(".codex"))
        .env("ARC_TRACE", "1")
        .args(["catchup", "--json"])
        .output()
        .unwrap();
    assert!(no_db.status.success(), "{no_db:?}");
    let no_db_json: Value = serde_json::from_slice(&no_db.stdout).unwrap();
    assert_eq!(no_db_json["schema"], "arc-catchup/12");
    for row in no_db_json["recent_sessions"].as_array().unwrap() {
        assert!(row.get("t3_delegates").is_none(), "{row}");
    }
    assert!(
        !String::from_utf8_lossy(&no_db.stderr).contains("t3_advisory_reads"),
        "missing T3 DB must perform zero T3 reads: {}",
        String::from_utf8_lossy(&no_db.stderr)
    );

    // 2. With a populated T3 SQLite fixture, `--sessions > 0` surfaces advisory counts & drill-down.
    let db_path = write_t3_delegate_fixture(
        &repo.home.join(".t3"),
        Some(env_id),
        &[(thread_id, "Catchup Lead", "codex", codex_session)],
        &[
            T3FixtureDelegate {
                subagent_id: "sub-c1",
                thread_id,
                child_thread_id: Some("t3-child-c1"),
                origin: "app_owned",
                status: "running",
                driver: "codex",
            },
            T3FixtureDelegate {
                subagent_id: "sub-c2",
                thread_id,
                child_thread_id: Some("t3-child-c2"),
                origin: "app_owned",
                status: "completed",
                driver: "claudeAgent",
            },
            T3FixtureDelegate {
                subagent_id: "sub-c3",
                thread_id,
                child_thread_id: None,
                origin: "provider_native",
                status: "failed",
                driver: "codex",
            },
        ],
    );

    let json_run = repo
        .arc(&repo.root)
        .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
        .env("CODEX_HOME", repo.home.join(".codex"))
        .args(["catchup", "--json"])
        .output()
        .unwrap();
    assert!(json_run.status.success(), "{json_run:?}");
    let val: Value = serde_json::from_slice(&json_run.stdout).unwrap();
    let codex_row = val["recent_sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["harness"] == "codex" && row["session"] == codex_session)
        .unwrap_or_else(|| panic!("expected codex session row: {val}"));
    let advisory = &codex_row["t3_delegates"];
    assert_eq!(advisory["thread_id"], thread_id, "{codex_row}");
    assert_eq!(advisory["basis"], "t3-projection", "{codex_row}");
    assert_eq!(advisory["authoritative"], false, "{codex_row}");
    assert_eq!(advisory["total"], 3, "{codex_row}");
    assert_eq!(advisory["by_status"]["running"], 1, "{codex_row}");
    assert_eq!(advisory["by_status"]["completed"], 1, "{codex_row}");
    assert_eq!(advisory["by_status"]["failed"], 1, "{codex_row}");
    assert_eq!(advisory["app_owned"], 2, "{codex_row}");
    assert_eq!(advisory["provider_native"], 1, "{codex_row}");
    assert_eq!(advisory["drill_down_command"], expected_cmd, "{codex_row}");
    assert!(
        !String::from_utf8_lossy(&json_run.stdout).contains("CANARY-T3-MSG"),
        "projection message bodies must not leak into catchup"
    );

    let text_run = stdout(
        repo.arc(&repo.root)
            .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
            .env("CODEX_HOME", repo.home.join(".codex"))
            .arg("catchup"),
    );
    assert!(
        text_run.len() < 8192,
        "default catchup text must remain compact (<8 KB), got {} bytes:\n{text_run}",
        text_run.len()
    );
    assert!(
        text_run.contains(&format!(
            "t3 delegates (advisory, t3-projection): 3 total (completed: 1, failed: 1, running: 1) — {expected_cmd}"
        )),
        "{text_run}"
    );
    assert!(!text_run.contains("CANARY-T3-MSG"), "{text_run}");

    // 3. `--sessions 0` performs ZERO T3 reads and omits all T3 advisory output.
    let zero_run = repo
        .arc(&repo.root)
        .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
        .env("CODEX_HOME", repo.home.join(".codex"))
        .env("ARC_TRACE", "1")
        .args(["catchup", "--sessions", "0", "--json"])
        .output()
        .unwrap();
    assert!(zero_run.status.success(), "{zero_run:?}");
    let zero_stdout = String::from_utf8_lossy(&zero_run.stdout);
    let zero_stderr = String::from_utf8_lossy(&zero_run.stderr);
    let zero_val: Value = serde_json::from_str(&zero_stdout).unwrap();
    assert!(zero_val["recent_sessions"].as_array().unwrap().is_empty());
    assert!(!zero_stdout.contains("t3_delegates"), "{zero_stdout}");
    assert!(!zero_stdout.contains("tapes exchange"), "{zero_stdout}");
    assert!(
        !zero_stderr.contains("t3_advisory_reads"),
        "catchup --sessions 0 must perform zero T3 reads: {zero_stderr}"
    );

    // 4. Corrupt / unreadable T3 store never breaks `arc catchup`.
    fs::write(&db_path, b"corrupted sqlite bytes").unwrap();
    let corrupt_run = repo
        .arc(&repo.root)
        .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
        .env("CODEX_HOME", repo.home.join(".codex"))
        .args(["catchup", "--json"])
        .output()
        .unwrap();
    assert!(corrupt_run.status.success(), "{corrupt_run:?}");
    assert!(
        corrupt_run.stderr.is_empty(),
        "corrupt T3 db must not spam stderr: {}",
        String::from_utf8_lossy(&corrupt_run.stderr)
    );
    let corrupt_val: Value = serde_json::from_slice(&corrupt_run.stdout).unwrap();
    for row in corrupt_val["recent_sessions"].as_array().unwrap() {
        assert!(row.get("t3_delegates").is_none(), "{row}");
    }
}
