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
        .args(["catchup", &change_id, "--transcript"])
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
        .args(["catchup", "--transcript"])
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
        .args(["catchup", "--transcript"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Uncommitted edits: absent"));
    fs::write(worktree.join("uncommitted.txt"), "work\n").unwrap();
    repo.arc(&worktree)
        .args(["catchup", "--transcript"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Uncommitted edits: present"));
}

#[test]
fn rescue_reports_missing_patchset_without_head_drift() {
    let repo = Repo::new();
    let (_, worktree) = begin(&repo, "no-patchset-rescue");

    repo.arc(&worktree)
        .args(["catchup", "--transcript"])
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
        .args(["claim", "--take"])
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
        .args(["claim", "--take"])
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
        .args(["claim", "--take"])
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
    let output = stdout(
        repo.arc(&worktree)
            .args(["catchup", "--transcript", "--json"]),
    );
    let value: serde_json::Value = serde_json::from_str(&output).unwrap();

    assert_eq!(value["schema"], "arc-rescue/5");
    assert!(value.get("transcript").is_some(), "{value}");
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
        let output =
            stdout(command.args(["catchup", change_id.as_str(), "--transcript", "--json"]));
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
        .args(["catchup", change_id.as_str(), "--transcript"])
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
                .args(["catchup", "--transcript", "--tail", "3", "--json"]),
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
        "catchup",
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
            .args(["catchup", "--transcript", "--json"]),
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
            .args(["catchup", "--transcript", "--json"]),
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
        "catchup",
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
        .args(["catchup", "--transcript"])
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
        "catchup",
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
        .args(["catchup", "--transcript"])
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
        .args(["catchup", "--transcript"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Unavailable: no recording of the claimed session in its harness's store",
        ));

    let output = stdout(
        repo.arc(&worktree)
            .env("PATH", path_without_tapes(&repo))
            .args(["catchup", "--transcript", "--json"]),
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
        .args(["catchup", "--transcript"])
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "Unavailable: claim harness/session is unknown",
        ));

    let output = stdout(
        repo.arc(&worktree)
            .args(["catchup", "--transcript", "--json"]),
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
            .args(["catchup", "--transcript", "--json"]),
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
        let mut args = vec!["catchup", change_id.as_str(), "--transcript", "--json"];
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
        "catchup",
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
        .args(["catchup", "--transcript"])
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
        .args(["catchup", "--transcript"])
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
        .args(["catchup", &file, "--transcript"])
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
            .args(["catchup", "--transcript", "--json"]),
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

    let json_out = stdout(
        repo.arc(&worktree)
            .args(["catchup", "--transcript", "--json"]),
    );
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
    let text_out = stdout(repo.arc(&worktree).args(["catchup", "--transcript"]));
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
    let take_json = stdout(repo.arc(&worktree).args(["claim", "--take", "--json"]));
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
        "catchup",
        &link_change,
        "--transcript",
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
    let empty_val: serde_json::Value = serde_json::from_str(&stdout(repo.arc(&empty_wt).args([
        "catchup",
        "--transcript",
        "--json",
    ])))
    .unwrap();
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
        .args(["catchup", "--transcript", "--json"])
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
        .args(["catchup", "--transcript", "--json"])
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
        .args(["catchup", "--transcript", "--json"])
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

/// Claim: When multiple native sessions share a single T3 thread with full
/// projection tables, `arc catchup` scopes delegate counts to each session's
/// `parent_provider_thread_id` and omits the advisory for sessions on the same
/// thread that dispatched zero delegates.
#[test]
fn catchup_scopes_t3_delegates_per_session_on_shared_t3_thread() {
    let repo = Repo::new();
    let env_id = "55555555-2222-4333-8444-555555555555";
    let thread_id = "t3-shared-lead";
    let opus_session = "11111111-2222-3333-4444-000000000077";
    let codex_session = "019f0000-0000-7000-8000-000000000088";

    // Write native recordings for both sessions in this project so `arc catchup` shows both.
    let claude_dir = repo.home.join(".claude/projects/-fixture");
    fs::create_dir_all(&claude_dir).unwrap();
    fs::write(
        claude_dir.join(format!("{opus_session}.jsonl")),
        format!(
            "{}\n",
            serde_json::json!({
                "type": "user",
                "sessionId": opus_session,
                "cwd": repo.root,
                "timestamp": "2026-12-13T00:05:00Z",
                "message": { "role": "user", "content": "lead work" }
            })
        ),
    )
    .unwrap();
    let codex_dir = repo.home.join(".codex/sessions/2026/12/13");
    fs::create_dir_all(&codex_dir).unwrap();
    fs::write(
        codex_dir.join(format!("rollout-2026-12-13T00-06-00-{codex_session}.jsonl")),
        format!(
            "{}\n{}\n",
            serde_json::json!({
                "timestamp": "2026-12-13T00:06:00Z",
                "type": "session_meta",
                "payload": { "id": codex_session, "cwd": repo.root }
            }),
            serde_json::json!({
                "timestamp": "2026-12-13T00:06:01Z",
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "user",
                    "content": [{ "type": "input_text", "text": "incoming lead" }]
                }
            })
        ),
    )
    .unwrap();

    // Full T3 projection schema (including turn_items & runs) with two provider sessions on one thread.
    let userdata = repo.home.join(".t3/userdata");
    fs::create_dir_all(&userdata).unwrap();
    fs::write(userdata.join("environment-id"), format!("{env_id}\n")).unwrap();
    let db = userdata.join("statev2.sqlite");
    let sql = format!(
        "CREATE TABLE orchestration_v2_projection_threads (
            thread_id TEXT PRIMARY KEY,
            title TEXT NOT NULL,
            default_provider TEXT,
            active_provider_thread_id TEXT,
            deleted_at TEXT,
            updated_at TEXT NOT NULL,
            payload_json TEXT NOT NULL
         );
         CREATE TABLE orchestration_v2_projection_provider_threads (
            provider_thread_id TEXT PRIMARY KEY,
            thread_id TEXT NOT NULL,
            last_run_ordinal INTEGER,
            payload_json TEXT NOT NULL
         );
         CREATE TABLE orchestration_v2_projection_messages (
            message_id TEXT PRIMARY KEY,
            thread_id TEXT NOT NULL,
            role TEXT NOT NULL,
            created_at TEXT NOT NULL,
            payload_json TEXT NOT NULL
         );
         CREATE TABLE orchestration_v2_projection_turn_items (
            turn_item_id TEXT PRIMARY KEY,
            thread_id TEXT NOT NULL,
            provider_thread_id TEXT,
            provider_turn_id TEXT,
            ordinal INTEGER NOT NULL,
            type TEXT NOT NULL,
            payload_json TEXT NOT NULL
         );
         CREATE TABLE orchestration_v2_projection_runs (
            run_id TEXT PRIMARY KEY,
            thread_id TEXT NOT NULL,
            provider_thread_id TEXT
         );
         CREATE TABLE orchestration_v2_projection_subagents (
            subagent_id TEXT PRIMARY KEY,
            thread_id TEXT NOT NULL,
            run_id TEXT,
            provider_thread_id TEXT,
            child_thread_id TEXT,
            origin TEXT NOT NULL,
            status TEXT NOT NULL,
            started_at TEXT,
            completed_at TEXT,
            updated_at TEXT NOT NULL,
            driver TEXT,
            provider_instance_id TEXT,
            completion_delivery_state TEXT
         );
         INSERT INTO orchestration_v2_projection_threads VALUES
            ('{thread_id}', 'Shared Lead Thread', 'codex', 'pt-codex', NULL, '2026-12-13T00:06:00Z', '{{}}');
         INSERT INTO orchestration_v2_projection_provider_threads VALUES
            ('pt-old', '{thread_id}', 1, '{{\"nativeThreadRef\":{{\"driver\":\"claudeAgent\",\"nativeId\":\"old-sess\"}}}}'),
            ('pt-opus', '{thread_id}', 2, '{{\"nativeThreadRef\":{{\"driver\":\"claudeAgent\",\"nativeId\":\"{opus_session}\"}}}}'),
            ('pt-codex', '{thread_id}', 3, '{{\"nativeThreadRef\":{{\"driver\":\"codex\",\"nativeId\":\"{codex_session}\"}}}}');
         INSERT INTO orchestration_v2_projection_messages VALUES
            ('m1', '{thread_id}', 'user', '2026-12-13T00:00:00Z', '{{\"text\":\"CANARY-T3-MSG\"}}');
         INSERT INTO orchestration_v2_projection_runs VALUES
            ('run-old', '{thread_id}', 'pt-old'),
            ('run-opus', '{thread_id}', 'pt-opus');
         INSERT INTO orchestration_v2_projection_subagents VALUES
            ('sub-old-1', '{thread_id}', 'run-old', 'pt-old', NULL, 'app_owned', 'completed', '2026-12-13T00:01:00Z', '2026-12-13T00:02:00Z', '2026-12-13T00:02:00Z', 'codex', 'inst-1', 'delivered'),
            ('sub-old-2', '{thread_id}', 'run-old', 'pt-old', NULL, 'app_owned', 'completed', '2026-12-13T00:01:00Z', '2026-12-13T00:02:00Z', '2026-12-13T00:02:00Z', 'codex', 'inst-1', 'delivered'),
            ('sub-old-3', '{thread_id}', 'run-old', 'pt-old', NULL, 'app_owned', 'completed', '2026-12-13T00:01:00Z', '2026-12-13T00:02:00Z', '2026-12-13T00:02:00Z', 'codex', 'inst-1', 'delivered'),
            ('sub-opus-1', '{thread_id}', 'run-opus', 'pt-opus', NULL, 'app_owned', 'running', '2026-12-13T00:05:00Z', NULL, '2026-12-13T00:05:30Z', 'antigravity', 'inst-1', 'pending'),
            ('sub-opus-2', '{thread_id}', 'run-opus', 'pt-opus', NULL, 'app_owned', 'running', '2026-12-13T00:05:00Z', NULL, '2026-12-13T00:05:30Z', 'antigravity', 'inst-1', 'pending');"
    );
    let status = Command::new("sqlite3").arg(&db).arg(&sql).status().unwrap();
    assert!(status.success());

    let json_out = stdout(
        repo.arc(&repo.root)
            .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
            .env("CODEX_HOME", repo.home.join(".codex"))
            .args(["catchup", "--json"]),
    );
    assert!(!json_out.contains("CANARY-T3-MSG"), "{json_out}");
    let val: serde_json::Value = serde_json::from_str(&json_out).unwrap();
    let sessions = val["recent_sessions"].as_array().unwrap();

    let opus_row = sessions
        .iter()
        .find(|r| r["harness"] == "claude" && r["session"] == opus_session)
        .unwrap_or_else(|| panic!("missing opus session in {val}"));
    let opus_adv = &opus_row["t3_delegates"];
    assert_eq!(opus_adv["scope"], "session", "{opus_row}");
    assert_eq!(opus_adv["total"], 2, "{opus_row}");
    assert_eq!(opus_adv["thread_total"], 5, "{opus_row}");
    assert_eq!(opus_adv["by_status"]["running"], 2, "{opus_row}");

    let codex_row = sessions
        .iter()
        .find(|r| r["harness"] == "codex" && r["session"] == codex_session)
        .unwrap_or_else(|| panic!("missing codex session in {val}"));
    assert!(
        codex_row.get("t3_delegates").is_none(),
        "incoming session with 0 delegates must not inherit thread-wide counts: {codex_row}"
    );

    let text_out = stdout(
        repo.arc(&repo.root)
            .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
            .env("CODEX_HOME", repo.home.join(".codex"))
            .arg("catchup"),
    );
    assert!(
        text_out.contains(
            "t3 delegates (advisory, t3-projection, session): 2 total (running: 2) [thread: 5 total]"
        ),
        "{text_out}"
    );
    assert!(!text_out.contains("CANARY-T3-MSG"), "{text_out}");
}

/// Claim: `arc status` and `arc show` surface non-authoritative running T3
/// delegates for open changes without altering `next_action`, ownership, or
/// `arc resume --startup`'s zero-T3-read boundary.
#[test]
fn status_and_show_surface_advisory_running_t3_delegates_without_affecting_next_action() {
    let repo = Repo::new();
    let env_id = "66666666-2222-4333-8444-555555555555";
    let thread_id = "t3-status-lead";
    let lead_session = "11111111-2222-4333-8444-000000000066";
    let link = format!("t3-thread://v2/{env_id}/{thread_id}");

    let out = stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "claude")
            .env("ARC_SESSION", lead_session)
            .env("ARC_SESSION_LINK", &link)
            .args(["begin", "ext-report-s1"]),
    );
    let change_id = opened_change_id(&out);
    let wt = repo.home.join(".worktrees/repo-ext-report-s1");

    let userdata = repo.home.join(".t3/userdata");
    fs::create_dir_all(&userdata).unwrap();
    fs::write(userdata.join("environment-id"), format!("{env_id}\n")).unwrap();
    let db = userdata.join("statev2.sqlite");
    let sql = format!(
        "CREATE TABLE orchestration_v2_projection_threads (
            thread_id TEXT PRIMARY KEY,
            title TEXT NOT NULL,
            default_provider TEXT,
            active_provider_thread_id TEXT,
            deleted_at TEXT,
            updated_at TEXT NOT NULL,
            payload_json TEXT NOT NULL
         );
         CREATE TABLE orchestration_v2_projection_provider_threads (
            provider_thread_id TEXT PRIMARY KEY,
            thread_id TEXT NOT NULL,
            last_run_ordinal INTEGER,
            payload_json TEXT NOT NULL
         );
         CREATE TABLE orchestration_v2_projection_subagents (
            subagent_id TEXT PRIMARY KEY,
            thread_id TEXT NOT NULL,
            run_id TEXT,
            provider_thread_id TEXT,
            child_thread_id TEXT,
            origin TEXT NOT NULL,
            status TEXT NOT NULL,
            started_at TEXT,
            completed_at TEXT,
            updated_at TEXT NOT NULL,
            driver TEXT,
            provider_instance_id TEXT,
            completion_delivery_state TEXT
         );
         INSERT INTO orchestration_v2_projection_threads VALUES
            ('{thread_id}', 'Lead', 'claudeAgent', 'pt-lead', NULL, '2026-12-13T00:00:00Z', '{{}}'),
            ('child-s1', 'Implement ext-report-s1 fix', 'antigravity', 'pt-c1', NULL, '2026-12-13T00:01:00Z', '{{}}'),
            ('child-s2', 'Implement ext-report-s2 fix', 'antigravity', 'pt-c2', NULL, '2026-12-13T00:01:00Z', '{{}}'),
            ('child-done', 'Finished ext-report-s1 check', 'antigravity', 'pt-c3', NULL, '2026-12-13T00:01:00Z', '{{}}');
         INSERT INTO orchestration_v2_projection_provider_threads VALUES
            ('pt-lead', '{thread_id}', 1, '{{\"nativeThreadRef\":{{\"driver\":\"claudeAgent\",\"nativeId\":\"{lead_session}\"}}}}');
         INSERT INTO orchestration_v2_projection_subagents VALUES
            ('sub-1', '{thread_id}', 'r1', 'pt-lead', 'child-s1', 'app_owned', 'running', '2026-12-13T00:01:00Z', NULL, '2026-12-13T00:02:00Z', 'antigravity', 'inst-1', 'pending'),
            ('sub-2', '{thread_id}', 'r1', 'pt-lead', 'child-s2', 'app_owned', 'running', '2026-12-13T00:01:00Z', NULL, '2026-12-13T00:02:00Z', 'antigravity', 'inst-1', 'pending'),
            ('sub-3', '{thread_id}', 'r1', 'pt-lead', 'child-done', 'app_owned', 'completed', '2026-12-13T00:00:30Z', '2026-12-13T00:01:00Z', '2026-12-13T00:01:00Z', 'antigravity', 'inst-1', 'delivered');"
    );
    let status_cmd = Command::new("sqlite3").arg(&db).arg(&sql).status().unwrap();
    assert!(status_cmd.success());

    let status_json: serde_json::Value =
        serde_json::from_str(&stdout(repo.arc(&repo.root).args(["status", &change_id]))).unwrap();
    assert_eq!(status_json["schema"], "arc-status/27");
    assert_eq!(status_json["next_action"], "snapshot");
    assert!(status_json["assigned_to"].is_null());
    assert!(status_json["claim"].is_null());
    let t3 = &status_json["t3_delegates"];
    assert_eq!(t3["basis"], "t3-projection", "{status_json}");
    assert_eq!(t3["authoritative"], false, "{status_json}");
    assert_eq!(t3["thread_id"], thread_id, "{status_json}");
    assert_eq!(t3["running_count"], 2, "{status_json}");
    assert_eq!(t3["matched"].as_array().unwrap().len(), 1, "{t3}");
    assert_eq!(t3["matched"][0]["subagent_id"], "sub-1", "{t3}");
    assert_eq!(t3["matched"][0]["matched_by"], "title_match", "{t3}");
    assert_eq!(t3["thread_running"].as_array().unwrap().len(), 1, "{t3}");
    assert_eq!(t3["thread_running"][0]["subagent_id"], "sub-2", "{t3}");
    assert_eq!(
        t3["drill_down_command"],
        format!("tapes exchange --delegates {link}")
    );

    let show_md = stdout(repo.arc(&repo.root).args(["show", &change_id]));
    assert!(
        show_md.contains("Advisory (t3-projection): 2 running T3 delegates"),
        "{show_md}"
    );
    assert!(
        show_md.contains("## T3 Delegates (advisory, t3-projection)"),
        "{show_md}"
    );
    assert!(show_md.contains("Implement ext-report-s1 fix"), "{show_md}");
    assert!(show_md.contains("Implement ext-report-s2 fix"), "{show_md}");
    assert!(
        show_md.contains(&format!("tapes exchange --delegates {link}")),
        "{show_md}"
    );

    let show_json: serde_json::Value = serde_json::from_str(&stdout(
        repo.arc(&repo.root).args(["show", &change_id, "--json"]),
    ))
    .unwrap();
    assert_eq!(show_json["t3_delegates"]["running_count"], 2, "{show_json}");

    // `arc resume --startup` MUST still make zero T3 reads and emit no `t3_delegates`.
    let startup_out = repo
        .arc(&wt)
        .env("ARC_TRACE", "1")
        .args(["catchup", "--startup", "--json"])
        .output()
        .unwrap();
    assert!(startup_out.status.success(), "{startup_out:?}");
    let startup_stdout = String::from_utf8_lossy(&startup_out.stdout);
    let startup_stderr = String::from_utf8_lossy(&startup_out.stderr);
    assert!(!startup_stdout.contains("t3_delegates"), "{startup_stdout}");
    assert!(
        !startup_stderr.contains("t3_advisory_reads"),
        "{startup_stderr}"
    );
}

/// Claim: Session-level `arc rescue --session` and bare `arc rescue` fallback
/// surface session identity, recent journal artifacts, open workbenches (with
/// recent files on disk), artifact claims, active lanes, advisory T3 delegates
/// (running and failed first), and optional `--transcript`, while refusing
/// `--take` cleanly and keeping missing explicit change errors intact.
#[test]
fn session_rescue_surfaces_planning_context_and_refuses_take() {
    let repo = Repo::new();
    let env_id = "77777777-2222-4333-8444-555555555555";
    let thread_id = "t3-planning-lead";
    let lead_session = "opus-planning-session-1";
    let link = format!("t3-thread://v2/{env_id}/{thread_id}");

    // Write a plan and a discussion under the interrupted lead session.
    let plan_out = stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "claude")
            .env("ARC_SESSION", lead_session)
            .env("ARC_SESSION_LINK", &link)
            .args(["journal", "plan", "onboard-fixes", "--body-file", "-"])
            .write_stdin("# Onboard Fixes Plan\n\nFix onboarding friction.\n"),
    );
    let plan_file = Path::new(plan_out.lines().last().unwrap().trim())
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "claude")
            .env("ARC_SESSION", lead_session)
            .args([
                "journal",
                "note",
                "rescue-design",
                "--kind",
                "discussion",
                "--body-file",
                "-",
            ])
            .write_stdin("# Rescue Design\n\nSession-level rescue.\n"),
    );

    // Open a workbench under the lead session and drop a scratch file into it.
    let wb_out = stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "claude")
            .env("ARC_SESSION", lead_session)
            .args([
                "journal",
                "workbench",
                "planning-scratch",
                "--purpose",
                "Prototype rescue design",
            ]),
    );
    let wb_path = wb_out.lines().last().unwrap().trim().to_string();
    fs::write(Path::new(&wb_path).join("notes.md"), "in-flight notes\n").unwrap();

    // Claim the plan artifact and open a lane under the lead session.
    repo.arc(&repo.root)
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", lead_session)
        .args(["claim", &plan_file])
        .assert()
        .success();
    repo.arc(&repo.root)
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", lead_session)
        .args(["journal", "lane", "open", "onboard-planning"])
        .assert()
        .success();

    // Write a native Claude recording for `--transcript`.
    let claude_dir = repo.home.join(".claude/projects/-fixture");
    fs::create_dir_all(&claude_dir).unwrap();
    fs::write(
        claude_dir.join(format!("{lead_session}.jsonl")),
        concat!(
            "{\"type\":\"user\",\"timestamp\":\"2026-12-13T00:00:00Z\",\"message\":{\"role\":\"user\",\"content\":\"draft the rescue plan\"}}\n",
            "{\"type\":\"assistant\",\"timestamp\":\"2026-12-13T00:00:05Z\",\"message\":{\"role\":\"assistant\",\"content\":\"started workbench and dispatched slices\"}}\n"
        ),
    )
    .unwrap();

    // Seed T3 SQLite DB with running, failed, and completed delegates.
    let userdata = repo.home.join(".t3/userdata");
    fs::create_dir_all(&userdata).unwrap();
    fs::write(userdata.join("environment-id"), format!("{env_id}\n")).unwrap();
    let db = userdata.join("statev2.sqlite");
    let sql = format!(
        "CREATE TABLE orchestration_v2_projection_threads (
            thread_id TEXT PRIMARY KEY,
            title TEXT NOT NULL,
            default_provider TEXT,
            active_provider_thread_id TEXT,
            deleted_at TEXT,
            updated_at TEXT NOT NULL,
            payload_json TEXT NOT NULL
         );
         CREATE TABLE orchestration_v2_projection_provider_threads (
            provider_thread_id TEXT PRIMARY KEY,
            thread_id TEXT NOT NULL,
            last_run_ordinal INTEGER,
            payload_json TEXT NOT NULL
         );
         CREATE TABLE orchestration_v2_projection_subagents (
            subagent_id TEXT PRIMARY KEY,
            thread_id TEXT NOT NULL,
            run_id TEXT,
            provider_thread_id TEXT,
            child_thread_id TEXT,
            origin TEXT NOT NULL,
            status TEXT NOT NULL,
            started_at TEXT,
            completed_at TEXT,
            updated_at TEXT NOT NULL,
            driver TEXT,
            provider_instance_id TEXT,
            completion_delivery_state TEXT
         );
         INSERT INTO orchestration_v2_projection_threads VALUES
            ('{thread_id}', 'Planning Lead', 'claudeAgent', 'pt-lead', NULL, '2026-12-13T00:00:00Z', '{{}}'),
            ('child-run', 'Slice 1 worker', 'antigravity', 'pt-r', NULL, '2026-12-13T00:01:00Z', '{{}}'),
            ('child-fail', 'Slice 2 worker', 'codex', 'pt-f', NULL, '2026-12-13T00:01:00Z', '{{}}'),
            ('child-ok', 'Slice 3 worker', 'codex', 'pt-o', NULL, '2026-12-13T00:01:00Z', '{{}}');
         INSERT INTO orchestration_v2_projection_provider_threads VALUES
            ('pt-lead', '{thread_id}', 1, '{{\"nativeThreadRef\":{{\"driver\":\"claudeAgent\",\"nativeId\":\"{lead_session}\"}}}}');
         INSERT INTO orchestration_v2_projection_subagents VALUES
            ('sub-fail', '{thread_id}', 'r1', 'pt-lead', 'child-fail', 'app_owned', 'failed', '2026-12-13T00:01:00Z', '2026-12-13T00:02:00Z', '2026-12-13T00:02:00Z', 'codex', 'inst-1', 'pending'),
            ('sub-run', '{thread_id}', 'r1', 'pt-lead', 'child-run', 'app_owned', 'running', '2026-12-13T00:01:00Z', NULL, '2026-12-13T00:03:00Z', 'antigravity', 'inst-2', 'pending'),
            ('sub-ok', '{thread_id}', 'r1', 'pt-lead', 'child-ok', 'app_owned', 'completed', '2026-12-13T00:00:30Z', '2026-12-13T00:01:00Z', '2026-12-13T00:01:00Z', 'codex', 'inst-1', 'delivered');"
    );
    let status_cmd = Command::new("sqlite3").arg(&db).arg(&sql).status().unwrap();
    assert!(status_cmd.success());

    // 1. Explicit `--session` rescue invoked by a different incoming lead.
    let json_out = stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "antigravity")
            .env("ARC_SESSION", "agy-incoming-lead")
            .args([
                "catchup",
                "--session",
                lead_session,
                "--transcript",
                "--json",
            ]),
    );
    let val: serde_json::Value = serde_json::from_str(&json_out).unwrap();
    assert_eq!(val["schema"], "arc-rescue/5", "{val}");
    assert_eq!(val["mode"], "session", "{val}");
    assert_eq!(val["session"]["harness"], "claude", "{val}");
    assert_eq!(val["session"]["session"], lead_session, "{val}");
    assert!(
        val["artifacts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["file"] == plan_file),
        "{val}"
    );
    let wbs = val["workbenches"].as_array().unwrap();
    assert_eq!(wbs.len(), 1, "{val}");
    assert_eq!(wbs[0]["opened_by_session"], true, "{val}");
    assert!(
        wbs[0]["recent_files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f == "notes.md"),
        "{val}"
    );
    assert!(
        val["artifact_claims"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["file"] == plan_file && c["owned_by_session"] == true),
        "{val}"
    );
    assert!(
        val["lanes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["topic"] == "onboard-planning" && l["owned_by_session"] == true),
        "{val}"
    );
    let t3 = &val["t3_delegates"];
    assert_eq!(t3["basis"], "t3-projection", "{t3}");
    assert_eq!(t3["authoritative"], false, "{t3}");
    let highlighted = t3["highlighted"].as_array().unwrap();
    assert_eq!(highlighted.len(), 2, "{t3}");
    assert_eq!(
        highlighted[0]["status"], "running",
        "running must list first: {t3}"
    );
    assert_eq!(highlighted[1]["status"], "failed", "{t3}");
    assert_eq!(val["transcript"]["source"], "tapes", "{val}");
    assert_eq!(val["transcript"]["count"], 2, "{val}");

    // 2. Bare `arc rescue` on master (no open change inferable) falls back to the predecessor session.
    let fallback_text = stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "antigravity")
            .env("ARC_SESSION", "agy-incoming-lead")
            .args(["catchup", "--session"]),
    );
    assert!(
        fallback_text.contains(&format!("# Session Rescue (`claude/{lead_session}`)")),
        "{fallback_text}"
    );
    assert!(
        fallback_text.contains("## Open Workbenches"),
        "{fallback_text}"
    );
    assert!(fallback_text.contains("notes.md"), "{fallback_text}");
    assert!(
        fallback_text.contains("## Artifact Claims"),
        "{fallback_text}"
    );
    assert!(fallback_text.contains("## Active Lanes"), "{fallback_text}");
    assert!(
        fallback_text.contains("## T3 Delegates (advisory, t3-projection)"),
        "{fallback_text}"
    );
    assert!(fallback_text.contains("Slice 1 worker"), "{fallback_text}");

    // 3. Retired `arc rescue` refuses with exit 2; `arc catchup --session` rejects `--take`.
    repo.arc(&repo.root)
        .args(["rescue", "--session", lead_session, "--take"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("arc catchup --session"));
    repo.arc(&repo.root)
        .args(["catchup", "--session", lead_session, "--take"])
        .assert()
        .code(2);

    // 4. Explicit missing change still fails cleanly.
    repo.arc(&repo.root)
        .args(["catchup", "nonexistent-change-xyz"])
        .assert()
        .failure();
}

/// Claim: `arc rescue --transcript` recognizes `antigravity` as a supported
/// session-store harness rather than rejecting it as `unknown-identity`.
#[test]
fn rescue_transcript_recognizes_antigravity_harness() {
    let repo = Repo::new();
    let agy_session = "11111111-2222-4333-8444-555555555555";
    let (_, worktree) = begin(&repo, "agy-transcript-rescue");
    claim_from_session(&repo, "agy-transcript-rescue", "antigravity", agy_session);

    let out = stdout(
        repo.arc(&worktree)
            .args(["catchup", "--transcript", "--json"]),
    );
    let val: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        val["transcript"]["cause"], "no-recording",
        "antigravity must resolve through session_store rather than failing as unknown-identity: {val}"
    );
}

/// Claim: `arc rescue --session` performs a bounded tail inspection even
/// without `--transcript`, surfacing failed turns and unanswered operator
/// requests sanitized to a single line (no newline or control injection),
/// while staying quiet when the recording is absent or cleanly answered.
#[test]
fn session_rescue_surfaces_failed_and_unanswered_last_turn_without_transcript_flag() {
    let repo = Repo::new();
    let failed_session = "019f0000-0000-7000-8000-000000000101";
    let clean_session = "019f0000-0000-7000-8000-000000000102";
    let missing_session = "019f0000-0000-7000-8000-000000000103";

    let codex_home = repo.home.join("codex-rescue-tail");
    let day = codex_home.join("sessions/2026/12/13");
    fs::create_dir_all(&day).unwrap();

    // 1. Codex session that hit a provider quota error on a brand-new operator
    //    request carrying an envelope, control characters, and a second line.
    let failed_lines = [
        serde_json::json!({
            "timestamp": "2026-12-13T10:00:00Z",
            "type": "session_meta",
            "payload": { "id": failed_session, "cwd": repo.root }
        }),
        serde_json::json!({
            "timestamp": "2026-12-13T10:01:00Z",
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "user",
                "content": [{
                    "type": "input_text",
                    "text": "<environment_context>hidden</environment_context>\n\nShip \x1b[31mSlice 1\r\x07 now\nDo not inject this second line"
                }]
            }
        }),
        serde_json::json!({
            "timestamp": "2026-12-13T10:01:02Z",
            "type": "event_msg",
            "payload": {
                "type": "task_complete",
                "error": {
                    "codex_error_info": "usage_limit_exceeded",
                    "message": "Provider quota exceeded\nRetry later"
                }
            }
        }),
    ];
    fs::write(
        day.join(format!(
            "rollout-2026-12-13T10-00-00-{failed_session}.jsonl"
        )),
        failed_lines
            .iter()
            .map(|v| v.to_string())
            .collect::<Vec<_>>()
            .join("\n")
            + "\n",
    )
    .unwrap();

    // 2. Cleanly answered Codex session.
    let clean_lines = [
        serde_json::json!({
            "timestamp": "2026-12-13T10:00:00Z",
            "type": "session_meta",
            "payload": { "id": clean_session, "cwd": repo.root }
        }),
        serde_json::json!({
            "timestamp": "2026-12-13T10:02:00Z",
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "user",
                "content": [{ "type": "input_text", "text": "Check status" }]
            }
        }),
        serde_json::json!({
            "timestamp": "2026-12-13T10:02:05Z",
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "assistant",
                "content": [{ "type": "output_text", "text": "Status is green." }]
            }
        }),
    ];
    fs::write(
        day.join(format!("rollout-2026-12-13T10-00-00-{clean_session}.jsonl")),
        clean_lines
            .iter()
            .map(|v| v.to_string())
            .collect::<Vec<_>>()
            .join("\n")
            + "\n",
    )
    .unwrap();

    // Without `--transcript`, failed session surfaces `last_turn` in JSON and text.
    let failed_json: serde_json::Value = serde_json::from_str(&stdout(
        repo.arc(&repo.root).env("CODEX_HOME", &codex_home).args([
            "catchup",
            "--session",
            failed_session,
            "--harness",
            "codex",
            "--json",
        ]),
    ))
    .unwrap();
    assert_eq!(failed_json["schema"], "arc-rescue/5");
    assert!(failed_json.get("transcript").is_none(), "{failed_json}");
    let lt = &failed_json["last_turn"];
    assert_eq!(lt["status"], "failed", "{failed_json}");
    assert_eq!(lt["terminal_outcome"], "usage_limit_exceeded", "{lt}");
    assert_eq!(
        lt["terminal_message"], "Provider quota exceeded Retry later",
        "{lt}"
    );
    assert_eq!(
        lt["unanswered_request"], "Ship [31mSlice 1 now",
        "must strip envelope, collapse controls, and keep only the first line: {lt}"
    );
    assert_eq!(lt["timestamp"], "2026-12-13T10:01:02Z", "{lt}");

    let failed_text = stdout(repo.arc(&repo.root).env("CODEX_HOME", &codex_home).args([
        "catchup",
        "--session",
        failed_session,
        "--harness",
        "codex",
    ]));
    let last_turn_lines: Vec<&str> = failed_text
        .lines()
        .filter(|l| l.starts_with("- Last turn:"))
        .collect();
    assert_eq!(
        last_turn_lines.len(),
        1,
        "expected exactly one sanitized Last turn line:\n{failed_text}"
    );
    assert!(
        last_turn_lines[0].contains("failed")
            && last_turn_lines[0].contains("Provider quota exceeded Retry later")
            && last_turn_lines[0].contains("Ship [31mSlice 1 now"),
        "{}",
        last_turn_lines[0]
    );
    assert!(
        !failed_text.contains("Do not inject this second line"),
        "second line of operator prompt must not leak into Last turn:\n{failed_text}"
    );
    assert!(
        !failed_text.contains('\x1b'),
        "control characters must never reach terminal output:\n{failed_text}"
    );

    // With `--transcript`, both `last_turn` and `transcript` populate from one read.
    let with_tx: serde_json::Value = serde_json::from_str(&stdout(
        repo.arc(&repo.root).env("CODEX_HOME", &codex_home).args([
            "catchup",
            "--session",
            failed_session,
            "--harness",
            "codex",
            "--transcript",
            "--json",
        ]),
    ))
    .unwrap();
    assert_eq!(with_tx["last_turn"]["status"], "failed", "{with_tx}");
    assert_eq!(with_tx["transcript"]["source"], "tapes", "{with_tx}");
    assert_eq!(with_tx["transcript"]["count"], 1, "{with_tx}");

    // Cleanly answered session stays quiet in Markdown while recording `assistant_close` in JSON.
    let clean_json: serde_json::Value = serde_json::from_str(&stdout(
        repo.arc(&repo.root).env("CODEX_HOME", &codex_home).args([
            "catchup",
            "--session",
            clean_session,
            "--harness",
            "codex",
            "--json",
        ]),
    ))
    .unwrap();
    assert_eq!(clean_json["last_turn"]["status"], "assistant_close");
    assert!(clean_json["last_turn"].get("unanswered_request").is_none());
    let clean_text = stdout(repo.arc(&repo.root).env("CODEX_HOME", &codex_home).args([
        "catchup",
        "--session",
        clean_session,
        "--harness",
        "codex",
    ]));
    assert!(
        !clean_text.contains("- Last turn:"),
        "cleanly answered session must stay quiet:\n{clean_text}"
    );

    // Missing recording omits `last_turn` cleanly without failing.
    let missing_json: serde_json::Value = serde_json::from_str(&stdout(
        repo.arc(&repo.root).env("CODEX_HOME", &codex_home).args([
            "catchup",
            "--session",
            missing_session,
            "--harness",
            "codex",
            "--json",
        ]),
    ))
    .unwrap();
    assert!(
        missing_json.get("last_turn").is_none(),
        "absent recording must omit last_turn cleanly: {missing_json}"
    );
}

/// Claim: `arc rescue --session` unpacks the artifact kind (not the topic)
/// from journal filenames and renders non-actionable kinds such as
/// `[conclusion]` without a misleading `/ open` suffix, while actionable open
/// plans render `[plan / open]`.
#[test]
fn session_rescue_unpacks_artifact_kind_and_omits_open_on_non_actionable_kinds() {
    let repo = Repo::new();
    let sess = "artifact-kind-session-1";

    let plan_out = stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "claude")
            .env("ARC_SESSION", sess)
            .args(["journal", "plan", "my-topic-plan", "--body-file", "-"])
            .write_stdin("# Plan Heading\n\nBody.\n"),
    );
    let plan_file = Path::new(plan_out.lines().last().unwrap().trim())
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    let concl_out = stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "claude")
            .env("ARC_SESSION", sess)
            .args([
                "journal",
                "note",
                "my-topic-done",
                "--kind",
                "conclusion",
                "--body-file",
                "-",
            ])
            .write_stdin("# Conclusion Heading\n\nDone.\n"),
    );
    let concl_file = Path::new(concl_out.lines().last().unwrap().trim())
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    let json_val: serde_json::Value = serde_json::from_str(&stdout(repo.arc(&repo.root).args([
        "catchup",
        "--session",
        sess,
        "--harness",
        "claude",
        "--json",
    ])))
    .unwrap();
    let artifacts = json_val["artifacts"].as_array().unwrap();
    let plan = artifacts
        .iter()
        .find(|a| a["file"] == plan_file)
        .unwrap_or_else(|| panic!("missing plan artifact in {json_val}"));
    assert_eq!(plan["kind"], "plan", "{plan}");
    assert_eq!(plan["actionable"], true, "{plan}");
    assert_eq!(plan["open"], true, "{plan}");

    let concl = artifacts
        .iter()
        .find(|a| a["file"] == concl_file)
        .unwrap_or_else(|| panic!("missing conclusion artifact in {json_val}"));
    assert_eq!(concl["kind"], "conclusion", "{concl}");
    assert_eq!(concl["actionable"], false, "{concl}");
    assert_eq!(concl["open"], false, "{concl}");

    let text =
        stdout(
            repo.arc(&repo.root)
                .args(["catchup", "--session", sess, "--harness", "claude"]),
        );
    assert!(
        text.contains(&format!("`{plan_file}` [plan / open]")),
        "open plan must render [plan / open]:\n{text}"
    );
    assert!(
        text.contains(&format!("`{concl_file}` [conclusion] (")),
        "conclusion must render [conclusion] without / open:\n{text}"
    );
    assert!(
        !text.contains("[conclusion / open]") && !text.contains("[my-topic-done / open]"),
        "must never print [conclusion / open] or topic as kind:\n{text}"
    );
}

/// Claim: `arc rescue --session` timestamps delegate rows using `completed_at`
/// / `updated_at` / `started_at` with relative ages and separates running or
/// recent (<1h) failures from older (>1h) unrelated failures.
#[test]
fn session_rescue_timestamps_delegates_and_separates_recent_vs_older_failures() {
    let repo = Repo::new();
    let env_id = "88888888-2222-4333-8444-555555555555";
    let thread_id = "t3-delegate-partition-lead";
    let lead_session = "019f0000-0000-7000-8000-000000000201";

    // Write a Codex recording at a fixed reference timestamp 2026-12-13T12:00:00Z
    // so session `last_activity` is deterministic.
    let codex_home = repo.home.join("codex-delegates");
    let day = codex_home.join("sessions/2026/12/13");
    fs::create_dir_all(&day).unwrap();
    fs::write(
        day.join(format!("rollout-2026-12-13T12-00-00-{lead_session}.jsonl")),
        format!(
            "{}\n{}\n",
            serde_json::json!({
                "timestamp": "2026-12-13T12:00:00Z",
                "type": "session_meta",
                "payload": { "id": lead_session, "cwd": repo.root }
            }),
            serde_json::json!({
                "timestamp": "2026-12-13T12:00:00Z",
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "user",
                    "content": [{ "type": "input_text", "text": "Coordinate delegates" }]
                }
            })
        ),
    )
    .unwrap();

    let userdata = repo.home.join(".t3/userdata");
    fs::create_dir_all(&userdata).unwrap();
    fs::write(userdata.join("environment-id"), format!("{env_id}\n")).unwrap();
    let db = userdata.join("statev2.sqlite");
    let sql = format!(
        "CREATE TABLE orchestration_v2_projection_threads (
            thread_id TEXT PRIMARY KEY,
            title TEXT NOT NULL,
            default_provider TEXT,
            active_provider_thread_id TEXT,
            deleted_at TEXT,
            updated_at TEXT NOT NULL,
            payload_json TEXT NOT NULL
         );
         CREATE TABLE orchestration_v2_projection_provider_threads (
            provider_thread_id TEXT PRIMARY KEY,
            thread_id TEXT NOT NULL,
            last_run_ordinal INTEGER,
            payload_json TEXT NOT NULL
         );
         CREATE TABLE orchestration_v2_projection_subagents (
            subagent_id TEXT PRIMARY KEY,
            thread_id TEXT NOT NULL,
            run_id TEXT,
            provider_thread_id TEXT,
            child_thread_id TEXT,
            origin TEXT NOT NULL,
            status TEXT NOT NULL,
            started_at TEXT,
            completed_at TEXT,
            updated_at TEXT NOT NULL,
            driver TEXT,
            provider_instance_id TEXT,
            completion_delivery_state TEXT
         );
         INSERT INTO orchestration_v2_projection_threads VALUES
            ('{thread_id}', 'Partition Lead', 'codex', 'pt-lead', NULL, '2026-12-13T12:00:00Z', '{{}}'),
            ('child-run', 'Active worker', 'antigravity', 'pt-r', NULL, '2026-12-13T11:59:00Z', '{{}}'),
            ('child-recent-fail', 'Recent failure', 'codex', 'pt-rf', NULL, '2026-12-13T11:58:00Z', '{{}}'),
            ('child-old-fail', 'Stale failure', 'codex', 'pt-of', NULL, '2026-12-13T09:00:00Z', '{{}}');
         INSERT INTO orchestration_v2_projection_provider_threads VALUES
            ('pt-lead', '{thread_id}', 1, '{{\"nativeThreadRef\":{{\"driver\":\"codex\",\"nativeId\":\"{lead_session}\"}}}}');
         INSERT INTO orchestration_v2_projection_subagents VALUES
            ('sub-run', '{thread_id}', 'r1', 'pt-lead', 'child-run', 'app_owned', 'running', '2026-12-13T11:55:00Z', NULL, '2026-12-13T11:59:00Z', 'antigravity', 'inst-1', 'pending'),
            ('sub-recent-fail', '{thread_id}', 'r1', 'pt-lead', 'child-recent-fail', 'app_owned', 'failed', '2026-12-13T11:50:00Z', '2026-12-13T11:58:00Z', '2026-12-13T11:58:10Z', 'codex', 'inst-1', 'pending'),
            ('sub-old-fail', '{thread_id}', 'r1', 'pt-lead', 'child-old-fail', 'app_owned', 'failed', '2026-12-13T08:50:00Z', '2026-12-13T09:00:00Z', '2026-12-13T09:00:05Z', 'codex', 'inst-1', 'delivered');"
    );
    let status_cmd = Command::new("sqlite3").arg(&db).arg(&sql).status().unwrap();
    assert!(status_cmd.success());

    let json_val: serde_json::Value = serde_json::from_str(&stdout(
        repo.arc(&repo.root).env("CODEX_HOME", &codex_home).args([
            "catchup",
            "--session",
            lead_session,
            "--harness",
            "codex",
            "--json",
        ]),
    ))
    .unwrap();
    let t3 = &json_val["t3_delegates"];
    assert_eq!(t3["highlighted"].as_array().unwrap().len(), 3, "{t3}");
    let active_recent = t3["active_or_recent"].as_array().unwrap();
    let older_failed = t3["older_failed"].as_array().unwrap();
    assert_eq!(active_recent.len(), 2, "{t3}");
    assert_eq!(active_recent[0]["subagent_id"], "sub-run", "{t3}");
    assert_eq!(active_recent[1]["subagent_id"], "sub-recent-fail", "{t3}");
    assert_eq!(
        active_recent[1]["completed_at"], "2026-12-13T11:58:00Z",
        "{t3}"
    );
    assert_eq!(older_failed.len(), 1, "{t3}");
    assert_eq!(older_failed[0]["subagent_id"], "sub-old-fail", "{t3}");
    assert_eq!(
        older_failed[0]["completed_at"], "2026-12-13T09:00:00Z",
        "{t3}"
    );

    let text = stdout(repo.arc(&repo.root).env("CODEX_HOME", &codex_home).args([
        "catchup",
        "--session",
        lead_session,
        "--harness",
        "codex",
    ]));
    let active_idx = text
        .find("- Active / recent delegates:")
        .unwrap_or_else(|| panic!("missing active/recent header:\n{text}"));
    let older_idx = text
        .find("- Older failed / interrupted delegates (>1h earlier, 1):")
        .unwrap_or_else(|| panic!("missing older failed header:\n{text}"));
    let active_section = &text[active_idx..older_idx];
    let older_section = &text[older_idx..];

    assert!(
        active_section.contains("Active worker") && active_section.contains("1m ago"),
        "active worker must appear in active section with relative age:\n{active_section}"
    );
    assert!(
        active_section.contains("Recent failure")
            && active_section.contains("2026-12-13T11:58:00Z")
            && active_section.contains("2m ago"),
        "recent failure must appear in active section with completed_at and age:\n{active_section}"
    );
    assert!(
        !active_section.contains("Stale failure"),
        "older failure must not appear in active/recent section:\n{active_section}"
    );
    assert!(
        older_section.contains("Stale failure")
            && older_section.contains("2026-12-13T09:00:00Z")
            && older_section.contains("3h ago"),
        "older failure must appear in older section with completed_at and age:\n{older_section}"
    );
}

#[test]
fn catchup_session_read_only_and_claim_take_release_and_hold_release() {
    let repo = Repo::new();
    repo.arc(&repo.root)
        .env("ARC_HARNESS", "codex")
        .env("ARC_SESSION", "sess-prev-1234")
        .args(["journal", "todo", "resume-me", "--body-file", "-"])
        .write_stdin("Left mid-flight\n")
        .assert()
        .success();

    let session_json = json_stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "codex")
            .env("ARC_SESSION", "sess-next-5678")
            .args(["catchup", "--session", "--json"]),
    );
    assert_eq!(session_json["mode"], "session", "{session_json}");
    assert_eq!(
        session_json["session"]["session"], "sess-prev-1234",
        "{session_json}"
    );
    assert!(
        session_json.get("transcript").is_none_or(|v| v.is_null()),
        "{session_json}"
    );

    let opened = stdout(repo.arc(&repo.root).args(["begin", "take-flow"]));
    let change_id = opened
        .split_whitespace()
        .find(|tok| tok.starts_with("take-flow-"))
        .unwrap()
        .to_string();

    // First session holds a claim with a 1s launch stage budget.
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "alice")
        .env("ARC_HARNESS", "codex")
        .env("ARC_SESSION", "sess-prev-1234")
        .args(["claim", &change_id, "--stage-budget", "launch=1s"])
        .assert()
        .success();

    // Non-stale claim refuses --take (exit 8).
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "bob")
        .env("ARC_HARNESS", "codex")
        .env("ARC_SESSION", "sess-next-5678")
        .args(["claim", &change_id, "--take"])
        .assert()
        .code(8);

    // Once stale, `arc claim --take` displaces the old claim cleanly.
    age_event(&repo, &change_id, "claim-set", 5);
    let take_out = stdout(
        repo.arc(&repo.root)
            .env("ARC_ACTOR", "bob")
            .env("ARC_HARNESS", "codex")
            .env("ARC_SESSION", "sess-next-5678")
            .args(["claim", &change_id, "--take"]),
    );
    assert!(take_out.contains(&change_id), "{take_out}");
    let owner =
        stdout(
            repo.arc(&repo.root)
                .args(["status", &change_id, "--get", "claim.owner.session"]),
        );
    assert_eq!(owner.trim(), "sess-next-5678");

    // `arc claim --release` releases the active claim cleanly.
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "bob")
        .env("ARC_HARNESS", "codex")
        .env("ARC_SESSION", "sess-next-5678")
        .args(["claim", &change_id, "--release"])
        .assert()
        .success();

    // `arc hold --release` lifts a hold cleanly.
    let hold_out =
        stdout(
            repo.arc(&repo.root)
                .args(["hold", &change_id, "--reason", "waiting on upstream"]),
        );
    let hold_id = hold_out.split_whitespace().nth(1).unwrap().to_string();
    let release_out = stdout(repo.arc(&repo.root).args([
        "hold",
        &change_id,
        "--release",
        &hold_id,
        "--reason",
        "upstream landed",
    ]));
    assert!(release_out.contains("released"), "{release_out}");
}

#[test]
fn catchup_reads_artifact_and_change_transcript_read_only() {
    let repo = Repo::new();
    let note_out = stdout(repo.arc(&repo.root).args([
        "journal",
        "note",
        "rescue-parity-art",
        "--title",
        "Rescue Parity Artifact",
    ]));
    let file = Path::new(note_out.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "alice")
        .env("ARC_HARNESS", "codex")
        .env("ARC_SESSION", "sess-artifact-owner")
        .args(["claim", &file])
        .assert()
        .success();

    let art_json = json_stdout(
        repo.arc(&repo.root)
            .env("ARC_ACTOR", "bob")
            .env("ARC_HARNESS", "claude")
            .env("ARC_SESSION", "sess-reader")
            .args(["catchup", &file, "--json"]),
    );
    assert_eq!(art_json["file"], file, "{art_json}");
    assert_eq!(
        art_json["claims"][0]["owner"]["session"], "sess-artifact-owner",
        "catchup <ARTIFACT.md> must not mutate the claim: {art_json}"
    );

    let art_transcript = repo
        .arc(&repo.root)
        .args(["catchup", &file, "--transcript"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&art_transcript.get_output().stderr);
    assert!(stderr.contains("checkpoints"), "{stderr}");

    let (change_id, wt) = begin(&repo, "catchup-transcript");
    let session = "019f0000-0000-7000-8000-000000000077";
    let claude_dir = repo.home.join(".claude/projects/-catchup-tx");
    fs::create_dir_all(&claude_dir).unwrap();
    fs::write(
        claude_dir.join(format!("{session}.jsonl")),
        format!(
            "{}\n{}\n",
            serde_json::json!({
                "type": "user",
                "sessionId": session,
                "cwd": &wt,
                "timestamp": "2026-12-13T00:00:00Z",
                "message": { "role": "user", "content": "first prompt" }
            }),
            serde_json::json!({
                "type": "user",
                "sessionId": session,
                "cwd": &wt,
                "timestamp": "2026-12-13T00:00:05Z",
                "message": { "role": "user", "content": "second prompt" }
            })
        ),
    )
    .unwrap();
    repo.arc(&wt)
        .env("ARC_ACTOR", "alice")
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", session)
        .args(["claim"])
        .assert()
        .success();

    let change_tx = json_stdout(
        repo.arc(&repo.root)
            .env("ARC_ACTOR", "bob")
            .env("ARC_HARNESS", "codex")
            .env("ARC_SESSION", "sess-reader")
            .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
            .args([
                "catchup",
                &change_id,
                "--transcript",
                "--tail",
                "2",
                "--json",
            ]),
    );
    assert_eq!(change_tx["schema"], "arc-rescue/5", "{change_tx}");
    assert_eq!(change_tx["change_id"], change_id, "{change_tx}");
    assert_eq!(
        change_tx["transcript"]["turns"].as_array().unwrap().len(),
        2,
        "{change_tx}"
    );

    // Read-only: claim owner did not change.
    let owner =
        stdout(
            repo.arc(&repo.root)
                .args(["status", &change_id, "--get", "claim.owner.session"]),
        );
    assert_eq!(owner.trim(), session);

    // Bare `arc catchup --transcript` inside a change worktree infers the change read-only.
    let inferred_tx = json_stdout(
        repo.arc(&wt)
            .env("ARC_ACTOR", "bob")
            .env("ARC_HARNESS", "codex")
            .env("ARC_SESSION", "sess-reader")
            .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
            .args(["catchup", "--transcript", "--tail", "1", "--json"]),
    );
    assert_eq!(inferred_tx["schema"], "arc-rescue/5", "{inferred_tx}");
    assert_eq!(inferred_tx["change_id"], change_id, "{inferred_tx}");
    assert_eq!(
        inferred_tx["transcript"]["turns"].as_array().unwrap().len(),
        1,
        "{inferred_tx}"
    );
    let owner_after =
        stdout(
            repo.arc(&repo.root)
                .args(["status", &change_id, "--get", "claim.owner.session"]),
        );
    assert_eq!(owner_after.trim(), session);
}
