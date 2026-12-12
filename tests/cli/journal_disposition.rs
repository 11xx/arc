//! Exact local judgments and reversal use the public journal writers.
use super::common::*;
use serde_json::{json, Value};

fn note(r: &Repo, topic: &str, kind: &str) -> String {
    journal_artifact(r, topic, kind, "# Scoped work\n").1
}

fn evidence(r: &Repo, file: &str, kind: &str, target: &str, extra: &[&str]) -> String {
    let observed = json_stdout(
        r.arc(&r.root)
            .args(["journal", "reconcile", target, "--json"]),
    );
    let basis = observed["items"][0]["body_digest"].as_str().unwrap();
    stdout(
        r.arc(&r.root)
            .args([
                "journal",
                "evidence",
                file,
                "--relation",
                kind,
                "--ref",
                target,
                "--basis",
                basis,
                "--reason",
                "Reviewed intent",
                "--body-file",
                "-",
            ])
            .args(extra)
            .write_stdin("Observed the indicated scope."),
    )
    .split_whitespace()
    .last()
    .unwrap()
    .into()
}

fn done(r: &Repo, file: &str, decision: &str) -> Value {
    json!({"file":file,"action":"done","reason":"Verified behavior",
        "decision":decision,"acceptance":"All cases exercised",
        "evidence":evidence(r,file,"supports",decision,&[])})
}

fn command(r: &Repo, items: &Value, kind: &str, token: Option<&str>) -> AssertCommand {
    let mut cmd = r.arc(&r.root);
    cmd.args(["journal", "consume", "--kind", kind, "--disposition", "-"])
        .write_stdin(items.to_string());
    if let Some(token) = token {
        cmd.args(["--apply", token]);
    } else {
        cmd.arg("--dry-run");
    }
    cmd
}

fn preview(r: &Repo, items: &Value) -> String {
    let output = json_stdout(&mut command(r, items, "todo", None));
    assert_eq!(output["schema"], "arc-journal-disposition/1");
    assert_eq!(output["applied"], false);
    output["token"].as_str().unwrap().into()
}

fn refused(dir: &Path, cmd: &mut AssertCommand) {
    let log = dir.join("events.jsonl");
    let before = fs::read(&log).unwrap();
    cmd.assert().failure();
    assert_eq!(fs::read(&log).unwrap(), before);
}

fn records(r: &Repo, file: &str) -> Vec<Value> {
    let report =
        json_stdout(
            r.arc(&r.root)
                .args(["journal", "reconcile", file, "--history", "--json"]),
        );
    report["history"]["artifacts"][file]["records"]
        .as_array()
        .unwrap()
        .clone()
}

#[test]
fn apply_rechecks_every_item_and_the_exact_selection_before_writing() {
    let r = Repo::new();
    let (dir, a) = journal_artifact(&r, "first", "todo", "# One\n");
    let b = note(&r, "other", "todo");
    let d = note(&r, "accepted", "decision");
    let items = json!([done(&r, &a, &d), done(&r, &b, &d)]);
    let before = fs::read(dir.join("events.jsonl")).unwrap();
    let token = preview(&r, &items);
    assert_eq!(before, fs::read(dir.join("events.jsonl")).unwrap());
    for args in [
        vec!["--outcome", "discarded"],
        vec!["--note", "bad"],
        vec!["--drop-questions"],
        vec!["--global"],
        vec![&a],
    ] {
        refused(&dir, command(&r, &items, "todo", None).args(args));
    }
    refused(
        &dir,
        command(&r, &items, "todo", Some(&token)).env("ARC_ACTOR", "other"),
    );
    refused(
        &dir,
        command(&r, &items, "todo", None)
            .env_remove("ARC_ACTOR")
            .env_remove("ARC_HARNESS")
            .env_remove("ARC_SESSION"),
    );
    refused(&dir, &mut command(&r, &items, "todo", Some("0.invalid")));
    for changed in [
        json!([items[1], items[0]]),
        json!([items[0]]),
        json!([items[0], items[0]]),
        json!([items[0],{"file":"*","action":"discarded","reason":"skip","evidence":items[1]["evidence"]}]),
    ] {
        refused(&dir, &mut command(&r, &changed, "todo", Some(&token)));
    }
    let mut changed = items.clone();
    changed[1]["reason"] = json!("another judgment");
    refused(&dir, &mut command(&r, &changed, "todo", Some(&token)));
    for key in ["acceptance", "decision", "evidence", "reason"] {
        let mut edited = items.clone();
        edited[1].as_object_mut().unwrap().remove(key);
        refused(&dir, &mut command(&r, &edited, "todo", None));
    }
    for file in [&b, &d] {
        let path = dir.join(file);
        let body = fs::read_to_string(&path).unwrap();
        fs::write(&path, format!("Amended\n{body}")).unwrap();
        refused(&dir, &mut command(&r, &items, "todo", Some(&token)));
        fs::write(&path, body).unwrap();
    }
    stdout(r.arc(&r.root).args(["claim", &b, "--ttl", "1m"]));
    refused(&dir, &mut command(&r, &items, "todo", Some(&token)));
    let claim = journal_event_log(&dir).last().unwrap()["claim_id"].clone();
    let mut acknowledged = items.clone();
    acknowledged[1]["acknowledge_claims"] = json!([claim]);
    let token = preview(&r, &acknowledged);
    stdout(
        r.arc(&r.root)
            .args(["journal", "consume", &d, "--outcome", "discarded"]),
    );
    refused(&dir, &mut command(&r, &acknowledged, "todo", Some(&token)));
    refused(&dir, &mut command(&r, &acknowledged, "todo", None));
    assert_eq!(
        journal_event_log(&dir)
            .iter()
            .filter(|e| e["event"] == "consumed")
            .count(),
        1
    );
}

#[test]
fn a_partial_judgment_transfers_only_to_a_live_residual_and_keeps_other_work_open() {
    let r = Repo::new();
    let (dir, file) = journal_artifact(&r, "split", "todo", "# Split\n");
    let owner = note(&r, "residual", "todo");
    let other = note(&r, "peer", "todo");
    let d = note(&r, "part", "decision");
    let id = evidence(
        &r,
        &file,
        "partial",
        &d,
        &["--portion", "first", "--residual", &owner],
    );
    let mut items = json!([{"file":file,"action":"superseded","owner":owner,"reason":"Other half retained","evidence":id},
        {"file":owner,"action":"keep","reason":"Unfinished","evidence":evidence(&r,&owner,"supports",&d,&[])},
        {"file":other,"action":"defer","reason":"Awaiting feedback","evidence":evidence(&r,&other,"supports",&d,&[])}]);
    let token = preview(&r, &items);
    for (idx, key, value) in [
        (0, "owner", json!(file)),
        (0, "owner", json!(other)),
        (1, "action", json!("discarded")),
    ] {
        let mut invalid = items.clone();
        invalid[idx][key] = value;
        refused(&dir, &mut command(&r, &invalid, "todo", None));
    }
    let mut invalid = items.clone();
    invalid[0] = json!({"file":file,"action":"done","reason":"half","acceptance":"half","decision":d,"evidence":id});
    refused(&dir, &mut command(&r, &invalid, "todo", None));
    let path = dir.join(&owner);
    let bytes = fs::read(&path).unwrap();
    fs::remove_file(&path).unwrap();
    refused(&dir, &mut command(&r, &items, "todo", Some(&token)));
    fs::write(&path, bytes).unwrap();
    let applied = json_stdout(&mut command(&r, &items, "todo", Some(&token)));
    assert_eq!(applied["items"][0]["residual"]["file"], owner);
    assert!(applied["items"][0]["consumption_id"].is_string());
    assert!(applied["items"][1]["consumption_id"].is_null());
    assert_eq!(
        journal_event_log(&dir)
            .iter()
            .filter(|e| e["event"] == "consumed")
            .count(),
        1
    );
    items[1]["action"] = json!("discarded");
    refused(&dir, &mut command(&r, &json!([items[1]]), "todo", None));
}

#[test]
fn duplicate_coverage_cannot_cycle_or_ignore_a_counterexample() {
    let r = Repo::new();
    let (dir, a) = journal_artifact(&r, "dup", "todo", "# Duplicate\n");
    let b = note(&r, "owner", "todo");
    let id = evidence(&r, &a, "duplicate-of", &b, &[]);
    let items =
        json!([{"file":a,"action":"superseded","reason":"Same scope","owner":b,"evidence":id}]);
    let token = preview(&r, &items);
    let back = evidence(&r, &b, "duplicate-of", &a, &[]);
    refused(&dir, &mut command(&r, &items, "todo", Some(&token)));
    let cycle = json!([{"file":b,"action":"superseded","reason":"Loop","owner":a,"evidence":back}]);
    refused(&dir, &mut command(&r, &cycle, "todo", None));
    let other = note(&r, "third", "todo");
    let d = note(&r, "verdict", "decision");
    let work = json!([done(&r, &other, &d)]);
    let token = preview(&r, &work);
    let blocker = note(&r, "incident", "incident");
    evidence(&r, &blocker, "contradicts", &d, &[]);
    refused(&dir, &mut command(&r, &work, "todo", Some(&token)));
    refused(&dir, &mut command(&r, &work, "todo", None));
}

#[test]
fn a_withdrawal_disputes_the_decision_and_only_the_selected_consumption_is_reversed() {
    let a = Repo::new();
    let b = Repo::new();
    super::journal_exchange::pair(&a, &b, "one", "two");
    let (dir, file) = journal_artifact(&a, "shared", "todo", "# Shared\n");
    let d = note(&a, "verdict", "decision");
    stdout(a.arc(&a.root).args(["journal", "archive", &d]));
    let items = json!([done(&a, &file, &d)]);
    let exchange = |from: &Repo, to: &Repo, name: &str| {
        let path = from.home.join(name);
        stdout(from.arc(&from.root).args([
            "journal",
            "export",
            &file,
            "--output",
            path.to_str().unwrap(),
        ]));
        stdout(
            to.arc(&to.root)
                .args(["journal", "import", path.to_str().unwrap()]),
        );
    };
    exchange(&a, &b, "initial");
    let token = preview(&a, &items);
    let peer_dir = PathBuf::from(stdout(b.arc(&b.root).args(["journal", "dir"])).trim());
    refused(&peer_dir, &mut command(&b, &items, "todo", Some(&token)));
    stdout(
        b.arc(&b.root)
            .args(["journal", "consume", &file, "--outcome", "discarded"]),
    );
    let applied = json_stdout(&mut command(&a, &items, "todo", Some(&token)));
    let id = applied["items"][0]["consumption_id"].as_str().unwrap();
    assert_eq!(id.len(), 64);
    assert_eq!(applied["token"], token);
    assert_eq!(applied["items"][0]["item"]["file"], file);
    exchange(&b, &a, "concurrent");
    let initial = records(&a, &file);
    assert_eq!(initial.iter().filter(|e| e["active"] == true).count(), 2);
    assert!(initial
        .iter()
        .any(|e| e["id"] == id && e["active"] == true && e["decision"] == d));
    stdout(a.arc(&a.root).args(["journal", "archive", &file]));
    stdout(b.arc(&b.root).args(["journal", "archive", &file]));
    stdout(
        a.arc(&a.root)
            .args([
                "journal",
                "retract",
                &file,
                "--target",
                items[0]["evidence"].as_str().unwrap(),
                "--body-file",
                "-",
            ])
            .write_stdin("Invalid premise."),
    );
    let history = records(&a, &file);
    assert!(
        history
            .iter()
            .any(|e| e["active"] == true && e["id"] == id && e["disputed"].is_string()),
        "{history:?}"
    );
    let reverse = |id: &str| {
        let mut cmd = a.arc(&a.root);
        cmd.args([
            "journal",
            "reopen",
            &file,
            "--consumption",
            id,
            "--reason",
            "Evidence withdrawn",
        ]);
        cmd
    };
    refused(&dir, &mut reverse(&"0".repeat(64)));
    refused(&dir, reverse(id).arg(&file));
    let before = journal_event_log(&dir);
    assert!(stdout(reverse(id).arg("--dry-run")).contains(id));
    assert_eq!(before, journal_event_log(&dir));
    assert!(stdout(&mut reverse(id)).contains("1 other active"));
    refused(&dir, &mut reverse(id));
    exchange(&a, &b, "reversal");
    for r in [&a, &b] {
        let history = records(r, &file);
        assert_eq!(history.iter().filter(|e| e["active"] == true).count(), 1);
        assert!(history
            .iter()
            .any(|e| e["active"] == true && e["outcome"] == "discarded"));
        assert!(history
            .iter()
            .any(|e| e["active"] == false && e["id"] == id && e["disputed"].is_string()));
        assert!(history.iter().any(|e| e["reopens"] == id));
        assert!(
            json_stdout(r.arc(&r.root).args(["journal", "doctor", "--json"]))["problems"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }
}

#[test]
fn competing_applies_publish_one_whole_batch_and_interrupted_publication_is_recoverable() {
    let r = Repo::new();
    let (dir, a) = journal_artifact(&r, "first", "todo", "# First\n");
    let b = note(&r, "second", "todo");
    let d = note(&r, "decision", "decision");
    let items = json!([done(&r, &a, &d), done(&r, &b, &d)]);
    let token = preview(&r, &items);
    let log = dir.join("events.jsonl");
    let before = fs::read_to_string(&log).unwrap();
    let input = r.home.join("selection");
    fs::write(&input, items.to_string()).unwrap();
    let run = || {
        let mut cmd = r.arc(&r.root);
        cmd.args([
            "journal",
            "consume",
            "--kind",
            "todo",
            "--disposition",
            input.to_str().unwrap(),
            "--apply",
            &token,
        ]);
        cmd
    };
    let mut one = run();
    let mut two = run();
    let first = thread::spawn(move || one.output().unwrap());
    let second = two.output().unwrap();
    let first = first.join().unwrap();
    assert_ne!(
        first.status.success(),
        second.status.success(),
        "{first:?} {second:?}"
    );
    let result = if first.status.success() {
        first
    } else {
        second
    };
    let applied: Value = serde_json::from_slice(&result.stdout).unwrap();
    let after = fs::read_to_string(&log).unwrap();
    assert_eq!(after[before.len()..].lines().count(), 2);
    for (idx, file) in [&a, &b].iter().enumerate() {
        let id = &applied["items"][idx]["consumption_id"];
        assert!(
            id.is_string()
                && records(&r, file)
                    .iter()
                    .any(|e| e["id"] == *id && e["active"] == true)
        );
    }
    let prepared = json!({"bodies":[],"body_bases":[],"events":after,"events_basis":before});
    let pending = dir.join("exchange/pending.json");
    for cut in [&before, &after] {
        fs::write(&log, cut).unwrap();
        fs::write(&pending, prepared.to_string()).unwrap();
        refused(&dir, &mut run());
        assert!(pending.exists());
        stdout(
            r.arc(&r.root)
                .args(["journal", "log", "recovery", "complete prepared append"]),
        );
        assert!(!pending.exists());
        assert!(fs::read_to_string(&log).unwrap().starts_with(&after));
        refused(&dir, &mut run());
    }
}

#[test]
fn a_new_question_invalidates_the_whole_selection_until_settled_and_revalidated() {
    let r = Repo::new();
    let (dir, a) = journal_artifact(&r, "first", "discussion", "# First\n");
    let b = note(&r, "second", "discussion");
    let d = note(&r, "decision", "decision");
    let conclusion = note(&r, "report", "conclusion");
    let other = note(&r, "third", "discussion");
    let invalid = json!([done(&r, &other, &conclusion)]);
    refused(&dir, &mut command(&r, &invalid, "discussion", None));
    let mut items = json!([done(&r, &a, &d), done(&r, &b, &d)]);
    let plan = json_stdout(&mut command(&r, &items, "discussion", None));
    stdout(
        r.arc(&r.root)
            .args([
                "journal",
                "question",
                &b,
                "--placement",
                "closing",
                "--option",
                "yes",
                "--option",
                "no",
                "--body-file",
                "-",
            ])
            .write_stdin("Ready?"),
    );
    refused(
        &dir,
        &mut command(&r, &items, "discussion", plan["token"].as_str()),
    );
    let q = journal_event_log(&dir).last().unwrap()["question_id"].clone();
    items[1] = done(&r, &b, &d);
    refused(&dir, &mut command(&r, &items, "discussion", None));
    stdout(
        r.arc(&r.root)
            .env("ARC_ACTOR", "operator")
            .args([
                "journal",
                "answer",
                &b,
                "--question",
                q.as_str().unwrap(),
                "--option",
                "yes",
                "--body-file",
                "-",
            ])
            .write_stdin("Proceed."),
    );
    refused(&dir, &mut command(&r, &items, "discussion", None));
    items[1] = done(&r, &b, &d);
    let plan = json_stdout(&mut command(&r, &items, "discussion", None));
    let applied = json_stdout(&mut command(
        &r,
        &items,
        "discussion",
        plan["token"].as_str(),
    ));
    assert_eq!(applied["token"], plan["token"]);
    for idx in 0..2 {
        assert_eq!(applied["items"][idx]["item"], plan["items"][idx]["item"]);
        assert!(applied["items"][idx]["consumption_id"].is_string());
    }
}

#[test]
fn ledger_citation_cannot_drift_between_preview_and_apply() {
    let r = Repo::new();
    let change = begin_without_checkout(&r, "observed", &[]);
    let path = fs::read_dir(event_dir(&r, &change))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let event = record["event_id"].as_str().unwrap();
    let (dir, a) = journal_artifact(&r, "first", "todo", "# First\n");
    let d = note(&r, "ruling", "decision");
    let id = evidence(
        &r,
        &a,
        "supports",
        &d,
        &["--cite-change", &change, "--cite-event", event],
    );
    let items = json!([{"file":a,"action":"done","decision":d,"reason":"Checked","acceptance":"Unit tests","evidence":id}]);
    let plan = json_stdout(&mut command(&r, &items, "todo", None));
    assert!(plan["ledger_observed_at"].is_string());
    assert_eq!(plan["items"][0]["ledger"]["event"], event);
    assert!(plan["items"][0]["ledger"]["event_digest"].is_string());
    stdout(r.arc(&r.root).args([
        "keep",
        &change,
        "--kind",
        "constraint",
        "--body",
        "Extra acceptance condition",
    ]));
    refused(
        &dir,
        &mut command(&r, &items, "todo", plan["token"].as_str()),
    );
    let token = preview(&r, &items);
    fs::remove_file(path).unwrap();
    refused(&dir, &mut command(&r, &items, "todo", Some(&token)));
    refused(&dir, &mut command(&r, &items, "todo", None));
}

#[test]
fn redirected_and_pending_references_and_withdrawn_or_detached_evidence_refuse() {
    use std::os::unix::fs::symlink;
    let r = Repo::new();
    let (dir, a) = journal_artifact(&r, "open", "todo", "# One\n");
    let d = note(&r, "accepted", "decision");
    let items = json!([done(&r, &a, &d)]);
    let token = preview(&r, &items);
    let log = dir.join("events.jsonl");
    let saved = fs::read_to_string(&log).unwrap();
    for name in [&a, &d] {
        let file = dir.join(name);
        let target = r.home.join("copy");
        fs::rename(&file, &target).unwrap();
        symlink(&target, &file).unwrap();
        refused(&dir, &mut command(&r, &items, "todo", Some(&token)));
        fs::remove_file(file).unwrap();
        fs::rename(&target, dir.join(name)).unwrap();
        let staged = dir.join(".transitions").join(name);
        fs::create_dir_all(staged.parent().unwrap()).unwrap();
        fs::write(&staged, "unfinished").unwrap();
        refused(&dir, &mut command(&r, &items, "todo", Some(&token)));
        fs::remove_file(staged).unwrap();
    }
    let mut entries = journal_event_log(&dir);
    let last = entries.last_mut().unwrap();
    last["relation"]["reason"] = json!("Substituted rationale");
    let modified = entries.iter().map(|e| format!("{e}\n")).collect::<String>();
    fs::write(&log, modified).unwrap();
    refused(&dir, &mut command(&r, &items, "todo", None));
    fs::write(&log, saved).unwrap();
    stdout(
        r.arc(&r.root)
            .args([
                "journal",
                "retract",
                &a,
                "--target",
                items[0]["evidence"].as_str().unwrap(),
                "--body-file",
                "-",
            ])
            .write_stdin("Unverified."),
    );
    refused(&dir, &mut command(&r, &items, "todo", Some(&token)));
    refused(&dir, &mut command(&r, &items, "todo", None));
}

#[test]
fn selecting_one_consumption_never_undoes_a_structural_handoff() {
    let r = Repo::new();
    let (dir, file) = journal_artifact(&r, "promote", "todo", "# Work\n");
    begin_without_checkout(&r, "promoted", &["--from-journal", &file]);
    let history = records(&r, &file);
    let id = history.iter().find(|row| row["active"] == true).unwrap()["id"]
        .as_str()
        .unwrap();
    let mut cmd = r.arc(&r.root);
    cmd.args([
        "journal",
        "reopen",
        &file,
        "--consumption",
        id,
        "--reason",
        "Want another pass",
    ]);
    let before = journal_event_log(&dir);
    cmd.assert()
        .failure()
        .stderr(predicates::str::contains("structural handoff"));
    assert_eq!(journal_event_log(&dir), before);
}
