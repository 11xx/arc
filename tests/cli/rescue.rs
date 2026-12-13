use super::common::*;
use predicates::prelude::*;
use std::os::unix::fs::PermissionsExt;

fn begin(repo: &Repo, slug: &str) -> (String, PathBuf) {
    let output = stdout(repo.arc(&repo.root).args(["begin", slug]));
    (
        opened_change_id(&output),
        repo.home.join(".worktrees").join(format!("repo-{slug}")),
    )
}

fn claim_from_dead_session(repo: &Repo, slug: &str) {
    claim_from_session(repo, slug, "dead-harness", "dead-session");
}

fn claim_from_session(repo: &Repo, slug: &str, harness: &str, session: &str) {
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "dead actor")
        .env("ARC_HARNESS", harness)
        .env("ARC_SESSION", session)
        .args(["claim", slug, "--stage-budget", "launch=1s"])
        .assert()
        .success();
}

/// A `PATH` with only `git` on it, so nothing named `tapes` is reachable.
fn path_without_tapes(repo: &Repo) -> PathBuf {
    let without_tapes = repo.home.join("without-tapes-bin");
    fs::create_dir_all(&without_tapes).unwrap();
    let git = std::env::split_paths(&std::env::var_os("PATH").expect("PATH is set"))
        .map(|dir| dir.join("git"))
        .find_map(|path| path.is_file().then(|| fs::canonicalize(path).unwrap()))
        .expect("git must be available on PATH");
    let link = without_tapes.join("git");
    let _ = fs::remove_file(&link);
    std::os::unix::fs::symlink(git, link).unwrap();
    without_tapes
}

/// A rescue projection without the fields it derives from the claim's age at
/// the moment of reading, so two reads of one claim compare equal however far
/// apart they ran.
fn without_claim_age(mut rescue: serde_json::Value) -> serde_json::Value {
    let claim = rescue["claim"]
        .as_object_mut()
        .expect("rescue reports the claim");
    claim.remove("age_seconds").expect("claim reports its age");
    claim.remove("stale").expect("claim reports staleness");
    rescue
        .as_object_mut()
        .unwrap()
        .remove("abandoned")
        .expect("rescue reports abandonment");
    rescue
}

#[test]
fn stale_foreign_claim_is_abandoned_and_reports_owner() {
    let repo = Repo::new();
    let (change_id, worktree) = begin(&repo, "stale-rescue");
    claim_from_dead_session(&repo, "stale-rescue");
    age_event(&repo, &change_id, "claim-set", 5);

    repo.arc(&worktree)
        .arg("rescue")
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Owner: dead actor via dead-harness/dead-session",
        ))
        .stdout(predicate::str::contains("State: stale"))
        .stdout(predicate::str::contains("Abandoned: yes"));
}

#[test]
fn fresh_foreign_claim_is_not_abandoned() {
    let repo = Repo::new();
    let (_, worktree) = begin(&repo, "fresh-rescue");
    claim_from_dead_session(&repo, "fresh-rescue");

    repo.arc(&worktree)
        .arg("rescue")
        .assert()
        .success()
        .stdout(predicate::str::contains("State: active"))
        .stdout(predicate::str::contains("Abandoned: no"));
}

#[test]
fn rescue_reports_dirty_and_clean_worktrees() {
    let repo = Repo::new();
    let (_, worktree) = begin(&repo, "dirty-rescue");

    repo.arc(&worktree)
        .arg("rescue")
        .assert()
        .success()
        .stdout(predicate::str::contains("Uncommitted edits: absent"));
    fs::write(worktree.join("uncommitted.txt"), "work\n").unwrap();
    repo.arc(&worktree)
        .arg("rescue")
        .assert()
        .success()
        .stdout(predicate::str::contains("Uncommitted edits: present"));
}

#[test]
fn rescue_reports_missing_patchset_without_head_drift() {
    let repo = Repo::new();
    let (_, worktree) = begin(&repo, "no-patchset-rescue");

    repo.arc(&worktree)
        .arg("rescue")
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Branch head: no patchset recorded",
        ))
        .stdout(predicate::str::contains("moved past").not());
}

#[test]
fn take_transfers_a_stale_claim_and_records_displaced_owner() {
    let repo = Repo::new();
    let (change_id, worktree) = begin(&repo, "take-rescue");
    claim_from_dead_session(&repo, "take-rescue");
    age_event(&repo, &change_id, "claim-set", 5);

    repo.arc(&worktree)
        .args(["rescue", "--take"])
        .assert()
        .success();
    let status: serde_json::Value =
        serde_json::from_str(&stdout(repo.arc(&worktree).arg("status"))).unwrap();
    assert_eq!(status["claim"]["owner"]["session"], "session-a");
    let claims = stdout(repo.arc(&worktree).args([
        "events",
        "--change",
        "take-rescue",
        "--type",
        "claim-set",
    ]));
    let takeover: serde_json::Value = serde_json::from_str(claims.lines().last().unwrap()).unwrap();
    assert_eq!(takeover["displaced"]["actor"], "dead actor");
    assert_eq!(takeover["displaced"]["stage"], "launch");
}

#[test]
fn take_claims_an_expired_foreign_claim_and_records_displacement() {
    let repo = Repo::new();
    let (change_id, worktree) = begin(&repo, "expired-rescue");
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "dead actor")
        .env("ARC_HARNESS", "dead-harness")
        .env("ARC_SESSION", "dead-session")
        .args(["claim", "expired-rescue", "--ttl", "1s"])
        .assert()
        .success();
    age_event(&repo, &change_id, "claim-set", 5);

    repo.arc(&worktree)
        .args(["rescue", "--take"])
        .assert()
        .success();
    let status: serde_json::Value =
        serde_json::from_str(&stdout(repo.arc(&worktree).arg("status"))).unwrap();
    assert_eq!(status["claim"]["owner"]["session"], "session-a");
    let claims = stdout(repo.arc(&worktree).args([
        "events",
        "--change",
        "expired-rescue",
        "--type",
        "claim-set",
    ]));
    let takeover: serde_json::Value = serde_json::from_str(claims.lines().last().unwrap()).unwrap();
    assert_eq!(takeover["displaced"]["actor"], "dead actor");
    assert_eq!(takeover["displaced"]["harness"], "dead-harness");
    assert_eq!(takeover["displaced"]["session"], "dead-session");
    assert_eq!(takeover["displaced"]["stage"], "launch");
    assert!(takeover["displaced"]["claim_id"].is_string());
}

#[test]
fn take_refuses_a_fresh_claim_without_changing_owner() {
    let repo = Repo::new();
    let (_, worktree) = begin(&repo, "refuse-rescue");
    claim_from_dead_session(&repo, "refuse-rescue");

    repo.arc(&worktree)
        .args(["rescue", "--take"])
        .assert()
        .code(8)
        .stderr(predicate::str::contains("not yet stale"));
    let status: serde_json::Value =
        serde_json::from_str(&stdout(repo.arc(&worktree).arg("status"))).unwrap();
    assert_eq!(status["claim"]["owner"]["session"], "dead-session");
}

#[test]
fn rescue_json_uses_versioned_schema() {
    let repo = Repo::new();
    let (_, worktree) = begin(&repo, "json-rescue");
    let output = stdout(repo.arc(&worktree).args(["rescue", "--json"]));
    let value: serde_json::Value = serde_json::from_str(&output).unwrap();

    assert_eq!(value["schema"], "arc-rescue/5");
    assert!(value.get("transcript").is_none());
}

/// One recording, read through the linked tapes library. Nothing named
/// `tapes` is on `PATH`, and the answer does not depend on whether it is:
/// location and shape knowledge travel in the binary's own dependencies.
#[test]
fn transcript_reads_a_recording_through_the_linked_library() {
    let repo = Repo::new();
    let session = "library-dead-session";
    let (change_id, worktree) = begin(&repo, "library-transcript");
    claim_from_session(&repo, "library-transcript", "claude", session);
    let project = repo.home.join(".claude/projects/-test-repo");
    fs::create_dir_all(&project).unwrap();
    fs::write(
        project.join(format!("{session}.jsonl")),
        concat!(
            "{\"type\":\"user\",\"timestamp\":\"1\",\"message\":{\"role\":\"user\",\"content\":\"the question\"}}\n",
            "{\"type\":\"system\",\"timestamp\":\"2\",\"message\":{\"role\":\"system\",\"content\":\"kept out of the operator view\"}}\n",
            "{\"type\":\"assistant\",\"timestamp\":\"3\",\"message\":{\"role\":\"assistant\",\"content\":\"the answer\"}}\n",
        ),
    )
    .unwrap();

    let without_tapes = path_without_tapes(&repo);
    let read = |path: Option<&Path>| -> serde_json::Value {
        let mut command = repo.arc(&worktree);
        if let Some(path) = path {
            command.env("PATH", path);
        }
        let output = stdout(command.args(["rescue", change_id.as_str(), "--transcript", "--json"]));
        serde_json::from_str(&output).unwrap()
    };

    let inherited = read(None);
    let restricted = read(Some(&without_tapes));
    assert_eq!(inherited["transcript"]["source"], "tapes");
    assert_eq!(inherited["transcript"]["count"], 2);
    assert_eq!(inherited["transcript"]["turns"][0]["text"], "the question");
    assert_eq!(inherited["transcript"]["turns"][1]["text"], "the answer");
    assert_eq!(without_claim_age(inherited), without_claim_age(restricted));

    repo.arc(&worktree)
        .env("PATH", &without_tapes)
        .args(["rescue", change_id.as_str(), "--transcript"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Source: tapes"))
        .stdout(predicate::str::contains("Turns: 2"));
}

#[test]
fn claude_transcript_returns_newest_window_oldest_first() {
    let repo = Repo::new();
    let session = "claude-dead-session";
    let (_, worktree) = begin(&repo, "claude-transcript");
    claim_from_session(&repo, "claude-transcript", "claude", session);
    let project = repo.home.join(".claude/projects/-test-repo");
    fs::create_dir_all(&project).unwrap();
    fs::write(
        project.join(format!("{session}.jsonl")),
        concat!(
            "{\"type\":\"user\",\"timestamp\":\"1\",\"message\":{\"role\":\"user\",\"content\":\"first\"}}\n",
            "{\"type\":\"assistant\",\"timestamp\":\"2\",\"message\":{\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"intermediate\"}]}}\n",
            "{\"type\":\"user\",\"timestamp\":\"3\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"second\"}]}}\n",
            "{\"type\":\"user\",\"timestamp\":\"4\",\"message\":{\"role\":\"user\",\"content\":\"third\"}}\n",
            "{\"type\":\"assistant\",\"timestamp\":\"5\",\"message\":{\"role\":\"assistant\",\"content\":\"final answer\"}}\n",
        ),
    )
    .unwrap();

    let output =
        stdout(
            repo.arc(&worktree)
                .args(["rescue", "--transcript", "--tail", "3", "--json"]),
        );
    let value: serde_json::Value = serde_json::from_str(&output).unwrap();
    let turns = value["transcript"]["turns"].as_array().unwrap();
    assert_eq!(value["transcript"]["count"], 3);
    assert_eq!(turns[0]["text"], "second");
    assert_eq!(turns[1]["text"], "third");
    assert_eq!(turns[2]["text"], "final answer");
}

#[test]
fn codex_rollout_yields_operator_turns() {
    let repo = Repo::new();
    let session = "019f0000-0000-7000-8000-000000000002";
    let (_, worktree) = begin(&repo, "codex-transcript");
    claim_from_session(&repo, "codex-transcript", "codex", session);
    let codex_home = repo.home.join("codex-state");
    let day = codex_home.join("sessions/2026/07/24");
    fs::create_dir_all(&day).unwrap();
    fs::write(
        day.join(format!("rollout-2026-07-24T00-00-00-{session}.jsonl")),
        concat!(
            "{\"type\":\"session_meta\",\"timestamp\":\"2026-07-24T00:00:00Z\",",
            "\"payload\":{\"id\":\"019f0000-0000-7000-8000-000000000002\"}}\n",
            "{\"type\":\"response_item\",\"timestamp\":\"2026-07-24T00:00:01Z\",",
            "\"payload\":{\"type\":\"message\",\"role\":\"user\",",
            "\"content\":[{\"type\":\"input_text\",\"text\":\"do the work\"}]}}\n",
            "{\"type\":\"response_item\",\"timestamp\":\"2026-07-24T00:00:02Z\",",
            "\"payload\":{\"type\":\"message\",\"role\":\"assistant\",",
            "\"content\":[{\"type\":\"output_text\",\"text\":\"work done\"}]}}\n",
        ),
    )
    .unwrap();

    let output = stdout(repo.arc(&worktree).env("CODEX_HOME", &codex_home).args([
        "rescue",
        "--transcript",
        "--json",
    ]));
    let value: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(value["transcript"]["source"], "tapes");
    assert_eq!(value["transcript"]["turns"][0]["text"], "do the work");
    assert_eq!(value["transcript"]["turns"][1]["text"], "work done");
}

#[test]
fn codex_rescue_requires_the_canonical_session_id() {
    let repo = Repo::new();
    let full = "019f0000-0000-7000-8000-000000000002";
    codex_recording(&repo, full, "gpt-fixture");
    let codex_home = repo.home.join("codex-state");
    let (_, exact_worktree) = begin(&repo, "exact-codex-read");
    claim_from_session(&repo, "exact-codex-read", "codex", full);
    let exact: serde_json::Value = serde_json::from_str(&stdout(
        repo.arc(&exact_worktree)
            .env("CODEX_HOME", &codex_home)
            .args(["rescue", "--transcript", "--json"]),
    ))
    .unwrap();
    assert_eq!(exact["transcript"]["count"], 2, "{exact}");
    assert_eq!(
        exact["transcript"]["turns"][0]["text"],
        "private full-id prompt"
    );

    let (_, prefix_worktree) = begin(&repo, "prefix-codex-read");
    claim_from_session(&repo, "prefix-codex-read", "codex", "019f0000");
    let prefix: serde_json::Value = serde_json::from_str(&stdout(
        repo.arc(&prefix_worktree)
            .env("CODEX_HOME", &codex_home)
            .args(["rescue", "--transcript", "--json"]),
    ))
    .unwrap();
    assert_eq!(prefix["transcript"]["count"], 0, "{prefix}");
    assert_eq!(prefix["transcript"]["cause"], "unreadable", "{prefix}");
    assert_eq!(
        prefix["transcript"]["reason"],
        format!("session 019f0000 resolves to the recording of a different id, {full}"),
        "{prefix}"
    );
    assert!(prefix["transcript"]["turns"].as_array().unwrap().is_empty());
    assert!(
        !prefix.to_string().contains("private full-id prompt"),
        "{prefix}"
    );
}

#[test]
fn ambiguous_codex_rescue_names_the_ambiguous_lookup() {
    let repo = Repo::new();
    codex_recording(&repo, "019f0000-0000-7000-8000-000000000002", "first-model");
    codex_recording(
        &repo,
        "019f0000-1234-4444-8888-111111111111",
        "second-model",
    );
    let (_, worktree) = begin(&repo, "ambiguous-codex-read");
    claim_from_session(&repo, "ambiguous-codex-read", "codex", "019f0000");
    let codex_home = repo.home.join("codex-state");
    let output = stdout(repo.arc(&worktree).env("CODEX_HOME", &codex_home).args([
        "rescue",
        "--transcript",
        "--json",
    ]));
    let value: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(value["transcript"]["count"], 0, "{value}");
    assert_eq!(value["transcript"]["cause"], "ambiguous", "{value}");
    assert!(value["transcript"]["reason"]
        .as_str()
        .unwrap()
        .contains("ambiguous"));
    assert!(!output.contains("private full-id prompt"));
    repo.arc(&worktree)
        .env("CODEX_HOME", &codex_home)
        .args(["rescue", "--transcript"])
        .assert()
        .success()
        .stdout(predicate::str::contains("ambiguous"));
}

#[test]
fn unreadable_codex_rescue_has_a_cause_and_reason() {
    let repo = Repo::new();
    let session = "019f0000-0000-7000-8000-000000000002";
    let path = codex_recording(&repo, session, "gpt-fixture");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    let (_, worktree) = begin(&repo, "unreadable-codex-read");
    claim_from_session(&repo, "unreadable-codex-read", "codex", session);
    let codex_home = repo.home.join("codex-state");

    let output = stdout(repo.arc(&worktree).env("CODEX_HOME", &codex_home).args([
        "rescue",
        "--transcript",
        "--json",
    ]));
    let value: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(value["transcript"]["count"], 0, "{value}");
    assert_eq!(value["transcript"]["cause"], "unreadable", "{value}");
    let reason = value["transcript"]["reason"].as_str().unwrap();
    assert!(
        reason.ends_with("open file failed (PermissionDenied)"),
        "{reason}"
    );
    assert!(!output.contains("private full-id prompt"));
    repo.arc(&worktree)
        .env("CODEX_HOME", &codex_home)
        .args(["rescue", "--transcript"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Unreadable"))
        .stdout(predicate::str::contains(reason))
        .stdout(predicate::str::contains(
            "- Coverage: incomplete stores: codex",
        ));
}

#[test]
fn missing_transcript_is_reported_without_failure() {
    let repo = Repo::new();
    let (_, worktree) = begin(&repo, "missing-transcript");
    claim_from_session(&repo, "missing-transcript", "claude", "missing-session");

    repo.arc(&worktree)
        .env("PATH", path_without_tapes(&repo))
        .args(["rescue", "--transcript"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Unavailable: no recording of the claimed session in its harness's store",
        ));

    let output = stdout(
        repo.arc(&worktree)
            .env("PATH", path_without_tapes(&repo))
            .args(["rescue", "--transcript", "--json"]),
    );
    let value: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(value["transcript"]["count"], 0);
    assert_eq!(value["transcript"]["cause"], "no-recording");
}

#[test]
fn unknown_claim_identity_is_reported_without_failure() {
    let repo = Repo::new();
    let (_, worktree) = begin(&repo, "unknown-transcript");
    claim_from_session(
        &repo,
        "unknown-transcript",
        "unknown-harness",
        "unknown-session",
    );

    repo.arc(&worktree)
        .args(["rescue", "--transcript"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Unavailable: claim harness/session is unknown",
        ));

    let output = stdout(
        repo.arc(&worktree)
            .args(["rescue", "--transcript", "--json"]),
    );
    let value: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(value["transcript"]["count"], 0);
    assert_eq!(value["transcript"]["cause"], "unknown-identity");
}

#[test]
fn malformed_transcript_lines_are_skipped() {
    let repo = Repo::new();
    let session = "malformed-session";
    let (_, worktree) = begin(&repo, "malformed-transcript");
    claim_from_session(&repo, "malformed-transcript", "claude", session);
    let project = repo.home.join(".claude/projects/-test-repo");
    fs::create_dir_all(&project).unwrap();
    fs::write(
        project.join(format!("{session}.jsonl")),
        concat!(
            "not json\n",
            "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"kept\"}}\n",
            "{\"broken\":\n",
        ),
    )
    .unwrap();

    let output = stdout(
        repo.arc(&worktree)
            .args(["rescue", "--transcript", "--json"]),
    );
    let value: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(value["transcript"]["count"], 1);
    assert_eq!(value["transcript"]["turns"][0]["text"], "kept");
}

/// The operator projection keeps every operator turn and the assistant's last
/// word, and `--tail` counts turns of that projection rather than records of
/// the recording.
#[test]
fn transcript_projects_operator_turns_before_tail() {
    let repo = Repo::new();
    let session = "agree-dead-session";
    let (change_id, worktree) = begin(&repo, "agreement-transcript");
    claim_from_session(&repo, "agreement-transcript", "claude", session);
    let project = repo.home.join(".claude/projects/-test-repo");
    fs::create_dir_all(&project).unwrap();
    fs::write(
        project.join(format!("{session}.jsonl")),
        concat!(
            "{\"type\":\"user\",\"timestamp\":\"1\",\"message\":{\"role\":\"user\",\"content\":\"q1\"}}\n",
            "{\"type\":\"assistant\",\"timestamp\":\"2\",\"message\":{\"role\":\"assistant\",\"content\":\"a1\"}}\n",
            "{\"type\":\"user\",\"timestamp\":\"3\",\"message\":{\"role\":\"user\",\"content\":\"q2\"}}\n",
            "{\"type\":\"assistant\",\"timestamp\":\"4\",\"message\":{\"role\":\"assistant\",\"content\":\"a2\"}}\n",
            "{\"type\":\"user\",\"timestamp\":\"5\",\"message\":{\"role\":\"user\",\"content\":\"q3\"}}\n",
            "{\"type\":\"assistant\",\"timestamp\":\"6\",\"message\":{\"role\":\"assistant\",\"content\":\"a3\"}}\n",
        ),
    )
    .unwrap();
    let without_tapes = path_without_tapes(&repo);
    let read = |path: Option<&Path>, tail: Option<&str>| -> serde_json::Value {
        let mut args = vec!["rescue", change_id.as_str(), "--transcript", "--json"];
        if let Some(tail) = tail {
            args.extend(["--tail", tail]);
        }
        let mut command = repo.arc(&worktree);
        if let Some(path) = path {
            command.env("PATH", path);
        }
        let output = stdout(command.args(&args));
        serde_json::from_str(&output).unwrap()
    };

    let whole = read(None, None);
    assert_eq!(whole["transcript"]["source"], "tapes");
    assert_eq!(whole["transcript"]["count"], 4);
    let texts: Vec<&str> = whole["transcript"]["turns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|turn| turn["text"].as_str().unwrap())
        .collect();
    assert_eq!(texts, ["q1", "q2", "q3", "a3"]);

    let tail = read(None, Some("3"));
    assert_eq!(tail["transcript"]["count"], 3);
    let tail_texts: Vec<&str> = tail["transcript"]["turns"]
        .as_array()
        .unwrap()
        .iter()
        .map(|turn| turn["text"].as_str().unwrap())
        .collect();
    assert_eq!(tail_texts, ["q2", "q3", "a3"]);
    assert_eq!(
        without_claim_age(read(Some(&without_tapes), None)),
        without_claim_age(whole)
    );
    assert_eq!(
        without_claim_age(read(Some(&without_tapes), Some("3"))),
        without_claim_age(tail)
    );
}

/// A recording whose newest operator turn lies before the read window reports
/// the turns the window holds, the bound the answer rests on, and a cause a
/// machine consumer can read.
#[test]
fn transcript_reports_text_outside_the_read_window() {
    let repo = Repo::new();
    let session = "bound-dead-session";
    let (_, worktree) = begin(&repo, "bound-transcript");
    claim_from_session(&repo, "bound-transcript", "claude", session);
    let project = repo.home.join(".claude/projects/-test-repo");
    fs::create_dir_all(&project).unwrap();

    let mut recording = String::from(
        "{\"type\":\"user\",\"timestamp\":\"1\",\"message\":{\"role\":\"user\",\"content\":\"the newest operator turn\"}}\n",
    );
    let filler = format!(
        "{{\"type\":\"assistant\",\"timestamp\":\"0\",\"message\":{{\"role\":\"tool\",\"content\":\"{}\"}}}}\n",
        "x".repeat(512)
    );
    while recording.len() < 5 * 1024 * 1024 {
        recording.push_str(&filler);
    }
    fs::write(project.join(format!("{session}.jsonl")), recording).unwrap();

    let without_tapes = path_without_tapes(&repo);
    let output = stdout(repo.arc(&worktree).env("PATH", &without_tapes).args([
        "rescue",
        "--transcript",
        "--json",
    ]));
    let value: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(value["transcript"]["count"], 0);
    assert_eq!(value["transcript"]["cause"], "outside-read-bound");
    assert_eq!(value["transcript"]["bound"]["kind"], "file-tail");
    assert_eq!(
        value["transcript"]["bound"]["window_bytes"],
        4 * 1024 * 1024
    );
    assert!(
        value["transcript"]["bound"]["skipped_bytes"]
            .as_u64()
            .unwrap()
            > 0
    );
    assert!(value["transcript"]["turns"].as_array().unwrap().is_empty());

    repo.arc(&worktree)
        .env("PATH", &without_tapes)
        .args(["rescue", "--transcript"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Bound:"))
        .stdout(predicate::str::contains("Outside read bound:"))
        .stdout(predicate::str::contains("earlier bytes were not read"));
}

/// A recording that fits the read window produces no bound-related message.
#[test]
fn short_recording_reports_no_bound() {
    let repo = Repo::new();
    let session = "short-dead-session";
    let (_, worktree) = begin(&repo, "short-transcript");
    claim_from_session(&repo, "short-transcript", "claude", session);
    let project = repo.home.join(".claude/projects/-test-repo");
    fs::create_dir_all(&project).unwrap();
    fs::write(
        project.join(format!("{session}.jsonl")),
        "{\"type\":\"user\",\"timestamp\":\"1\",\"message\":{\"role\":\"user\",\"content\":\"only turn\"}}\n",
    )
    .unwrap();

    repo.arc(&worktree)
        .env("PATH", path_without_tapes(&repo))
        .args(["rescue", "--transcript"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Turns: 1"))
        .stdout(predicate::str::contains("Bound:").not())
        .stdout(predicate::str::contains("Outside read bound:").not());
}

/// An artifact keeps checkpoints rather than a claimed session, so
/// `--transcript` has nothing to read there. The refusal says so in one
/// readable line.
#[test]
fn rescue_refuses_a_transcript_of_an_artifact_in_one_line() {
    let repo = Repo::new();
    let (_, file) = journal_artifact(&repo, "no-transcript", "todo", "# Queued\n");

    let out = repo
        .arc(&repo.root)
        .args(["rescue", &file, "--transcript"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(stderr.contains("its checkpoints"), "{stderr}");
    assert!(
        !stderr.contains("   "),
        "refusal must not carry a run of spaces: {stderr}"
    );
}

#[test]
fn unreadable_rescue_with_long_non_ascii_path_bounds_reason_cleanly() {
    let repo = Repo::new();
    let session = "019f0000-0000-7000-8000-000000000002";
    let non_ascii_home = repo
        .home
        .join("日本語-café-🦀")
        .join("セッション記録-".repeat(10))
        .join("保管庫-é-🚀".repeat(8));
    let day = non_ascii_home.join("sessions/2026/07/20");
    fs::create_dir_all(&day).unwrap();
    let path = day.join(format!("rollout-2026-07-20T00-00-00-{session}.jsonl"));
    fs::write(
        &path,
        format!(
            "{}\n{}\n",
            serde_json::json!({"type":"session_meta","payload":{"id":session}}),
            serde_json::json!({"type":"turn_context","payload":{"model":"gpt-fixture","effort":"high"}}),
        ),
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();

    let (_, worktree) = begin(&repo, "bounded-unreadable-rescue");
    claim_from_session(&repo, "bounded-unreadable-rescue", "codex", session);

    let output = stdout(
        repo.arc(&worktree)
            .env("CODEX_HOME", &non_ascii_home)
            .args(["rescue", "--transcript", "--json"]),
    );
    let value: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(value["transcript"]["cause"], "unreadable", "{value}");
    let reason = value["transcript"]["reason"].as_str().unwrap();
    assert_eq!(reason.chars().count(), 240, "{reason}");
    assert!(reason.contains('…'), "{reason}");
    assert!(!reason.contains('\n'), "{reason}");
    assert!(
        reason.ends_with("open file failed (PermissionDenied)"),
        "{reason}"
    );
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
}

#[test]
fn rescue_surfaces_advisory_t3_delegates_and_drill_down() {
    let repo = Repo::new();
    let env_id = "11111111-2222-4333-8444-555555555555";
    let native_session = "019f0000-0000-7000-8000-000000000010";
    let thread_id = "t3-lead-rescue-1";
    let empty_thread_id = "t3-lead-empty-0";
    let t3_home = repo.home.join(".t3");
    write_t3_delegate_fixture(
        &t3_home,
        Some(env_id),
        &[
            (thread_id, "Lead Thread", "codex", native_session),
            (
                empty_thread_id,
                "Empty Thread",
                "codex",
                "019f0000-0000-7000-8000-000000000011",
            ),
        ],
        &[
            T3FixtureDelegate {
                subagent_id: "sub-1",
                thread_id,
                child_thread_id: Some("t3-child-1"),
                origin: "app_owned",
                status: "running",
                driver: "codex",
            },
            T3FixtureDelegate {
                subagent_id: "sub-2",
                thread_id,
                child_thread_id: Some("t3-child-2"),
                origin: "app_owned",
                status: "completed",
                driver: "claudeAgent",
            },
            T3FixtureDelegate {
                subagent_id: "sub-3",
                thread_id,
                child_thread_id: Some("t3-child-3"),
                origin: "app_owned",
                status: "failed",
                driver: "antigravity",
            },
            T3FixtureDelegate {
                subagent_id: "sub-4",
                thread_id,
                child_thread_id: None,
                origin: "provider_native",
                status: "cancelled",
                driver: "claudeAgent",
            },
            T3FixtureDelegate {
                subagent_id: "sub-5",
                thread_id,
                child_thread_id: None,
                origin: "custom_host",
                status: "waiting",
                driver: "codex",
            },
        ],
    );

    let (change_id, worktree) = begin(&repo, "t3-rescue-delegates");
    claim_from_session(&repo, "t3-rescue-delegates", "codex", native_session);
    age_event(&repo, &change_id, "claim-set", 5);

    let json_out = stdout(repo.arc(&worktree).args(["rescue", "--json"]));
    let value: serde_json::Value = serde_json::from_str(&json_out).unwrap();
    assert_eq!(value["schema"], "arc-rescue/5");
    let expected_cmd = format!("tapes exchange --delegates t3-thread://v2/{env_id}/{thread_id}");
    let delegates = &value["t3_delegates"];
    assert_eq!(delegates["thread_id"], thread_id, "{value}");
    assert_eq!(delegates["basis"], "t3-projection", "{value}");
    assert_eq!(delegates["authoritative"], false, "{value}");
    assert_eq!(delegates["total"], 5, "{value}");
    assert_eq!(delegates["by_status"]["running"], 1, "{value}");
    assert_eq!(delegates["by_status"]["completed"], 1, "{value}");
    assert_eq!(delegates["by_status"]["failed"], 1, "{value}");
    assert_eq!(delegates["by_status"]["cancelled"], 1, "{value}");
    assert_eq!(delegates["by_status"]["waiting"], 1, "{value}");
    assert_eq!(delegates["app_owned"], 3, "{value}");
    assert_eq!(delegates["provider_native"], 1, "{value}");
    assert_eq!(delegates["other_origin"], 1, "{value}");
    assert_eq!(delegates["drill_down_command"], expected_cmd, "{value}");
    // Message projection text must never leak into arc rescue.
    assert!(!json_out.contains("CANARY-T3-MSG"), "{json_out}");

    // Text output surfaces the advisory section and fixed drill-down command.
    let text_out = stdout(repo.arc(&worktree).arg("rescue"));
    assert!(
        text_out.contains("## T3 Delegates (advisory, t3-projection)"),
        "{text_out}"
    );
    assert!(text_out.contains("authoritative: false"), "{text_out}");
    assert!(
        text_out.contains(
            "Recorded counts: 5 total (cancelled: 1, completed: 1, failed: 1, running: 1, waiting: 1; app_owned: 3, provider_native: 1, other: 1)"
        ),
        "{text_out}"
    );
    assert!(text_out.contains(&expected_cmd), "{text_out}");
    assert!(!text_out.contains("CANARY-T3-MSG"), "{text_out}");

    // `--take` preserves the abandoned owner's T3 delegates rather than the rescuer's.
    let take_json = stdout(repo.arc(&worktree).args(["rescue", "--take", "--json"]));
    let take_val: serde_json::Value = serde_json::from_str(&take_json).unwrap();
    assert_eq!(
        take_val["t3_delegates"]["thread_id"], thread_id,
        "{take_val}"
    );
    assert_eq!(take_val["t3_delegates"]["total"], 5, "{take_val}");

    // An unclaimed change with a recorded T3 `session_link` also resolves its T3 thread.
    let link = format!("t3-thread://v2/{env_id}/{thread_id}");
    let out = stdout(
        repo.arc(&repo.root)
            .env("ARC_SESSION_LINK", &link)
            .args(["begin", "t3-link-rescue"]),
    );
    let link_change = opened_change_id(&out);
    let link_json: serde_json::Value = serde_json::from_str(&stdout(repo.arc(&repo.root).args([
        "rescue",
        &link_change,
        "--json",
    ])))
    .unwrap();
    assert_eq!(
        link_json["t3_delegates"]["thread_id"], thread_id,
        "{link_json}"
    );
    assert_eq!(link_json["t3_delegates"]["total"], 5, "{link_json}");

    // A matching T3 thread with zero delegates omits `t3_delegates` cleanly.
    let (_, empty_wt) = begin(&repo, "t3-empty-delegates");
    claim_from_session(
        &repo,
        "t3-empty-delegates",
        "codex",
        "019f0000-0000-7000-8000-000000000011",
    );
    let empty_val: serde_json::Value =
        serde_json::from_str(&stdout(repo.arc(&empty_wt).args(["rescue", "--json"]))).unwrap();
    assert!(empty_val.get("t3_delegates").is_none(), "{empty_val}");
}

#[test]
fn rescue_omits_t3_delegates_cleanly_when_store_is_missing_unreadable_or_mismatched() {
    let repo = Repo::new();
    let native_session = "019f0000-0000-7000-8000-000000000020";
    let (_, worktree) = begin(&repo, "t3-broken-store");
    claim_from_session(&repo, "t3-broken-store", "codex", native_session);

    // 1. Missing T3 store.
    let out = repo
        .arc(&worktree)
        .args(["rescue", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(
        out.stderr.is_empty(),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let val: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(val.get("t3_delegates").is_none(), "{val}");

    // 2. Corrupt / unreadable SQLite file.
    let userdata = repo.home.join(".t3/userdata");
    fs::create_dir_all(&userdata).unwrap();
    let db = userdata.join("statev2.sqlite");
    fs::write(&db, b"not a valid sqlite database\x00\xff").unwrap();
    let out = repo
        .arc(&worktree)
        .args(["rescue", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(
        out.stderr.is_empty(),
        "unexpected stderr on corrupt T3 db: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let val: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(val.get("t3_delegates").is_none(), "{val}");

    // 3. Schema-mismatched SQLite DB (missing `orchestration_v2_projection_subagents`).
    let _ = fs::remove_file(&db);
    let created = Command::new("sqlite3")
        .arg(&db)
        .arg(
            "CREATE TABLE orchestration_v2_projection_threads (thread_id TEXT PRIMARY KEY, title TEXT, updated_at TEXT);
             CREATE TABLE orchestration_v2_projection_provider_threads (provider_thread_id TEXT, thread_id TEXT, payload_json TEXT);
             INSERT INTO orchestration_v2_projection_threads VALUES ('t-mismatch', 'Mismatch', '2026-12-13T00:00:00Z');
             INSERT INTO orchestration_v2_projection_provider_threads VALUES ('pt-1', 't-mismatch', '{\"nativeThreadRef\":{\"driver\":\"codex\",\"nativeId\":\"019f0000-0000-7000-8000-000000000020\"}}');",
        )
        .status()
        .unwrap();
    assert!(created.success());
    let out = repo
        .arc(&worktree)
        .args(["rescue", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(
        out.stderr.is_empty(),
        "unexpected stderr on schema-mismatched T3 db: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let val: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(val.get("t3_delegates").is_none(), "{val}");
}

/// Negative control: `arc env` and ledger/journal writes must NEVER consult
/// T3 projection delegate status for identity attribution or child stop
/// evidence, even when the active native session has running `app_owned` T3
/// delegates in `statev2.sqlite`.
#[test]
fn env_and_writes_never_use_t3_delegates_as_attribution_or_stop_evidence() {
    let repo = Repo::new();
    let session = "11111111-2222-3333-4444-000000000099";
    let env_id = "22222222-2222-4333-8444-555555555555";
    let thread_id = "t3-lead-neg-control";

    // Native Claude recording with NO native subagents.
    let claude_dir = repo.home.join(".claude/projects/-fixture");
    fs::create_dir_all(&claude_dir).unwrap();
    fs::write(
        claude_dir.join(format!("{session}.jsonl")),
        format!(
            "{}\n{}\n",
            serde_json::json!({
                "type": "user",
                "sessionId": session,
                "cwd": repo.root,
                "timestamp": "2026-12-13T00:00:00Z",
                "message": { "role": "user", "content": "work" }
            }),
            serde_json::json!({
                "type": "assistant",
                "sessionId": session,
                "cwd": repo.root,
                "timestamp": "2026-12-13T00:00:05Z",
                "message": {
                    "id": "msg_1",
                    "role": "assistant",
                    "model": "claude-opus-4-6",
                    "content": [{ "type": "text", "text": "done" }]
                }
            })
        ),
    )
    .unwrap();

    // T3 projection maps this Claude session to a thread with a RUNNING app_owned delegate.
    write_t3_delegate_fixture(
        &repo.home.join(".t3"),
        Some(env_id),
        &[(thread_id, "Lead Claude Thread", "claudeAgent", session)],
        &[T3FixtureDelegate {
            subagent_id: "sub-running-app-owned",
            thread_id,
            child_thread_id: Some("t3-child-running"),
            origin: "app_owned",
            status: "running",
            driver: "codex",
        }],
    );

    // 1. `arc env` must resolve native Claude identity cleanly with zero T3 advisory reads.
    let env_out = repo
        .arc(&repo.root)
        .env_remove("ARC_HARNESS")
        .env_remove("ARC_SESSION")
        .env_remove("ARC_TEST_FIXTURE_IDENTITY")
        .env("CLAUDE_SESSION_ID", session)
        .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
        .env("ARC_TRACE", "1")
        .arg("env")
        .output()
        .unwrap();
    assert!(env_out.status.success(), "{env_out:?}");
    let env_stdout = String::from_utf8_lossy(&env_out.stdout);
    let env_stderr = String::from_utf8_lossy(&env_out.stderr);
    assert!(
        env_stdout.contains(&format!("ARC_HARNESS='claude' ARC_SESSION='{session}'")),
        "{env_stdout}"
    );
    assert!(
        !env_stdout.contains("stop evidence") && !env_stdout.contains("unfinished"),
        "T3 app_owned delegates must never trigger stop-evidence warnings in arc env: {env_stdout}"
    );
    assert!(
        !env_stderr.contains("t3_advisory_reads"),
        "arc env must make zero T3 advisory reads: {env_stderr}"
    );

    // 2. Ledger snapshot and journal write under that session succeed without T3 reads or attribution interference.
    let (_, wt) = begin(&repo, "t3-neg-write");
    repo.commit(&wt, "work.txt", "content\n", "feat: work");
    let snap_out = repo
        .arc(&wt)
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", session)
        .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
        .env("ARC_TRACE", "1")
        .args(["snapshot", "t3-neg-write"])
        .output()
        .unwrap();
    assert!(snap_out.status.success(), "{snap_out:?}");
    assert!(
        !String::from_utf8_lossy(&snap_out.stderr).contains("t3_advisory_reads"),
        "arc snapshot must make zero T3 advisory reads: {}",
        String::from_utf8_lossy(&snap_out.stderr)
    );

    let note_out = repo
        .arc(&repo.root)
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", session)
        .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
        .env("ARC_TRACE", "1")
        .args(["journal", "note", "t3-neg-note", "--body-file", "-"])
        .write_stdin("# Note\n\nBody.\n")
        .output()
        .unwrap();
    assert!(note_out.status.success(), "{note_out:?}");
    assert!(
        !String::from_utf8_lossy(&note_out.stderr).contains("t3_advisory_reads"),
        "arc journal note must make zero T3 advisory reads: {}",
        String::from_utf8_lossy(&note_out.stderr)
    );
}
