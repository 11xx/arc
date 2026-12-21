//! The commands every landing runs, `check` and `integrate`, and the journal
//! queue a lead reads beside them, read the ledger a fixed number of times
//! however many changes it holds. Counts come from the `ARC_TRACE` record and
//! from the file `ARC_TEST_LEDGER_READS` names.

use super::common::*;
use serde_json::Value;

/// One traced run of `arc args` from `cwd`: its trace record, its read counts
/// and its exit status.
pub(crate) fn traced(repo: &Repo, cwd: &Path, args: &[&str]) -> (Value, Value, Option<i32>) {
    let counts = repo.home.join("landing-reads.json");
    let _ = fs::remove_file(&counts);
    let output = repo
        .arc(cwd)
        .env("ARC_TRACE", "1")
        .env("ARC_TEST_LEDGER_READS", &counts)
        .args(args)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    let record = stderr
        .lines()
        .find(|line| line.contains("\"arc-perf/1\""))
        .map(|line| serde_json::from_str(line).unwrap())
        .unwrap_or_else(|| panic!("arc {args:?} writes a trace record: {stderr}"));
    let counts = serde_json::from_slice(&fs::read(&counts).unwrap()).unwrap();
    (record, counts, output.status.code())
}

/// A ledger holding one imported change and one repository event, so the
/// reads cover an import batch and the repository events.
fn ledger_with_import() -> Repo {
    let source = Repo::new();
    let (imported, _, _) = change_with_patchset(&source, "received");
    let bundle = source.home.join("received.json");
    source
        .arc(&source.root)
        .args([
            "replica",
            "bundle",
            "export",
            &imported,
            "--output",
            bundle.to_str().unwrap(),
        ])
        .assert()
        .success();
    let repo = Repo::new();
    deliver_git_objects(&source, &repo);
    repo.arc(&repo.root)
        .args(["replica", "bundle", "import", bundle.to_str().unwrap()])
        .assert()
        .success();
    let (dispatched, _, _) = change_with_patchset(&repo, "dispatched");
    stdout(repo.arc(&repo.root).args([
        "run",
        "dispatch",
        "--route",
        "fixture-route",
        "--worktree",
        "/work/run",
        "--change",
        &dispatched,
    ]));
    repo
}

/// Open `count` more changes beside whatever the ledger holds.
fn add_changes(repo: &Repo, first: usize, count: usize) {
    for index in first..first + count {
        begin_without_checkout(repo, &format!("more-{index}"), &[]);
    }
}

/// Open, approve and integrate a change.
fn land(repo: &Repo, slug: &str) {
    let (_, worktree, _) = change_with_patchset(repo, slug);
    repo.arc(&worktree)
        .args(["review", slug, "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["integrate", slug])
        .assert()
        .success();
}

/// The changes the ledger holds: a directory each, and each change an import
/// batch carries, if the ledger holds any.
pub(crate) fn changes_held(repo: &Repo) -> u64 {
    let ledger = repo.root.join(".git/arc");
    let mut changes: std::collections::BTreeSet<String> = fs::read_dir(ledger.join("changes"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    let imports = fs::read_dir(ledger.join("imports"));
    for entry in imports.into_iter().flatten() {
        let batch: Value =
            serde_json::from_slice(&fs::read(entry.unwrap().path()).unwrap()).unwrap();
        changes.insert(batch["change_id"].as_str().unwrap().to_string());
    }
    changes.len() as u64
}

/// The read counts that must not grow with the ledger, named for a failure.
fn fixed_reads(record: &Value, counts: &Value) -> Vec<(&'static str, Value)> {
    vec![
        (
            "repository materializations",
            record["counts"]["repository_materializations"].clone(),
        ),
        (
            "scope derivations",
            record["counts"]["scope_derivations"].clone(),
        ),
        (
            "replica materializations",
            record["counts"]["replica_materializations"].clone(),
        ),
        (
            "import enumerations",
            record["ledger"]["import"]["enumerations"].clone(),
        ),
        (
            "most reads of one change file",
            counts["most_reads_per_file"]["change"].clone(),
        ),
        (
            "most reads of one repository file",
            counts["most_reads_per_file"]["repository"].clone(),
        ),
        (
            "most reads of one import batch",
            counts["most_reads_per_file"]["import"].clone(),
        ),
    ]
}

/// Assert one read of everything `arc args` needs: one repository
/// materialization, one scope, one read of the replica state, each ledger
/// file read and each import batch decoded once, and no change reduced twice.
fn assert_read_once(repo: &Repo, args: &[&str]) {
    let (record, counts, _) = traced(repo, &repo.root, args);
    for (name, value) in fixed_reads(&record, &counts) {
        assert_eq!(value, 1, "arc {args:?}: {name}: {record} {counts}");
    }
    assert_eq!(
        record["ledger"]["import"]["decoded"], record["ledger"]["import"]["opened"],
        "arc {args:?}: {record}"
    );
    let reduced = record["counts"]["changes_reduced"].as_u64().unwrap();
    assert!(
        reduced <= changes_held(repo),
        "arc {args:?} reduced {reduced} changes of {}: {record}",
        changes_held(repo)
    );
}

/// Claim: `arc check` of an open or an integrated change reads the ledger
/// once: one repository materialization, one scope and one read of the
/// replica state, every ledger file read once and no change reduced twice,
/// however many changes the ledger holds. Rejects a check whose report, debt
/// and review-queue reads each read and reduce the whole ledger again, and a
/// scope or an authority refusal that reads the replica state for itself.
#[test]
fn check_reads_the_ledger_once_however_many_changes() {
    let repo = ledger_with_import();
    let (open, _, _) = change_with_patchset(&repo, "open");
    land(&repo, "landed");
    add_changes(&repo, 0, 2);
    for change in [open.as_str(), "landed"] {
        assert_read_once(&repo, &["check", change]);
        assert_read_once(&repo, &["check", change, "--json"]);
    }
    add_changes(&repo, 2, 3);
    for change in [open.as_str(), "landed"] {
        assert_read_once(&repo, &["check", change]);
    }
}

/// Claim: `arc journal open` reads the ledger once however many changes it
/// holds. Rejects a queue that materializes the repository events, the
/// import batches or the scope once per inventory pass.
#[test]
fn journal_open_reads_the_ledger_once_however_many_changes() {
    let repo = ledger_with_import();
    change_with_patchset(&repo, "open");
    repo.arc(&repo.root)
        .args(["journal", "todo", "follow-up"])
        .write_stdin("Follow up.\n")
        .args(["--body-file", "-"])
        .assert()
        .success();
    add_changes(&repo, 0, 2);
    assert_read_once(&repo, &["journal", "open"]);
    add_changes(&repo, 2, 3);
    assert_read_once(&repo, &["journal", "open"]);
    // Warm repeat hits the validated journal projection cache and reads no ledger files.
    let (warm, warm_counts, warm_code) = traced(&repo, &repo.root, &["journal", "open", "--json"]);
    assert_eq!(warm_code, Some(0), "{warm}");
    assert_eq!(
        warm["cache"]["journal_projection"]["hits"].as_u64(),
        Some(1),
        "expected warm journal projection cache hit: {warm}"
    );
    for (name, value) in fixed_reads(&warm, &warm_counts) {
        assert!(
            value.is_null() || value.as_u64() == Some(0),
            "warm arc journal open --json should skip ledger reads for {name}: {warm} {warm_counts}"
        );
    }
    // Cold JSON read after another ledger mutation still reads the ledger at most once.
    add_changes(&repo, 5, 1);
    assert_read_once(&repo, &["journal", "open", "--json"]);
}

/// The reads one traced integration of a fresh approved change makes in a
/// ledger holding `extra` more changes.
fn integration_reads(extra: usize) -> (Value, Value, u64) {
    let repo = ledger_with_import();
    add_changes(&repo, 0, extra);
    let (_, worktree, _) = change_with_patchset(&repo, "landing");
    repo.arc(&worktree)
        .args(["review", "landing", "--verdict", "approved"])
        .assert()
        .success();
    let (record, counts, code) = traced(&repo, &repo.root, &["integrate", "landing"]);
    assert_eq!(code, Some(0), "{record}");
    (record, counts, changes_held(&repo))
}

/// Claim: `arc integrate` reads the repository events once per read of the
/// ledger it makes, however many changes the ledger holds: the change once
/// before the locks, the confirming re-read under them, the readiness report
/// and the confirmation. Rejects a change read that materializes the
/// repository events once for its rewrites and again for its projection, and
/// a landing that reads the change a second time before the locks.
#[test]
fn integrate_reads_the_ledger_once_per_read_however_many_changes() {
    let (few, few_counts, few_changes) = integration_reads(1);
    let (many, many_counts, many_changes) = integration_reads(5);
    for (record, counts) in [(&few, &few_counts), (&many, &many_counts)] {
        assert_eq!(
            record["counts"]["repository_materializations"], 4,
            "{record} {counts}"
        );
        assert_eq!(record["counts"]["status_reports"], 2, "{record}");
    }
    for ((name, few_value), (_, many_value)) in fixed_reads(&few, &few_counts)
        .into_iter()
        .zip(fixed_reads(&many, &many_counts))
    {
        assert_eq!(
            few_value, many_value,
            "{name} grew from {few_value} to {many_value} with more changes"
        );
    }
    // Each change is reduced by the readiness report and by the confirmation.
    let reduced = |record: &Value| record["counts"]["changes_reduced"].as_u64().unwrap();
    assert_eq!(
        reduced(&many) - reduced(&few),
        2 * (many_changes - few_changes),
        "{few} {many}"
    );
}

/// The trace record of a queue that lands one tagged, approved change in a
/// ledger holding `extra` more changes.
fn queued_integration_reads(extra: usize) -> Value {
    let repo = ledger_with_import();
    add_changes(&repo, 0, extra);
    let (landing, worktree, _) = change_with_patchset(&repo, "queued");
    repo.arc(&worktree)
        .args(["review", "queued", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["metadata", &landing, "--tag", "#queued"])
        .assert()
        .success();
    let (record, _, code) = traced(&repo, &repo.root, &["integrate", "--tag", "#queued"]);
    assert_eq!(code, Some(0), "{record}");
    record
}

/// Claim: a queued landing reads the change once between its readiness turn
/// and the locks, however many changes the ledger holds: the queue's
/// selection, the turn's state, its readiness report and its last state
/// before the merge, then the re-read under the locks, the readiness report
/// and the confirmation. Rejects a merge step that reads the change again
/// before taking the locks.
#[test]
fn a_queued_landing_reads_its_change_once_before_the_locks() {
    for extra in [1, 4] {
        let record = queued_integration_reads(extra);
        assert_eq!(
            record["counts"]["repository_materializations"], QUEUED_MATERIALIZATIONS,
            "{record}"
        );
    }
}

/// The repository materializations a one-member queue makes.
const QUEUED_MATERIALIZATIONS: u64 = 9;

/// The trace record and the integration event of landing a fresh approved
/// change in a store that holds integration authority as replica `authority`,
/// in a ledger holding `extra` more changes, and the event that granted the
/// authority.
fn replica_integration_reads(extra: usize) -> (Value, Value, String) {
    let repo = ledger_with_import();
    repo.arc(&repo.root)
        .args(["replica", "init", "authority"])
        .assert()
        .success();
    add_changes(&repo, 0, extra);
    let (landing, worktree, _) = change_with_patchset(&repo, "landing");
    repo.arc(&worktree)
        .args(["review", "landing", "--verdict", "approved"])
        .assert()
        .success();
    let (record, _, code) = traced(&repo, &repo.root, &["integrate", "landing"]);
    assert_eq!(code, Some(0), "{record}");
    let integrated = stdout(repo.arc(&repo.root).args(["events", "--change", &landing]))
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|event| event["event_type"] == "change-integrated")
        .expect("the landing records its integration");
    let replica_events = repo.root.join(".git/arc/replicas/events");
    let grants: Vec<String> = fs::read_dir(replica_events)
        .unwrap()
        .map(|entry| {
            let path = entry.unwrap().path();
            path.file_stem().unwrap().to_string_lossy().into_owned()
        })
        .collect();
    assert_eq!(grants.len(), 1, "one replica event: {grants:?}");
    (record, integrated, grants[0].clone())
}

/// Claim: `arc integrate` reads the replica state once, whatever it derives
/// from it and however many changes the ledger holds: the authority refusal,
/// every scope derivation, the readiness reports' refusals and the authority
/// the integration records all answer from the read made under the
/// replica-state lock it holds throughout, which every replica write takes.
/// The integration still records the grant that authorizes it. Rejects a
/// scope derivation, refusal check or authority observation that reads the
/// replica state for itself.
#[test]
fn integrate_reads_the_replica_state_once_however_many_changes() {
    for extra in [1, 5] {
        let (record, integrated, grant) = replica_integration_reads(extra);
        assert_eq!(record["counts"]["replica_materializations"], 1, "{record}");
        assert_eq!(integrated["authority_grant_event_id"], grant.as_str());
    }
    for extra in [1, 5] {
        let (record, _, _) = integration_reads(extra);
        assert_eq!(record["counts"]["replica_materializations"], 1, "{record}");
    }
}

/// Open a change on `base` blocked by `blocked_by`, commit to it, snapshot
/// and approve it.
fn approved_on(repo: &Repo, slug: &str, base: &str, blocked_by: &[String]) {
    let mut args = vec!["begin", slug, "--base", base];
    for blocker in blocked_by {
        args.extend(["--blocked-by", blocker]);
    }
    stdout(repo.arc(&repo.root).args(&args));
    let worktree = repo.home.join(".worktrees").join(format!("repo-{slug}"));
    repo.commit(
        &worktree,
        &format!("{slug}.txt"),
        &format!("{slug}\n"),
        &format!("feat: {slug}"),
    );
    stdout(repo.arc(&worktree).args(["snapshot", slug]));
    repo.arc(&worktree)
        .args(["review", slug, "--verdict", "approved"])
        .assert()
        .success();
}

/// The trace record of integrating a change blocked by `count` integrated
/// prerequisites, each stacked on the one before.
fn integration_with_prerequisites(count: usize) -> Value {
    let repo = ledger_with_import();
    let mut base = "master".to_string();
    let mut prerequisites = Vec::new();
    for index in 0..count {
        let slug = format!("prerequisite-{index}");
        approved_on(&repo, &slug, &base, &[]);
        stdout(repo.arc(&repo.root).args(["integrate", &slug]));
        base = format!("arc/{slug}");
        prerequisites.push(slug);
    }
    approved_on(&repo, "dependent", &base, &prerequisites);
    let (record, _, code) = traced(&repo, &repo.root, &["integrate", "dependent"]);
    assert_eq!(code, Some(0), "{record}");
    record
}

/// Claim: the authorization basis reads every prerequisite through one read
/// of the ledger, so integrating a change blocked by more prerequisites
/// materializes the repository events, lists the import batches and derives
/// the scope no more often. Rejects a basis that reads each prerequisite
/// from a fresh store read of its own.
#[test]
fn integrate_reads_prerequisites_through_one_read() {
    let one = integration_with_prerequisites(1);
    let three = integration_with_prerequisites(3);
    for (name, path) in [
        (
            "repository materializations",
            "/counts/repository_materializations",
        ),
        ("scope derivations", "/counts/scope_derivations"),
        (
            "replica materializations",
            "/counts/replica_materializations",
        ),
        ("import enumerations", "/ledger/import/enumerations"),
    ] {
        assert_eq!(
            one.pointer(path),
            three.pointer(path),
            "{name} grew with prerequisites: {one} {three}"
        );
    }
}

/// The repository events the ledger holds: a file each, and each one an
/// import batch carries, counted once by ID.
fn repository_events_held(repo: &Repo) -> u64 {
    let ledger = repo.root.join(".git/arc");
    let mut ids: std::collections::BTreeSet<String> =
        fs::read_dir(ledger.join("repository/events"))
            .into_iter()
            .flatten()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter_map(|name| name.strip_suffix(".json").map(str::to_string))
            .collect();
    for entry in fs::read_dir(ledger.join("imports")).into_iter().flatten() {
        let batch: Value =
            serde_json::from_slice(&fs::read(entry.unwrap().path()).unwrap()).unwrap();
        for event in batch["repository_events"].as_array().unwrap() {
            ids.insert(event["event_id"].as_str().unwrap().to_string());
        }
    }
    ids.len() as u64
}

/// Claim: a command that shares its reads types each repository event at
/// most once, however many changes and repository events the ledger holds:
/// every read of the ledger it opens, and every reader of the repository
/// events beside them, takes the events typed once. Rejects each read, or a
/// reader such as recent sessions, typing the repository events again.
#[test]
fn shared_reads_type_each_repository_event_once() {
    let repo = ledger_with_import();
    let (open, _, _) = change_with_patchset(&repo, "open");
    land(&repo, "landed");
    for (round, extra) in [(0, 0), (1, 3)] {
        add_changes(&repo, round * 10, extra);
        for index in 0..extra {
            stdout(repo.arc(&repo.root).args([
                "run",
                "dispatch",
                "--route",
                "fixture-route",
                "--worktree",
                &format!("/work/run-{index}"),
                "--change",
                &open,
            ]));
        }
        let held = repository_events_held(&repo);
        for args in [
            &["catchup"][..],
            &["catchup", "--json"][..],
            &["check", &open][..],
            &["check", "landed", "--json"][..],
            &["journal", "open"][..],
        ] {
            let (record, _, code) = traced(&repo, &repo.root, args);
            assert_ne!(code, Some(1), "arc {args:?} failed: {record}");
            let typed = record["ledger"]["repository"]["typed"]
                .as_u64()
                .unwrap_or(0);
            assert!(
                typed <= held,
                "arc {args:?} typed {typed} repository events of {held}: {record}"
            );
        }
    }
}

/// Claim: `arc gates --json` aggregates overrun observations across a large
/// multi-change ledger (with an import batch and repository events) in a single
/// pass—one repository materialization, zero change state reductions, every
/// ledger file read at most once—while single-change `arc check` stays bounded.
#[test]
fn gates_report_reads_large_ledger_in_one_pass_without_reducing_changes() {
    let repo = ledger_with_import();
    repo.redeclare_gates(
        "[gates.unit]\ncommand = \"true\"\nbudget = \"1s\"\n[budget]\ntotal = \"1s\"\n",
    );
    let (open, open_wt, _) = change_with_patchset(&repo, "open-large");
    repo.arc(&open_wt)
        .args(["verify", "--gate", "unit"])
        .assert()
        .success();

    // Synthesize 60 additional integrated changes with budgeted receipts
    // directly in the ledger so the fixture scales cleanly without 60 git commits.
    let repo_id =
        serde_json::from_slice::<Value>(&fs::read(repo.root.join(".git/arc/config.json")).unwrap())
            .unwrap()["repository_id"]
            .as_str()
            .unwrap()
            .to_string();
    for i in 0..60usize {
        let cid = format!("bulk-chg-{i:03}");
        let dir = repo.root.join(".git/arc/changes").join(&cid).join("events");
        fs::create_dir_all(&dir).unwrap();
        let open_id = ulid::Ulid::new().to_string();
        let ver_id = ulid::Ulid::new().to_string();
        let int_id = ulid::Ulid::new().to_string();
        let slow = i % 3 == 0;
        let run_ms = if slow { 1400 } else { 400 };
        let verdict = if slow { "over-budget" } else { "within-budget" };
        fs::write(
            dir.join(format!("{open_id}.json")),
            serde_json::to_vec(&serde_json::json!({
                "schema_version": 15,
                "event_id": open_id,
                "repository_id": repo_id,
                "change_id": cid,
                "actor": "tester",
                "created_at": "2026-12-12T00:00:00Z",
                "event_type": "change-opened",
                "slug": cid,
                "title": cid,
                "profile": "local",
                "target_branch": "master",
                "branch": format!("arc/{cid}"),
                "base": "b0"
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            dir.join(format!("{ver_id}.json")),
            serde_json::to_vec(&serde_json::json!({
                "schema_version": 15,
                "event_id": ver_id,
                "repository_id": repo_id,
                "change_id": cid,
                "actor": "tester",
                "created_at": "2026-12-12T00:01:00Z",
                "event_type": "verification-recorded",
                "declaration": "sha256:bulk-decl",
                "gate": "unit",
                "command": "true",
                "revision": format!("rev-{i:03}"),
                "result": "pass",
                "exit_code": 0,
                "duration_ms": run_ms,
                "run_ms": run_ms,
                "budget_at_run": {
                    "verdict": verdict,
                    "budget_ms": 1000,
                    "run_ms": run_ms,
                    "excess_ms": if slow { 400 } else { 0 },
                    "sources": []
                },
                "hostname": "host-bulk",
                "run_id": format!("run-bulk-{i:03}"),
                "tested_tree": format!("tree-bulk-{i:03}"),
                "tree": format!("tree-bulk-{i:03}")
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            dir.join(format!("{int_id}.json")),
            serde_json::to_vec(&serde_json::json!({
                "schema_version": 15,
                "event_id": int_id,
                "repository_id": repo_id,
                "change_id": cid,
                "actor": "tester",
                "created_at": "2026-12-12T00:02:00Z",
                "event_type": "change-integrated",
                "integrated_commit": format!("commit-{i:03}"),
                "source_patchset_id": "ps-1",
                "source_head": format!("rev-{i:03}"),
                "target_branch": "master",
                "target_before": "b0",
                "authorization": {
                    "verdict_event_id": "ev-v",
                    "gate_evidence": { "unit": ver_id },
                    "prerequisites": [],
                    "blocking_findings": [],
                    "holds": [],
                    "gates": {},
                    "policy": {
                        "forbid_self_approval": false,
                        "require_declared_actor": false,
                        "provenance_git_identity": "tester"
                    }
                }
            }))
            .unwrap(),
        )
        .unwrap();
    }

    let started = std::time::Instant::now();
    let (record, counts, code) = traced(&repo, &repo.root, &["gates", "--json"]);
    let elapsed = started.elapsed();
    assert_eq!(code, Some(0), "{record}");
    assert_eq!(
        record["counts"]["repository_materializations"], 1,
        "gates must materialize repository events once: {record}"
    );
    assert_eq!(
        record["counts"]["changes_reduced"].as_u64().unwrap_or(0),
        0,
        "gates must not reduce change states: {record}"
    );
    assert_eq!(record["ledger"]["import"]["enumerations"], 1, "{record}");
    assert_eq!(
        record["ledger"]["import"]["decoded"], record["ledger"]["import"]["opened"],
        "{record}"
    );
    for ns in ["change", "repository", "import"] {
        let most = counts["most_reads_per_file"][ns].as_u64().unwrap_or(0);
        assert!(
            most <= 1,
            "arc gates read a {ns} ledger file {most} times: {counts}"
        );
    }
    assert!(
        elapsed < std::time::Duration::from_secs(10),
        "arc gates on 60+ changes took too long: {elapsed:?}"
    );

    // Confirm aggregated counts match the 60 bulk changes + 1 live change.
    let report = json_stdout(repo.arc(&repo.root).args(["gates", "--json"]));
    let bulk_group = report["overruns"]["groups"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["key"]["declaration_digest"] == "sha256:bulk-decl")
        .expect("bulk group present");
    assert_eq!(bulk_group["qualifying_passes"], 60);
    assert_eq!(bulk_group["slow_passes"], 20);
    assert_eq!(bulk_group["distinct_landed_trees"], 60);
    assert_eq!(bulk_group["distinct_slow_landed_trees"], 20);

    // Single-change check stays bounded with no repeated whole-ledger scan.
    assert_read_once(&repo, &["check", &open]);
}
