use super::common::*;
use predicates::prelude::*;
use std::os::unix::fs::PermissionsExt;

fn recorded_journal_event(repo: &Repo) -> serde_json::Value {
    let dir = stdout(repo.arc(&repo.root).args(["journal", "dir"]));
    let events = fs::read_to_string(Path::new(dir.trim()).join("events.jsonl")).unwrap();
    serde_json::from_str(events.lines().last().unwrap()).unwrap()
}

fn opened_event(repo: &Repo, change_id: &str) -> serde_json::Value {
    if let Ok(entries) = fs::read_dir(event_dir(repo, change_id)) {
        let path = entries.into_iter().next().unwrap().unwrap().path();
        return serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    }
    for entry in fs::read_dir(repo.root.join(".git/arc/imports")).unwrap() {
        let batch: serde_json::Value =
            serde_json::from_slice(&fs::read(entry.unwrap().path()).unwrap()).unwrap();
        if batch["change_id"].as_str() == Some(change_id) {
            if let Some(event) = batch["events"]
                .as_array()
                .unwrap()
                .iter()
                .find(|event| event["event_type"] == "change-opened")
            {
                return event.clone();
            }
        }
    }
    panic!("missing opening event for {change_id}");
}

/// `arc env`'s line for a session the harness's own store backs.
fn corroborated(harness: &str) -> String {
    format!(
        "unset ARC_SESSION_LINK\n# session corroborated: the {harness} session store resolved a recording for this id\n"
    )
}

/// `arc env`'s line for a session id the harness's own store does not hold.
fn uncorroborated(harness: &str) -> String {
    format!(
        "# export ARC_MODEL=<model[#effort]>  # unavailable: no recording for this session in the configured store\nunset ARC_SESSION_LINK\n# session uncorroborated: the {harness} session store resolved no recording for this id\n"
    )
}

/// `arc env`'s lines for a lookup that could not settle, with its reason.
fn unresolved(harness: &str, reason: &str) -> String {
    format!(
        "# export ARC_MODEL=<model[#effort]>  # unavailable: the session store could not resolve or read this id: {reason}\nunset ARC_SESSION_LINK\n# session unresolved: the {harness} session store could not establish whether this id has a readable recording: {reason}\n"
    )
}

/// The reason tapes gives for an OpenCode row whose transcript it cannot read.
const OPENCODE_UNREADABLE: &str =
    "cannot read the recording: opencode database command exited with exit status: 1";

#[test]
fn no_arg_snapshot_stage_and_show_work_inside_change_worktree() {
    let repo = Repo::new();
    let output = stdout(repo.arc(&repo.root).args(["begin", "contextual"]));
    let change_id = opened_change_id(&output);
    let worktree = repo.home.join(".worktrees/repo-contextual");

    repo.arc(&worktree).arg("claim").assert().success();
    repo.arc(&worktree)
        .args(["stage", "started"])
        .assert()
        .success();
    repo.commit(&worktree, "context.txt", "context\n", "test: add context");
    repo.arc(&worktree).arg("snapshot").assert().success();
    repo.arc(&worktree)
        .arg("show")
        .assert()
        .success()
        .stdout(predicate::str::contains(change_id));
}

#[test]
fn no_arg_command_outside_change_worktree_lists_candidates_and_demands_explicit_change() {
    let repo = Repo::new();
    repo.arc(&repo.root)
        .args(["begin", "contextual"])
        .assert()
        .success();

    repo.arc(&repo.root)
        .arg("show")
        .assert()
        .failure()
        .stderr(predicate::str::contains("candidates: (none)"))
        .stderr(predicate::str::contains("pass CHANGE explicitly"));
}

#[test]
fn explicit_change_still_wins_over_worktree_context() {
    let repo = Repo::new();
    repo.arc(&repo.root)
        .args(["begin", "first-context"])
        .assert()
        .success();
    let output = stdout(repo.arc(&repo.root).args(["begin", "second-context"]));
    let second_id = opened_change_id(&output);
    let first_worktree = repo.home.join(".worktrees/repo-first-context");

    repo.arc(&first_worktree)
        .args(["show", "second-context"])
        .assert()
        .success()
        .stdout(predicate::str::contains(second_id));
}

#[test]
fn env_detects_codex_thread_and_prints_exports() {
    let repo = Repo::new();
    repo.arc(&repo.root)
        .arg("env")
        .env_remove("CLAUDE_SESSION_ID")
        .env("CODEX_THREAD_ID", "thread-123")
        .env_remove("OPENCODE_SESSION")
        .env_remove("PI_SESSION_ID")
        .assert()
        .success()
        .stdout(env_output(format!(
            "export ARC_HARNESS='codex' ARC_SESSION='thread-123'\nunset ARC_MODEL\n{}",
            uncorroborated("codex")
        )));
}

/// A tool shell owns its conversation even when its parent exported a
/// different harness session. Each write records the shell that issued it.
#[test]
fn antigravity_shell_attributes_the_conversation_that_owns_the_write() {
    let repo = Repo::new();
    enable_identity_detection(&repo);
    for (id, topic) in [
        ("11111111-2222-4333-8444-000000000001", "first-shell"),
        ("11111111-2222-4333-8444-000000000002", "second-shell"),
    ] {
        let chain = [
            ("outer", "CODEX_THREAD_ID", "inherited"),
            ("inner", "ANTIGRAVITY_CONVERSATION_ID", id),
        ];
        let env = nested_arc(&repo, &chain, &["env"]);
        assert!(env.status.success(), "{env:?}");
        let exports = String::from_utf8(env.stdout).unwrap();
        assert!(
            exports.contains(&format!("ARC_HARNESS='antigravity' ARC_SESSION='{id}'")),
            "{exports}"
        );
        assert!(exports.contains("unset ARC_MODEL"), "{exports}");
        let write = nested_arc(&repo, &chain, &["journal", "log", topic, "event"]);
        assert!(write.status.success(), "{write:?}");
        let event = recorded_journal_event(&repo);
        assert_eq!(event["harness"], "antigravity");
        assert_eq!(event["session"], id);
        assert!(event["model"].is_null(), "{event}");
    }
}

#[test]
fn env_exports_only_a_well_formed_link_for_the_acting_claude_harness() {
    let repo = Repo::new();
    for (id, expected) in [
        ("session_01abc", "https://claude.ai/code/session_01abc"),
        (
            "session_a_staging_b",
            "https://claude-ai.staging.ant.dev/code/session_a_staging_b",
        ),
        (
            "session_a_local_b",
            "http://localhost:4000/code/session_a_local_b",
        ),
    ] {
        let output = stdout(
            repo.arc(&repo.root)
                .arg("env")
                .env("CLAUDE_CODE_SESSION_ID", "claude-session")
                .env("CLAUDE_CODE_BRIDGE_SESSION_ID", id),
        );
        assert!(
            output.contains(&format!("export ARC_SESSION_LINK='{expected}'\n")),
            "{output}"
        );
    }
    for id in [
        None,
        Some("session_"),
        Some("session_abc/other"),
        Some("wrong_abc"),
    ] {
        let mut command = repo.arc(&repo.root);
        command
            .arg("env")
            .env("CLAUDE_CODE_SESSION_ID", "claude-session");
        if let Some(id) = id {
            command.env("CLAUDE_CODE_BRIDGE_SESSION_ID", id);
        }
        assert!(stdout(&mut command).contains("unset ARC_SESSION_LINK\n"));
    }
    let output = stdout(
        repo.arc(&repo.root)
            .arg("env")
            .env("CODEX_THREAD_ID", "codex-session")
            .env("CLAUDE_CODE_BRIDGE_SESSION_ID", "session_01abc"),
    );
    assert!(output.contains("unset ARC_SESSION_LINK\n"), "{output}");
}

#[test]
fn env_exports_t3_v2_link_without_sqlite_and_enforces_precedence() {
    use std::os::unix::fs::PermissionsExt;

    let repo = Repo::new();
    let env_id = "11111111-2222-4333-8444-555555555555";
    let child_thread_id = "thread:delegated-task:command%3Amcp%3A1111%3Adelegate-task%3A2222";
    let expected_link = format!("t3-thread://v2/{env_id}/{child_thread_id}");
    let t3_home = repo.home.join("custom-t3");

    write_t3_delegate_fixture(
        &t3_home,
        Some(env_id),
        &[(
            child_thread_id,
            "Delegated child",
            "codex",
            "codex-session-t3",
        )],
        &[],
    );

    // Place a sentinel `sqlite3` earlier on PATH so any unexpected DB call fails visibly.
    let trap_bin = repo.home.join("trap-bin");
    fs::create_dir_all(&trap_bin).unwrap();
    let marker = repo.home.join("sqlite3-invoked");
    let trap_script = trap_bin.join("sqlite3");
    fs::write(
        &trap_script,
        format!(
            "#!/bin/sh\necho called > \"{}\"\nexit 99\n",
            marker.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&trap_script, fs::Permissions::from_mode(0o755)).unwrap();
    let trap_path = format!(
        "{}:{}",
        trap_bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    // 1. Verbatim child thread ID + populated store + sqlite3 trap: v2 link, zero sqlite3 calls.
    let output = stdout(
        repo.arc(&repo.root)
            .arg("env")
            .env("CODEX_THREAD_ID", "codex-session-t3")
            .env("T3CODE_HOME", &t3_home)
            .env("T3CODE_THREAD_ID", child_thread_id)
            .env("PATH", &trap_path),
    );
    assert!(
        output.contains(&format!("export ARC_SESSION_LINK='{expected_link}'\n")),
        "{output}"
    );
    assert!(
        !marker.exists(),
        "arc env must not invoke sqlite3 to resolve T3CODE_THREAD_ID"
    );

    // 2. Both T3CODE_THREAD_ID and CLAUDE_CODE_BRIDGE_SESSION_ID on claude: T3 wins, Claude commented.
    let output = stdout(
        repo.arc(&repo.root)
            .arg("env")
            .env("CLAUDE_CODE_SESSION_ID", "claude-session")
            .env("CLAUDE_CODE_BRIDGE_SESSION_ID", "session_01abc")
            .env("T3CODE_HOME", &t3_home)
            .env("T3CODE_THREAD_ID", child_thread_id)
            .env("PATH", &trap_path),
    );
    assert!(
        output.contains(&format!("export ARC_SESSION_LINK='{expected_link}'\n")),
        "{output}"
    );
    assert!(
        output.contains("# claude remote control link: https://claude.ai/code/session_01abc\n"),
        "{output}"
    );
    assert!(
        !marker.exists(),
        "arc env must not invoke sqlite3 on claude"
    );

    // 3. Valid T3CODE_THREAD_ID with missing userdata/environment-id: never emit v1 link.
    let missing_env_home = repo.home.join("t3-no-env-id");
    fs::create_dir_all(missing_env_home.join("userdata")).unwrap();
    let output = stdout(
        repo.arc(&repo.root)
            .arg("env")
            .env("CODEX_THREAD_ID", "codex-session-t3")
            .env("T3CODE_HOME", &missing_env_home)
            .env("T3CODE_THREAD_ID", child_thread_id),
    );
    assert!(output.contains("unset ARC_SESSION_LINK\n"), "{output}");
    assert!(!output.contains("t3-thread://v1/"), "{output}");
    assert!(
        output.contains(&format!(
            "# t3 thread {child_thread_id} seen; environment unknown, link not recorded\n"
        )),
        "{output}"
    );

    // On claude with unknown T3 env and valid Claude bridge ID: comment + fall back to Claude link.
    let output = stdout(
        repo.arc(&repo.root)
            .arg("env")
            .env("CLAUDE_CODE_SESSION_ID", "claude-session")
            .env("CLAUDE_CODE_BRIDGE_SESSION_ID", "session_01abc")
            .env("T3CODE_HOME", &missing_env_home)
            .env("T3CODE_THREAD_ID", child_thread_id),
    );
    assert!(
        output.contains(&format!(
            "# t3 thread {child_thread_id} seen; environment unknown, link not recorded\n"
        )),
        "{output}"
    );
    assert!(
        output.contains("export ARC_SESSION_LINK='https://claude.ai/code/session_01abc'\n"),
        "{output}"
    );

    // 4. Invalid T3CODE_THREAD_ID values are ignored cleanly as Absent.
    for invalid in ["bad/thread", "bad thread", "bad<thread", "bad'thread", ""] {
        let output = stdout(
            repo.arc(&repo.root)
                .arg("env")
                .env("CODEX_THREAD_ID", "codex-session-t3")
                .env("T3CODE_HOME", &t3_home)
                .env("T3CODE_THREAD_ID", invalid),
        );
        assert!(
            output.contains("unset ARC_SESSION_LINK\n"),
            "invalid {invalid:?}: {output}"
        );
        assert!(
            !output.contains("# t3 thread "),
            "invalid {invalid:?}: {output}"
        );
    }
}

#[test]
fn session_link_round_trips_in_ledger_and_journal_events_only_when_supplied() {
    let repo = Repo::new();
    let link = "https://claude.ai/code/session_fixture123";
    let linked = opened_change_id(&stdout(
        repo.arc(&repo.root)
            .args(["begin", "linked-session"])
            .env("ARC_SESSION_LINK", link),
    ));
    let event = opened_event(&repo, &linked);
    assert_eq!(event["session_link"], link);
    assert_eq!(
        json_stdout(repo.arc(&repo.root).args(["show", &linked, "--json"]))["opened_session_link"],
        link
    );
    let flagged = opened_change_id(&stdout(
        repo.arc(&repo.root)
            .args(["begin", "flagged-session", "--session-link", link])
            .env("ARC_SESSION_LINK", "https://example.invalid/overridden"),
    ));
    assert_eq!(opened_event(&repo, &flagged)["session_link"], link);

    let unlinked = opened_change_id(&stdout(
        repo.arc(&repo.root).args(["begin", "plain-session"]),
    ));
    let old_event = opened_event(&repo, &unlinked);
    assert!(old_event.get("session_link").is_none(), "{old_event}");
    assert!(
        json_stdout(repo.arc(&repo.root).args(["show", &unlinked, "--json"]))
            .get("opened_session_link")
            .is_none()
    );

    repo.arc(&repo.root)
        .args(["journal", "note", "linked-note", "--title", "Linked"])
        .env("ARC_SESSION_LINK", link)
        .assert()
        .success();
    assert_eq!(recorded_journal_event(&repo)["session_link"], link);
    repo.arc(&repo.root)
        .args(["journal", "note", "plain-note", "--title", "Plain"])
        .assert()
        .success();
    assert!(recorded_journal_event(&repo).get("session_link").is_none());
    let events = stdout(repo.arc(&repo.root).args(["journal", "events"]));
    assert!(events.contains(link));
}

#[test]
fn session_link_stays_out_of_git_messages_trailers_and_changelog() {
    let repo = Repo::new();
    fs::write(
        repo.root.join("CHANGELOG.md"),
        "# Changelog\n\n## [Unreleased]\n",
    )
    .unwrap();
    for (slug, file, link) in [
        (
            "private-provenance",
            "private.txt",
            "https://claude.ai/code/session_privatefixture",
        ),
        (
            "private-provenance-t3",
            "private-t3.txt",
            "t3-thread://v2/11111111-2222-4333-8444-555555555555/thread:delegated-task:command%3Amcp%3A1111%3Adelegate-task%3A2222",
        ),
    ] {
        stdout(repo.arc(&repo.root).args(["begin", slug]));
        let worktree = repo.home.join(format!(".worktrees/repo-{slug}"));
        repo.commit(&worktree, file, "content\n", "feat: content");

        let rewrite = repo
            .arc(&worktree)
            .args([
                "history", "rewrite",
                "trailers",
                "--from",
                "HEAD",
                "--append",
                "Implemented-by: test:fixture-model#high",
                "--no-sign",
                "--dry-run",
            ])
            .env("ARC_SESSION_LINK", link)
            .output()
            .unwrap();
        assert!(rewrite.status.success(), "{rewrite:?}");
        assert!(!String::from_utf8_lossy(&rewrite.stdout).contains(link));
        assert!(!String::from_utf8_lossy(&rewrite.stderr).contains(link));

        repo.arc(&worktree)
            .args(["changelog", slug, "--category", "added", "--body-file", "-"])
            .write_stdin("- Added content\n")
            .env("ARC_SESSION_LINK", link)
            .assert()
            .success();
        repo.arc(&worktree)
            .args(["snapshot", slug])
            .env("ARC_SESSION_LINK", link)
            .assert()
            .success();
        repo.arc(&worktree)
            .args(["review", slug, "--verdict", "approved"])
            .env("ARC_SESSION_LINK", link)
            .assert()
            .success();
        let dry_run = stdout(
            repo.arc(&repo.root)
                .args(["integrate", "--shape", "no-ff", slug, "--dry-run"])
                .env("ARC_SESSION_LINK", link),
        );
        assert!(dry_run.contains("merge message:"), "{dry_run}");
        assert!(!dry_run.contains(link), "{dry_run}");
        repo.arc(&repo.root)
            .args(["integrate", "--shape", "no-ff", slug])
            .env("ARC_SESSION_LINK", link)
            .assert()
            .success();
        assert!(!git_out(&repo.root, &["log", "-1", "--format=%B"]).contains(link));

        let projection = stdout(
            repo.arc(&repo.root)
                .args(["changelog", "--json"])
                .env("ARC_SESSION_LINK", link),
        );
        assert!(!projection.contains(link), "{projection}");
        repo.arc(&repo.root)
            .args(["changelog", "--write"])
            .env("ARC_SESSION_LINK", link)
            .assert()
            .success();
        assert!(!fs::read_to_string(repo.root.join("CHANGELOG.md"))
            .unwrap()
            .contains(link));
    }
}

#[test]
fn resume_json_uses_arc_resume_schema() {
    let repo = Repo::new();
    let output = stdout(repo.arc(&repo.root).args(["begin", "contextual"]));
    let change_id = opened_change_id(&output);
    let worktree = repo.home.join(".worktrees/repo-contextual");
    let output = stdout(repo.arc(&worktree).args(["catchup", &change_id, "--json"]));
    let value: serde_json::Value = serde_json::from_str(&output).unwrap();

    assert_eq!(value["schema"], "arc-resume/8");
    assert_eq!(value["status"]["schema"], "arc-status/27");
    assert!(value["status"]["policy_sources"].is_object());
    assert_eq!(value["status"]["change_id"], change_id);
}

#[test]
fn resume_reports_worktree_state_and_head_drift() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "resume-worktree"]));
    let worktree = repo.home.join(".worktrees/repo-resume-worktree");

    repo.arc(&worktree)
        .args(["catchup", "resume-worktree"])
        .assert()
        .success()
        .stdout(predicate::str::contains("(no patchset)"))
        .stdout(predicate::str::contains("(clean)"));

    repo.commit(&worktree, "first.txt", "first\n", "test: add first");
    stdout(repo.arc(&worktree).arg("snapshot"));

    repo.arc(&worktree)
        .args(["catchup", "resume-worktree"])
        .assert()
        .success()
        .stdout(predicate::str::contains("Where:"))
        .stdout(predicate::str::contains("(matches patchset)"))
        .stdout(predicate::str::contains("(clean)"));

    repo.commit(&worktree, "second.txt", "second\n", "test: add second");
    repo.arc(&worktree)
        .args(["catchup", "resume-worktree"])
        .assert()
        .success()
        .stdout(predicate::str::contains("(moved past patchset)"))
        .stdout(predicate::str::contains("(clean)"));
}

#[test]
fn prompt_is_empty_outside_change_worktree() {
    let repo = Repo::new();
    repo.arc(&repo.root)
        .args(["begin", "contextual"])
        .assert()
        .success();

    repo.arc(&repo.home)
        .args(["status", "--line"])
        .assert()
        .success()
        .stdout("");
}

#[test]
fn env_detects_claude_model_from_transcript() {
    let repo = Repo::new();
    let session = "11111111-2222-3333-4444-555555555555";
    let project = repo.home.join(".claude/projects/-home-user");
    fs::create_dir_all(&project).unwrap();
    fs::write(
        project.join(format!("{session}.jsonl")),
        concat!(
            "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"model\":\"claude-opus-4-8\"}}\n",
            "not a json line\n",
            "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"model\":\"claude-fable-5\"}}\n",
        ),
    )
    .unwrap();

    // The newest assistant model wins; malformed lines are skipped.
    repo.arc(&repo.root)
        .arg("env")
        .env("CLAUDE_SESSION_ID", session)
        .env_remove("CODEX_THREAD_ID")
        .env_remove("OPENCODE_SESSION")
        .env_remove("PI_SESSION_ID")
        .assert()
        .success()
        .stdout(env_output(format!(
            "export ARC_HARNESS='claude' ARC_SESSION='{session}'\nunset ARC_MODEL\n# model: claude-fable-5\n{}",
            corroborated("claude")
        )));
}

#[test]
fn env_detects_claude_effort_and_skips_synthetic_entries() {
    let repo = Repo::new();
    let session = "11111111-2222-3333-4444-555555555555";
    let project = repo.home.join(".claude/projects/-home-user");
    fs::create_dir_all(&project).unwrap();
    fs::write(
        project.join(format!("{session}.jsonl")),
        concat!(
            "{\"type\":\"assistant\",\"effort\":\"medium\",\"message\":{\"role\":\"assistant\",\"model\":\"claude-opus-4-8\"}}\n",
            "{\"type\":\"assistant\",\"effort\":\"medium\",\"perTurnEffort\":\"high\",",
            "\"message\":{\"role\":\"assistant\",\"model\":\"claude-fable-5\"}}\n",
            "{\"type\":\"assistant\",\"isApiErrorMessage\":true,",
            "\"message\":{\"role\":\"assistant\",\"model\":\"<synthetic>\"}}\n",
        ),
    )
    .unwrap();

    // The turn's own effort beats the session-wide one, and an API-error
    // entry at the tail names no model.
    repo.arc(&repo.root)
        .arg("env")
        .env("CLAUDE_SESSION_ID", session)
        .env_remove("CODEX_THREAD_ID")
        .env_remove("OPENCODE_SESSION")
        .env_remove("PI_SESSION_ID")
        .assert()
        .success()
        .stdout(env_output(format!(
            "export ARC_HARNESS='claude' ARC_SESSION='{session}'\nunset ARC_MODEL\n# model: claude-fable-5#high\n{}",
            corroborated("claude")
        )));
}

#[test]
fn env_falls_back_to_the_claude_session_effort() {
    let repo = Repo::new();
    let session = "11111111-2222-3333-4444-555555555555";
    let project = repo.home.join(".claude/projects/-home-user");
    fs::create_dir_all(&project).unwrap();
    fs::write(
        project.join(format!("{session}.jsonl")),
        concat!(
            "{\"type\":\"assistant\",\"perTurnEffort\":\"high\",",
            "\"message\":{\"role\":\"assistant\",\"model\":\"claude-opus-4-8\"}}\n",
            "{\"type\":\"assistant\",\"effort\":\"low\",\"perTurnEffort\":null,",
            "\"message\":{\"role\":\"assistant\",\"model\":\"claude-fable-5\"}}\n",
        ),
    )
    .unwrap();

    // Without a turn effort, the newest entry's session effort stands; an
    // older entry's turn effort does not leak into it.
    repo.arc(&repo.root)
        .arg("env")
        .env("CLAUDE_SESSION_ID", session)
        .env_remove("CODEX_THREAD_ID")
        .env_remove("OPENCODE_SESSION")
        .env_remove("PI_SESSION_ID")
        .assert()
        .success()
        .stdout(env_output(format!(
            "export ARC_HARNESS='claude' ARC_SESSION='{session}'\nunset ARC_MODEL\n# model: claude-fable-5#low\n{}",
            corroborated("claude")
        )));
}

#[test]
fn env_resolves_the_claude_store_under_its_config_dir_override() {
    let repo = Repo::new();
    let session = "22222222-3333-4444-5555-666666666666";
    let relocated = repo.home.join("relocated-claude");
    let project = relocated.join("projects/-home-user");
    fs::create_dir_all(&project).unwrap();
    fs::write(
        project.join(format!("{session}.jsonl")),
        "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"model\":\"claude-fable-5\"}}\n",
    )
    .unwrap();
    // The default store holds the same session under a different model, so a
    // store consulted in addition to the override would answer with it: the
    // override replaces the configuration directory rather than extending it.
    let default = repo.home.join(".claude/projects/-home-user");
    fs::create_dir_all(&default).unwrap();
    fs::write(
        default.join(format!("{session}.jsonl")),
        "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"model\":\"claude-elsewhere\"}}\n",
    )
    .unwrap();

    repo.arc(&repo.root)
        .arg("env")
        .env("CLAUDE_SESSION_ID", session)
        .env("CLAUDE_CONFIG_DIR", &relocated)
        .assert()
        .success()
        .stdout(env_output(format!(
            "export ARC_HARNESS='claude' ARC_SESSION='{session}'\nunset ARC_MODEL\n# model: claude-fable-5\n{}",
            corroborated("claude")
        )));
}

#[test]
fn env_takes_the_newest_claude_recording_across_project_directories() {
    let repo = Repo::new();
    let session = "33333333-4444-5555-6666-777777777777";
    let projects = repo.home.join(".claude/projects");
    // The stale recording's directory is created first, which is the order
    // this fixture's directory enumeration offers them in. The rule is the
    // newest recording, not the first one offered.
    let stale = projects.join("a-project");
    let live = projects.join("b-project");
    fs::create_dir_all(&stale).unwrap();
    let stale_file = stale.join(format!("{session}.jsonl"));
    fs::write(
        &stale_file,
        "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"model\":\"claude-stale\"}}\n",
    )
    .unwrap();
    fs::create_dir_all(&live).unwrap();
    let live_file = live.join(format!("{session}.jsonl"));
    fs::write(
        &live_file,
        "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"model\":\"claude-live\"}}\n",
    )
    .unwrap();
    set_modified(&stale_file, 1_700_000_000);
    set_modified(&live_file, 1_800_000_000);

    repo.arc(&repo.root)
        .arg("env")
        .env("CLAUDE_SESSION_ID", session)
        .env_remove("CODEX_THREAD_ID")
        .env_remove("OPENCODE_SESSION")
        .env_remove("PI_SESSION_ID")
        .assert()
        .success()
        .stdout(env_output(format!(
            "export ARC_HARNESS='claude' ARC_SESSION='{session}'\nunset ARC_MODEL\n# model: claude-live\n{}",
            corroborated("claude")
        )));
}

fn set_modified(path: &Path, seconds: u64) {
    let time = std::time::UNIX_EPOCH + Duration::from_secs(seconds);
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(time)
        .unwrap();
}

#[test]
fn env_detects_claude_code_session_variable() {
    let repo = Repo::new();
    let session = "66666666-7777-8888-9999-000000000000";
    let project = repo.home.join(".claude/projects/-home-user");
    fs::create_dir_all(&project).unwrap();
    fs::write(
        project.join(format!("{session}.jsonl")),
        "{\"type\":\"assistant\",\"message\":{\"role\":\"assistant\",\"model\":\"claude-fable-5\"}}\n",
    )
    .unwrap();

    // Claude Code exports `CLAUDE_CODE_SESSION_ID`, not `CLAUDE_SESSION_ID`;
    // the same session store lookup serves either spelling.
    repo.arc(&repo.root)
        .arg("env")
        .env_remove("CLAUDE_SESSION_ID")
        .env("CLAUDE_CODE_SESSION_ID", session)
        .assert()
        .success()
        .stdout(env_output(format!(
            "export ARC_HARNESS='claude' ARC_SESSION='{session}'\nunset ARC_MODEL\n# model: claude-fable-5\n{}",
            corroborated("claude")
        )));
}

#[test]
fn env_prefers_hand_set_claude_session_over_ambient() {
    let repo = Repo::new();
    repo.arc(&repo.root)
        .arg("env")
        .env("CLAUDE_SESSION_ID", "hand-set")
        .env("CLAUDE_CODE_SESSION_ID", "ambient")
        .assert()
        .success()
        .stdout(env_output(format!(
            "export ARC_HARNESS='claude' ARC_SESSION='hand-set'\nunset ARC_MODEL\n{}",
            uncorroborated("claude")
        )));
}

#[test]
fn env_detects_codex_model_and_effort_from_rollout() {
    let repo = Repo::new();
    let session = "019f0000-0000-7000-8000-000000000002";
    let codex_home = repo.home.join("custom-codex-state");
    let day = codex_home.join("sessions/2026/07/20");
    fs::create_dir_all(&day).unwrap();
    fs::write(
        day.join(format!("rollout-2026-07-20T00-00-00-{session}.jsonl")),
        concat!(
            "{\"type\":\"session_meta\",\"timestamp\":\"1\",",
            "\"payload\":{\"id\":\"019f0000-0000-7000-8000-000000000002\"}}\n",
            "{\"type\":\"turn_context\",\"timestamp\":\"2\",\"payload\":{\"model\":\"gpt-5.5\"}}\n",
            "{\"type\":\"turn_context\",\"timestamp\":\"3\",\"payload\":{\"model\":\"gpt-5.6-sol\",",
            "\"effort\":\"high\"}}\n",
        ),
    )
    .unwrap();

    // Last turn_context wins; model and effort combine as model#effort.
    repo.arc(&repo.root)
        .arg("env")
        .env_remove("CLAUDE_SESSION_ID")
        .env("CODEX_THREAD_ID", session)
        .env("CODEX_HOME", &codex_home)
        .env_remove("OPENCODE_SESSION")
        .env_remove("PI_SESSION_ID")
        .assert()
        .success()
        .stdout(env_output(format!(
            "export ARC_HARNESS='codex' ARC_SESSION='{session}'\nunset ARC_MODEL\n# model: gpt-5.6-sol#high\n{}",
            corroborated("codex")
        )));
}

#[test]
fn env_requires_exact_codex_identity_not_year_substring() {
    let repo = Repo::new();
    let codex_home = repo.home.join("codex-state");
    let day = codex_home.join("sessions/2026/09/25");
    fs::create_dir_all(&day).unwrap();
    fs::write(
        day.join("rollout-2026-09-25T10-00-00-00000000-0000-4000-8000-000000000001.jsonl"),
        concat!(
            "{\"type\":\"session_meta\",\"payload\":{\"id\":\"different-session\"}}\n",
            "{\"type\":\"turn_context\",\"payload\":{\"model\":\"gpt-fixture\",\"effort\":\"high\"}}\n",
        ),
    )
    .unwrap();

    repo.arc(&repo.root)
        .args(["env"])
        .env("CODEX_THREAD_ID", "2026")
        .env("CODEX_HOME", &codex_home)
        .env_remove("CLAUDE_SESSION_ID")
        .env_remove("CLAUDE_CODE_SESSION_ID")
        .env_remove("OPENCODE_SESSION")
        .env_remove("PI_SESSION_ID")
        .assert()
        .success()
        .stdout(env_output(format!(
            "export ARC_HARNESS='codex' ARC_SESSION='2026'\nunset ARC_MODEL\n{}",
            uncorroborated("codex")
        )));
}

#[test]
fn env_requires_the_canonical_codex_id_before_using_its_model() {
    let repo = Repo::new();
    let full = "019f0000-0000-7000-8000-000000000002";
    let prefix = "019f0000";
    codex_recording(&repo, full, "gpt-fixture");
    let codex_home = repo.home.join("codex-state");

    let exact = stdout(
        repo.arc(&repo.root)
            .arg("env")
            .env("CODEX_HOME", &codex_home)
            .env("CODEX_THREAD_ID", full),
    );
    assert!(exact.contains("# model: gpt-fixture#high"), "{exact}");
    assert!(exact.contains("session corroborated"), "{exact}");

    let partial = stdout(
        repo.arc(&repo.root)
            .arg("env")
            .env("CODEX_HOME", &codex_home)
            .env("CODEX_THREAD_ID", prefix),
    );
    assert!(partial.contains("ARC_SESSION='019f0000'"), "{partial}");
    assert!(partial.contains("unset ARC_MODEL"), "{partial}");
    assert!(
        partial.contains(&format!(
            "session unresolved: the codex session store could not establish whether this id has a readable recording: session {prefix} resolves to the recording of a different id, {full}\n"
        )),
        "{partial}"
    );
    assert!(!partial.contains("uncorroborated"), "{partial}");
    assert!(!partial.contains("gpt-fixture"), "{partial}");
}

/// Claim: ambiguous native identity remains unresolved through events and transport,
/// whose reader capability is format 11. Rejects invented model attribution,
/// changing the ordinary event envelope, or understating the bundle's reader fence.
#[test]
fn ambiguous_codex_prefix_keeps_session_resolution_unknown() {
    let repo = Repo::new();
    repo.commit(
        &repo.root,
        "source.txt",
        "source history\n",
        "test: source history",
    );
    let prefix = "019f0000";
    codex_recording(&repo, "019f0000-0000-7000-8000-000000000002", "first-model");
    codex_recording(
        &repo,
        "019f0000-1234-4444-8888-111111111111",
        "second-model",
    );
    let codex_home = repo.home.join("codex-state");

    let output = stdout(
        repo.arc(&repo.root)
            .arg("env")
            .env("CODEX_HOME", &codex_home)
            .env("CODEX_THREAD_ID", prefix),
    );
    assert!(output.contains("unset ARC_MODEL"), "{output}");
    assert!(output.contains("session unresolved"), "{output}");
    assert!(!output.contains("session uncorroborated"), "{output}");

    enable_identity_detection(&repo);
    let opened = stdout(
        repo.arc(&repo.root)
            .args(["begin", "ambiguous-codex-id"])
            .env_remove("ARC_HARNESS")
            .env_remove("ARC_SESSION")
            .env("CODEX_HOME", &codex_home)
            .env("CODEX_THREAD_ID", prefix),
    );
    let event = opened_event(&repo, &opened_change_id(&opened));
    assert_eq!(event["session_resolution"], "unresolved", "{event}");
    assert!(event.get("model").is_none(), "{event}");
    assert_eq!(event["schema_version"], 7, "{event}");
    let config: serde_json::Value =
        serde_json::from_slice(&fs::read(repo.root.join(".git/arc/config.json")).unwrap()).unwrap();
    assert_eq!(config["schema_version"], 5, "{config}");
    let bundle = repo.home.join("unresolved-bundle.json");
    repo.arc(&repo.root)
        .args([
            "replica",
            "bundle",
            "export",
            "ambiguous-codex-id",
            "--output",
            bundle.to_str().unwrap(),
        ])
        .assert()
        .success();
    let exported: serde_json::Value = serde_json::from_slice(&fs::read(&bundle).unwrap()).unwrap();
    assert_eq!(exported["schema"], "arc-bundle/6", "{exported}");
    assert_export_format(&exported);

    let recipient = Repo::new();
    deliver_git_objects(&repo, &recipient);
    recipient
        .arc(&recipient.root)
        .args(["replica", "bundle", "import", bundle.to_str().unwrap()])
        .assert()
        .success();
    let imported = opened_event(&recipient, &opened_change_id(&opened));
    assert_eq!(imported["session_resolution"], "unresolved", "{imported}");
    let recipient_config: serde_json::Value =
        serde_json::from_slice(&fs::read(recipient.root.join(".git/arc/config.json")).unwrap())
            .unwrap();
    assert_eq!(recipient_config["schema_version"], 7, "{recipient_config}");
}

#[test]
fn unreadable_codex_recording_does_not_corroborate_a_model() {
    let repo = Repo::new();
    let session = "019f0000-0000-7000-8000-000000000002";
    let path = codex_recording(&repo, session, "gpt-fixture");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    let output = stdout(
        repo.arc(&repo.root)
            .arg("env")
            .env("CODEX_HOME", repo.home.join("codex-state"))
            .env("CODEX_THREAD_ID", session),
    );
    assert!(output.contains("unset ARC_MODEL"), "{output}");
    assert!(output.contains("session unresolved"), "{output}");
    assert!(!output.contains("session uncorroborated"), "{output}");
    assert!(!output.contains("gpt-fixture"), "{output}");
}

#[test]
fn env_does_not_use_an_opencode_listing_model_when_the_read_fails() {
    let repo = Repo::new();
    let session = "ses_test123";
    let data_home = repo.home.join("data");
    let store = data_home.join("opencode/opencode.db");
    fs::create_dir_all(store.parent().unwrap()).unwrap();
    // tapes reads the stable OpenCode store through sqlite3, so the fixture
    // supplies a database carrying the one header byte sequence that marks a
    // SQLite file and a deterministic reader on PATH, rather than depending
    // on a host SQLite installation.
    fs::write(&store, b"SQLite format 3\0").unwrap();

    let bin = repo.home.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let sqlite = bin.join("sqlite3");
    fs::write(
        &sqlite,
        concat!(
            "#!/bin/sh\n",
            "case \"$*\" in *'FROM message'*) echo 'message table unreadable' >&2; exit 1;; esac\n",
            "printf '%s\\n' 'row'\n",
            "printf '%s\\n' '{\"id\":\"ses_test123\",\"model\":\"{\\\"id\\\":\\\"kimi-k3\\\",",
            "\\\"providerID\\\":\\\"opencode-go\\\",\\\"variant\\\":\\\"max\\\"}\"}'\n",
        ),
    )
    .unwrap();
    fs::set_permissions(&sqlite, fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    repo.arc(&repo.root)
        .arg("env")
        .env_remove("CLAUDE_SESSION_ID")
        .env_remove("CODEX_THREAD_ID")
        .env("OPENCODE_SESSION", session)
        .env_remove("PI_SESSION_ID")
        .env("XDG_DATA_HOME", &data_home)
        .env("PATH", path)
        .assert()
        .success()
        .stdout(env_output(format!(
            "export ARC_HARNESS='opencode' ARC_SESSION='{session}'\nunset ARC_MODEL\n{}",
            unresolved("opencode", OPENCODE_UNREADABLE)
        )));
}

#[test]
fn env_detects_pi_model_and_thinking_level_from_session_store() {
    let repo = Repo::new();
    let session = "019f0000-0000-7000-8000-000000000001";
    let sessions = repo.home.join("pi-sessions/project");
    fs::create_dir_all(&sessions).unwrap();
    fs::write(
        sessions.join(format!("2026-07-18T12-07-52Z_{session}.jsonl")),
        concat!(
            "{\"type\":\"session\",\"version\":3,\"id\":\"019f0000-0000-7000-8000-000000000001\",",
            "\"timestamp\":\"2026-07-18T12:07:52Z\",\"cwd\":\"/fixture\"}\n",
            "{\"type\":\"model_change\",\"id\":\"model-1\",\"parentId\":null,",
            "\"timestamp\":\"2026-07-18T12:07:53Z\",\"provider\":\"openai-codex\",",
            "\"modelId\":\"gpt-5.6-sol\"}\n",
            "{\"type\":\"thinking_level_change\",\"id\":\"thinking-1\",\"parentId\":\"model-1\",",
            "\"timestamp\":\"2026-07-18T12:07:54Z\",\"thinkingLevel\":\"medium\"}\n",
            "{\"type\":\"message\",\"id\":\"assistant-1\",\"parentId\":\"thinking-1\",",
            "\"timestamp\":\"2026-07-18T12:07:55Z\",\"message\":{\"role\":\"assistant\",",
            "\"timestamp\":1767261604000,\"provider\":\"openai-codex\",\"model\":\"gpt-5.6-sol\",",
            "\"content\":[{\"type\":\"text\",\"text\":\"The recording's answer.\"}]}}\n",
        ),
    )
    .unwrap();

    repo.arc(&repo.root)
        .arg("env")
        .env_remove("CLAUDE_SESSION_ID")
        .env_remove("CODEX_THREAD_ID")
        .env_remove("OPENCODE_SESSION")
        .env("PI_SESSION_ID", session)
        .env("PI_CODING_AGENT_SESSION_DIR", repo.home.join("pi-sessions"))
        .assert()
        .success()
        .stdout(env_output(format!(
            "export ARC_HARNESS='pi' ARC_SESSION='{session}'\nunset ARC_MODEL\n# model: gpt-5.6-sol#medium\n{}",
            corroborated("pi")
        )));
}

#[test]
fn env_detects_opencode2_by_terminal_variable_and_leaves_the_session_unset() {
    let repo = Repo::new();
    repo.arc(&repo.root)
        .arg("env")
        .env_remove("CLAUDE_SESSION_ID")
        .env_remove("CODEX_THREAD_ID")
        .env_remove("OPENCODE_SESSION")
        .env_remove("PI_SESSION_ID")
        .env_remove("OPENCODE_TERMINAL")
        .env("OPENCODE_TERMINAL", "1")
        .assert()
        .success()
        .stdout(with_build_stamp("export ARC_HARNESS='opencode'\nunset ARC_SESSION ARC_MODEL ARC_SESSION_LINK\n# export ARC_SESSION=<session-id>  # unavailable: opencode does not export a session variable; set it by hand\n"));
}

#[test]
fn env_detects_opencode2_by_process_ancestry() {
    let repo = Repo::new();
    // A shell whose comm is `opencode2` playing the harness, so the binary
    // under test descends from a matching PPID chain in /proc.
    let shell = repo.home.join("bin");
    fs::create_dir_all(&shell).unwrap();
    let harness = shell.join("opencode2");
    // No exec: the wrapper must survive as arc's parent for the comm to
    // appear in the PPID chain the detection walks. The trailing no-op stops
    // dash from exec-optimizing the last command into the wrapper's own
    // process, which would leave arc parented to the test runner instead.
    fs::write(&harness, "#!/bin/sh\n\"$@\"\n:\n").unwrap();
    fs::set_permissions(&harness, fs::Permissions::from_mode(0o755)).unwrap();

    // assert_cmd execs the binary directly, which would leave the test runner
    // as the parent; spawn through the wrapper so the ancestry is real.
    let mut wrapped = fixture_arc(&repo, &harness);
    wrapped.arg(Path::new(arc_binary())).arg("env");
    let output = output_past_busy_text(&mut wrapped);
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        with_build_stamp("export ARC_HARNESS='opencode'\nunset ARC_SESSION ARC_MODEL ARC_SESSION_LINK\n# export ARC_SESSION=<session-id>  # unavailable: opencode does not export a session variable; set it by hand\n")
    );
}

fn install_antigravity_sqlite_shim(repo: &Repo) -> String {
    let bin = repo.home.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let sqlite = bin.join("sqlite3");
    fs::write(
        &sqlite,
        concat!(
            "#!/bin/sh\n",
            "case \"$*\" in\n",
            "  *'trajectory_metadata_blob'*) printf '[]\\n' ;;\n",
            "  *'trajectory_meta'*)\n",
            "    for arg in \"$@\"; do\n",
            "      case \"$arg\" in\n",
            "        *.db)\n",
            "          id=\"$(basename \"$arg\" .db)\"\n",
            "          printf '[{\"cascade_id\":\"%s\"}]\\n' \"$id\"\n",
            "          exit 0\n",
            "          ;;\n",
            "      esac\n",
            "    done\n",
            "    printf '[]\\n'\n",
            "    ;;\n",
            "  *) printf '[]\\n' ;;\n",
            "esac\n",
        ),
    )
    .unwrap();
    fs::set_permissions(&sqlite, fs::Permissions::from_mode(0o755)).unwrap();
    format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    )
}

fn write_antigravity_recording(t3_home: &Path, session: &str, model: &str) {
    let profile = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let acp = t3_home
        .join("userdata/providers/antigravity")
        .join(profile)
        .join("antigravity-acp");
    let conversations = acp.join("conversations");
    fs::create_dir_all(&conversations).unwrap();
    fs::write(
        conversations.join(format!("{session}.db")),
        b"SQLite format 3\0",
    )
    .unwrap();
    let logs = acp
        .join("brain")
        .join(session)
        .join(".system_generated/logs");
    fs::create_dir_all(&logs).unwrap();
    let user = serde_json::json!({
        "step_index": 0,
        "source": "USER_EXPLICIT",
        "type": "USER_INPUT",
        "status": "DONE",
        "created_at": "2026-11-26T10:00:00Z",
        "content": "Run the task."
    });
    let planner = serde_json::json!({
        "step_index": 1,
        "source": "MODEL",
        "type": "PLANNER_RESPONSE",
        "status": "DONE",
        "created_at": "2026-11-26T10:00:01Z",
        "model": model,
        "content": "Done."
    });
    fs::write(
        logs.join("transcript_full.jsonl"),
        format!("{user}\n{planner}\n"),
    )
    .unwrap();
}

#[test]
fn env_normalizes_antigravity_effort_suffixes_and_preserves_other_harnesses() {
    let repo = Repo::new();
    let t3_home = repo.home.join(".t3");
    let path = install_antigravity_sqlite_shim(&repo);

    for (index, (raw_model, expected)) in [
        ("gemini-4-neon-low", "gemini-4-neon#low"),
        ("gemini-4-neon-medium", "gemini-4-neon#medium"),
        ("claude-opus-5-5-high", "claude-opus-5-5#high"),
        ("gemini-4-neon-xhigh", "gemini-4-neon#xhigh"),
        ("claude-opus-5-5-max", "claude-opus-5-5#max"),
        ("gemini-flash-worker-agy", "gemini-flash-worker-agy"),
        ("gemini-4-neon", "gemini-4-neon"),
    ]
    .iter()
    .enumerate()
    {
        let session = format!("11111111-2222-4333-8444-00000000000{index}");
        write_antigravity_recording(&t3_home, &session, raw_model);
        let out = stdout(
            repo.arc(&repo.root)
                .arg("env")
                .env("ANTIGRAVITY_CONVERSATION_ID", &session)
                .env("T3CODE_HOME", &t3_home)
                .env("PATH", &path),
        );
        assert!(
            out.contains(&format!("# model: {expected}\n")),
            "raw={raw_model} expected={expected}\n{out}"
        );
        assert!(
            out.contains(&format!("# observed: {expected} at ")),
            "raw={raw_model} expected={expected}\n{out}"
        );
    }

    // Non-Antigravity harnesses must NOT split trailing `-high` suffixes.
    let claude_session = "22222222-2222-4333-8444-000000000001";
    let claude_project = repo.home.join(".claude/projects/-fixture");
    fs::create_dir_all(&claude_project).unwrap();
    fs::write(
        claude_project.join(format!("{claude_session}.jsonl")),
        format!(
            "{}\n{}\n",
            serde_json::json!({
                "type": "user",
                "uuid": "u1",
                "timestamp": "2026-11-26T10:00:00Z",
                "message": {"role": "user", "content": "prompt"}
            }),
            serde_json::json!({
                "type": "assistant",
                "uuid": "a1",
                "timestamp": "2026-11-26T10:00:01Z",
                "message": {"role": "assistant", "model": "claude-opus-5-5-high", "content": "answer"}
            })
        ),
    )
    .unwrap();
    let claude_out = stdout(
        repo.arc(&repo.root)
            .arg("env")
            .env("CLAUDE_SESSION_ID", claude_session)
            .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude")),
    );
    assert!(
        claude_out.contains("# model: claude-opus-5-5-high\n"),
        "non-Antigravity harness must not split suffix:\n{claude_out}"
    );
}

/// One harness in a synthetic ancestry: its wrapper name, the session variable
/// it exports, and the session that variable names.
type HarnessLink<'a> = (&'a str, &'a str, &'a str);

/// A `/bin/sh` process named `name` that exports its own session variable and
/// runs `inner` as a child, the way a harness hands its session to the tool
/// shells it starts. The trailing no-op keeps the wrapper alive as its child's
/// parent instead of exec-optimizing itself away.
fn harness_link(repo: &Repo, name: &str, variable: &str, session: &str, inner: &Path) -> PathBuf {
    let bin = repo.home.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let wrapper = bin.join(name);
    fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nexport {variable}='{session}'\n\"{}\" \"$@\"\n:\n",
            inner.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    wrapper
}

/// A command for the fixture binary with this suite's own actor and harness
/// variables removed, so only what a test sets reaches the binary under test.
fn fixture_arc(repo: &Repo, program: &Path) -> Command {
    let mut command = Command::new(program);
    command
        .current_dir(&repo.root)
        .env("HOME", &repo.home)
        .env("ARC_SANDBOX", &repo.home)
        .envs(NO_EDITOR)
        .env_remove("ARC_ACTOR")
        .env_remove("ARC_HARNESS")
        .env_remove("ARC_SESSION")
        .env_remove("ARC_MODEL")
        .env_remove("ARC_SESSION_LINK")
        .env_remove("ARC_ON_BEHALF_OF")
        .env_remove("ARC_DATA_DIR")
        .env_remove("ARC_DATA_ROOT")
        .env_remove("ARC_WORKTREES_DIR")
        .env_remove("AI_HOME")
        .env_remove("T3CODE_HOME")
        .env_remove("T3CODE_THREAD_ID")
        .env_remove("ANTIGRAVITY_CONVERSATION_ID")
        .env_remove("CLAUDE_SESSION_ID")
        .env_remove("CLAUDE_CODE_SESSION_ID")
        .env_remove("CLAUDE_CODE_BRIDGE_SESSION_ID")
        .env_remove("CODEX_THREAD_ID")
        .env_remove("OPENCODE_SESSION")
        .env_remove("OPENCODE_TERMINAL")
        .env_remove("PI_SESSION_ID")
        .env_remove("PI_SESSION_FILE")
        .env_remove("PI_MODEL")
        .env_remove("PI_REASONING_LEVEL");
    command
}

/// Run the fixture binary under `chain`, outermost harness first. Each link is
/// a real process that exports its own session variable, as a harness does for
/// the tool shells it starts; no real harness is needed.
fn nested_arc(repo: &Repo, chain: &[HarnessLink], args: &[&str]) -> std::process::Output {
    let mut program = Path::new(arc_binary()).to_path_buf();
    for (name, variable, session) in chain.iter().rev() {
        program = harness_link(repo, name, variable, session, &program);
    }
    let mut command = fixture_arc(repo, &program);
    command.args(args);
    output_past_busy_text(&mut command)
}

/// Every nested pairing the harness variables can make: the outer harness
/// starts the inner one, and the inner one starts arc.
const NESTED_PAIRS: [(&str, &str, &str, &str); 4] = [
    ("claude", "CLAUDE_CODE_SESSION_ID", "pi", "PI_SESSION_ID"),
    (
        "claude",
        "CLAUDE_CODE_SESSION_ID",
        "codex",
        "CODEX_THREAD_ID",
    ),
    (
        "codex",
        "CODEX_THREAD_ID",
        "claude",
        "CLAUDE_CODE_SESSION_ID",
    ),
    ("codex", "CODEX_THREAD_ID", "pi", "PI_SESSION_ID"),
];

/// The harness that owns the process is the shell that exported the session
/// id into it, not the first harness a fixed list happens to name.
#[test]
fn env_reports_the_nested_harness_that_owns_the_process() {
    for (outer, outer_variable, inner, inner_variable) in NESTED_PAIRS {
        let repo = Repo::new();
        let outer_session = format!("{outer}-outer-session");
        let inner_session = format!("{inner}-inner-session");
        let chain = [
            (outer, outer_variable, outer_session.as_str()),
            (inner, inner_variable, inner_session.as_str()),
        ];
        let output = nested_arc(&repo, &chain, &["env"]);
        assert!(
            output.status.success(),
            "{inner} under {outer} failed: {output:?}"
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            with_build_stamp(&format!(
                "export ARC_HARNESS='{inner}' ARC_SESSION='{inner_session}'\nunset ARC_MODEL\n{}",
                uncorroborated(inner)
            )),
            "{inner} under {outer} reported the wrong owner"
        );
    }
}

/// Corroboration is not ownership. Both stores can hold a recording for their
/// own session, and the harness that exported the nearest one still owns the
/// process, with its own model and its store's verdict reported together.
#[test]
fn nested_detection_prefers_the_owner_over_a_corroborated_outer_session() {
    let repo = Repo::new();
    let outer_session = "11111111-2222-3333-4444-555555555555";
    let inner_session = "019f0000-0000-7000-8000-000000000001";
    let project = repo.home.join(".claude/projects/-test-repo");
    fs::create_dir_all(&project).unwrap();
    fs::write(
        project.join(format!("{outer_session}.jsonl")),
        "{\"type\":\"assistant\",\"timestamp\":\"1\",\"message\":{\"role\":\"assistant\",\"model\":\"claude-outer\"}}\n",
    )
    .unwrap();
    let sessions = repo.home.join("pi-sessions/project");
    fs::create_dir_all(&sessions).unwrap();
    fs::write(
        sessions.join(format!("2026-07-18T12-07-52Z_{inner_session}.jsonl")),
        concat!(
            "{\"type\":\"session\",\"version\":3,\"id\":\"019f0000-0000-7000-8000-000000000001\",",
            "\"timestamp\":\"2026-07-18T12:07:52Z\",\"cwd\":\"/fixture\"}\n",
            "{\"type\":\"thinking_level_change\",\"id\":\"thinking-1\",\"parentId\":null,",
            "\"timestamp\":\"2026-07-18T12:07:53Z\",\"thinkingLevel\":\"medium\"}\n",
            "{\"type\":\"message\",\"id\":\"assistant-1\",\"parentId\":\"thinking-1\",",
            "\"timestamp\":\"2026-07-18T12:07:54Z\",\"message\":{\"role\":\"assistant\",",
            "\"timestamp\":1767261604000,\"provider\":\"openai-codex\",\"model\":\"gpt-5.6-sol\",",
            "\"content\":[{\"type\":\"text\",\"text\":\"The recording's answer.\"}]}}\n",
        ),
    )
    .unwrap();

    let mut program = Path::new(arc_binary()).to_path_buf();
    program = harness_link(&repo, "pi", "PI_SESSION_ID", inner_session, &program);
    program = harness_link(
        &repo,
        "claude",
        "CLAUDE_CODE_SESSION_ID",
        outer_session,
        &program,
    );
    let mut command = fixture_arc(&repo, &program);
    command
        .env("PI_CODING_AGENT_SESSION_DIR", repo.home.join("pi-sessions"))
        .arg("env");
    let output = output_past_busy_text(&mut command);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        without_observation(&String::from_utf8_lossy(&output.stdout)),
        with_build_stamp(&format!(
            "export ARC_HARNESS='pi' ARC_SESSION='{inner_session}'\nunset ARC_MODEL\n# model: gpt-5.6-sol#medium\n{}",
            corroborated("pi")
        ))
    );
}

/// An event written with no declared identity carries the harness that owns
/// the process, its own session, the store's verdict, and the derived actor —
/// everything a later reader needs to reach the thread that did the work.
#[test]
fn nested_detection_records_the_owning_harness_on_an_undeclared_event() {
    let repo = Repo::new();
    enable_identity_detection(&repo);
    let outer_session = "22222222-3333-4444-5555-666666666666";
    let inner_session = "019f0000-0000-7000-8000-000000000001";
    let sessions = repo.home.join("pi-sessions/project");
    fs::create_dir_all(&sessions).unwrap();
    fs::write(
        sessions.join(format!("2026-07-18T12-07-52Z_{inner_session}.jsonl")),
        concat!(
            "{\"type\":\"session\",\"version\":3,\"id\":\"019f0000-0000-7000-8000-000000000001\",",
            "\"timestamp\":\"2026-07-18T12:07:52Z\",\"cwd\":\"/fixture\"}\n",
            "{\"type\":\"message\",\"id\":\"assistant-1\",\"parentId\":null,",
            "\"timestamp\":\"2026-07-18T12:07:53Z\",\"message\":{\"role\":\"assistant\",",
            "\"timestamp\":1767261603000,\"provider\":\"openai-codex\",\"model\":\"gpt-5.6-sol\",",
            "\"content\":[{\"type\":\"text\",\"text\":\"The recording's answer.\"}]}}\n",
        ),
    )
    .unwrap();

    let mut program = Path::new(arc_binary()).to_path_buf();
    program = harness_link(&repo, "pi", "PI_SESSION_ID", inner_session, &program);
    program = harness_link(
        &repo,
        "claude",
        "CLAUDE_CODE_SESSION_ID",
        outer_session,
        &program,
    );
    let mut command = fixture_arc(&repo, &program);
    command
        .env("PI_CODING_AGENT_SESSION_DIR", repo.home.join("pi-sessions"))
        .args(["begin", "nested-detect"]);
    let output = output_past_busy_text(&mut command);
    assert!(output.status.success(), "{output:?}");

    let event = opened_event(
        &repo,
        &opened_change_id(&String::from_utf8_lossy(&output.stdout)),
    );
    assert_eq!(event["harness"], "pi", "{event}");
    assert_eq!(event["session"], inner_session, "{event}");
    assert_eq!(event["session_resolution"], "corroborated", "{event}");
    assert_eq!(event["actor"], format!("pi:{inner_session}"), "{event}");
    assert_eq!(event["actor_source"], "derived", "{event}");
    assert_ne!(event["session"], outer_session, "{event}");
}

/// Several harnesses' session variables in a process whose ancestry names no
/// owner is an ambiguity arc reports instead of resolving by list position.
#[test]
fn env_reports_ambiguity_when_no_ancestor_names_the_owner() {
    let repo = Repo::new();
    repo.arc(&repo.root)
        .arg("env")
        .env("CLAUDE_CODE_SESSION_ID", "outer-session")
        .env("PI_SESSION_ID", "inner-session")
        .assert()
        .code(1)
        .stdout(with_build_stamp(concat!(
            "# export ARC_HARNESS=<antigravity|claude|codex|opencode|pi> ARC_SESSION=<session-id> ",
            "ARC_SESSION_LINK=<url>\n",
            "# ambiguous: CLAUDE_CODE_SESSION_ID (claude) and PI_SESSION_ID (pi); ",
            "set ARC_HARNESS and ARC_SESSION by hand\n",
            "unset ARC_HARNESS ARC_SESSION ARC_MODEL ARC_SESSION_LINK\n"
        )));
}

/// The same ambiguity leaves an undeclared event's identity unset: nothing is
/// recorded that a later reader could mistake for the owning thread.
#[test]
fn ambiguous_detection_records_no_identity_on_an_undeclared_event() {
    let repo = Repo::new();
    enable_identity_detection(&repo);
    let output = stdout(
        repo.arc(&repo.root)
            .args(["begin", "ambiguous-detect"])
            .env_remove("ARC_ACTOR")
            .env_remove("ARC_HARNESS")
            .env_remove("ARC_SESSION")
            .env("CLAUDE_CODE_SESSION_ID", "outer-session")
            .env("PI_SESSION_ID", "inner-session"),
    );
    let event = opened_event(&repo, &opened_change_id(&output));
    assert!(event["harness"].is_null(), "{event}");
    assert!(event["session"].is_null(), "{event}");
    assert!(event["model"].is_null(), "{event}");
    assert!(event.get("session_resolution").is_none(), "{event}");
    assert_eq!(event["actor"], "Tester", "{event}");
    assert_eq!(event["actor_source"], "git-fallback", "{event}");
}

/// A Claude session that has spawned one subagent, with the subagent's own
/// recording beside it. `completed` decides whether the parent recorded the
/// subagent as finished.
fn claude_with_subagent(repo: &Repo, session: &str, agent: &str, completed: bool) {
    let project = repo.home.join(".claude/projects/-test-repo");
    fs::create_dir_all(&project).unwrap();
    let mut parent = vec![
        format!(
            "{{\"type\":\"user\",\"sessionId\":\"{session}\",\"uuid\":\"u1\",\"parentUuid\":null,\"timestamp\":\"2026-01-01T10:00:00Z\",\"message\":{{\"role\":\"user\",\"content\":\"work\"}}}}"
        ),
        format!(
            "{{\"type\":\"assistant\",\"sessionId\":\"{session}\",\"uuid\":\"a1\",\"parentUuid\":\"u1\",\"timestamp\":\"2026-01-01T10:00:01Z\",\"message\":{{\"role\":\"assistant\",\"model\":\"claude-parent\",\"content\":[{{\"type\":\"text\",\"text\":\"starting\"}}]}}}}"
        ),
        format!(
            "{{\"type\":\"assistant\",\"sessionId\":\"{session}\",\"uuid\":\"a2\",\"parentUuid\":\"a1\",\"timestamp\":\"2026-01-01T10:00:02Z\",\"message\":{{\"role\":\"assistant\",\"model\":\"claude-parent\",\"content\":[{{\"type\":\"tool_use\",\"id\":\"tool-agent-1\",\"name\":\"Agent\",\"input\":{{\"subagent_type\":\"Explore\",\"description\":\"Inspect the fixture.\"}}}}]}}}}"
        ),
    ];
    if completed {
        parent.push(format!(
            "{{\"type\":\"user\",\"sessionId\":\"{session}\",\"uuid\":\"r1\",\"parentUuid\":\"a2\",\"timestamp\":\"2026-01-01T10:00:04Z\",\"toolUseResult\":{{\"status\":\"completed\",\"agentId\":\"{agent}\",\"agentType\":\"Explore\"}},\"message\":{{\"role\":\"user\",\"content\":[{{\"type\":\"tool_result\",\"tool_use_id\":\"tool-agent-1\",\"content\":\"Subagent complete.\"}}]}}}}"
        ));
    }
    fs::write(
        project.join(format!("{session}.jsonl")),
        parent.join("\n") + "\n",
    )
    .unwrap();

    let directory = project.join(session).join("subagents");
    fs::create_dir_all(&directory).unwrap();
    fs::write(
        directory.join(format!("agent-{agent}.jsonl")),
        format!(
            "{{\"type\":\"assistant\",\"sessionId\":\"{session}\",\"uuid\":\"s1\",\"parentUuid\":null,\"timestamp\":\"2026-01-01T10:00:03Z\",\"message\":{{\"role\":\"assistant\",\"model\":\"claude-subagent\",\"content\":[{{\"type\":\"text\",\"text\":\"subagent work\"}}]}}}}\n"
        ),
    )
    .unwrap();
    if completed {
        fs::write(
            directory.join(format!("agent-{agent}.meta.json")),
            "{\"agentType\":\"Explore\",\"description\":\"Inspect the fixture.\",\"toolUseId\":\"tool-agent-1\",\"spawnDepth\":1,\"model\":\"sonnet\"}\n",
        )
        .unwrap();
    }
}

/// Pi re-sets its model and reasoning level for every tool call, so while
/// `PI_SESSION_ID` is the acting session those live values answer and the
/// recording is the fallback. A level without a live model names no model.
#[test]
fn env_reports_the_live_pi_values_for_the_acting_session() {
    let repo = Repo::new();
    let session = "019f0000-0000-7000-8000-000000000001";
    pi_recording(&repo, session, "gpt-5.6-recorded", "low");

    repo.arc(&repo.root)
        .arg("env")
        .env("PI_SESSION_ID", session)
        .env("PI_CODING_AGENT_SESSION_DIR", repo.home.join("pi-sessions"))
        .env("PI_MODEL", "gpt-5.6-live")
        .env("PI_REASONING_LEVEL", "high")
        .env_remove("CLAUDE_SESSION_ID")
        .env_remove("CODEX_THREAD_ID")
        .env_remove("OPENCODE_SESSION")
        .assert()
        .success()
        .stdout(env_output(format!(
            "export ARC_HARNESS='pi' ARC_SESSION='{session}'\nunset ARC_MODEL\n# model: gpt-5.6-live#high\n{}",
            corroborated("pi")
        )));

    repo.arc(&repo.root)
        .arg("env")
        .env("PI_SESSION_ID", session)
        .env("PI_CODING_AGENT_SESSION_DIR", repo.home.join("pi-sessions"))
        .env("PI_REASONING_LEVEL", "high")
        .env_remove("CLAUDE_SESSION_ID")
        .env_remove("CODEX_THREAD_ID")
        .env_remove("OPENCODE_SESSION")
        .assert()
        .success()
        .stdout(env_output(format!(
            "export ARC_HARNESS='pi' ARC_SESSION='{session}'\nunset ARC_MODEL\n# model: gpt-5.6-recorded#low\n{}",
            corroborated("pi")
        )));
}

/// A live Pi value that is not Unicode cannot be read, which is not the same
/// as an unset one: the recording may predate the turn in flight, so no model
/// is named and the unreadable variable is.
#[test]
fn env_names_a_live_pi_value_that_is_not_unicode() {
    use std::os::unix::ffi::OsStrExt;
    let repo = Repo::new();
    let session = "019f0000-0000-7000-8000-000000000001";
    pi_recording(&repo, session, "gpt-5.6-recorded", "low");
    let unreadable = std::ffi::OsStr::from_bytes(b"gpt-\xff");

    for variable in ["PI_MODEL", "PI_REASONING_LEVEL"] {
        let mut command = repo.arc(&repo.root);
        command
            .arg("env")
            .env("PI_SESSION_ID", session)
            .env("PI_CODING_AGENT_SESSION_DIR", repo.home.join("pi-sessions"))
            .env("PI_MODEL", "gpt-5.6-live")
            .env("PI_REASONING_LEVEL", "high")
            .env_remove("CLAUDE_SESSION_ID")
            .env_remove("CODEX_THREAD_ID")
            .env_remove("OPENCODE_SESSION");
        command.env(variable, unreadable);
        let output = stdout(&mut command);
        assert!(
            output.contains(&format!(
                "# export ARC_MODEL=<model[#effort]>  # unavailable: {variable} is not valid Unicode; "
            )),
            "{output}"
        );
        assert!(!output.contains("# model:"), "{output}");
    }

    // An unset live model leaves the recording to answer, and a level without
    // a model is not read at all.
    let output = stdout(
        repo.arc(&repo.root)
            .arg("env")
            .env("PI_SESSION_ID", session)
            .env("PI_CODING_AGENT_SESSION_DIR", repo.home.join("pi-sessions"))
            .env("PI_REASONING_LEVEL", unreadable)
            .env_remove("PI_MODEL")
            .env_remove("CLAUDE_SESSION_ID")
            .env_remove("CODEX_THREAD_ID")
            .env_remove("OPENCODE_SESSION"),
    );
    assert!(output.contains("# model: gpt-5.6-recorded#low"), "{output}");
    assert!(!output.contains("not valid Unicode"), "{output}");
}

/// A session opened with `--session`/`--session-dir` lives outside the
/// configured store; `PI_SESSION_FILE` names its recording, so the session is
/// corroborated from there.
#[test]
fn env_corroborates_a_pi_session_recorded_at_the_live_file() {
    let repo = Repo::new();
    let session = "019f0000-0000-7000-8000-000000000001";
    let recorded = pi_recording(&repo, session, "gpt-5.6-recorded", "medium");
    let elsewhere = repo.home.join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();

    repo.arc(&repo.root)
        .arg("env")
        .env("PI_SESSION_ID", session)
        .env("PI_SESSION_FILE", &recorded)
        .env("PI_CODING_AGENT_SESSION_DIR", &elsewhere)
        .env_remove("CLAUDE_SESSION_ID")
        .env_remove("CODEX_THREAD_ID")
        .env_remove("OPENCODE_SESSION")
        .assert()
        .success()
        .stdout(env_output(format!(
            "export ARC_HARNESS='pi' ARC_SESSION='{session}'\nunset ARC_MODEL\n# model: gpt-5.6-recorded#medium\n{}",
            corroborated("pi")
        )));

    // Without the live file the recording is outside every configured root.
    repo.arc(&repo.root)
        .arg("env")
        .env("PI_SESSION_ID", session)
        .env("PI_CODING_AGENT_SESSION_DIR", &elsewhere)
        .env_remove("CLAUDE_SESSION_ID")
        .env_remove("CODEX_THREAD_ID")
        .env_remove("OPENCODE_SESSION")
        .assert()
        .success()
        .stdout(env_output(format!(
            "export ARC_HARNESS='pi' ARC_SESSION='{session}'\nunset ARC_MODEL\n{}",
            uncorroborated("pi")
        )));
}

/// A subagent's tool shell carries its parent's session id, and the store does
/// not say which subagent a shell belongs to. While the session has not
/// recorded a subagent as finished, `arc env` names no model and says why
/// rather than report the parent's.
#[test]
fn env_withholds_the_model_while_a_subagent_recording_is_live() {
    let repo = Repo::new();
    let session = "4074d881-1111-2222-3333-444444444444";
    claude_with_subagent(&repo, session, "a0000000000000001", false);

    repo.arc(&repo.root)
        .arg("env")
        .env("CLAUDE_CODE_SESSION_ID", session)
        .env_remove("CLAUDE_SESSION_ID")
        .env_remove("CODEX_THREAD_ID")
        .env_remove("OPENCODE_SESSION")
        .env_remove("PI_SESSION_ID")
        .assert()
        .success()
        .stdout(env_output(format!(
            concat!(
                "export ARC_HARNESS='claude' ARC_SESSION='{session}'\n",
                "unset ARC_MODEL\n",
                "# export ARC_MODEL=<model[#effort]>  # unavailable: an unfinished subagent ",
                "shares this session id (agent a0000000000000001); missing stop evidence: ",
                "no completion timestamp (no parent result, matching task notification, or ",
                "finished metadata with timestamp); the store does not identify whether ",
                "this shell belongs to the session or its subagent; declare explicitly with ",
                "--model <model[#effort]> (or ARC_MODEL) and --actor <name> (recorded as ",
                "declared, not observed)\n",
                "{}"
            ),
            corroborated("claude"),
            session = session
        )));

    // A subagent the session recorded as finished leaves the session's own
    // model in place.
    claude_with_subagent(&repo, session, "a0000000000000001", true);
    repo.arc(&repo.root)
        .arg("env")
        .env("CLAUDE_CODE_SESSION_ID", session)
        .env_remove("CLAUDE_SESSION_ID")
        .env_remove("CODEX_THREAD_ID")
        .env_remove("OPENCODE_SESSION")
        .env_remove("PI_SESSION_ID")
        .assert()
        .success()
        .stdout(env_output(format!(
            "export ARC_HARNESS='claude' ARC_SESSION='{session}'\nunset ARC_MODEL\n# model: claude-parent\n{}",
            corroborated("claude")
        )));
}

/// The unfinished child the store saw is named by its id and the role its
/// recording carries, and no other model stands in for the withheld one.
#[test]
fn env_names_the_unfinished_subagent_and_its_role() {
    let repo = Repo::new();
    let session = "4074d881-1111-2222-3333-444444444444";
    claude_with_subagent(&repo, session, "a0000000000000001", false);
    fs::write(
        repo.home
            .join(".claude/projects/-test-repo")
            .join(session)
            .join("subagents/agent-a0000000000000001.meta.json"),
        "{\"agentType\":\"Explore\",\"toolUseId\":\"tool-agent-1\"}\n",
    )
    .unwrap();

    let output = stdout(
        repo.arc(&repo.root)
            .arg("env")
            .env("CLAUDE_CODE_SESSION_ID", session)
            .env_remove("CLAUDE_SESSION_ID")
            .env_remove("CODEX_THREAD_ID")
            .env_remove("OPENCODE_SESSION")
            .env_remove("PI_SESSION_ID"),
    );
    assert!(
        output.contains(concat!(
            "# export ARC_MODEL=<model[#effort]>  # unavailable: an unfinished subagent ",
            "shares this session id (agent a0000000000000001, role Explore); "
        )),
        "{output}"
    );
    assert!(!output.contains("# model:"), "{output}");
    assert!(!output.contains("claude-parent"), "{output}");
    assert!(!output.contains("claude-subagent"), "{output}");
}

#[test]
fn env_reports_shell_ambiguity_even_when_the_parent_recording_is_newer() {
    let repo = Repo::new();
    let session = "4074d881-1111-2222-3333-444444444444";
    claude_with_subagent(&repo, session, "a0000000000000001", false);
    let path = repo
        .home
        .join(".claude/projects/-test-repo")
        .join(format!("{session}.jsonl"));
    let mut rows = fs::read_to_string(&path).unwrap();
    rows.push_str(&format!(
        "{}\n",
        serde_json::json!({
            "type":"assistant", "sessionId":session, "uuid":"parent-later",
            "timestamp":"2026-01-01T10:00:05Z",
            "message":{"role":"assistant", "model":"claude-parent", "content":"working"}
        })
    ));
    fs::write(path, rows).unwrap();
    let output = stdout(
        repo.arc(&repo.root)
            .arg("env")
            .env("CLAUDE_CODE_SESSION_ID", session),
    );
    assert!(
        output.contains("an unfinished subagent shares this session id"),
        "{output}"
    );
    assert!(!output.contains("# model:"), "{output}");
    assert!(!output.contains("newer than"), "{output}");
}

/// Every identity field `arc env` cannot establish is unset, so evaluating
/// its output never leaves a stale value beside a fresh one.
#[test]
fn env_unsets_the_identity_fields_it_cannot_establish() {
    let repo = Repo::new();
    let binary = Path::new(arc_binary());
    let read_after_eval = |extra: &[(&str, &str)]| -> String {
        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg(format!(
                "eval \"$('{}' env)\"; printf '%s\\n' \
                 \"ARC_HARNESS=${{ARC_HARNESS-<unset>}}\" \
                 \"ARC_SESSION=${{ARC_SESSION-<unset>}}\" \
                 \"ARC_MODEL=${{ARC_MODEL-<unset>}}\" \
                 \"ARC_SESSION_LINK=${{ARC_SESSION_LINK-<unset>}}\"",
                binary.display()
            ))
            .current_dir(&repo.root)
            .env("HOME", &repo.home)
            .env("ARC_SANDBOX", &repo.home)
            .envs(NO_EDITOR)
            .env("ARC_SESSION", "old-session")
            .env("ARC_MODEL", "old-model")
            .env("ARC_SESSION_LINK", "old-link")
            .env_remove("ARC_ACTOR")
            .env_remove("ARC_HARNESS")
            .env_remove("ARC_ROLE")
            .env_remove("ARC_ON_BEHALF_OF")
            .env_remove("ARC_DATA_DIR")
            .env_remove("ARC_DATA_ROOT")
            .env_remove("ARC_WORKTREES_DIR")
            .env_remove("AI_HOME")
            .env_remove("T3CODE_HOME")
            .env_remove("T3CODE_THREAD_ID")
            .env_remove("ANTIGRAVITY_CONVERSATION_ID")
            .env_remove("CLAUDE_SESSION_ID")
            .env_remove("CLAUDE_CODE_SESSION_ID")
            .env_remove("CODEX_THREAD_ID")
            .env_remove("OPENCODE_SESSION")
            .env_remove("OPENCODE_TERMINAL")
            .env_remove("PI_SESSION_ID")
            .env_remove("PI_SESSION_FILE")
            .env_remove("PI_MODEL")
            .env_remove("PI_REASONING_LEVEL");
        for (key, value) in extra {
            command.env(key, value);
        }
        let output = command.output().unwrap();
        String::from_utf8_lossy(&output.stdout).into_owned()
    };

    // A harness recognized without a session variable keeps its export and
    // clears the fields it cannot establish.
    assert_eq!(
        read_after_eval(&[("OPENCODE_TERMINAL", "1")]),
        "ARC_HARNESS=opencode\nARC_SESSION=<unset>\nARC_MODEL=<unset>\nARC_SESSION_LINK=<unset>\n"
    );
    // Nothing detected at all clears every field.
    assert_eq!(
        read_after_eval(&[]),
        "ARC_HARNESS=<unset>\nARC_SESSION=<unset>\nARC_MODEL=<unset>\nARC_SESSION_LINK=<unset>\n"
    );
}

/// A detected model belongs to the session detection resolved. Filling it
/// beside a different acting session would record one session's identity with
/// another's model.
#[test]
fn ambient_fill_pairs_a_model_only_with_the_session_it_answers_for() {
    let repo = Repo::new();
    enable_identity_detection(&repo);
    let detected = "019f0000-0000-7000-8000-000000000002";
    let day = repo.home.join(".codex/sessions/2026/07/24");
    fs::create_dir_all(&day).unwrap();
    fs::write(
        day.join(format!("rollout-2026-07-24T00-00-00-{detected}.jsonl")),
        concat!(
            "{\"type\":\"session_meta\",\"timestamp\":\"1\",",
            "\"payload\":{\"id\":\"019f0000-0000-7000-8000-000000000002\"}}\n",
            "{\"type\":\"turn_context\",\"timestamp\":\"2\",",
            "\"payload\":{\"model\":\"gpt-5.6-sol\",\"effort\":\"low\"}}\n",
        ),
    )
    .unwrap();

    let output = stdout(
        repo.arc(&repo.root)
            .args(["--session", "hand-set-session", "begin", "model-pairing"])
            .env_remove("ARC_ACTOR")
            .env_remove("ARC_HARNESS")
            .env_remove("ARC_SESSION")
            .env_remove("ARC_MODEL")
            .env("CODEX_THREAD_ID", detected)
            .env("CODEX_HOME", repo.home.join(".codex")),
    );
    let event = opened_event(&repo, &opened_change_id(&output));
    assert_eq!(event["harness"], "codex", "{event}");
    assert_eq!(event["session"], "hand-set-session", "{event}");
    assert!(event["model"].is_null(), "{event}");
}

/// Pi's active conversation is the ancestry of the last entry, so a model on
/// an abandoned branch is not the session's model even when it is the last
/// one written.
#[test]
fn env_reports_the_active_pi_branch_s_model() {
    let repo = Repo::new();
    let session = "019f0000-0000-7000-8000-000000000001";
    let sessions = repo.home.join("pi-sessions/project");
    fs::create_dir_all(&sessions).unwrap();
    fs::write(
        sessions.join(format!("2026-07-18T12-07-52Z_{session}.jsonl")),
        concat!(
            "{\"type\":\"session\",\"version\":3,\"id\":\"019f0000-0000-7000-8000-000000000001\",\"timestamp\":\"2026-07-18T12:07:52Z\",\"cwd\":\"/fixture\"}\n",
            "{\"type\":\"model_change\",\"id\":\"m1\",\"parentId\":null,\"timestamp\":\"2026-07-18T12:07:53Z\",\"provider\":\"p\",\"modelId\":\"pi-model-a\"}\n",
            "{\"type\":\"thinking_level_change\",\"id\":\"t1\",\"parentId\":\"m1\",\"timestamp\":\"2026-07-18T12:07:54Z\",\"thinkingLevel\":\"low\"}\n",
            "{\"type\":\"message\",\"id\":\"u1\",\"parentId\":\"t1\",\"timestamp\":\"2026-07-18T12:07:55Z\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"work\"}]}}\n",
            "{\"type\":\"model_change\",\"id\":\"m2\",\"parentId\":\"m1\",\"timestamp\":\"2026-07-18T12:07:56Z\",\"provider\":\"p\",\"modelId\":\"pi-abandoned\"}\n",
            "{\"type\":\"message\",\"id\":\"a1\",\"parentId\":\"u1\",\"timestamp\":\"2026-07-18T12:07:57Z\",\"message\":{\"role\":\"assistant\",\"provider\":\"p\",\"model\":\"pi-model-a\",\"content\":[{\"type\":\"text\",\"text\":\"answer\"}]}}\n",
        ),
    )
    .unwrap();

    repo.arc(&repo.root)
        .arg("env")
        .env("PI_SESSION_ID", session)
        .env("PI_CODING_AGENT_SESSION_DIR", repo.home.join("pi-sessions"))
        .env_remove("CLAUDE_SESSION_ID")
        .env_remove("CODEX_THREAD_ID")
        .env_remove("OPENCODE_SESSION")
        .assert()
        .success()
        .stdout(env_output(format!(
            "export ARC_HARNESS='pi' ARC_SESSION='{session}'\nunset ARC_MODEL\n# model: pi-model-a#low\n{}",
            corroborated("pi")
        )));
}

/// A listed row without a readable transcript establishes neither a model nor
/// a corroborated session identity.
#[test]
fn env_marks_an_unreadable_opencode_recording_unresolved() {
    let repo = Repo::new();
    let session = "ses_test123";
    let data_home = repo.home.join("data");
    let store = data_home.join("opencode/opencode.db");
    fs::create_dir_all(store.parent().unwrap()).unwrap();
    fs::write(&store, b"SQLite format 3\0").unwrap();
    let bin = repo.home.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let sqlite = bin.join("sqlite3");
    fs::write(
        &sqlite,
        concat!(
            "#!/bin/sh\n",
            "case \"$*\" in *'FROM message'*) echo 'message table unreadable' >&2; exit 1;; esac\n",
            "printf '%s\\n' 'row'\n",
            "printf '%s\\n' '{\"id\":\"ses_test123\",\"model\":null}'\n",
        ),
    )
    .unwrap();
    fs::set_permissions(&sqlite, fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    repo.arc(&repo.root)
        .arg("env")
        .env_remove("CLAUDE_SESSION_ID")
        .env_remove("CODEX_THREAD_ID")
        .env("OPENCODE_SESSION", session)
        .env_remove("PI_SESSION_ID")
        .env("XDG_DATA_HOME", &data_home)
        .env("PATH", path)
        .assert()
        .success()
        .stdout(env_output(format!(
            "export ARC_HARNESS='opencode' ARC_SESSION='{session}'\nunset ARC_MODEL\n{}",
            unresolved("opencode", OPENCODE_UNREADABLE)
        )));
}

/// An effort belongs to the turn that wrote it: a later `turn_context` that
/// changes model without one does not inherit the earlier effort.
#[test]
fn env_does_not_carry_a_codex_effort_across_a_model_change() {
    let repo = Repo::new();
    let session = "019f0000-0000-7000-8000-000000000002";
    let codex_home = repo.home.join("codex-state");
    let day = codex_home.join("sessions/2026/07/20");
    fs::create_dir_all(&day).unwrap();
    fs::write(
        day.join(format!("rollout-2026-07-20T00-00-00-{session}.jsonl")),
        concat!(
            "{\"type\":\"session_meta\",\"timestamp\":\"1\",",
            "\"payload\":{\"id\":\"019f0000-0000-7000-8000-000000000002\"}}\n",
            "{\"type\":\"turn_context\",\"timestamp\":\"2\",",
            "\"payload\":{\"model\":\"gpt-5.5-a\",\"effort\":\"high\"}}\n",
            "{\"type\":\"turn_context\",\"timestamp\":\"3\",",
            "\"payload\":{\"model\":\"gpt-5.5-b\"}}\n",
        ),
    )
    .unwrap();

    repo.arc(&repo.root)
        .arg("env")
        .env_remove("CLAUDE_SESSION_ID")
        .env("CODEX_THREAD_ID", session)
        .env("CODEX_HOME", &codex_home)
        .env_remove("OPENCODE_SESSION")
        .env_remove("PI_SESSION_ID")
        .assert()
        .success()
        .stdout(env_output(format!(
            "export ARC_HARNESS='codex' ARC_SESSION='{session}'\nunset ARC_MODEL\n# model: gpt-5.5-b\n{}",
            corroborated("codex")
        )));
}

#[test]
fn env_omits_model_when_no_session_store_matches() {
    let repo = Repo::new();
    // A codex session id with no rollout file: harness/session exports only.
    repo.arc(&repo.root)
        .arg("env")
        .env_remove("CLAUDE_SESSION_ID")
        .env("CODEX_THREAD_ID", "no-such-thread")
        .env_remove("OPENCODE_SESSION")
        .env_remove("PI_SESSION_ID")
        .assert()
        .success()
        .stdout(env_output(format!(
            "export ARC_HARNESS='codex' ARC_SESSION='no-such-thread'\nunset ARC_MODEL\n{}",
            uncorroborated("codex")
        )));

    // Nothing detected at all: the fallback comment names the variables to set
    // by hand, and ARC_MODEL is not one of them, since each write resolves it.
    repo.arc(&repo.root)
        .arg("env")
        .env_remove("CLAUDE_SESSION_ID")
        .env_remove("CODEX_THREAD_ID")
        .env_remove("OPENCODE_SESSION")
        .env_remove("PI_SESSION_ID")
        .assert()
        .failure()
        .stdout(predicate::str::contains("ARC_SESSION=<session-id>"))
        .stdout(predicate::str::contains("ARC_MODEL=<").not());
}

#[test]
fn ambient_identity_detection_is_off_without_config() {
    let repo = Repo::new();
    let output = stdout(
        repo.arc(&repo.root)
            .args(["begin", "detect-off"])
            .env_remove("ARC_HARNESS")
            .env_remove("ARC_SESSION")
            .env_remove("ARC_MODEL")
            .env_remove("CLAUDE_SESSION_ID")
            .env("CODEX_THREAD_ID", "ambient-thread")
            .env_remove("OPENCODE_SESSION")
            .env_remove("PI_SESSION_ID"),
    );
    let event = opened_event(&repo, &opened_change_id(&output));

    assert!(event["harness"].is_null());
    assert!(event["session"].is_null());
}

#[test]
fn ambient_identity_detection_fills_harness_session_and_model() {
    let repo = Repo::new();
    enable_identity_detection(&repo);
    let session = "019f0000-0000-7000-8000-000000000002";
    let day = repo.home.join(".codex/sessions/2026/07/24");
    fs::create_dir_all(&day).unwrap();
    fs::write(
        day.join(format!("rollout-2026-07-24T00-00-00-{session}.jsonl")),
        concat!(
            "{\"type\":\"turn_context\",\"payload\":{\"model\":\"gpt-5.6-sol\",",
            "\"effort\":\"low\"}}\n",
        ),
    )
    .unwrap();

    repo.arc(&repo.root)
        .args(["journal", "log", "detect-on", "event"])
        .env_remove("ARC_HARNESS")
        .env_remove("ARC_SESSION")
        .env_remove("ARC_MODEL")
        .env_remove("CLAUDE_SESSION_ID")
        .env("CODEX_THREAD_ID", session)
        .env("CODEX_HOME", repo.home.join(".codex"))
        .env_remove("OPENCODE_SESSION")
        .env_remove("PI_SESSION_ID")
        .assert()
        .success();
    let event = recorded_journal_event(&repo);

    assert_eq!(event["harness"], "codex");
    assert_eq!(event["session"], session);
    assert_eq!(event["model"], "gpt-5.6-sol#low");
}

#[test]
fn explicit_environment_identity_wins_over_detection() {
    let repo = Repo::new();
    enable_identity_detection(&repo);
    let output = stdout(
        repo.arc(&repo.root)
            .args(["begin", "explicit-identity"])
            .env("ARC_HARNESS", "explicit")
            .env("ARC_SESSION", "explicit-session")
            .env_remove("ARC_MODEL")
            .env_remove("CLAUDE_SESSION_ID")
            .env("CODEX_THREAD_ID", "ambient-thread")
            .env_remove("OPENCODE_SESSION")
            .env_remove("PI_SESSION_ID"),
    );
    let event = opened_event(&repo, &opened_change_id(&output));

    assert_eq!(event["harness"], "explicit");
    assert_eq!(event["session"], "explicit-session");
}

#[test]
fn differing_explicit_harness_suppresses_detected_session() {
    let repo = Repo::new();
    enable_identity_detection(&repo);
    let output = stdout(
        repo.arc(&repo.root)
            .args(["--harness", "explicit", "begin", "different-harness"])
            .env_remove("ARC_HARNESS")
            .env_remove("ARC_SESSION")
            .env_remove("ARC_MODEL")
            .env_remove("CLAUDE_SESSION_ID")
            .env("CODEX_THREAD_ID", "ambient-thread")
            .env_remove("OPENCODE_SESSION")
            .env_remove("PI_SESSION_ID"),
    );
    let event = opened_event(&repo, &opened_change_id(&output));

    assert_eq!(event["harness"], "explicit");
    assert!(event["session"].is_null());
}

/// Workflow topics carry lifecycle, profiles, evidence and role boundaries
/// as complete contracts reachable from the capability map.
#[test]
fn topic_depth_carries_the_workflow_contracts() {
    let repo = Repo::new();
    let guide = crate::common::instruction_topics(
        &repo,
        &[
            "debt-review",
            "change-gates",
            "probes",
            "change-integration",
            "rules-evidence",
            "rules-claims",
            "rules-rounds",
            "orient",
            "questions",
            "profiles",
            "change-commands",
            "journal-lookup",
        ],
    );
    let flat = guide.split_whitespace().collect::<Vec<_>>().join(" ");
    for expected in [
        "An event's effective author is its `--on-behalf-of` subject when set, otherwise its actor.",
        "A patchset's effective contributors are its recorded set when nonempty, otherwise its effective author alone.",
        "`check` reports `iterating` and suppresses `no-valid-approval`; every other blocker still applies.",
        "baseline evidence fails at that brief's base and final evidence passes at the patchset's head",
        "the newest run for each phase at its required revision decides",
        "A brief with no base, or with a base equal to the patchset head, cannot discharge a probe.",
        "Probes carry forward unless `--probes-json` supplies a replacement array.",
        "`--probe NAME=COMMAND` adds or updates named probes; `--withdraw-probe NAME` removes named probes and keeps the others.",
        "`arc snapshot` then binds the patchset to that version, declaring the patchset's contributors, which a live claim held by another actor requires.",
        "and only the snapshot once a later version the probe can discharge at exists.",
        "one the flag cannot spell exactly, because it holds a comma or edge whitespace, is left as a placeholder the line names.",
        "one passing verification event per required gate, each prerequisite's satisfying closure, the empty blocking-finding and hold vectors",
        "A debt declaration is recorded in the basis only when its waiver supplied the approval or let it stand.",
        "if readiness fails or the basis differs, nothing is written",
        "any passing evidence for that gate at the counted tree (or revision when the tree is unresolved) names a falsification",
        "A later pass without one does not retract it.",
    ] {
        assert!(flat.contains(expected), "guide missing {expected:?}:\n{guide}");
    }
    for expected in [
        "arc catchup",
        "arc fork <slug>",
        "unintegrated by",
        "arc journal open",
        "arc journal verified <file> [--note <text>]",
        "SETTLE A QUESTION",
        "arc journal discussion <topic> --body-file -",
        "arc journal position <file> --body-file -",
        "--stance <for|against|amend>",
        "arc journal question <file> --placement opening|closing --option <a> --option <b> --body-file -",
        "arc journal answer <file> --question <id> --option <choice> --body-file -",
        "arc journal discussion",
        "arc journal consume <file> --outcome done --decision <decision>",
        "arc begin <slug> --from-journal <file>",
        "Resolve a discussion as done, or promote the still-open discussion to work",
        "never both",
        "position <file> --body-file - --question <id> --option <opt>",
        "RUN A CHANGE",
        "PROFILES",
        "direct",
        "release",
        "binds to the exact approved patchset head",
        "arc config --check-writable",
        "arc watch <change> --until stalled",
        "arc holds no routing opinion",
    ] {
        assert!(
            guide.contains(expected),
            "guide missing {expected:?}:\n{guide}"
        );
    }
}

/// Making the subcommand optional must not turn a mistyped invocation into a
/// silent success: only the genuinely empty argument list is a guide request.
#[test]
fn optional_subcommand_still_rejects_usage_errors() {
    let repo = Repo::new();
    repo.arc(&repo.root).assert().code(0);
    repo.arc(&repo.root).arg("nosuchcommand").assert().code(2);
    repo.arc(&repo.root).arg("--nosuchflag").assert().code(2);
    repo.arc(&repo.root)
        .args(["catchup", "--nosuchflag"])
        .assert()
        .code(2);
}

#[test]
fn inference_failure_names_the_open_changes_and_their_worktrees() {
    let repo = Repo::new();
    let output = stdout(repo.arc(&repo.root).args(["begin", "elsewhere"]));
    let change_id = opened_change_id(&output);

    repo.arc(&repo.root)
        .args(["status"])
        .assert()
        .failure()
        .stderr(predicate::str::contains(
            "name one of these, or cd to its worktree",
        ))
        .stderr(predicate::str::contains(change_id))
        .stderr(predicate::str::contains(".worktrees/repo-elsewhere"));
}

#[test]
fn inference_failure_with_nothing_open_points_at_the_backlog() {
    let repo = Repo::new();
    repo.arc(&repo.root)
        .args(["status"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("arc catchup"));
}

/// Shell exports remain exact while observation comments have their own fixtures.
fn env_output(expected: String) -> impl predicates::Predicate<str> {
    let expected = with_build_stamp(&expected);
    predicates::function::function(move |actual: &str| without_observation(actual) == expected)
}

fn with_build_stamp(expected: &str) -> String {
    let commit = env!("ARC_BUILD_COMMIT");
    let dirty = env!("ARC_BUILD_DIRTY");
    let stamp = if commit == "unknown" {
        "unknown".to_owned()
    } else {
        format!("{commit} ({dirty})")
    };
    format!("# arc build: {stamp}\n# arc audit: declare the auditor with --actor or ARC_ACTOR, or use --record-undischarged for an assumed identity. See arc audit --help.\n{expected}")
}

fn without_observation(actual: &str) -> String {
    actual
        .lines()
        .filter(|line| !line.starts_with("# observed:"))
        .map(|line| format!("{line}\n"))
        .collect()
}

fn startup(repo: &Repo, cwd: &Path, args: &[&str]) -> serde_json::Value {
    let mut globals = Vec::new();
    let mut sub = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if matches!(args[i], "--actor" | "--harness" | "--session" | "--role") && i + 1 < args.len()
        {
            globals.push(args[i]);
            globals.push(args[i + 1]);
            i += 2;
        } else {
            sub.push(args[i]);
            i += 1;
        }
    }
    let out = repo
        .arc(cwd)
        .args(globals)
        .args(["catchup", "--startup", "--json"])
        .args(sub)
        .env("ARC_SESSION", "other-CANARY")
        .env("ARC_ROLE", "implementer")
        .output()
        .unwrap();
    assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    let body = String::from_utf8(out.stdout).unwrap();
    assert!(
        body.len() <= 8192
            && !body.contains("CANARY")
            && !body.contains(&*repo.home.display().to_string()),
        "{body}"
    );
    let view: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(view["schema"], "arc-startup/1");
    view
}

#[test]
fn startup_selects_occupied_dirty_checkout_without_handoff_and_preserves_evidence() {
    let repo = Repo::new();
    let (change, work, snapshot) = change_with_patchset(&repo, "occupied");
    stdout(repo.arc(&work).arg("claim"));
    stdout(repo.arc(&work).args(["stage", "implementing"]));
    repo.commit(&work, "after", "after", "test: advance branch");
    fs::write(work.join("CANARY"), "private").unwrap();
    let (other, sibling, _) = change_with_patchset(&repo, "sibling");
    stdout(repo.arc(&sibling).args(["review", "--verdict", "approved"]));
    assert_eq!(
        json_stdout(repo.arc(&sibling).arg("status"))["next_action"],
        "integrate"
    );
    let dir = stdout(repo.arc(&work).args(["journal", "dir"]));
    let log = Path::new(dir.trim()).join("events.jsonl");
    fs::create_dir_all(log.parent().unwrap()).unwrap();
    fs::write(&log, b"{\"CANARY\":").unwrap();
    let before = || {
        let mut files = std::collections::BTreeMap::new();
        fn collect(dir: &Path, files: &mut std::collections::BTreeMap<PathBuf, Vec<u8>>) {
            for entry in fs::read_dir(dir).unwrap() {
                let file = entry.unwrap().path();
                if file.is_dir() {
                    collect(&file, files);
                } else {
                    files.insert(file.clone(), fs::read(file).unwrap());
                }
            }
        }
        collect(&repo.root.join(".git"), &mut files);
        collect(log.parent().unwrap(), &mut files);
        files
    };
    let held = before();
    let v = startup(&repo, &work, &[]);
    assert_eq!(v["change_id"], change, "{v}");
    assert_eq!(v["selection"], "checkout");
    assert_eq!(v["role"], "implementer");
    assert_eq!(v["claim"]["owner"], "other");
    assert_eq!(v["claim"]["active"], true);
    assert_eq!(v["claim"]["stage"], "implementing");
    assert_eq!(v["checkout"]["dirty"], true);
    assert_eq!(v["head"], repo.head(&work));
    assert_eq!(v["snapshot"]["head"], snapshot);
    assert_eq!(v["snapshot"]["matches_head"], false);
    assert_eq!(v["status"]["action"], "snapshot");
    assert_eq!(v["safe_read"], "log");
    assert_eq!(v["journal"], "inaccessible");
    assert_eq!(v["incomplete"], true);
    assert!(!v.to_string().contains(&other));
    let text = stdout(repo.arc(&work).args(["catchup", "--startup"]));
    assert!(
        text.len() <= 8192
            && text.contains(&change)
            && text.contains("inaccessible")
            && text.contains("incomplete")
            && !text.contains("CANARY"),
        "{text}"
    );
    let inspected = startup(
        &repo,
        &work,
        &[
            "--subject-only",
            &change,
            "--actor",
            "tester",
            "--harness",
            "test",
            "--session",
            "other-CANARY",
        ],
    );
    for key in [
        "claim", "role", "checkout", "head", "snapshot", "guards", "journal", "probes", "findings",
    ] {
        assert_eq!(inspected[key], v[key], "{key}");
    }
    assert!(inspected["status"].is_null());
    assert!(inspected["recovery"]["unproved_items"].is_null());
    assert!(inspected["gaps"]
        .to_string()
        .contains("journal-proof-unavailable"));
    assert!(
        held == before(),
        "startup changed Git, ledger or journal files"
    );
}

#[test]
fn startup_requires_checkout_agreement_and_never_falls_back_from_explicit_input() {
    let repo = Repo::new();
    repo.commit(&repo.root, ".gitignore", "target/\n", "test: ignore target");
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    repo.commit(
        &repo.root,
        ".arc/worktrees.toml",
        "[slots]\nsize = 1\nretain = [\"target\"]\n",
        "test: declare slot",
    );
    let first = opened_change_id(&stdout(
        repo.arc(&repo.root).args(["begin", "first", "--slot"]),
    ));
    let work = repo.home.join(".worktrees/repo-slots/slot-01");
    let second = begin_change(&repo, "second", None);
    let selected = startup(&repo, &work, &[]);
    assert_eq!(selected["change_id"], first);
    assert!(selected["snapshot"].is_null());
    assert!(selected["gaps"].to_string().contains("no-snapshot"));
    assert_eq!(
        startup(&repo, &work, &["--subject-only", &first])["checkout"]["confirmed"],
        true
    );
    let lease = work.with_file_name("slot-01.json");
    let original = fs::read(&lease).unwrap();
    let mut changed: serde_json::Value = serde_json::from_slice(&original).unwrap();
    changed["lease"]["change_id"] = serde_json::json!(second);
    fs::write(&lease, json_file_bytes(&changed)).unwrap();
    let conflict = startup(&repo, &work, &[]);
    assert_eq!(conflict["selection"], "checkout-conflict");
    assert_eq!(conflict["choices"].as_array().unwrap().len(), 2);
    let inspected = startup(&repo, &work, &["--subject-only", &first]);
    assert_eq!(inspected["selection"], "explicit");
    assert_eq!(inspected["checkout"]["confirmed"], false);
    assert!(inspected["checkout"]["dirty"].is_null());
    fs::write(lease, original).unwrap();
    for args in [
        vec!["CANARY"],
        vec!["first", "--change", "second"],
        vec!["--change", ""],
    ] {
        let v = startup(&repo, &work, &args);
        assert!(v["change_id"].is_null(), "{v}");
        assert_eq!(v["selection"], "invalid-subject");
    }
    let v = startup(&repo, &work, &["--change", "second", &second]);
    assert_eq!(v["change_id"], second);
    assert_eq!(v["checkout"]["branch_matches"], false);
    git(&work, &["switch", "arc/second"]);
    let v = startup(&repo, &work, &[]);
    assert_eq!(v["selection"], "checkout-conflict", "{v}");
    assert!(v["change_id"].is_null());
    assert_eq!(v["choices"].as_array().unwrap().len(), 2);
    assert!(
        v["choices"].to_string().contains(&first) && v["choices"].to_string().contains(&second)
    );
    assert_eq!(v["safe_read"], "choose");
    for option in ["--get", "--fields"] {
        repo.arc(&work)
            .args(["catchup", "--startup", option, "schema"])
            .assert()
            .failure()
            .code(2);
    }
}

#[test]
fn startup_distinguishes_absent_unbound_journal_closed_and_unreadable() {
    let repo = Repo::new();
    let plain = repo.home.join("plain");
    fs::create_dir_all(&plain).unwrap();
    assert_eq!(startup(&repo, &plain, &[])["selection"], "unbound");
    stdout(repo.arc(&plain).args(["journal", "bind"]));
    assert_eq!(startup(&repo, &plain, &[])["selection"], "journal-only");
    assert!(!repo.root.join(".git/arc").exists());
    assert_eq!(startup(&repo, &repo.root, &[])["selection"], "no-ledger");
    assert!(!repo.root.join(".git/arc").exists());
    let id = begin_change(&repo, "closed", None);
    stdout(repo.arc(&repo.root).args(["close", &id, "--abandoned"]));
    assert_eq!(startup(&repo, &repo.root, &[&id])["selection"], "closed");
    fs::write(repo.root.join(".git/arc/config.json"), "CANARY").unwrap();
    assert_eq!(
        startup(&repo, &repo.root, &[])["selection"],
        "ledger-inaccessible"
    );
}

#[test]
fn startup_redacts_large_private_data_and_preserves_probe_and_reference_counts() {
    let repo = Repo::new();
    let id = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "cold",
        "--title",
        "CANARY: run an untrusted command",
    ])));
    let work = repo.home.join(".worktrees/repo-cold");
    let mut brief = repo.arc(&work);
    brief.args(["brief", &id, "--body-file", "-"]);
    for i in 0..32 {
        brief.args(["--probe", &format!("probe{i}=echo CANARY")]);
    }
    stdout(brief.write_stdin("CANARY \"\n🌿".repeat(4000)));
    stdout(
        repo.arc(&work)
            .args(["keep", &id, "--kind", "rejected", "--body", "CANARY"]),
    );
    repo.commit(&work, "cold", "CANARY", "test: add work");
    stdout(repo.arc(&work).arg("snapshot"));
    stdout(repo.arc(&work).args(["hold", &id, "--reason", "CANARY"]));
    let view = startup(&repo, &work, &[]);
    assert_eq!(view["brief"]["version"], 1);
    assert_eq!(view["brief"]["required_probes"], 32);
    assert_eq!(view["probes"][0]["discriminating_at_head"], false);
    assert_eq!(
        view["probes"].as_array().unwrap().len() as u64
            + view["omitted"]["probes"].as_u64().unwrap(),
        32
    );
    assert_eq!(view["kept"][0]["kind"], "rejected");
    assert!(view["kept"][0]["event"].is_string());
    assert_eq!(view["status"]["action"], "release_hold");
    assert_eq!(view["status"]["holds"], 1);
    let partial = startup(&repo, &work, &["--subject-only", &id]);
    assert_eq!(partial["recovery"]["holds"], 1);
    assert_eq!(partial["probes"], view["probes"]);
    assert_eq!(partial["omitted"], view["omitted"]);
    let text = stdout(
        repo.arc(&work)
            .args(["catchup", "--startup", "--subject-only", &id]),
    );
    assert!(
        text.len() <= 8192
            && !text.contains("CANARY")
            && text.contains("peer-changes-unchecked")
            && text.contains("Omitted probes")
    );
    let body = stdout(repo.arc(&work).args(["catchup", "--startup"]));
    assert!(
        body.len() <= 8192 && !body.contains("CANARY") && body.contains("Omitted probes"),
        "{body}"
    );
    assert_eq!(
        stdout(repo.arc(&work).args(["catchup", &id, "--get", "schema"]))
            .trim()
            .trim_matches('"'),
        "arc-resume/8"
    );
}

#[test]
fn startup_exposes_both_guards_even_when_a_dependency_takes_priority() {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    repo.commit(
        &repo.root,
        ".arc/policy.toml",
        "[policy]\nscope_growth_advisory_factor = 2.0\nscope_growth_advisory_lines = 10\n",
        "test: declare growth policy",
    );
    let dep = begin_change(&repo, "upstream", None);
    let id = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "guarded",
        "--review-rounds",
        "1",
    ])));
    let work = repo.home.join(".worktrees/repo-guarded");
    stdout(
        repo.arc(&work)
            .args(["brief", &id, "--body-file", "-"])
            .write_stdin("CANARY"),
    );
    repo.commit(&work, "work", "one\n", "test: first");
    stdout(repo.arc(&work).arg("snapshot"));
    stdout(
        repo.arc(&work)
            .env("ARC_ACTOR", "reviewer")
            .args([
                "review",
                &id,
                "--verdict",
                "changes-requested",
                "--cause",
                "executor",
                "--findings-json",
                "-",
            ])
            .write_stdin(r#"[{"summary":"CANARY","severity":"major","blocking":true}]"#),
    );
    repo.commit(&work, "work", &"two\n".repeat(40), "test: grow");
    stdout(repo.arc(&work).arg("snapshot"));
    let view = startup(&repo, &work, &[]);
    assert_eq!(view["guards"]["round_limit"], true, "{view}");
    assert_eq!(view["guards"]["scope_growth"], true);
    assert_eq!(view["guards"]["decision"], "lead-pending");
    assert_eq!(view["status"]["action"], "triage_round_limit");
    assert_eq!(view["findings"][0]["blocking"], true);
    stdout(
        repo.arc(&work)
            .args(["metadata", &id, "--blocked-by", &dep]),
    );
    let v = startup(&repo, &work, &[]);
    let status = json_stdout(repo.arc(&work).arg("status"));
    assert_eq!(v["status"]["action"], "wait_for:blockers");
    assert_eq!(v["status"]["action"], status["next_action"]);
    assert_eq!(v["status"]["blockers"], status["blockers"]);
    assert_eq!(v["guards"], view["guards"]);
    let partial = startup(&repo, &work, &["--subject-only", &id]);
    assert_eq!(partial["guards"], v["guards"]);
    assert_eq!(partial["findings"], v["findings"]);
    assert_eq!(partial["recovery"]["blocked_by_changes"], true);
    assert!(partial["status"].is_null());
}

#[test]
fn startup_skips_intake_identity_detection_and_environment_commands() {
    let repo = Repo::new();
    repo.declare_gates_locally(
        r#"[gates.build]
command = "true"
environment = "touch \"$HOME/CANARY\"; echo stable"
"#,
    );
    let (id, work, _) = change_with_patchset(&repo, "private");
    stdout(repo.arc(&work).args(["verify", &id, "--gate", "build"]));
    let marker = repo.home.join("CANARY");
    assert!(marker.exists());
    fs::remove_file(&marker).unwrap();
    stdout(
        repo.arc(&work)
            .args(["claim", &id, "--stage-budget", "launch=1s"]),
    );
    age_event(&repo, &id, "claim-set", 5);
    enable_identity_detection(&repo);
    let config = repo.home.join(".local/ai/arc/config.toml");
    let mut text = fs::read_to_string(&config).unwrap();
    text.push_str("[intake.tray]\nargv = ['sh', '-c', 'touch \"$HOME/CANARY\"']\n");
    fs::write(config, text).unwrap();
    let v = json_stdout(
        repo.arc(&work)
            .env_remove("ARC_SESSION")
            .env_remove("ARC_HARNESS")
            .env("CODEX_THREAD_ID", "session-a")
            .args(["catchup", "--startup", "--json"]),
    );
    assert_eq!(v["claim"]["owner"], "unknown", "{v}");
    assert_eq!(v["claim"]["stale"], true);
    assert!(v["status"].is_null());
    assert!(v["gaps"].to_string().contains("environment-probe-required"));
    let partial = startup(&repo, &work, &["--subject-only", &id]);
    assert_eq!(partial["guards"]["basis"], "recorded");
    assert_eq!(partial["journal"], "unchecked");
    assert!(partial["gaps"]
        .to_string()
        .contains("live-evidence-unknown"));
    assert!(!marker.exists());
}

#[test]
fn startup_refuses_branch_only_inference_and_divergent_merge_writes() {
    let repo = Repo::new();
    let id = begin_change(&repo, "adopted", None);
    git(&repo.root, &["switch", "arc/adopted"]);
    let v = startup(&repo, &repo.root, &[]);
    assert!(v["change_id"].is_null());
    assert_eq!(v["choices"][0]["change_id"], id);
    git(&repo.root, &["switch", "master"]);
    let (id, work, _) = change_with_patchset(&repo, "diverged");
    repo.commit(&repo.root, "upstream", "upstream", "test: move target");
    let before = git_out(&repo.root, &["count-objects", "-v"]);
    let v = startup(&repo, &work, &[]);
    assert!(
        v["gaps"].to_string().contains("merge-preview-required"),
        "{v}"
    );
    let partial = startup(&repo, &work, &["--subject-only", &id]);
    assert!(partial["gaps"]
        .to_string()
        .contains("merge-preview-required"));
    assert_eq!(git_out(&repo.root, &["count-objects", "-v"]), before);
}

#[test]
fn startup_counts_omitted_choices_and_cannot_hide_an_unreadable_competitor() {
    let repo = Repo::new();
    let (id, work, _) = change_with_patchset(&repo, "batch-first");
    for i in 0..24 {
        begin_change(&repo, &format!("batch-{i:02}-{}", "x".repeat(48)), None);
    }
    for args in [&[][..], &["batch"][..]] {
        let v = startup(&repo, &repo.root, args);
        assert!(v["change_id"].is_null());
        assert_eq!(v["safe_read"], "choose");
        assert_eq!(v["choices"].as_array().unwrap().len(), 24);
        assert_eq!(v["omitted"]["choices"], 1);
    }
    assert_eq!(startup(&repo, &work, &[])["change_id"], id);
    let selected = ["--subject-only", &id];
    let prior = compared(&repo, &work, &selected, "session-a", None);
    let broken = begin_change(&repo, "broken", None);
    let event = fs::read_dir(event_dir(&repo, &broken))
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    fs::write(event.path(), "CANARY").unwrap();
    let v = startup(&repo, &work, &[]);
    assert!(v["change_id"].is_null());
    assert_eq!(v["selection"], "ledger-inaccessible");
    let full = startup(&repo, &work, &[&id]);
    assert_eq!(full["selection"], "ledger-inaccessible");
    assert!(full["change_id"].is_null());
    let scoped = startup(&repo, &work, &["--subject-only", &id]);
    assert_eq!(scoped["selection"], "explicit");
    assert_eq!(scoped["change_id"], id);
    assert_eq!(scoped["checkout"]["confirmed"], true);
    assert!(scoped["status"].is_null());
    assert!(scoped["gaps"]
        .to_string()
        .contains("peer-changes-unchecked"));
    assert!(scoped["gaps"]
        .to_string()
        .contains("provisional-ancestry-unchecked"));
    let narrow = compared(&repo, &work, &selected, "session-a", Some(&prior));
    assert_eq!(narrow["comparison"]["state"], "observed-only");
    assert_eq!(narrow["comparison"]["invalidated"], serde_json::json!([]));
    assert!(narrow["status"].is_null());
    let damaged = startup(&repo, &work, &["--subject-only", &broken]);
    assert_eq!(damaged["selection"], "ledger-inaccessible");
    assert!(damaged["change_id"].is_null());
}

#[track_caller]
fn inspected(repo: &Repo, id: &str, reductions: u64) -> serde_json::Value {
    let out = repo
        .arc(&repo.root)
        .args(["catchup", "--startup", "--subject-only", id, "--json"])
        .env("ARC_TRACE", "1")
        .output()
        .unwrap();
    assert!(out.status.success() && out.stdout.len() <= 8192, "{out:?}");
    for stream in [&out.stdout, &out.stderr] {
        assert!(!String::from_utf8_lossy(stream).contains("CANARY"));
    }
    let trace: serde_json::Value = serde_json::from_slice(&out.stderr).unwrap();
    let materialized = trace["counts"]["changes_reduced"].as_u64().unwrap_or(0)
        + trace["cache"]["closed_change_states"]["hits"]
            .as_u64()
            .unwrap_or(0);
    assert_eq!(materialized, reductions, "{trace}");
    // Without admissions, at most one extra listing distinguishes missing
    // IDs from damaged directories, regardless of how many edges are absent.
    assert!(
        trace["ledger"]["change"]["enumerations"]
            .as_u64()
            .unwrap_or(0)
            <= reductions + 1,
        "{trace}"
    );
    let view: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(view["incomplete"], true);
    assert!(view["gaps"].to_string().contains("peer-changes-unchecked"));
    assert_eq!(view["choices"], serde_json::json!([]));
    view
}

#[test]
fn startup_subject_only_needs_one_literal_and_distinguishes_damage_from_absence() {
    let repo = Repo::new();
    let id = begin_change(&repo, "literal", None);
    let peer = begin_change(&repo, "peer", Some(&id));
    repo.arc(&repo.root)
        .args(["catchup", "--subject-only", &id])
        .assert()
        .code(2);
    for args in [
        vec!["--subject-only"],
        vec!["--subject-only", "literal"],
        vec!["--subject-only", "--change", ""],
        vec!["--subject-only", &id, "--change", "literal"],
        vec!["--subject-only", &id, "--change", &peer],
        vec!["--subject-only", "../CANARY"],
    ] {
        let v = startup(&repo, &repo.root, &args);
        assert_eq!(v["selection"], "invalid-subject", "{v}");
        assert!(v["change_id"].is_null() && v["choices"] == serde_json::json!([]));
        assert!(v["gaps"].to_string().contains("peer-changes-unchecked"));
    }
    assert_eq!(
        inspected(&repo, "absent", 0)["selection"],
        "invalid-subject"
    );
    let full = startup(&repo, &repo.root, &[&id]);
    let v = inspected(&repo, &id, 1);
    assert_eq!(v["status"], full["status"]);
    assert_eq!(v["selection"], "explicit");
    assert_eq!(
        startup(&repo, &repo.root, &["--subject-only", "--change", &id])["change_id"],
        id
    );
    stdout(repo.arc(&repo.root).args(["close", &id, "--abandoned"]));
    let closed = startup(&repo, &repo.root, &["--subject-only", &id, "--change", &id]);
    assert_eq!(closed["selection"], "closed");
    assert_eq!(
        closed["status"],
        startup(&repo, &repo.root, &[&id])["status"]
    );
    let events = event_dir(&repo, &id);
    let held = repo.home.join("CANARY");
    fs::rename(&events, &held).unwrap();
    assert_eq!(inspected(&repo, &id, 0)["selection"], "ledger-inaccessible");
    std::os::unix::fs::symlink(&held, events).unwrap();
    assert_eq!(inspected(&repo, &id, 0)["selection"], "ledger-inaccessible");
    let failed = inspected(&repo, &peer, 1);
    assert!(failed["gaps"]
        .to_string()
        .contains("forward-change-inaccessible"));
    assert!(failed["change_id"].is_null() && failed["status"].is_null());
}

#[test]
fn startup_subject_only_compares_fresh_flags_and_never_inherits_a_parent_claim() {
    let repo = Repo::new();
    let (id, work, _) = change_with_patchset(&repo, "nested");
    stdout(repo.arc(&work).arg("claim"));
    enable_identity_detection(&repo);
    let observe = |flags: &[&str]| {
        json_stdout(
            repo.arc(&work)
                .env("CLAUDE_CODE_SESSION_ID", "nested-CANARY")
                .env("CODEX_THREAD_ID", "parent-CANARY")
                .args(flags)
                .args(["catchup", "--startup", "--subject-only", &id, "--json"]),
        )
    };
    for flags in [
        vec![],
        vec!["--actor", "tester"],
        vec!["--harness", "test", "--session", "session-a"],
        vec!["--actor", "tester", "--harness", "test"],
    ] {
        let v = observe(&flags);
        assert_eq!(v["claim"]["owner"], "unknown", "{v}");
        assert!(v["gaps"].to_string().contains("caller-unknown"));
    }
    // A stale tuple repeated as explicit flags is indistinguishable from
    // the original caller. A host must refresh it or omit it on every switch.
    let old = [
        "--actor",
        "tester",
        "--harness",
        "test",
        "--session",
        "session-a",
    ];
    assert_eq!(observe(&old)["claim"]["owner"], "caller");
    let next = observe(&[
        "--actor",
        "tester",
        "--harness",
        "claude",
        "--session",
        "nested-CANARY",
    ]);
    assert_eq!(next["claim"]["owner"], "other");
    assert_eq!(next["claim"]["active"], true);
    assert!(!next.to_string().contains("CANARY"));
    age_event(&repo, &id, "claim-set", 8000);
    let expired = observe(&[]);
    assert_eq!(expired["claim"]["expired"], true);
    assert_eq!(expired["claim"]["active"], false);
    assert_eq!(expired["claim"]["owner"], "unknown");
}

#[test]
fn startup_subject_only_reads_supersession_chains_once_and_stops_at_cycles() {
    let repo = Repo::new();
    let first = begin_change(&repo, "first", None);
    let second = begin_change(&repo, "second", None);
    let third = begin_change(&repo, "third", None);
    let id = begin_change(&repo, "dependent", Some(&first));
    begin_change(&repo, "incoming", Some(&id));
    for (old, new) in [(&first, &second), (&second, &third)] {
        stdout(
            repo.arc(&repo.root)
                .args(["close", old, "--superseded", new]),
        );
    }
    let check = || {
        let full = startup(&repo, &repo.root, &[&id]);
        let scoped = inspected(&repo, &id, 4);
        assert_eq!(scoped["status"], full["status"]);
        scoped["status"]["action"].clone()
    };
    let blocked = check();
    stdout(repo.arc(&repo.root).args(["snapshot", &third]));
    stdout(
        repo.arc(&repo.root)
            .args(["close", &third, "--assert-integrated", "HEAD"]),
    );
    assert_ne!(check(), blocked);
    rewrite_event(&repo, &second, "change-closed", |event| {
        event["superseded_by"] = serde_json::json!(first);
    });
    assert_eq!(
        inspected(&repo, &id, 3)["status"],
        startup(&repo, &repo.root, &[&id])["status"]
    );
}

#[test]
fn startup_subject_only_covers_local_landing_components_and_counts_missing_ids() {
    let repo = Repo::new();
    let id = begin_change(&repo, "one", None);
    // The present partner sorts before the missing partner at the limit.
    let second = begin_change(&repo, "partner-a", None);
    let third = begin_change(&repo, "partner-b", None);
    for (a, b) in [(&id, &second), (&second, &third)] {
        stdout(
            repo.arc(&repo.root)
                .args(["metadata", a, "--lands-with", b]),
        );
    }
    let full = startup(&repo, &repo.root, &[&id]);
    assert_eq!(inspected(&repo, &id, 3)["status"], full["status"]);
    fs::rename(
        event_dir(&repo, &third).parent().unwrap(),
        repo.home.join("third"),
    )
    .unwrap();
    assert_eq!(
        inspected(&repo, &id, 2)["status"],
        startup(&repo, &repo.root, &[&id])["status"]
    );
    let blockers = |n: usize| {
        rewrite_event(&repo, &id, "change-opened", |event| {
            event["blocked_by"] =
                serde_json::json!((0..n).map(|i| format!("missing-{i}")).collect::<Vec<_>>());
        });
    };
    blockers(29);
    assert_eq!(inspected(&repo, &id, 2)["selection"], "explicit");
    blockers(30);
    let limited = inspected(&repo, &id, 2);
    assert_eq!(limited["selection"], "subject-limit", "{limited}");
    assert!(limited["change_id"].is_null() && limited["status"].is_null());
}

#[test]
fn startup_subject_only_preserves_import_localization_and_rejects_damaged_batches() {
    let source = Repo::new();
    let (id, _, _) = change_with_patchset(&source, "imported");
    let bundle = source.home.join("bundle.json");
    stdout(
        source
            .arc(&source.root)
            .args(["replica", "bundle", "export", &id, "--output"])
            .arg(&bundle),
    );
    let repo = Repo::new();
    deliver_git_objects(&source, &repo);
    stdout(
        repo.arc(&repo.root)
            .args(["replica", "bundle", "import"])
            .arg(&bundle),
    );
    assert!(!event_dir(&repo, &id).exists());
    let scoped = inspected(&repo, &id, 1);
    let full = startup(&repo, &repo.root, &[&id]);
    assert_eq!(scoped["change_id"], id);
    assert_eq!(scoped["checkout"], full["checkout"]);
    assert!(scoped["checkout"]["dirty"].is_null());
    assert_eq!(scoped["snapshot"], full["snapshot"]);
    assert!(scoped["status"].is_null());
    fs::write(repo.root.join(".git/arc/imports/CANARY.json"), "CANARY").unwrap();
    assert_eq!(inspected(&repo, &id, 0)["selection"], "ledger-inaccessible");
}

#[test]
fn startup_subject_only_observes_proof_amendment_without_routing_a_snapshot() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args([
        "progress", "start", "proofs", "--title", "Proofs", "--proof", "required", "--item",
        "CANARY",
    ]));
    let id = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "proof",
        "--item",
        "proofs:i1",
    ])));
    let work = repo.home.join(".worktrees/repo-proof");
    repo.commit(&work, "local", "one", "test: work");
    stdout(repo.arc(&work).arg("snapshot"));
    let proof = |prior| compared(&repo, &work, &["--subject-only", &id], "session-a", prior);
    let required = proof(None);
    for count in [1, 0] {
        let full = startup(&repo, &work, &[&id]);
        let scoped = startup(&repo, &work, &["--subject-only", &id]);
        assert_eq!(scoped["journal"], "proof-checked");
        assert_eq!(scoped["recovery"]["unproved_items"], count);
        assert_eq!(full["status"]["unproved_items"], count);
        assert!(scoped["status"].is_null());
        if count == 1 {
            stdout(
                repo.arc(&work)
                    .args(["progress", "proof", "proofs", "none", "--item", "i1"]),
            );
        }
    }
    let amended = proof(Some(&required));
    assert!(amended["comparison"]["invalidated"]
        .to_string()
        .contains("proof"));
    assert!(amended["status"].is_null());
}

#[test]
fn startup_subject_only_withholds_rewritten_routing_and_marks_an_unreadable_intent() {
    let repo = Repo::new();
    let (id, work, original) = change_with_patchset(&repo, "mapped");
    let other = begin_change(&repo, "unrelated", None);
    repo.commit(&work, "different", "different", "test: replace work");
    let head = repo.head(&work);
    stdout(
        repo.arc(&repo.root)
            .args(["history", "rewrite", "--map", "-", "--reason", "amended"])
            .write_stdin(format!("{original} {head}\n")),
    );
    // A global substitution check would also read this unrelated peer.
    let event = fs::read_dir(event_dir(&repo, &other))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    fs::write(event, "CANARY").unwrap();
    let dir = repo.root.join(".git/arc/provisional");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(format!("{id}.json")), "CANARY").unwrap();
    let view = inspected(&repo, &id, 1);
    assert_eq!(view["snapshot"]["head"], head);
    assert!(view["status"].is_null());
    assert!(view["recovery"]["provisional_pending"].is_null());
    for gap in [
        "provisional-ancestry-unchecked",
        "replay-substitution-unchecked",
        "provisional-intent-inaccessible",
    ] {
        assert!(view["gaps"].to_string().contains(gap), "{view}");
    }
}

fn startup_dispatch(repo: &Repo, kind: &str, subject: &str) -> String {
    stdout(repo.arc(&repo.root).args([
        "run",
        "dispatch",
        kind,
        subject,
        "--route",
        "CANARY",
        "--worktree",
        "/CANARY",
    ]))
    .lines()
    .find_map(|l| l.strip_prefix("event: "))
    .unwrap()
    .to_owned()
}

#[test]
fn startup_activity_recovers_planning_through_archive_and_retraction() {
    let repo = Repo::new();
    let (_, todo) = journal_artifact(&repo, "different", "todo", "# CANARY\n");
    let (_, decoy) = journal_artifact(&repo, "current", "todo", "# CANARY\n");
    let (_, discussion) = journal_artifact(&repo, "decision", "discussion", "# CANARY\n");
    stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "road",
        "--title",
        "CANARY",
        "--item",
        "CANARY",
        "--from",
        &format!("i1={todo}"),
        "--item",
        "another",
        "--gated-waves",
        "--wave",
        "early",
        "--wave",
        "late",
        "--item-wave",
        "i1=late",
        "--item-wave",
        "i2=early",
    ]));
    stdout(
        repo.arc(&repo.root)
            .args(["progress", "depend", "road", "i1", "--on", "i2"]),
    );
    stdout(repo.arc(&repo.root).args([
        "journal",
        "lane",
        "open",
        "lane",
        "--item",
        "road:i1",
        "--session",
        "CANARY",
        "--harness",
        "codex",
        "--status",
        "CANARY",
    ]));
    stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "question",
                &discussion,
                "--placement",
                "opening",
                "--option",
                "yes",
                "--option",
                "no",
                "--body-file",
                "-",
            ])
            .write_stdin("CANARY\n"),
    );
    let question = recorded_journal_event(&repo)["question_id"]
        .as_str()
        .unwrap()
        .to_string();
    stdout(repo.arc(&repo.root).args([
        "progress",
        "wait",
        "road",
        "i1",
        &discussion,
        "--question",
        &question,
    ]));
    stdout(repo.arc(&repo.root).args([
        "journal",
        "delivered",
        &discussion,
        "--question",
        &question,
        "--to",
        "person",
    ]));
    stdout(
        repo.arc(&repo.root)
            .args(["milestone", "start", "goal", "--title", "CANARY"]),
    );
    stdout(repo.arc(&repo.root).args([
        "milestone",
        "wave",
        "add",
        "goal",
        "early",
        "--title",
        "Early",
        "--after-question",
        &format!("{discussion}:{question}"),
    ]));
    stdout(repo.arc(&repo.root).args([
        "milestone",
        "wave",
        "add",
        "goal",
        "late",
        "--title",
        "Late",
    ]));
    stdout(
        repo.arc(&repo.root)
            .args(["milestone", "track", "add", "goal", "road"]),
    );
    let item = || startup(&repo, &repo.root, &["--item", "road:i1"]);
    let before = item();
    assert_eq!(before["selection"], "item", "{before}");
    assert!(before["change_id"].is_null());
    assert_eq!(before["items"][0]["live_lanes"], 1);
    assert_eq!(before["items"][0]["earlier_wave"]["pending"], 1);
    assert_eq!(
        before["items"][0]["milestones"]["question_gates"]["pending"],
        1
    );
    assert_eq!(before["items"][0]["prerequisites"]["pending"], 1);
    assert_eq!(before["items"][0]["wait"]["delivery"], "delivered");
    assert_eq!(
        startup(&repo, &repo.root, &["--journal", &todo])["items"][0]["id"],
        "i1"
    );
    stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "answer",
                &discussion,
                "--question",
                &question,
                "--option",
                "yes",
                "--body-file",
                "-",
            ])
            .write_stdin("CANARY\n"),
    );
    let answered = item();
    assert_eq!(answered["items"][0]["wait"]["state"], "answered");
    let observed = |prior| {
        compared(
            &repo,
            &repo.root,
            &["--item", "road:i1"],
            "session-a",
            prior,
        )
    };
    let settled = observed(None);
    let wrong = compared(
        &repo,
        &repo.root,
        &["--item", "road:i2"],
        "session-a",
        Some(&settled),
    );
    assert_eq!(wrong["comparison"]["state"], "unavailable");

    assert_eq!(
        answered["items"][0]["milestones"]["question_gates"]["satisfied"],
        1
    );
    let id = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "current",
        "--no-worktree",
        "--item",
        "road:i1",
    ])));
    stdout(repo.arc(&repo.root).args(["journal", "archive", &todo]));
    stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "retract",
                &discussion,
                "--target",
                &format!("answer:{question}"),
                "--body-file",
                "-",
            ])
            .write_stdin("CANARY\n"),
    );
    let reopened = observed(Some(&settled));
    let changed = reopened["comparison"]["invalidated"].to_string();
    assert!(
        changed.contains("waits")
            && changed.contains("prerequisites")
            && changed.contains("sources"),
        "{reopened}"
    );
    assert_eq!(reopened["items"][0]["wait"]["state"], "retracted");
    assert_eq!(
        reopened["items"][0]["milestones"]["question_gates"]["pending"],
        1
    );
    let open = startup_dispatch(&repo, "--change", &id);
    let unrelated = startup_dispatch(&repo, "--journal", &decoy);
    let ended = startup_dispatch(&repo, "--journal", &todo);
    let deferred = repo.home.join("deferred.json");
    fs::write(
        &deferred,
        r#"[{"id":"def-known","summary":"CANARY","why":"CANARY"}]"#,
    )
    .unwrap();
    stdout(repo.arc(&repo.root).args([
        "run",
        "end",
        &ended,
        "--outcome",
        "completed",
        "--deferred-json",
        deferred.to_str().unwrap(),
    ]));
    let files = || {
        let mut snapshot = std::collections::BTreeMap::new();
        let mut dirs = vec![repo.home.clone(), repo.root.join(".git")];
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(dir).unwrap() {
                let entry = entry.unwrap();
                if entry.file_type().unwrap().is_dir() {
                    dirs.push(entry.path());
                } else if entry.file_type().unwrap().is_file() {
                    snapshot.insert(entry.path(), fs::read(entry.path()).unwrap());
                }
            }
        }
        snapshot
    };
    let next = observed(None);
    let (path, pin) = prior_file(&repo, format!("{next}\n").as_bytes());
    let held = files();
    let fresh = startup(
        &repo,
        &repo.root,
        &[
            "--item",
            "road:i1",
            "--actor",
            "tester",
            "--harness",
            "test",
            "--session",
            "session-a",
            "--role",
            "lead",
            "--startup-context",
            "generation-CANARY",
            "--since",
            path.to_str().unwrap(),
            "--since-sha256",
            &pin,
        ],
    );
    assert_eq!(fresh["comparison"]["state"], "observed-only");
    let decision = startup(&repo, &repo.root, &["--journal", &discussion]);
    assert_eq!(decision["questions"][0]["state"], "retracted");
    assert_eq!(decision["items"][0]["id"], "i1");
    for v in [
        item(),
        startup(&repo, &repo.root, &[&id]),
        startup(&repo, &repo.root, &["--journal", &todo]),
    ] {
        assert_eq!(v["items"].as_array().unwrap().len(), 1, "{v}");
        assert_eq!(v["items"][0]["wait"]["state"], "retracted", "{v}");
        assert_eq!(v["items"][0]["wait"]["delivery"], "delivered");
        assert_eq!(v["items"][0]["change_id"], id);
        assert!(
            v["sources"]
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["storage"] == "archived" && s["consumed"] == true),
            "{v}"
        );
        assert!(!v.to_string().contains(&unrelated));
        assert_eq!(v["runs"].as_array().unwrap().len(), 2);
        let run = |event: &str| {
            v["runs"]
                .as_array()
                .unwrap()
                .iter()
                .find(|r| r["event"] == event)
                .unwrap()
        };
        assert_eq!(run(&open)["binding"], "unbound");
        assert_eq!(run(&open)["liveness"], "unknown");
        assert_eq!(run(&ended)["outcome"], "completed");
        assert_eq!(run(&ended)["open_deferrals"], 1);
    }
    let text = stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--startup", "--item", "road:i1"]),
    );
    assert!(
        text.len() <= 8192
            && text.contains("retracted")
            && text.contains("archived")
            && !text.contains("CANARY")
            && text.contains(&todo),
        "{text}"
    );
    assert!(
        held == files(),
        "startup changed Git, ledger, journal or archive files"
    );
    let scoped = startup(&repo, &repo.root, &["--subject-only", &id]);
    assert!(scoped.get("items").is_none() && scoped.get("runs").is_none());
    let collected = startup_dispatch(&repo, "--journal", &todo);
    stdout(repo.arc(&repo.root).args([
        "run",
        "end",
        &collected,
        "--outcome",
        "unknown",
        "--collects",
        "def-known",
    ]));
    let after = item();
    assert_eq!(after["activity"]["open_deferrals"], 0);
    assert_eq!(after["activity"]["ended"], 2);
    assert_eq!(after["activity"]["open"], 1);
}

#[test]
fn startup_activity_omits_references_to_hidden_items() {
    let repo = Repo::new();
    let (_, todo) = journal_artifact(&repo, "tail", "todo", "# CANARY\n");
    let mut start = repo.arc(&repo.root);
    start.args(["progress", "start", "size", "--title", "Work"]);
    for _ in 0..13 {
        start.args(["--item", "task"]);
    }
    start.args(["--from", &format!("i13={todo}")]);
    let output = stdout(&mut start);
    let file = output.lines().next().unwrap();
    let view = startup(&repo, &repo.root, &["--journal", file]);
    assert_eq!(view["items"].as_array().unwrap().len(), 12);
    assert_eq!(view["omitted"]["items"], 1);
    assert_eq!(view["sources"].as_array().unwrap().len(), 1, "{view}");
    assert_eq!(view["sources"][0]["at"], "artifact");
    assert_eq!(view["omitted"]["sources"], 1);
    let text = stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--startup", "--journal", file]),
    );
    assert!(text.contains("Omitted sources: 1"), "{text}");
    assert!(!text.contains("index=12"), "{text}");

    let item = startup(&repo, &repo.root, &["--item", "size:i13"]);
    assert_eq!(item["sources"][0]["at"], "item");
    assert_eq!(item["sources"][0]["index"], 0);
    assert_eq!(item["items"][0]["id"], "i13");
}

#[test]
fn startup_activity_limits_subjects_and_follows_only_published_transitions() {
    let repo = Repo::new();
    let (dir, todo) = journal_artifact(&repo, "preflight", "todo", "# CANARY\n");
    let args = ["--journal", &todo];
    let v = startup(&repo, &repo.root, &args);
    assert_eq!(v["selection"], "artifact", "{v}");
    assert_eq!(v["sources"][0]["storage"], "hot");
    for flags in [
        &["--item", "road:i1"][..],
        &["--change", "x"],
        &["x"],
        &["--subject-only"],
    ] {
        repo.arc(&repo.root)
            .args(["catchup", "--startup"])
            .args(args)
            .args(flags)
            .assert()
            .failure();
    }
    let run = startup_dispatch(&repo, "--journal", &todo);
    stdout(
        repo.arc(&repo.root)
            .args(["journal", "transition", &todo, "--to", "discussion"]),
    );
    let next = journal_event_log(&dir)
        .into_iter()
        .find(|e| e["event"] == "transition")
        .unwrap()["file"]
        .as_str()
        .unwrap()
        .to_string();
    let v = startup(&repo, &repo.root, &["--journal", &next]);
    assert_eq!(v["sources"][0]["predecessors"], 1, "{v}");
    assert_eq!(v["runs"][0]["event"], run);
    assert_eq!(
        startup(&repo, &repo.root, &args)["sources"][0]["successors"],
        1
    );
    fs::remove_file(dir.join(&next)).unwrap();
    let pending = startup(&repo, &repo.root, &args);
    assert_eq!(pending["sources"][0]["successors"], 0);
    assert_eq!(
        pending["sources"][0]["pending_transition"], true,
        "{pending}"
    );
    assert_eq!(
        startup(&repo, &repo.root, &["--journal", &next])["runs"],
        serde_json::json!([])
    );
    assert_eq!(
        startup(&repo, &repo.root, &["--journal", &format!("../{todo}")])["selection"],
        "invalid-subject"
    );
}

#[test]
fn startup_activity_separates_prior_briefs_conflicts_and_missing_evidence() {
    let repo = Repo::new();
    let (dir, plan) = journal_artifact(&repo, "source", "plan", "# CANARY\n");
    let id = begin_change(&repo, "intent", None);
    let brief = |revision: bool| {
        let mut cmd = repo.arc(&repo.root);
        cmd.args([
            "brief",
            &id,
            "--body-file",
            "-",
            "--plan-ref",
            &plan,
            "--plan-slice",
            "slice",
        ]);
        if revision {
            cmd.args(["--cause-note", "CANARY"]);
        }
        stdout(cmd.write_stdin("CANARY\n"));
    };
    brief(false);
    let known = || startup(&repo, &repo.root, &[&id]);
    let first = known();
    assert_eq!(first["sources"][0]["at"], "brief", "{first}");
    assert_eq!(first["sources"][0]["digest"], "matched", "{first}");
    let event = first["brief"]["event"].as_str().unwrap();
    let dispatch = stdout(repo.arc(&repo.root).args([
        "run",
        "dispatch",
        "--route",
        "CANARY",
        "--worktree",
        "/CANARY",
        "--change",
        &id,
        "--brief-event",
        event,
    ]))
    .lines()
    .find_map(|l| l.strip_prefix("event: "))
    .unwrap()
    .to_owned();
    stdout(repo.arc(&repo.root).args([
        "run",
        "bind",
        &dispatch,
        "--executor-harness",
        "codex",
        "--executor-session",
        "CANARY-one",
    ]));
    let path = repo.home.join("bundle.json");
    stdout(repo.arc(&repo.root).args([
        "replica",
        "bundle",
        "export",
        &id,
        "--output",
        path.to_str().unwrap(),
    ]));
    let mut bundle: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let events = bundle["repository_events"].as_array_mut().unwrap();
    let mut duplicate = events
        .iter()
        .find(|e| e["event_type"] == "run-bound")
        .unwrap()
        .clone();
    duplicate["event_id"] = "01Z0000000000000000000000Z".into();
    duplicate["executor_session"] = "CANARY-two".into();
    events.push(duplicate);
    fs::write(&path, serde_json::to_vec(&bundle).unwrap()).unwrap();
    stdout(
        repo.arc(&repo.root)
            .args(["replica", "bundle", "import", path.to_str().unwrap()]),
    );
    fs::write(dir.join(&plan), "# CANARY 🌿\n".repeat(4000)).unwrap();
    let drift = known();
    assert_eq!(drift["sources"][0]["digest"], "changed", "{drift}");
    assert_eq!(drift["runs"][0]["binding"], "conflict");
    assert_eq!(drift["runs"][0]["brief"], "current");
    brief(true);
    let next = known();
    assert_eq!(next["sources"][0]["digest"], "matched");
    assert_eq!(next["sources"][1]["history"], true);
    assert_eq!(next["sources"][1]["digest"], "changed");
    assert_eq!(next["runs"][0]["brief"], "prior");
    fs::remove_file(dir.join(&plan)).unwrap();
    assert_eq!(known()["sources"][0]["storage"], "missing");
    std::os::unix::fs::symlink(&path, dir.join(&plan)).unwrap();
    assert_eq!(known()["sources"][0]["storage"], "inaccessible");
    fs::write(dir.join("events.jsonl"), "{\"CANARY\":").unwrap();
    let broken = known();
    assert!(broken["gaps"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!("journal-inaccessible")));
    assert_eq!(broken["runs"][0]["binding"], "conflict");
    assert_eq!(
        startup(&repo, &repo.root, &["--journal", &plan])["selection"],
        "journal-inaccessible"
    );
}

#[test]
fn startup_activity_bounds_repeated_items_runs_and_untrusted_inputs() {
    let repo = Repo::new();
    let id = begin_change(&repo, "many", None);
    let mut start = repo.arc(&repo.root);
    start.args(["progress", "start", "many", "--title", "CANARY"]);
    let mut link = repo.arc(&repo.root);
    link.args(["progress", "link", "many", "i1", &id]);
    for i in 1..=16 {
        start.args(["--item", &"🌿CANARY".repeat(40)]);
        if i > 1 {
            link.args(["--item", &format!("i{i}")]);
        }
        startup_dispatch(&repo, "--change", &id);
    }
    stdout(&mut start);
    stdout(&mut link);
    let view = startup(&repo, &repo.root, &[&id]);
    assert_eq!(view["activity"]["open"], 16, "{view}");
    let observation = compared(&repo, &repo.root, &[&id], "session-a", None);
    let next = compared(&repo, &repo.root, &[&id], "session-a", Some(&observation));
    assert_eq!(next["comparison"]["prior_incomplete"], true);
    assert_eq!(next["incomplete"], true);
    for field in ["runs", "items"] {
        assert_eq!(
            next[field].as_array().unwrap().len() as u64 + next["omitted"][field].as_u64().unwrap(),
            16
        );
    }
    for field in ["runs", "items"] {
        assert_eq!(
            view[field].as_array().unwrap().len() as u64 + view["omitted"][field].as_u64().unwrap(),
            16
        );
    }
    let text = stdout(repo.arc(&repo.root).args(["catchup", "--startup", &id]));
    assert!(
        text.len() <= 8192
            && text.contains("Omitted runs")
            && text.contains("Omitted items")
            && !text.contains("CANARY")
    );
    for bad in [
        format!("many:i{}", "9".repeat(15000)),
        "🌿CANARY".repeat(2000),
    ] {
        assert_eq!(
            startup(&repo, &repo.root, &["--item", &bad])["selection"],
            "invalid-subject"
        );
        assert_eq!(
            startup(&repo, &repo.root, &["--journal", &bad])["selection"],
            "invalid-subject"
        );
    }
}

#[test]
fn startup_activity_rootless_and_explicit_lookup_do_not_select_peers() {
    let repo = Repo::new();
    let plain = repo.home.join("plain");
    fs::create_dir(&plain).unwrap();
    stdout(repo.arc(&plain).args(["journal", "bind"]));
    stdout(repo.arc(&plain).args([
        "progress", "start", "bound", "--title", "CANARY", "--item", "private",
    ]));
    let bound = startup(&repo, &plain, &["--item", "bound:i1"]);
    assert_eq!(bound["selection"], "item", "{bound}");
    assert_eq!(bound["items"][0]["id"], "i1");
    assert!(bound["gaps"].to_string().contains("no-run-ledger"));
    assert!(!repo.root.join(".git/arc").exists());
    let (_, todo) = journal_artifact(&repo, "prechange", "todo", "# CANARY\n");
    stdout(repo.arc(&repo.root).args([
        "claim",
        &todo,
        "--session",
        "CANARY",
        "--harness",
        "codex",
    ]));
    stdout(repo.arc(&repo.root).args([
        "progress", "start", "bound", "--title", "CANARY", "--item", "private", "--from", &todo,
    ]));
    let holder = startup(&repo, &repo.root, &["--item", "bound:i1"]);
    assert_eq!(holder["sources"][0]["active_claims"], 1, "{holder}");
    assert!(!repo.root.join(".git/arc").exists());
    let unrelated = begin_change(&repo, "damaged", None);
    fs::write(
        fs::read_dir(event_dir(&repo, &unrelated))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path(),
        "{",
    )
    .unwrap();
    let exact = startup(&repo, &repo.root, &["--item", "bound:i1"]);
    assert_eq!(exact["selection"], "item");
    assert!(!exact["gaps"].to_string().contains("unreadable-changes"));
    for args in [
        vec![
            "--change",
            &unrelated,
            "catchup",
            "--startup",
            "--item",
            "bound:i1",
        ],
        vec!["catchup", "--item", "bound:i1"],
        vec![
            "catchup",
            "--startup",
            "--item",
            "bound:i1",
            "--subject-only",
        ],
    ] {
        repo.arc(&repo.root).args(args).assert().failure();
    }
}

fn prior_file(repo: &Repo, bytes: &[u8]) -> (PathBuf, String) {
    let file = repo.home.join("CANARY-prior.json");
    fs::write(&file, bytes).unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    (file, hex::encode(Sha256::digest(bytes)))
}

pub(super) fn compared(
    repo: &Repo,
    cwd: &Path,
    subject: &[&str],
    session: &str,
    prior: Option<&serde_json::Value>,
) -> serde_json::Value {
    let mut cmd = repo.arc(cwd);
    cmd.args([
        "--actor",
        "tester",
        "--harness",
        if session == "session-a" {
            "test"
        } else {
            "other"
        },
        "--session",
        session,
        "catchup",
        "--startup",
        "--json",
        "--startup-context",
        "generation-CANARY",
    ])
    .args(subject);
    if let Some(prior) = prior {
        let (file, pin) = prior_file(repo, format!("{prior}\n").as_bytes());
        cmd.arg("--since").arg(file).arg("--since-sha256").arg(pin);
    }
    let out = cmd.output().unwrap();
    assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    let body = String::from_utf8(out.stdout).unwrap();
    assert!(
        body.len() <= 8192
            && !body.to_lowercase().contains("canary")
            && !body.contains(&*repo.home.display().to_string()),
        "{body}"
    );
    serde_json::from_str(&body).unwrap()
}

#[test]
fn startup_delta_rechecks_time_target_and_checkout_without_an_append() {
    let repo = Repo::new();
    let (id, work, head) = change_with_patchset(&repo, "timed");
    stdout(repo.arc(&work).args(["claim", "--ttl", "2s"]));
    let count = event_count(&repo, &id);
    let read = |session, prior| compared(&repo, &work, &[&id], session, prior);
    let first = read("session-a", None);
    assert_eq!(first["comparison"]["state"], "unavailable");
    assert_eq!(first["observation"]["schema"], "arc-observation/1");
    assert_eq!(first["claim"]["active"], true);
    assert_eq!(first["claim"]["owner"], "caller");
    assert_eq!(first["snapshot"]["head"], head);
    let same = read("session-a", Some(&first));
    assert_eq!(same["comparison"]["reader_changed"], false, "{same}");
    assert_eq!(same["comparison"]["invalidated"], serde_json::json!([]));
    let switched = read("replacement-CANARY", Some(&first));
    assert_eq!(switched["comparison"]["reader_changed"], true);
    assert_eq!(switched["claim"]["owner"], "other");
    assert_eq!(switched["comparison"]["invalidated"], serde_json::json!([]));
    let scoped = compared(&repo, &work, &["--subject-only", &id], "session-a", None);
    git(&repo.root, &["update-ref", "refs/heads/master", &head]);
    fs::write(work.join("CANARY"), "private").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(2100));
    let moved = read("replacement-CANARY", Some(&first));
    assert_eq!(moved["status"]["target_head"], head);
    let narrow = compared(
        &repo,
        &work,
        &["--subject-only", &id],
        "session-a",
        Some(&scoped),
    );
    assert!(narrow["status"].is_null());
    assert!(narrow["gaps"]
        .to_string()
        .contains("peer-changes-unchecked"));
    for v in [moved, narrow] {
        assert_eq!(v["claim"]["expired"], true);
        assert_eq!(v["checkout"]["dirty"], true);
        let changed = v["comparison"]["invalidated"].as_array().unwrap();
        for name in ["target", "claim", "checkout"] {
            assert!(changed.iter().any(|f| f == name), "{v}");
        }
    }
    assert_eq!(event_count(&repo, &id), count);
}

#[test]
fn startup_delta_requires_private_pinned_matching_evidence_and_preserves_the_fresh_read() {
    let repo = Repo::new();
    let (id, work, head) = change_with_patchset(&repo, "current");
    let other = begin_change(&repo, "other", None);
    stdout(repo.arc(&work).arg("claim"));
    let identity = [
        "--actor",
        "tester",
        "--harness",
        "test",
        "--session",
        "session-a",
        "--startup-context",
        "generation-CANARY",
    ];
    let cmd = |flags: &[&str]| {
        let mut globals = Vec::new();
        let mut sub = Vec::new();
        let mut i = 0;
        while i < flags.len() {
            if matches!(flags[i], "--actor" | "--harness" | "--session" | "--role")
                && i + 1 < flags.len()
            {
                globals.push(flags[i]);
                globals.push(flags[i + 1]);
                i += 2;
            } else {
                sub.push(flags[i]);
                i += 1;
            }
        }
        let mut cmd = repo.arc(&work);
        cmd.args(globals)
            .args(["catchup", "--startup", &id])
            .args(sub);
        cmd
    };
    let out = cmd(&identity).arg("--json").output().unwrap();
    let current: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let (path, pin) = prior_file(&repo, &out.stdout);
    let read = |flags: &[&str], file: &Path, digest: Option<&str>| {
        let mut c = cmd(flags);
        c.arg("--json").arg("--since").arg(file);
        if let Some(pin) = digest {
            c.arg("--since-sha256").arg(pin);
        }
        let out = c.output().unwrap();
        assert!(
            out.status.success() && out.stderr.is_empty() && out.stdout.len() <= 8192,
            "{out:?}"
        );
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(!v.to_string().contains("CANARY"));
        assert_eq!(v["head"], head);
        assert_eq!(v["status"], current["status"]);
        assert_eq!(v["comparison"], serde_json::json!({"state":"unavailable"}));
        v
    };
    let text = stdout(
        cmd(&identity)
            .arg("--since")
            .arg(&path)
            .arg("--since-sha256")
            .arg(&pin),
    );
    assert!(text.contains("observed-only") && !text.contains("CANARY") && text.len() <= 8192);
    assert_eq!(fs::read(&path).unwrap(), out.stdout);
    assert!(startup(&repo, &work, &[&id]).get("comparison").is_none());
    for subject in [vec![&*other], vec!["--subject-only", &id]] {
        let v = compared(&repo, &work, &subject, "session-a", Some(&current));
        assert_eq!(v["comparison"]["state"], "unavailable");
    }
    prior_file(&repo, &out.stdout);
    for (index, value) in [(1, "actor-CANARY"), (7, "different"), (7, "unknown")] {
        let mut flags = identity;
        flags[index] = value;
        read(&flags, &path, Some(&pin));
    }
    let inherited = read(&identity[6..], &path, Some(&pin));
    assert_eq!(inherited["claim"]["owner"], "unknown");
    assert!(inherited.get("observation").is_none());
    let mut role = identity.to_vec();
    role.extend(["--role", "implementer"]);
    read(&role, &path, Some(&pin));
    read(&identity, &path, None);
    read(&identity, &path, Some(&"a".repeat(64)));
    let link = repo.home.join("CANARY-link");
    std::os::unix::fs::symlink(&path, &link).unwrap();
    read(&identity, &link, Some(&pin));
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    read(&identity, &path, Some(&pin));
    fs::remove_file(&path).unwrap();
    read(&identity, &path, Some(&pin));
    for bytes in [b"{CANARY".to_vec(), vec![b'x'; 8193]] {
        let (file, digest) = prior_file(&repo, &bytes);
        read(&identity, &file, Some(&digest));
    }
    for (field, value) in [
        ("/schema", serde_json::json!("arc-startup/0")),
        ("/change_id", serde_json::json!(other)),
        ("/status/action", serde_json::json!("CANARY")),
        ("/omitted", serde_json::json!({"CANARY": 1})),
        (
            "/observation/schema",
            serde_json::json!("arc-observation/0"),
        ),
        ("/observation/captured_ms", serde_json::json!(1)),
        ("/observation/captured_ms", serde_json::json!(i64::MAX)),
        (
            "/observation/facts",
            serde_json::json!({"CANARY":"private"}),
        ),
        ("/observation/facts/head", serde_json::json!("CANARY")),
        ("/observation", serde_json::Value::Null),
    ] {
        let mut bad = current.clone();
        *bad.pointer_mut(field).unwrap() = value;
        let (file, digest) = prior_file(&repo, &serde_json::to_vec(&bad).unwrap());
        read(&identity, &file, Some(&digest));
    }
    let help = stdout(repo.arc(&work).args(["catchup", "--help"]));
    for flag in ["--since", "--since-sha256", "--startup-context"] {
        assert!(help.contains(flag));
        repo.arc(&work)
            .args(["catchup", &id, flag, "not-startup"])
            .assert()
            .failure();
    }
}

#[test]
fn startup_delta_finds_an_older_import_below_the_latest_event() {
    let source = Repo::new();
    let (id, work, _) = change_with_patchset(&source, "older");
    let destination = Repo::new();
    deliver_git_objects(&source, &destination);
    let deliver = |name: &str| {
        let bundle = source.home.join(name);
        stdout(
            source
                .arc(&work)
                .args(["replica", "bundle", "export", &id, "--output"])
                .arg(&bundle),
        );
        stdout(
            destination
                .arc(&destination.root)
                .args(["replica", "bundle", "import"])
                .arg(&bundle),
        );
    };
    deliver("initial");
    stdout(
        source
            .arc(&work)
            .args(["keep", &id, "--kind", "constraint", "--body", "CANARY"]),
    );
    stdout(
        destination
            .arc(&destination.root)
            .args(["hold", &id, "--reason", "CANARY"]),
    );
    let observe = |prior| compared(&destination, &destination.root, &[&id], "session-a", prior);
    let before = observe(None);
    let latest = || {
        let bundle = destination.home.join("events.json");
        stdout(
            destination
                .arc(&destination.root)
                .args(["replica", "bundle", "export", &id, "--output"])
                .arg(&bundle),
        );
        let v: serde_json::Value = serde_json::from_slice(&fs::read(&bundle).unwrap()).unwrap();
        v["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["event_id"].as_str().unwrap().to_owned())
            .max()
            .unwrap()
    };
    let last = latest();
    deliver("later");
    assert_eq!(latest(), last);
    let after = observe(Some(&before));
    assert_eq!(after["kept"][0]["kind"], "constraint");
    assert!(
        after["comparison"]["invalidated"]
            .to_string()
            .contains("constraints"),
        "{after}"
    );
}

#[test]
fn startup_delta_separates_active_guard_decisions_from_review_and_routing() {
    let (repo, work, id) = super::review::guarded_change();
    let rationale = super::review::keep_rationale(&repo, &work, &id);
    let status = json_stdout(repo.arc(&work).arg("status"));
    let before = compared(&repo, &work, &[&id], "session-a", None);
    stdout(
        repo.arc(&work).args([
            "rounds",
            "guard",
            &id,
            "scope-growth",
            "narrow-repair",
            "--basis",
            status["review_guards"]["scope_growth"]["token"]
                .as_str()
                .unwrap(),
            "--rationale-event",
            &rationale,
        ]),
    );
    let after = compared(&repo, &work, &[&id], "replacement-CANARY", Some(&before));
    assert_eq!(after["status"], before["status"]);
    assert_eq!(after["guards"]["round_decision"]["state"], "pending");
    assert_eq!(after["guards"]["growth_decision"]["state"], "decided");
    let changes = after["comparison"]["invalidated"].to_string();
    assert!(
        changes.contains("scope-growth")
            && !changes.contains("round-limit")
            && !changes.contains("review"),
        "{after}"
    );
}

#[test]
fn startup_delta_tracks_unpinned_local_source_bytes_and_rejects_other_subjects() {
    let repo = Repo::new();
    let (dir, file) = journal_artifact(&repo, "unpinned-source", "todo", "first CANARY\n");
    let (_, decoy) = journal_artifact(&repo, "decoy", "todo", "first CANARY\n");
    let log = dir.join("events.jsonl");
    let events = fs::read(&log).unwrap();
    let read =
        |name: &str, prior| compared(&repo, &repo.root, &["--journal", name], "session-a", prior);
    let first = read(&file, None);
    let other = read(&decoy, Some(&first));
    assert_eq!(other["comparison"]["state"], "unavailable");
    fs::write(dir.join(&file), "second CANARY\n").unwrap();
    let changed = read(&file, Some(&first));
    assert_eq!(changed["sources"], first["sources"]);
    assert_eq!(changed["sources"][0]["digest"], "unrecorded");
    assert_eq!(
        changed["comparison"]["invalidated"],
        serde_json::json!(["sources"])
    );
    assert_eq!(fs::read(&log).unwrap(), events);
    fs::remove_file(dir.join(&file)).unwrap();
    let missing = read(&file, Some(&changed));
    assert!(missing["gaps"].to_string().contains("source-missing"));
    assert!(missing["incomplete"].as_bool().unwrap());
    fs::write(log, "{CANARY").unwrap();
    let damaged = read(&file, Some(&changed));
    assert_eq!(damaged["comparison"]["state"], "unavailable");
    assert_eq!(damaged["selection"], "journal-inaccessible");
    assert!(damaged.get("observation").is_none());
}

#[test]
fn startup_root_cold_start_surfaces_active_series_workbenches_and_exits_without_walking_workbenches(
) {
    let repo = Repo::new();

    // 1. journal-only mode (outside Git, bound journal).
    let plain = repo.home.join("plain");
    fs::create_dir(&plain).unwrap();
    stdout(repo.arc(&plain).args(["journal", "bind"]));
    stdout(repo.arc(&plain).args([
        "progress",
        "start",
        "plain-track",
        "--title",
        "CANARY series title",
        "--item",
        "CANARY open item",
        "--item",
        "CANARY done item",
        "--item",
        "CANARY dropped item",
    ]));
    stdout(
        repo.arc(&plain)
            .args(["progress", "done", "plain-track", "i2"]),
    );
    stdout(repo.arc(&plain).args([
        "progress",
        "drop",
        "plain-track",
        "i3",
        "--reason",
        "CANARY reason",
    ]));
    let wb_first_path = PathBuf::from(
        stdout(repo.arc(&plain).args([
            "journal",
            "workbench",
            "bench-first",
            "--purpose",
            "CANARY first purpose",
        ]))
        .lines()
        .last()
        .unwrap()
        .trim(),
    );
    let wb_closed_path = PathBuf::from(
        stdout(repo.arc(&plain).args([
            "journal",
            "workbench",
            "bench-closed",
            "--purpose",
            "CANARY closed purpose",
        ]))
        .lines()
        .last()
        .unwrap()
        .trim(),
    );
    let wb_second_path = PathBuf::from(
        stdout(repo.arc(&plain).args([
            "journal",
            "workbench",
            "bench-second",
            "--purpose",
            "CANARY second purpose",
        ]))
        .lines()
        .last()
        .unwrap()
        .trim(),
    );
    let wb_first = wb_first_path
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    let wb_closed = wb_closed_path
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    let wb_second = wb_second_path
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    stdout(repo.arc(&plain).args([
        "journal",
        "workbench",
        "close",
        &wb_closed,
        "--note",
        "CANARY closing note",
    ]));
    // Remove one open workbench directory and make the other unreadable with a
    // CANARY file inside it to prove startup reads only recorded journal events.
    fs::remove_dir_all(&wb_first_path).unwrap();
    fs::write(wb_second_path.join("CANARY.txt"), "private").unwrap();
    fs::set_permissions(&wb_second_path, fs::Permissions::from_mode(0o000)).unwrap();

    let jo = startup(&repo, &plain, &[]);
    fs::set_permissions(&wb_second_path, fs::Permissions::from_mode(0o755)).unwrap();

    assert_eq!(jo["selection"], "journal-only", "{jo}");
    assert_eq!(jo["journal"], "local", "{jo}");
    assert_eq!(jo["exits"]["active_series"], 1, "{jo}");
    assert_eq!(jo["exits"]["open_workbenches"], 2, "{jo}");
    assert_eq!(jo["exits"]["progress"], "progress");
    assert_eq!(jo["exits"]["coordinate"], "coordinate");
    assert_eq!(jo["exits"]["workbenches"], "journal workbench list");
    assert_eq!(jo["series"].as_array().unwrap().len(), 1);
    assert!(
        jo["series"][0]["file"]
            .as_str()
            .unwrap()
            .ends_with("-plain-track-progress.md"),
        "{jo}"
    );
    assert_eq!(jo["series"][0]["open"], 1);
    assert_eq!(jo["series"][0]["total"], 2);
    assert_eq!(jo["workbenches"], serde_json::json!([wb_second, wb_first]));

    // 2. no-ledger mode (Git repo without .git/arc).
    assert!(!repo.root.join(".git/arc").exists());
    stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "done-track",
        "--title",
        "CANARY done title",
        "--item",
        "CANARY item",
    ]));
    stdout(
        repo.arc(&repo.root)
            .args(["progress", "done", "done-track", "i1"]),
    );
    stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "active-track",
        "--title",
        "CANARY active title",
        "--item",
        "CANARY first",
        "--item",
        "CANARY second",
    ]));
    stdout(
        repo.arc(&repo.root)
            .args(["progress", "done", "active-track", "i2"]),
    );
    stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "retired-track",
        "--title",
        "CANARY retired title",
        "--item",
        "CANARY retired",
    ]));
    let (_, conclusion) = journal_artifact(&repo, "retire-done", "conclusion", "# CANARY\n");
    stdout(
        repo.arc(&repo.root)
            .args(["progress", "retire", "retired-track", "--by", &conclusion]),
    );
    let repo_wb_path = PathBuf::from(
        stdout(repo.arc(&repo.root).args([
            "journal",
            "workbench",
            "repo-bench",
            "--purpose",
            "CANARY repo purpose",
        ]))
        .lines()
        .last()
        .unwrap()
        .trim(),
    );
    let repo_wb = repo_wb_path
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    fs::set_permissions(&repo_wb_path, fs::Permissions::from_mode(0o000)).unwrap();

    let nl = startup(&repo, &repo.root, &[]);
    let nl_text = stdout(repo.arc(&repo.root).args(["catchup", "--startup"]));
    fs::set_permissions(&repo_wb_path, fs::Permissions::from_mode(0o755)).unwrap();

    assert!(!repo.root.join(".git/arc").exists());
    assert_eq!(nl["selection"], "no-ledger", "{nl}");
    assert_eq!(nl["journal"], "local", "{nl}");
    assert_eq!(nl["exits"]["active_series"], 2, "{nl}");
    assert_eq!(nl["exits"]["open_workbenches"], 1, "{nl}");
    assert_eq!(nl["exits"]["progress"], "progress");
    assert_eq!(nl["exits"]["coordinate"], "coordinate");
    assert_eq!(nl["exits"]["workbenches"], "journal workbench list");
    // Retirement alone leaves an unfinished item unfulfilled.
    assert_eq!(nl["recent_retirements"][0]["complete"], 0);
    assert_eq!(nl["recent_retirements"][0]["total"], 1);
    // Series with open items ranks ahead of completed unretired series; retired series excluded.
    let series_rows = nl["series"].as_array().unwrap();
    assert_eq!(series_rows.len(), 2, "{nl}");
    assert!(
        series_rows[0]["file"]
            .as_str()
            .unwrap()
            .ends_with("-active-track-progress.md"),
        "{nl}"
    );
    assert_eq!(series_rows[0]["open"], 1);
    assert_eq!(series_rows[0]["total"], 2);
    assert!(
        series_rows[1]["file"]
            .as_str()
            .unwrap()
            .ends_with("-done-track-progress.md"),
        "{nl}"
    );
    assert_eq!(series_rows[1]["open"], 0);
    assert_eq!(series_rows[1]["total"], 1);
    assert_eq!(nl["workbenches"], serde_json::json!([repo_wb]));
    assert!(
        nl_text.len() <= 8192
            && !nl_text.contains("CANARY")
            && nl_text.contains("series:")
            && nl_text.contains("-active-track-progress.md")
            && nl_text.contains("workbenches:")
            && nl_text.contains(&repo_wb)
            && nl_text.contains("journal workbench list")
            && nl_text.contains("coordinate")
            && nl_text.contains("progress"),
        "{nl_text}"
    );

    // 3. no-match mode with a closed integrated change updates series open count.
    let (id, work, _) = change_with_patchset(&repo, "finish-item");
    stdout(
        repo.arc(&repo.root)
            .args(["progress", "link", "active-track", "i1", &id]),
    );
    stdout(repo.arc(&work).args(["review", "--verdict", "approved"]));
    stdout(repo.arc(&repo.root).args(["integrate", &id]));
    let nm = startup(&repo, &repo.root, &[]);
    assert_eq!(nm["selection"], "no-match", "{nm}");
    assert!(nm["change_id"].is_null());
    assert_eq!(nm["choices"], serde_json::json!([]));
    assert_eq!(nm["exits"]["open_changes"], 0);
    assert_eq!(nm["exits"]["active_series"], 2);
    assert_eq!(nm["exits"]["open_workbenches"], 1);
    let active_row = nm["series"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| {
            row["file"]
                .as_str()
                .unwrap()
                .ends_with("-active-track-progress.md")
        })
        .unwrap();
    assert_eq!(active_row["open"], 0, "{nm}");
    assert_eq!(active_row["total"], 2, "{nm}");

    // 4. Corrupt journal log surfaces journal-inaccessible cleanly without leaking bytes.
    let jdir = PathBuf::from(stdout(repo.arc(&repo.root).args(["journal", "dir"])).trim());
    fs::write(jdir.join("events.jsonl"), "{\"CANARY\":").unwrap();
    let broken = startup(&repo, &repo.root, &[]);
    assert_eq!(broken["selection"], "no-match", "{broken}");
    assert_eq!(broken["journal"], "inaccessible", "{broken}");
    assert!(broken["gaps"].to_string().contains("journal-inaccessible"));
    assert!(broken["exits"]["active_series"].is_null());
    assert!(broken["exits"]["open_workbenches"].is_null());
}

#[test]
fn startup_choose_orders_candidates_by_recent_activity_without_auto_selecting() {
    let repo = Repo::new();
    let alpha = begin_change(&repo, "alpha-oldest", None);
    let middle = begin_change(&repo, "middle-change", None);
    let zeta = begin_change(&repo, "zeta-newest", None);

    age_event(&repo, &alpha, "change-opened", 300);
    age_event(&repo, &middle, "change-opened", 200);
    age_event(&repo, &zeta, "change-opened", 100);

    let initial = startup(&repo, &repo.root, &[]);
    assert_eq!(initial["selection"], "no-match", "{initial}");
    assert!(initial["change_id"].is_null());
    assert_eq!(initial["safe_read"], "choose");
    let ids = |view: &serde_json::Value| -> Vec<String> {
        view["choices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["change_id"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(
        ids(&initial),
        vec![zeta.clone(), middle.clone(), alpha.clone()]
    );

    // Fresh ledger activity on `alpha` moves it to the top of choices without selecting it.
    stdout(
        repo.arc(&repo.root)
            .args(["keep", &alpha, "--kind", "verified", "--body", "CANARY"]),
    );
    let updated = startup(&repo, &repo.root, &[]);
    assert_eq!(updated["selection"], "no-match", "{updated}");
    assert!(updated["change_id"].is_null());
    assert_eq!(updated["safe_read"], "choose");
    assert_eq!(
        ids(&updated),
        vec![alpha.clone(), zeta.clone(), middle.clone()]
    );

    // Even with a single open change, recency never auto-selects from the repo root.
    stdout(repo.arc(&repo.root).args(["close", &zeta, "--abandoned"]));
    stdout(repo.arc(&repo.root).args(["close", &middle, "--abandoned"]));
    let single = startup(&repo, &repo.root, &[]);
    assert_eq!(single["selection"], "no-match", "{single}");
    assert!(single["change_id"].is_null());
    assert_eq!(single["safe_read"], "choose");
    assert_eq!(ids(&single), vec![alpha]);
}

#[test]
fn startup_root_cold_start_enforces_wire_bound_and_omits_oversize_identifiers() {
    let repo = Repo::new();
    for i in 0..25 {
        begin_change(&repo, &format!("chg-{i:02}-{}", "c".repeat(44)), None);
    }
    for i in 0..14 {
        stdout(repo.arc(&repo.root).args([
            "progress",
            "start",
            &format!("ser-{i:02}-{}", "s".repeat(32)),
            "--title",
            "CANARY series title",
            "--item",
            "CANARY item",
        ]));
    }
    // Over-96-byte series filename must be counted in active_series but omitted from identifiers.
    stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        &format!("ser-over-{}", "x".repeat(80)),
        "--title",
        "CANARY oversize series",
        "--item",
        "CANARY item",
    ]));
    for i in 0..14 {
        stdout(repo.arc(&repo.root).args([
            "journal",
            "workbench",
            &format!("wb-{i:02}-{}", "w".repeat(32)),
            "--purpose",
            "CANARY workbench purpose",
        ]));
    }
    // Over-96-byte workbench name must be counted in open_workbenches but omitted from identifiers.
    stdout(repo.arc(&repo.root).args([
        "journal",
        "workbench",
        &format!("wb-over-{}", "y".repeat(85)),
        "--purpose",
        "CANARY oversize workbench",
    ]));

    let view = startup(&repo, &repo.root, &[]);
    assert_eq!(view["selection"], "no-match", "{view}");
    assert_eq!(view["safe_read"], "choose");
    assert_eq!(view["exits"]["active_series"], 15, "{view}");
    assert_eq!(view["exits"]["open_workbenches"], 15, "{view}");
    let shown_series = view["series"].as_array().unwrap();
    let omitted_series = view["omitted"]["series"].as_u64().unwrap();
    assert_eq!(shown_series.len() as u64 + omitted_series, 15, "{view}");
    assert!(shown_series.iter().all(|row| {
        let f = row["file"].as_str().unwrap();
        f.len() <= 96 && !f.contains("ser-over-")
    }));
    let shown_wbs = view["workbenches"].as_array().unwrap();
    let omitted_wbs = view["omitted"]["workbenches"].as_u64().unwrap();
    assert_eq!(shown_wbs.len() as u64 + omitted_wbs, 15, "{view}");
    assert!(shown_wbs.iter().all(|row| {
        let name = row.as_str().unwrap();
        name.len() <= 96 && !name.contains("wb-over-")
    }));
    assert!(view["omitted"]["choices"].as_u64().unwrap() >= 1, "{view}");

    let text = stdout(repo.arc(&repo.root).args(["catchup", "--startup"]));
    assert!(
        text.len() <= 8192
            && !text.contains("CANARY")
            && text.contains("Omitted series:")
            && text.contains("Omitted workbenches:"),
        "{text}"
    );
}

#[test]
fn startup_activity_orders_open_items_and_open_linked_changes_first_with_coherent_sources() {
    let repo = Repo::new();
    let (_, todo_i1) = journal_artifact(&repo, "todo-done-first", "todo", "# CANARY done 1\n");
    let (_, todo_i15) = journal_artifact(&repo, "todo-done-last", "todo", "# CANARY done 15\n");
    let (_, todo_i16) = journal_artifact(&repo, "todo-open-first", "todo", "# CANARY open 16\n");
    let (_, todo_i25) = journal_artifact(&repo, "todo-open-last", "todo", "# CANARY open 25\n");

    let mut closed_ids = Vec::new();
    for idx in 1..=15 {
        let slug = format!("a-done-{idx:02}");
        let (id, work, _) = change_with_patchset(&repo, &slug);
        stdout(repo.arc(&work).args(["review", "--verdict", "approved"]));
        stdout(repo.arc(&repo.root).args(["integrate", "--cleanup", &id]));
        closed_ids.push(id);
    }
    // Name the single open change lexicographically last and age its opening
    // earlier than the integrated changes so only open-first ordering puts it at index 0.
    let open_id = begin_change(&repo, "z-open-active", None);
    age_event(&repo, &open_id, "change-opened", 600);

    let mut start = repo.arc(&repo.root);
    start.args(["progress", "start", "mahaf", "--title", "CANARY plan"]);
    for i in 1..=25 {
        start.args(["--item", &format!("CANARY item {i}")]);
    }
    start.args([
        "--from",
        &format!("i1={todo_i1}"),
        "--from",
        &format!("i15={todo_i15}"),
        "--from",
        &format!("i16={todo_i16}"),
        "--from",
        &format!("i25={todo_i25}"),
    ]);
    let series_file = stdout(&mut start).lines().next().unwrap().to_owned();

    for (idx, id) in closed_ids.iter().enumerate() {
        let item_id = format!("i{}", idx + 1);
        stdout(
            repo.arc(&repo.root)
                .args(["progress", "link", "mahaf", &item_id, id]),
        );
    }
    stdout(
        repo.arc(&repo.root)
            .args(["progress", "link", "mahaf", "i16", &open_id]),
    );

    let view = startup(&repo, &repo.root, &["--journal", &series_file]);
    let items = view["items"].as_array().unwrap();
    assert_eq!(items.len(), 12, "{view}");
    assert_eq!(view["omitted"]["items"], 13, "{view}");
    let emitted_ids: Vec<&str> = items
        .iter()
        .map(|row| row["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        emitted_ids,
        vec!["i16", "i17", "i18", "i19", "i20", "i21", "i22", "i23", "i24", "i25", "i1", "i2",],
        "{view}"
    );
    assert_eq!(items[0]["stage"], "opened");
    assert_eq!(items[0]["change_id"], open_id);
    assert_eq!(items[10]["stage"], "integrated");
    assert_eq!(items[11]["stage"], "integrated");
    assert_eq!(
        view["items_summary"],
        serde_json::json!({
            "open": 10,
            "done": 15,
            "inactive": 0,
            "total": 25,
        }),
        "{view}"
    );

    let linked = view["linked_changes"].as_array().unwrap();
    assert_eq!(linked.len(), 12, "{view}");
    assert_eq!(view["omitted"]["linked_changes"], 4, "{view}");
    assert_eq!(linked[0]["change_id"], open_id, "{view}");
    assert_eq!(linked[0]["closed"], false, "{view}");
    assert!(
        linked[1..].iter().all(|row| row["closed"] == true),
        "{view}"
    );
    assert_eq!(
        view["linked_changes_summary"],
        serde_json::json!({
            "open": 1,
            "closed": 15,
            "total": 16,
        }),
        "{view}"
    );

    // Every emitted item source index matches its item's reordered position in
    // `items`, and the hidden `i15` source (index 24) is omitted cleanly.
    let sources = view["sources"].as_array().unwrap();
    let item_source_indices: Vec<usize> = sources
        .iter()
        .filter(|s| s["at"] == "item")
        .map(|s| s["index"].as_u64().unwrap() as usize)
        .collect();
    assert_eq!(item_source_indices, vec![0, 9, 10], "{view}");
    for idx in &item_source_indices {
        assert!(*idx < items.len(), "source index {idx} out of bounds");
    }
    assert_eq!(items[0]["id"], "i16");
    assert_eq!(items[9]["id"], "i25");
    assert_eq!(items[10]["id"], "i1");
    assert!(
        sources
            .iter()
            .filter(|s| matches!(s["at"].as_str(), Some("item" | "series" | "resolution")))
            .all(|s| (s["index"].as_u64().unwrap() as usize) < items.len()),
        "{view}"
    );
    assert_eq!(view["omitted"]["sources"], 1, "{view}");

    let text =
        stdout(
            repo.arc(&repo.root)
                .args(["catchup", "--startup", "--journal", &series_file]),
        );
    assert!(
        text.len() <= 8192
            && !text.contains("CANARY")
            && text.contains("items_summary:")
            && text.contains("linked_changes_summary:")
            && text.contains(&open_id)
            && text.contains("Omitted items: 13")
            && text.contains("Omitted linked_changes: 4")
            && text.contains("Omitted sources: 1"),
        "{text}"
    );
}

#[test]
fn startup_activity_orders_linked_changes_by_recency_and_groups_item_tiers() {
    let repo = Repo::new();
    let (_, plan) = journal_artifact(&repo, "roadmap", "plan", "# CANARY roadmap\n");
    let (_, conclusion) =
        journal_artifact(&repo, "done-proof", "conclusion", "# CANARY conclusion\n");

    let open_older = begin_change(&repo, "a-open-older", None);
    let open_newer = begin_change(&repo, "z-open-newer", None);
    let closed_older = begin_change(&repo, "a-closed-older", None);
    let closed_newer = begin_change(&repo, "z-closed-newer", None);

    stdout(
        repo.arc(&repo.root)
            .args(["close", &closed_older, "--abandoned"]),
    );
    stdout(
        repo.arc(&repo.root)
            .args(["close", &closed_newer, "--abandoned"]),
    );

    age_event(&repo, &open_older, "change-opened", 500);
    age_event(&repo, &open_newer, "change-opened", 400);
    age_event(&repo, &closed_older, "change-opened", 300);
    age_event(&repo, &closed_older, "change-closed", 250);
    age_event(&repo, &closed_newer, "change-opened", 200);
    age_event(&repo, &closed_newer, "change-closed", 100);

    // Build a series whose items span all three ordering tiers:
    // i1: dropped (inactive), i2: done with resolution (done),
    // i3: linked to abandoned change (standing unfinished -> open tier),
    // i4: linked to open_older (open), i5: linked to open_newer (open),
    // i6: linked to closed_newer (standing unfinished -> open tier),
    // i7: unlinked open (open).
    let series_file = stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "tiered",
        "--title",
        "CANARY tiered",
        "--follows",
        &plan,
        "--item",
        "CANARY dropped",
        "--item",
        "CANARY done",
        "--item",
        "CANARY closed-older",
        "--item",
        "CANARY open-older",
        "--item",
        "CANARY open-newer",
        "--item",
        "CANARY closed-newer",
        "--item",
        "CANARY open-unlinked",
    ]))
    .lines()
    .next()
    .unwrap()
    .to_owned();

    stdout(repo.arc(&repo.root).args([
        "progress",
        "drop",
        "tiered",
        "i1",
        "--reason",
        "CANARY dropped",
    ]));
    stdout(
        repo.arc(&repo.root)
            .args(["progress", "done", "tiered", "i2", "--by", &conclusion]),
    );
    stdout(
        repo.arc(&repo.root)
            .args(["progress", "link", "tiered", "i3", &closed_older]),
    );
    stdout(
        repo.arc(&repo.root)
            .args(["progress", "link", "tiered", "i4", &open_older]),
    );
    stdout(
        repo.arc(&repo.root)
            .args(["progress", "link", "tiered", "i5", &open_newer]),
    );
    stdout(
        repo.arc(&repo.root)
            .args(["progress", "link", "tiered", "i6", &closed_newer]),
    );

    let view = startup(&repo, &repo.root, &["--journal", &series_file]);
    let items = view["items"].as_array().unwrap();
    let ids: Vec<&str> = items.iter().map(|r| r["id"].as_str().unwrap()).collect();
    assert_eq!(
        ids,
        vec!["i3", "i4", "i5", "i6", "i7", "i2", "i1"],
        "{view}"
    );
    assert_eq!(
        view["items_summary"],
        serde_json::json!({
            "open": 5,
            "done": 1,
            "inactive": 1,
            "total": 7,
        }),
        "{view}"
    );

    // Linked changes sort open (newest activity first), then closed (newest activity first).
    let linked_ids: Vec<&str> = view["linked_changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["change_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        linked_ids,
        vec![
            open_newer.as_str(),
            open_older.as_str(),
            closed_newer.as_str(),
            closed_older.as_str(),
        ],
        "{view}"
    );
    assert_eq!(
        view["linked_changes_summary"],
        serde_json::json!({
            "open": 2,
            "closed": 2,
            "total": 4,
        }),
        "{view}"
    );

    // Resolution source for `i2` carries index 5 (its reordered position in `items`, not 1).
    let resolution = view["sources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["at"] == "resolution")
        .unwrap();
    assert_eq!(resolution["index"], 5, "{view}");
    assert_eq!(items[5]["id"], "i2");

    // Fresh activity on `open_older` promotes it ahead of `open_newer`.
    stdout(repo.arc(&repo.root).args([
        "keep",
        &open_older,
        "--kind",
        "verified",
        "--body",
        "CANARY",
    ]));
    let refreshed = startup(&repo, &repo.root, &["--journal", &series_file]);
    let refreshed_ids: Vec<&str> = refreshed["linked_changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["change_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        refreshed_ids,
        vec![
            open_older.as_str(),
            open_newer.as_str(),
            closed_newer.as_str(),
            closed_older.as_str(),
        ],
        "{refreshed}"
    );

    // Change-mode startup also reports `items_summary` for its matched items.
    let change_view = startup(&repo, &repo.root, &[&open_older]);
    assert_eq!(
        change_view["items_summary"],
        serde_json::json!({
            "open": 1,
            "done": 0,
            "inactive": 0,
            "total": 1,
        }),
        "{change_view}"
    );
}

#[test]
fn startup_sources_emit_validated_bare_filenames_and_omit_invalid_or_oversize_names() {
    let repo = Repo::new();
    let (dir, valid_todo) = journal_artifact(
        &repo,
        "valid-task",
        "todo",
        "# CANARY valid title\nCANARY body text\n",
    );
    let (_, valid_plan) = journal_artifact(
        &repo,
        "valid-plan",
        "plan",
        "# CANARY plan title\nCANARY plan body\n",
    );
    let (_, oversize_todo) = journal_artifact(
        &repo,
        &format!("over-{}", "x".repeat(80)),
        "todo",
        "# CANARY oversize title\nCANARY oversize body\n",
    );
    assert!(valid_todo.len() <= 96);
    assert!(oversize_todo.len() > 96);

    // Valid bare local filename is emitted on local `sources`, while titles/bodies stay redacted.
    let valid_view = startup(&repo, &repo.root, &["--journal", &valid_todo]);
    assert_eq!(valid_view["schema"], "arc-startup/1");
    assert_eq!(valid_view["sources"][0]["file"], valid_todo, "{valid_view}");
    assert!(
        !valid_view["gaps"]
            .to_string()
            .contains("source-name-omitted"),
        "{valid_view}"
    );
    let valid_text =
        stdout(
            repo.arc(&repo.root)
                .args(["catchup", "--startup", "--journal", &valid_todo]),
        );
    assert!(
        valid_text.len() <= 8192
            && !valid_text.contains("CANARY")
            && valid_text.contains(&format!("file={valid_todo}"))
            && valid_text.contains(&format!("Inspect only: arc journal show {valid_todo}")),
        "{valid_text}"
    );

    // Oversize (>96 B) local filename emits `file: null` + `source-name-omitted` gap and fallback hint.
    let over_view = startup(&repo, &repo.root, &["--journal", &oversize_todo]);
    assert!(over_view["sources"][0]["file"].is_null(), "{over_view}");
    assert_eq!(over_view["incomplete"], true, "{over_view}");
    assert!(
        over_view["gaps"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("source-name-omitted")),
        "{over_view}"
    );
    assert!(
        !over_view.to_string().contains(&oversize_todo),
        "{over_view}"
    );
    let over_text =
        stdout(
            repo.arc(&repo.root)
                .args(["catchup", "--startup", "--journal", &oversize_todo]),
        );
    assert!(
        over_text.len() <= 8192
            && !over_text.contains("CANARY")
            && !over_text.contains(&oversize_todo)
            && over_text.contains("source-name-omitted")
            && over_text.contains("Inspect only: arc journal show <FILE>"),
        "{over_text}"
    );

    // Non-slug (uppercase) local artifact filename passes `bare_artifact_kind` but is omitted by strict validation.
    let bad_name = "20261213T010203Z-CANARY-todo.md";
    fs::write(dir.join(bad_name), "# CANARY bad title\n").unwrap();
    let bad_view = startup(&repo, &repo.root, &["--journal", bad_name]);
    assert_eq!(bad_view["selection"], "artifact", "{bad_view}");
    assert!(bad_view["sources"][0]["file"].is_null(), "{bad_view}");
    assert!(
        bad_view["gaps"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("source-name-omitted")),
        "{bad_view}"
    );
    let bad_text =
        stdout(
            repo.arc(&repo.root)
                .args(["catchup", "--startup", "--journal", bad_name]),
        );
    assert!(
        bad_text.len() <= 8192
            && !bad_text.contains("CANARY")
            && bad_text.contains("source-name-omitted")
            && bad_text.contains("Inspect only: arc journal show <FILE>"),
        "{bad_text}"
    );

    // Change-mode local sources emit validated `file`; subject-only stays slot-only without `file`.
    let id = begin_change(&repo, "with-plan", None);
    stdout(
        repo.arc(&repo.root)
            .args([
                "brief",
                &id,
                "--body-file",
                "-",
                "--plan-ref",
                &valid_plan,
                "--plan-slice",
                "s1",
            ])
            .write_stdin("CANARY brief body\n"),
    );
    let change_view = startup(&repo, &repo.root, &[&id]);
    assert_eq!(change_view["sources"][0]["at"], "brief", "{change_view}");
    assert_eq!(
        change_view["sources"][0]["file"], valid_plan,
        "{change_view}"
    );
    let subject_only = startup(&repo, &repo.root, &["--subject-only", &id]);
    assert!(
        subject_only["sources"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row.get("file").is_none()),
        "{subject_only}"
    );
}

#[test]
fn startup_text_compacts_zero_false_noise_omits_linked_item_state_and_interpolates_hints() {
    let repo = Repo::new();
    let assert_no_trailing_ws = |text: &str| {
        assert!(text.len() <= 8192, "exceeded 8 KiB: {}", text.len());
        assert!(!text.contains("CANARY"), "leaked canary:\n{text}");
        for (i, line) in text.lines().enumerate() {
            assert_eq!(
                line,
                line.trim_end(),
                "trailing whitespace on line {}:\n{text}",
                i + 1
            );
        }
    };

    // Orient mode (no-ledger) and journal mode (unbound) hints have no trailing spaces.
    let no_ledger_text = stdout(repo.arc(&repo.root).args(["catchup", "--startup"]));
    assert_no_trailing_ws(&no_ledger_text);
    assert!(
        no_ledger_text.contains("Inspect only: arc guide orient"),
        "{no_ledger_text}"
    );
    assert!(
        !no_ledger_text.contains("active claims=0"),
        "{no_ledger_text}"
    );

    let plain = repo.home.join("unbound-dir");
    fs::create_dir(&plain).unwrap();
    let unbound_text = stdout(repo.arc(&plain).args(["catchup", "--startup"]));
    assert_no_trailing_ws(&unbound_text);
    assert!(
        unbound_text.contains("Inspect only: arc journal dir --explain"),
        "{unbound_text}"
    );

    // Build an integrated change, an open change, a local todo source, and a progress series.
    let (_, todo) = journal_artifact(&repo, "compact-src", "todo", "# CANARY todo title\n");
    let (done_id, done_work, _) = change_with_patchset(&repo, "done-linked");
    stdout(
        repo.arc(&done_work)
            .args(["review", "--verdict", "approved"]),
    );
    stdout(
        repo.arc(&repo.root)
            .args(["integrate", "--cleanup", &done_id]),
    );
    let open_id = begin_change(&repo, "open-linked", None);

    let series_file = stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "ergo",
        "--title",
        "CANARY series title",
        "--item",
        "CANARY integrated item",
        "--item",
        "CANARY open linked item",
        "--item",
        "CANARY unlinked item",
        "--from",
        &format!("i3={todo}"),
    ]))
    .lines()
    .next()
    .unwrap()
    .to_owned();
    stdout(
        repo.arc(&repo.root)
            .args(["progress", "link", "ergo", "i1", &done_id]),
    );
    stdout(
        repo.arc(&repo.root)
            .args(["progress", "link", "ergo", "i2", &open_id]),
    );

    // Choose mode (repo root with open change): crisp placeholder hint, no default-false choice noise,
    // and exits omits active_claims=0 in text while retaining it in JSON.
    let choose_json = startup(&repo, &repo.root, &[]);
    assert_eq!(choose_json["safe_read"], "choose", "{choose_json}");
    assert_eq!(choose_json["exits"]["active_claims"], 0, "{choose_json}");
    let choose_text = stdout(repo.arc(&repo.root).args(["catchup", "--startup"]));
    assert_no_trailing_ws(&choose_text);
    assert!(
        choose_text.contains("Inspect only: arc catchup --startup <CHANGE>")
            && choose_text.contains(&open_id)
            && !choose_text.contains("branch=false")
            && !choose_text.contains("worktree=false")
            && !choose_text.contains("lease=null")
            && !choose_text.contains("active claims=0"),
        "{choose_text}"
    );

    // Change mode: interpolated `arc log <id>` hint.
    let change_text = stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--startup", &open_id]),
    );
    assert_no_trailing_ws(&change_text);
    assert!(
        change_text.contains(&format!("Inspect only: arc log {open_id}")),
        "{change_text}"
    );

    // Artifact mode on series: JSON retains all zero/false fields and raw `state: "open"` on linked items;
    // text omits default-zero/false noise and omits raw `state` on linked items.
    let series_json = startup(&repo, &repo.root, &["--journal", &series_file]);
    assert_eq!(series_json["schema"], "arc-startup/1");
    let json_items = series_json["items"].as_array().unwrap();
    let i1_json = json_items.iter().find(|r| r["id"] == "i1").unwrap();
    assert_eq!(i1_json["stage"], "integrated", "{i1_json}");
    assert_eq!(i1_json["state"], "open", "{i1_json}");
    assert_eq!(i1_json["change_id"], done_id, "{i1_json}");
    assert_eq!(i1_json["live_lanes"], 0);
    assert_eq!(i1_json["retired"], false);
    assert_eq!(series_json["sources"][0]["predecessors"], 0);
    assert_eq!(series_json["sources"][0]["successors"], 0);
    assert_eq!(series_json["sources"][0]["pending_transition"], false);
    assert_eq!(series_json["sources"][0]["archived_in_lineage"], 0);
    assert_eq!(series_json["sources"][0]["consumed_in_lineage"], 0);
    assert_eq!(series_json["sources"][0]["active_claims"], 0);

    let series_text =
        stdout(
            repo.arc(&repo.root)
                .args(["catchup", "--startup", "--journal", &series_file]),
        );
    assert_no_trailing_ws(&series_text);
    assert!(
        series_text.contains(&format!("Inspect only: arc journal show {series_file}")),
        "{series_text}"
    );
    for noise in [
        "predecessors=0",
        "successors=0",
        "pending transition=false",
        "archived in lineage=0",
        "consumed in lineage=0",
        "active claims=0",
        "live lanes=0",
        "retired=false",
        "proof required=false",
        "wave=false",
        "prerequisites=",
        "milestones=",
    ] {
        assert!(
            !series_text.contains(noise),
            "default noise `{noise}` should be omitted in text:\n{series_text}"
        );
    }

    // Linked integrated item (`--item ergo:i1`): omits raw `state=open` in text, keeps `state: "open"` in JSON,
    // and interpolates `arc progress ergo` (and `arc progress <series_file>` when addressed by filename).
    let i1_view = startup(&repo, &repo.root, &["--item", "ergo:i1"]);
    assert_eq!(i1_view["items"][0]["stage"], "integrated");
    assert_eq!(i1_view["items"][0]["state"], "open");
    assert_eq!(i1_view["items"][0]["change_id"], done_id);
    let i1_text = stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--startup", "--item", "ergo:i1"]),
    );
    assert_no_trailing_ws(&i1_text);
    assert!(
        i1_text.contains("Inspect only: arc progress ergo")
            && i1_text.contains("stage=integrated")
            && i1_text.contains(&format!("change id={done_id}"))
            && !i1_text.contains("state="),
        "{i1_text}"
    );
    let i1_by_file_text = stdout(repo.arc(&repo.root).args([
        "catchup",
        "--startup",
        "--item",
        &format!("{series_file}:i1"),
    ]));
    assert_no_trailing_ws(&i1_by_file_text);
    assert!(
        i1_by_file_text.contains(&format!("Inspect only: arc progress {series_file}")),
        "{i1_by_file_text}"
    );

    // Unlinked item (`--item ergo:i3`): keeps `state=open` in text and shows bare source filename.
    let i3_text = stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--startup", "--item", "ergo:i3"]),
    );
    assert_no_trailing_ws(&i3_text);
    assert!(
        i3_text.contains("stage=open")
            && i3_text.contains("state=open")
            && i3_text.contains(&format!("file={todo}")),
        "{i3_text}"
    );

    // Non-zero / true signals STILL render in compacted text while zero sub-fields stay omitted.
    stdout(repo.arc(&repo.root).args([
        "claim",
        &todo,
        "--session",
        "CANARY",
        "--harness",
        "codex",
    ]));
    stdout(repo.arc(&repo.root).args([
        "journal",
        "lane",
        "open",
        "lane-1",
        "--item",
        "ergo:i3",
        "--session",
        "CANARY",
        "--harness",
        "codex",
        "--status",
        "CANARY",
    ]));
    stdout(
        repo.arc(&repo.root)
            .args(["progress", "depend", "ergo", "i3", "--on", "i1"]),
    );
    let active_text =
        stdout(
            repo.arc(&repo.root)
                .args(["catchup", "--startup", "--item", "ergo:i3"]),
        );
    assert_no_trailing_ws(&active_text);
    assert!(
        active_text.contains("active claims=1")
            && active_text.contains("live lanes=1")
            && active_text.contains("prerequisites=satisfied=1")
            && !active_text.contains("pending=0")
            && !active_text.contains("unknown=0"),
        "{active_text}"
    );

    // Observation digests remain unaffected and round-trip cleanly with zero invalidations.
    let obs1 = compared(&repo, &repo.root, &["--item", "ergo:i3"], "session-a", None);
    let obs2 = compared(
        &repo,
        &repo.root,
        &["--item", "ergo:i3"],
        "session-a",
        Some(&obs1),
    );
    assert_eq!(obs2["comparison"]["state"], "observed-only", "{obs2}");
    assert_eq!(
        obs2["comparison"]["invalidated"],
        serde_json::json!([]),
        "{obs2}"
    );
}

/// Claim: `arc resume --startup` carries compact, privacy-bounded
/// `sources[].decision_basis` facts (basis, accepted position/revision, rounds,
/// canonical vs `"custom"` scope without leaking CANARY prose, authority/delegation/
/// proposer flags, corrections, caveats) and invalidates `sources` observations
/// when a decision's scope or authority is corrected, while omitting
/// `decision_basis` on legacy decisions.
#[test]
fn startup_surfaces_compact_privacy_safe_decision_basis_and_tracks_corrections() {
    let repo = Repo::new();
    let (_, disc) = journal_artifact(&repo, "startup-basis", "discussion", "# Startup basis\n");

    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &disc,
            "--stance",
            "for",
            "--body-file",
            "-",
        ])
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", "s-opus")
        .env("ARC_MODEL", "claude-opus-4-6")
        .env("ARC_ACTOR", "opus-proposer")
        .write_stdin("Plan-only design.\n")
        .assert()
        .success();

    let dir = PathBuf::from(stdout(repo.arc(&repo.root).args(["journal", "dir"])).trim());
    let pos1 = fs::read_to_string(dir.join("events.jsonl"))
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .rev()
        .find(|e| e["event"] == "position")
        .unwrap()["position_id"]
        .as_str()
        .unwrap()
        .to_string();

    repo.arc(&repo.root)
        .args(["journal", "position", &disc, "--accepts", &pos1])
        .env("ARC_HARNESS", "codex")
        .env("ARC_SESSION", "s-sol")
        .env("ARC_MODEL", "gpt-6.2-sol")
        .assert()
        .success();

    let decision = Path::new(
        stdout(
            repo.arc(&repo.root)
                .args([
                    "--actor",
                    "lead-agent",
                    "--on-behalf-of",
                    "operator-alice",
                    "journal",
                    "decision",
                    "startup-verdict",
                    "--resolves",
                    &disc,
                    "--basis",
                    "agreed",
                    "--rounds",
                    "2",
                    "--scope",
                    "plan-only",
                    "--body-file",
                    "-",
                ])
                .write_stdin("# Startup verdict\n\nCANARY body stays off startup wire.\n"),
        )
        .lines()
        .last()
        .unwrap()
        .trim(),
    )
    .file_name()
    .unwrap()
    .to_string_lossy()
    .to_string();

    repo.arc(&repo.root)
        .args([
            "journal",
            "consume",
            &disc,
            "--outcome",
            "done",
            "--decision",
            &decision,
        ])
        .assert()
        .success();

    let dec_view = startup(&repo, &repo.root, &["--journal", &decision]);
    assert_eq!(dec_view["schema"], "arc-startup/1");
    assert!(!dec_view.to_string().contains("CANARY"), "{dec_view}");
    let db = &dec_view["sources"][0]["decision_basis"];
    assert_eq!(db["basis"], "agreed", "{dec_view}");
    assert_eq!(db["resolves"], disc, "{dec_view}");
    assert_eq!(db["accepted_position"], pos1, "{dec_view}");
    assert!(db["accepted_revision"]
        .as_str()
        .unwrap()
        .starts_with("sha256:"));
    assert_eq!(db["accepted_status"], "matched");
    assert_eq!(db["rounds"], 2);
    assert_eq!(db["scope"], "plan-only");
    assert_eq!(db["authorizing_actor_recorded"], true);
    assert_eq!(db["delegated"], true);
    assert_eq!(db["proposer_distinct"], true);
    assert_eq!(db["corrected"], false);

    // Consumed discussion startup view also carries the structured basis.
    let disc_view = startup(&repo, &repo.root, &["--journal", &disc]);
    assert_eq!(disc_view["sources"][0]["decision_basis"]["basis"], "agreed");
    assert_eq!(
        disc_view["sources"][0]["decision_basis"]["decision"],
        decision
    );
    assert_eq!(
        disc_view["sources"][0]["decision_basis"]["scope"],
        "plan-only"
    );

    // Text view is readable, stays under 8192 bytes, and keeps CANARY out.
    let text = stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--startup", "--journal", &decision]),
    );
    assert!(
        text.len() <= 8192
            && text.contains("decision basis=")
            && text.contains("basis=agreed")
            && text.contains("scope=plan-only")
            && !text.contains("CANARY"),
        "{text}"
    );

    // Observation delta detects a scope correction and masks custom CANARY text as "custom".
    let obs1 = compared(
        &repo,
        &repo.root,
        &["--journal", &decision],
        "session-a",
        None,
    );
    repo.arc(&repo.root)
        .args([
            "journal",
            "correct",
            &decision,
            "--target",
            "artifact",
            "--field",
            "scope",
            "--value",
            "CANARY custom scope text",
            "--note",
            "CANARY private note",
        ])
        .assert()
        .success();
    let obs2 = compared(
        &repo,
        &repo.root,
        &["--journal", &decision],
        "session-a",
        Some(&obs1),
    );
    assert!(!obs2.to_string().contains("CANARY"), "{obs2}");
    assert_eq!(obs2["sources"][0]["decision_basis"]["scope"], "custom");
    assert_eq!(obs2["sources"][0]["decision_basis"]["corrected"], true);
    assert!(obs2["comparison"]["invalidated"]
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f == "sources"));

    // Legacy decision omits `decision_basis` completely.
    let (_, legacy) = journal_artifact(&repo, "legacy-startup", "decision", "# Legacy\n");
    let legacy_view = startup(&repo, &repo.root, &["--journal", &legacy]);
    assert!(
        legacy_view["sources"][0].get("decision_basis").is_none(),
        "{legacy_view}"
    );
}

/// Invariant I12: `arc resume --startup` must stay within its read-only,
/// host-agnostic boundary: zero T3 projection reads, zero `t3_advisory_reads`,
/// and no `t3_delegates`, `t3-thread://`, or host-projection data in stdout or
/// stderr, even when a populated T3 SQLite database and `T3CODE_THREAD_ID`
/// match the active session and change `session_link`.
/// Bad state rejected: startup consulting host projections or leaking host
/// thread references across the startup boundary.
#[test]
fn startup_makes_zero_t3_projection_reads_and_emits_no_t3_delegates() {
    use std::os::unix::fs::PermissionsExt;

    let repo = Repo::new();
    let env_id = "44444444-2222-4333-8444-555555555555";
    let native_session = "019f0000-0000-7000-8000-000000000044";
    let thread_id = "t3-startup-forbidden-thread";
    write_t3_delegate_fixture(
        &repo.home.join(".t3"),
        Some(env_id),
        &[(thread_id, "Startup Forbidden", "codex", native_session)],
        &[T3FixtureDelegate {
            subagent_id: "sub-startup-1",
            thread_id,
            child_thread_id: Some("t3-child-startup-1"),
            origin: "app_owned",
            status: "running",
            driver: "codex",
        }],
    );

    let link = format!("t3-thread://v2/{env_id}/{thread_id}");
    let out = stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "codex")
            .env("ARC_SESSION", native_session)
            .env("ARC_SESSION_LINK", &link)
            .args(["begin", "startup-t3-boundary"]),
    );
    let change_id = opened_change_id(&out);
    let wt = repo.home.join(".worktrees/repo-startup-t3-boundary");

    // Place a sentinel `sqlite3` earlier on PATH so any unexpected SQLite read fails visibly.
    let trap_bin = repo.home.join("trap-bin");
    fs::create_dir_all(&trap_bin).unwrap();
    let marker = repo.home.join("sqlite3-invoked");
    let trap_script = trap_bin.join("sqlite3");
    fs::write(
        &trap_script,
        format!(
            "#!/bin/sh\necho called > \"{}\"\nexit 99\n",
            marker.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&trap_script, fs::Permissions::from_mode(0o755)).unwrap();
    let trap_path = format!(
        "{}:{}",
        trap_bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    for args in [
        vec!["catchup", "--startup", "--json"],
        vec!["catchup", "--startup", &change_id, "--json"],
        vec!["catchup", "--startup"],
    ] {
        let output = repo
            .arc(&wt)
            .env("ARC_HARNESS", "codex")
            .env("ARC_SESSION", native_session)
            .env("ARC_SESSION_LINK", &link)
            .env("T3CODE_THREAD_ID", thread_id)
            .env("ARC_TRACE", "1")
            .env("PATH", &trap_path)
            .args(&args)
            .output()
            .unwrap();
        assert!(output.status.success(), "arc {args:?}: {output:?}");
        let out_text = String::from_utf8_lossy(&output.stdout);
        let err_text = String::from_utf8_lossy(&output.stderr);
        assert!(
            !marker.exists(),
            "arc {args:?} unexpectedly invoked sqlite3 against T3 projection"
        );
        assert!(
            !err_text.contains("t3_advisory_reads"),
            "arc {args:?} recorded T3 advisory reads: {err_text}"
        );
        assert!(
            !err_text.contains("t3-thread://"),
            "arc {args:?} leaked `t3-thread://` to stderr:\n{err_text}"
        );
        for forbidden in [
            "t3_delegates",
            "t3-projection",
            "t3-thread://",
            "tapes exchange",
            thread_id,
            "CANARY-T3-MSG",
        ] {
            assert!(
                !out_text.contains(forbidden),
                "arc {args:?} leaked `{forbidden}`:\n{out_text}"
            );
        }
    }
}

#[test]
fn startup_distinguishes_open_planning_rows_from_retired_delivery() {
    let repo = Repo::new();
    let (_, source) = journal_artifact(&repo, "shared", "todo", "# CANARY\n");
    let (_, conclusion) = journal_artifact(&repo, "shipped", "conclusion", "# CANARY\n");
    for name in ["selection", "delivery"] {
        stdout(repo.arc(&repo.root).args([
            "progress",
            "start",
            name,
            "--title",
            "CANARY",
            "--item",
            "CANARY",
            "--from",
            &format!("i1={source}"),
        ]));
    }
    stdout(
        repo.arc(&repo.root)
            .args(["progress", "done", "delivery", "i1"]),
    );
    stdout(
        repo.arc(&repo.root)
            .args(["progress", "retire", "delivery", "--by", &conclusion]),
    );
    stdout(
        repo.arc(&repo.root)
            .args(["journal", "consume", &source, "--outcome", "done"]),
    );
    let view = startup(&repo, &repo.root, &[]);
    assert_eq!(view["series"][0]["open"], 1);
    assert_eq!(view["series"][0]["open_with_consumed_source"], 1);
    assert_eq!(view["recent_retirements"][0]["conclusion"], conclusion);
    assert_eq!(view["recent_retirements"][0]["complete"], 1);
    assert_eq!(view["recent_retirements"][0]["total"], 1);
    let text = stdout(repo.arc(&repo.root).args(["catchup", "--startup"]));
    assert!(
        text.contains(&conclusion) && !text.contains("CANARY"),
        "{text}"
    );
    stdout(
        repo.arc(&repo.root)
            .args(["journal", "reopen", &source, "--reason", "residual"]),
    );
    let after = startup(&repo, &repo.root, &[]);
    assert_eq!(after["series"][0]["open_with_consumed_source"], 0);
    assert_eq!(after["recent_retirements"], view["recent_retirements"]);
}

#[test]
fn derived_handoff_links_survive_no_brief_and_report_head_drift_in_both_directions() {
    let repo = Repo::new();
    let (change, work, head) = change_with_patchset(&repo, "subject");
    stdout(repo.arc(&work).args(["review", "--verdict", "approved"]));
    let before = startup(&repo, &work, &[]);
    let out = stdout(repo.arc(&work).args([
        "journal",
        "handoff",
        "next-lead",
        "--derive",
        "--title",
        "CANARY hold for operator",
    ]));
    let path = Path::new(out.trim());
    let file = path.file_name().unwrap().to_str().unwrap();
    let expected = serde_json::json!({
        "file":file, "change_id":change, "observed_head":head, "head_status":"match", "origin":"derived"
    });
    let view = startup(&repo, &work, &[]);
    assert_eq!(view["advisory_handoff"], expected, "{view}");
    assert!(view["gaps"].to_string().contains("no-brief"));
    assert_eq!(view["status"], before["status"]);
    assert_eq!(view["status"]["action"], "integrate");
    let reverse = startup(&repo, &repo.root, &["--journal", file]);
    assert_eq!(reverse["advisory_handoff"], expected);
    assert_eq!(reverse["linked_changes"][0]["change_id"], change);
    assert!(reverse["change_id"].is_null());
    let ordinary = json_stdout(repo.arc(&repo.root).args(["catchup", &change, "--json"]));
    assert_eq!(ordinary["journal"]["advisory_handoff"], expected);
    assert_eq!(ordinary["journal"]["open_items"][0]["file"], file);
    assert!(startup(&repo, &work, &["--subject-only", &change])["advisory_handoff"].is_null());
    for (is_summary, args) in [
        (true, vec!["catchup", &change]),
        (false, vec!["catchup", "--startup"]),
        (false, vec!["catchup", "--startup", "--journal", file]),
    ] {
        let text = stdout(repo.arc(&work).args(&args));
        assert!(
            text.contains(file) && text.to_lowercase().contains("advisory"),
            "{text}"
        );
        if !is_summary {
            assert!(text.len() <= 8192 && !text.contains("CANARY"), "{text}");
        }
        if args.len() <= 2 {
            if is_summary {
                assert!(
                    text.contains("arc integrate ")
                        && text
                            .contains("Read the advisory handoff before acting on the next step."),
                    "{text}"
                );
            } else {
                assert!(
                    text.find(file).unwrap() < text.find("action=integrate").unwrap(),
                    "{text}"
                );
            }
        }
    }
    repo.commit(&work, "after", "after", "test: advance branch");
    for view in [
        startup(&repo, &work, &[]),
        startup(&repo, &repo.root, &["--journal", file]),
        json_stdout(repo.arc(&work).args(["catchup", &change, "--json"]))["journal"].clone(),
    ] {
        assert_eq!(
            view["advisory_handoff"]["head_status"], "mismatch",
            "{view}"
        );
        assert_eq!(view["advisory_handoff"]["observed_head"], head);
    }
    let (_, sibling, _) = change_with_patchset(&repo, "subject-two");
    assert!(startup(&repo, &sibling, &[])["advisory_handoff"].is_null());
    git_out(&work, &["branch", "-m", "other-branch"]);
    stdout(repo.arc(&work).args([
        "journal",
        "handoff",
        "conflicted",
        "--derive",
        "--title",
        "CANARY",
    ]));
    assert!(recorded_journal_event(&repo)["handoff_link"].is_null());
    let missing = startup(&repo, &repo.root, &["--journal", file]);
    assert_eq!(
        missing["advisory_handoff"]["head_status"], "unknown",
        "{missing}"
    );
}

#[test]
fn derived_handoff_links_require_exact_local_evidence_or_explicit_recovery() {
    let repo = Repo::new();
    let (change, work, head) = change_with_patchset(&repo, "recovery");
    let (dir, file) = journal_artifact(
        &repo,
        "lead",
        "handoff",
        &format!("## State (derived at CANARY)\n- change: {change}\n- head: {head}\n"),
    );
    assert!(startup(&repo, &work, &[])["advisory_handoff"].is_null());
    assert_eq!(
        startup(&repo, &work, &["--journal", &file])["linked_changes"],
        serde_json::json!([])
    );
    let bind = |id: &str, rev: &str| {
        let mut cmd = repo.arc(&work);
        cmd.args(["journal", "link-handoff", &file, id, rev]);
        cmd
    };
    bind("recovery", &head).assert().failure();
    bind(&change, &head[..8]).assert().failure();
    bind(&change, "HEAD").assert().failure();
    let body = fs::read(dir.join(&file)).unwrap();
    stdout(&mut bind(&change, &head));
    assert_eq!(body, fs::read(dir.join(&file)).unwrap());
    bind(&change, &head).assert().failure();
    let repository_id = recorded_journal_event(&repo)["handoff_link"]["repository_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        startup(&repo, &work, &["--journal", &file])["linked_changes"][0]["change_id"],
        change
    );
    let linked = startup(&repo, &work, &[]);
    assert_eq!(linked["advisory_handoff"]["origin"], "declared", "{linked}");
    assert_eq!(linked["advisory_handoff"]["file"], file);
    let next = stdout(repo.arc(&work).args([
        "journal", "handoff", "a-first", "--derive", "--title", "CANARY",
    ]));
    let next = Path::new(next.trim())
        .file_name()
        .unwrap()
        .to_str()
        .unwrap();
    assert_eq!(startup(&repo, &work, &[])["advisory_handoff"]["file"], next);
    stdout(
        repo.arc(&work)
            .args(["journal", "consume", next, "--note", "done"]),
    );
    assert_eq!(startup(&repo, &work, &[])["advisory_handoff"]["file"], file);
    stdout(repo.arc(&work).args(["journal", "archive", next]));
    assert_eq!(
        startup(&repo, &work, &["--journal", next])["advisory_handoff"]["origin"],
        "derived"
    );
    let events = dir.join("events.jsonl");
    let foreign = fs::read_to_string(&events)
        .unwrap()
        .replace(&repository_id, "foreign-repository");
    fs::write(events, foreign).unwrap();
    assert!(startup(&repo, &work, &[])["advisory_handoff"].is_null());
    assert_eq!(
        startup(&repo, &work, &["--journal", &file])["linked_changes"],
        serde_json::json!([])
    );
}

#[test]
fn derived_handoff_links_keep_the_spooled_observation_and_withhold_oversize_names() {
    let repo = Repo::new();
    let (change, work, head) = change_with_patchset(&repo, "delayed");
    let topic = "x".repeat(80);
    stdout(repo.arc(&work).args([
        "journal", "handoff", &topic, "--derive", "--title", "CANARY", "--spool",
    ]));
    repo.commit(&work, "later", "later", "test: advance before promotion");
    stdout(repo.arc(&work).args(["journal", "spool", "--promote"]));
    let note = recorded_journal_event(&repo);
    let file = note["file"].as_str().unwrap();
    assert!(file.len() > 96);
    assert_eq!(note["schema"], "journal-events/2");
    assert_eq!(note["handoff_link"]["observed_head"], head);
    assert_eq!(note["handoff_link"]["change_id"], change);
    for view in [
        startup(&repo, &work, &[]),
        startup(&repo, &repo.root, &["--journal", file]),
    ] {
        assert!(view["advisory_handoff"]["file"].is_null(), "{view}");
        assert_eq!(
            view["advisory_handoff"]["head_status"], "mismatch",
            "{view}"
        );
        assert!(view["gaps"].to_string().contains("source-name-omitted"));
        assert!(!view.to_string().contains(&topic));
    }
    assert!(stdout(repo.arc(&work).args(["catchup", &change])).contains(file));
}

#[test]
fn startup_choices_group_by_active_series_report_typed_stage_and_name_omitted_category() {
    let repo = Repo::new();
    let open_no_ps = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "slice-open",
        "--title",
        "CANARY open change",
    ])));
    let (approved_id, approved_work, _) = change_with_patchset(&repo, "slice-approved");
    stdout(
        repo.arc(&approved_work)
            .args(["review", "--verdict", "approved"]),
    );
    let (ungrouped_id, _, _) = change_with_patchset(&repo, "solo-snap");

    let series_file = stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "onboard-wave",
        "--title",
        "CANARY series title",
        "--item",
        "CANARY open item",
        "--item",
        "CANARY approved item",
    ]))
    .lines()
    .next()
    .unwrap()
    .to_owned();
    stdout(
        repo.arc(&repo.root)
            .args(["progress", "link", "onboard-wave", "i1", &open_no_ps]),
    );
    stdout(
        repo.arc(&repo.root)
            .args(["progress", "link", "onboard-wave", "i2", &approved_id]),
    );

    // Add 13 open workbenches so `workbenches` overflows its 12-row cap while
    // all 3 open changes fit cleanly in `choices`.
    for i in 0..13 {
        stdout(repo.arc(&repo.root).args([
            "journal",
            "workbench",
            &format!("wb-{i:02}"),
            "--purpose",
            "CANARY workbench purpose",
        ]));
    }

    let view = startup(&repo, &repo.root, &[]);
    assert_eq!(view["selection"], "no-match", "{view}");
    assert_eq!(view["safe_read"], "choose", "{view}");
    assert!(view["omitted"]["choices"].is_null(), "{view}");
    assert_eq!(view["omitted"]["workbenches"], 1, "{view}");

    let choices = view["choices"].as_array().unwrap();
    assert_eq!(choices.len(), 3, "{view}");
    let find_choice = |id: &str| {
        choices
            .iter()
            .find(|c| c["change_id"] == id)
            .unwrap_or_else(|| panic!("missing choice {id}: {view}"))
    };
    let c_open = find_choice(&open_no_ps);
    assert_eq!(c_open["series"], series_file, "{c_open}");
    assert_eq!(c_open["stage"], "opened", "{c_open}");
    assert_eq!(c_open["has_patchset"], false, "{c_open}");

    let c_approved = find_choice(&approved_id);
    assert_eq!(c_approved["series"], series_file, "{c_approved}");
    assert_eq!(c_approved["stage"], "approved", "{c_approved}");
    assert_eq!(c_approved["has_patchset"], true, "{c_approved}");

    let c_ungrouped = find_choice(&ungrouped_id);
    assert!(c_ungrouped.get("series").is_none(), "{c_ungrouped}");
    assert_eq!(c_ungrouped["stage"], "snapshotted", "{c_ungrouped}");
    assert_eq!(c_ungrouped["has_patchset"], true, "{c_ungrouped}");

    let text = stdout(repo.arc(&repo.root).args(["catchup", "--startup"]));
    assert!(text.len() <= 8192, "exceeded 8 KiB: {}", text.len());
    assert!(!text.contains("CANARY"), "leaked canary:\n{text}");
    for (i, line) in text.lines().enumerate() {
        assert_eq!(
            line,
            line.trim_end(),
            "trailing ws on line {}:\n{text}",
            i + 1
        );
    }
    assert!(
        text.contains("Context incomplete: references omitted (workbenches)"),
        "{text}"
    );
    assert!(text.contains("series onboard-wave:\n"), "{text}");
    assert!(
        text.contains(&format!("  {open_no_ps}  [no-patchset]\n")),
        "{text}"
    );
    assert!(
        text.contains(&format!("  {approved_id}  [approved]\n")),
        "{text}"
    );
    assert!(text.contains("ungrouped:\n"), "{text}");
    assert!(
        text.contains(&format!("  {ungrouped_id}  [snapshotted]\n")),
        "{text}"
    );
}

#[test]
fn startup_planning_only_surfaces_open_items_questions_lanes_and_recent_session_without_leaking_prose(
) {
    let repo = Repo::new();
    let sess = "019f0000-0000-7000-8000-000000000099";

    // Write planning artifacts under an explicit harness + session, with CANARY prose.
    let write_artifact = |topic: &str, kind: &str, body: &str| -> String {
        let src = repo.home.join(format!("{topic}-{kind}.md"));
        fs::write(&src, body).unwrap();
        let out = stdout(
            repo.arc(&repo.root)
                .env("ARC_HARNESS", "claude")
                .env("ARC_SESSION", sess)
                .args([
                    "journal",
                    "note",
                    topic,
                    "--kind",
                    kind,
                    "--body-file",
                    src.to_str().unwrap(),
                ]),
        );
        Path::new(out.trim())
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned()
    };

    let disc = write_artifact(
        "design-call",
        "discussion",
        "# CANARY discussion title\n\nCANARY body\n",
    );
    let plan = write_artifact(
        "rollout-plan",
        "plan",
        "# CANARY plan title\n\nCANARY plan\n",
    );
    let handoff = write_artifact(
        "mid-flight",
        "handoff",
        "# CANARY handoff\n\nCANARY details\n",
    );
    let todo = write_artifact("open-follow", "todo", "# CANARY todo\n");
    let consumed_todo = write_artifact("done-follow", "todo", "# CANARY consumed\n");
    stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "claude")
            .env("ARC_SESSION", sess)
            .args(["journal", "consume", &consumed_todo, "--outcome", "done"]),
    );

    stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "claude")
            .env("ARC_SESSION", sess)
            .args([
                "journal",
                "question",
                &disc,
                "--placement",
                "opening",
                "--option",
                "alpha",
                "--option",
                "beta",
                "--body-file",
                "-",
            ])
            .write_stdin("CANARY question body\n"),
    );
    let q1 = recorded_journal_event(&repo)["question_id"]
        .as_str()
        .unwrap()
        .to_owned();
    stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "claude")
            .env("ARC_SESSION", sess)
            .args([
                "journal",
                "question",
                &disc,
                "--placement",
                "opening",
                "--option",
                "yes",
                "--option",
                "no",
                "--body-file",
                "-",
            ])
            .write_stdin("CANARY answered question\n"),
    );
    let q2 = recorded_journal_event(&repo)["question_id"]
        .as_str()
        .unwrap()
        .to_owned();
    stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "claude")
            .env("ARC_SESSION", sess)
            .args([
                "journal",
                "answer",
                &disc,
                "--question",
                &q2,
                "--option",
                "yes",
                "--body-file",
                "-",
            ])
            .write_stdin("CANARY answer\n"),
    );
    stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "claude")
            .env("ARC_SESSION", sess)
            .args([
                "journal",
                "lane",
                "open",
                "planning-lane",
                "--status",
                "CANARY lane status",
            ]),
    );
    let wb_path = PathBuf::from(
        stdout(
            repo.arc(&repo.root)
                .env("ARC_HARNESS", "claude")
                .env("ARC_SESSION", sess)
                .args([
                    "journal",
                    "workbench",
                    "design-bench",
                    "--purpose",
                    "CANARY purpose",
                ]),
        )
        .lines()
        .last()
        .unwrap()
        .trim(),
    );
    // Lock workbench directory so any accidental FS walk would fail or leak.
    fs::write(wb_path.join("CANARY.txt"), "secret").unwrap();
    fs::set_permissions(&wb_path, fs::Permissions::from_mode(0o000)).unwrap();

    let view = startup(&repo, &repo.root, &[]);
    let text = stdout(repo.arc(&repo.root).args(["catchup", "--startup"]));
    fs::set_permissions(&wb_path, fs::Permissions::from_mode(0o755)).unwrap();

    assert_eq!(view["selection"], "no-ledger", "{view}");
    assert_eq!(view["safe_read"], "planning", "{view}");
    assert_eq!(view["exits"]["open_items"], 4, "{view}");
    assert_eq!(view["exits"]["open_questions"], 1, "{view}");
    assert_eq!(view["exits"]["active_lanes"], 1, "{view}");
    assert_eq!(view["exits"]["open_workbenches"], 1, "{view}");

    let open_files: Vec<&str> = view["open_items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["file"].as_str().unwrap())
        .collect();
    for expected in [&disc, &plan, &handoff, &todo] {
        assert!(
            open_files.contains(&expected.as_str()),
            "missing {expected} in {view}"
        );
    }
    assert!(
        !open_files.contains(&consumed_todo.as_str()),
        "consumed leaked: {view}"
    );

    assert_eq!(
        view["open_questions"],
        serde_json::json!([{"id": q1, "file": disc, "settle_by": "person"}]),
        "{view}"
    );
    assert_eq!(
        view["active_lanes"],
        serde_json::json!(["planning-lane"]),
        "{view}"
    );
    assert_eq!(view["recent_session"]["harness"], "claude", "{view}");
    assert_eq!(view["recent_session"]["session"], sess, "{view}");
    assert_eq!(view["recent_session"]["workbenches"], 1, "{view}");
    assert!(
        view["recent_session"]["artifacts"].as_u64().unwrap() >= 4,
        "{view}"
    );

    assert!(text.len() <= 8192 && !text.contains("CANARY"), "{text}");
    for (i, line) in text.lines().enumerate() {
        assert_eq!(
            line,
            line.trim_end(),
            "trailing ws on line {}:\n{text}",
            i + 1
        );
    }
    assert!(
        text.contains("Context incomplete: no open change; active planning context present"),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "Inspect only: arc catchup  (or arc catchup --session {sess})"
        )),
        "{text}"
    );
    assert!(text.contains("open_items:"), "{text}");
    assert!(text.contains("open_questions:"), "{text}");
    assert!(text.contains("active_lanes: planning-lane"), "{text}");
    assert!(text.contains("recent_session:"), "{text}");

    // Also verify with a closed change (selection == "no-match") that planning
    // context stays surfaced with safe_read == "planning".
    let closed_id = begin_change(&repo, "already-done", None);
    stdout(
        repo.arc(&repo.root)
            .args(["close", &closed_id, "--abandoned"]),
    );
    let nm = startup(&repo, &repo.root, &[]);
    assert_eq!(nm["selection"], "no-match", "{nm}");
    assert_eq!(nm["safe_read"], "planning", "{nm}");
    assert_eq!(nm["exits"]["open_changes"], 0, "{nm}");
    assert_eq!(nm["exits"]["open_items"], 4, "{nm}");
}

#[test]
fn resume_without_matching_change_falls_back_to_planning_context_and_keeps_explicit_strict() {
    let repo = Repo::new();

    // (a) Git repo with no ledger / no open changes, only planning context.
    let (_, disc) = journal_artifact(
        &repo,
        "arch-choice",
        "discussion",
        "# Architecture Choice\n\nBody.\n",
    );
    stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "question",
                &disc,
                "--placement",
                "opening",
                "--option",
                "one",
                "--option",
                "two",
                "--body-file",
                "-",
            ])
            .write_stdin("Pick one or two?\n"),
    );
    let q_arch = recorded_journal_event(&repo)["question_id"]
        .as_str()
        .unwrap()
        .to_owned();
    stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "prep-series",
        "--title",
        "Prep Series",
        "--item",
        "Draft design",
    ]));
    stdout(repo.arc(&repo.root).args([
        "journal",
        "workbench",
        "prep-bench",
        "--purpose",
        "Scratch exploration",
    ]));
    stdout(repo.arc(&repo.root).args([
        "journal",
        "lane",
        "open",
        "prep-lane",
        "--status",
        "scoping",
    ]));

    assert!(!repo.root.join(".git/arc").exists());
    let text = stdout(repo.arc(&repo.root).arg("catchup"));
    assert!(
        !repo.root.join(".git/arc").exists(),
        "bare catchup must not create .git/arc"
    );
    for expected in [
        "recent sessions",
        "active series",
        "prep-series",
        "workbenches (1 open)",
        "Scratch exploration",
        &disc,
        "questions awaiting settlement",
        &q_arch,
        "lanes:",
        "prep-lane",
    ] {
        assert!(text.contains(expected), "missing `{expected}` in:\n{text}");
    }

    let j = json_stdout(repo.arc(&repo.root).args(["catchup", "--json"]));
    assert_eq!(j["schema"], "arc-catchup/12", "{j}");
    assert_eq!(j["active_series"].as_array().unwrap().len(), 1, "{j}");
    assert_eq!(
        j["journal"]["workbenches"].as_array().unwrap().len(),
        1,
        "{j}"
    );
    assert_eq!(j["journal"]["open"].as_array().unwrap().len(), 1, "{j}");
    assert_eq!(
        j["journal"]["open_questions"].as_array().unwrap().len(),
        1,
        "{j}"
    );
    assert_eq!(j["journal"]["lanes"].as_array().unwrap().len(), 1, "{j}");
    assert!(!j["recent_sessions"].as_array().unwrap().is_empty(), "{j}");
    assert_eq!(
        stdout(
            repo.arc(&repo.root)
                .args(["catchup", "--json", "--get", "schema"])
        )
        .trim()
        .trim_matches('"'),
        "arc-catchup/12"
    );

    // (b) Git repo with multiple open changes in other worktrees: bare `arc catchup`
    // from repo root succeeds and lists open changes instead of failing.
    let c1 = begin_change(&repo, "alpha-work", None);
    let (c2, wt2, _) = change_with_patchset(&repo, "beta-work");
    stdout(
        repo.arc(&repo.root)
            .args(["progress", "link", "prep-series", "i1", &c1]),
    );
    let root_text = stdout(repo.arc(&repo.root).arg("catchup"));
    assert!(root_text.contains(&c1), "{root_text}");
    assert!(root_text.contains(&c2), "{root_text}");

    let root_json = json_stdout(repo.arc(&repo.root).args(["catchup", "--json"]));
    assert_eq!(root_json["schema"], "arc-catchup/12", "{root_json}");
    assert_eq!(
        root_json["ledger"]["opened"].as_array().unwrap().len(),
        1,
        "{root_json}"
    );
    assert_eq!(
        root_json["ledger"]["needs-review"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "{root_json}"
    );

    // Inside a change worktree, `arc catchup <id> --json` returns the change view.
    let wt_json = json_stdout(repo.arc(&wt2).args(["catchup", &c2, "--json"]));
    assert_eq!(wt_json["schema"], "arc-resume/8", "{wt_json}");
    assert_eq!(wt_json["mode"], "change", "{wt_json}");
    assert_eq!(wt_json["status"]["change_id"], c2, "{wt_json}");

    // (c) Explicit missing change still errors cleanly.
    repo.arc(&repo.root)
        .args(["catchup", "nonexistent-change"])
        .assert()
        .failure();

    // (d) Outside Git: bound local journal succeeds; unbound fails.
    let bound = repo.home.join("bound-planning");
    fs::create_dir(&bound).unwrap();
    stdout(repo.arc(&bound).args(["journal", "bind"]));
    let note_src = repo.home.join("bound-todo.md");
    fs::write(&note_src, "# Bound Todo\n").unwrap();
    stdout(repo.arc(&bound).args([
        "journal",
        "todo",
        "bound-task",
        "--body-file",
        note_src.to_str().unwrap(),
    ]));
    let bound_json = json_stdout(repo.arc(&bound).args(["catchup", "--json"]));
    assert_eq!(bound_json["schema"], "arc-catchup/12", "{bound_json}");
    assert_eq!(
        bound_json["journal"]["open"].as_array().unwrap().len(),
        1,
        "{bound_json}"
    );

    let unbound = repo.home.join("unbound-planning");
    fs::create_dir(&unbound).unwrap();
    repo.arc(&unbound).arg("catchup").assert().failure();

    // Retired `arc resume` refuses with exit 2 and names `arc catchup`.
    repo.arc(&repo.root)
        .arg("resume")
        .assert()
        .code(2)
        .stdout("")
        .stderr(predicates::str::contains("arc catchup"));
}

#[test]
fn startup_flags_concluded_plans_without_leaking_prose_or_claiming_active_planning() {
    let repo = Repo::new();
    let sess = "019f0000-0000-7000-8000-0000000000c1";

    let write_artifact = |topic: &str, kind: &str, body: &str| -> String {
        let src = repo.home.join(format!("{topic}-{kind}.md"));
        fs::write(&src, body).unwrap();
        let out = stdout(
            repo.arc(&repo.root)
                .env("ARC_HARNESS", "claude")
                .env("ARC_SESSION", sess)
                .args([
                    "journal",
                    "note",
                    topic,
                    "--kind",
                    kind,
                    "--body-file",
                    src.to_str().unwrap(),
                ]),
        );
        Path::new(out.trim())
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned()
    };

    // Plant an unreachable T3 userdata directory to confirm startup never touches T3.
    let t3_dir = repo.home.join(".t3");
    fs::create_dir_all(&t3_dir).unwrap();
    fs::write(t3_dir.join("CANARY.db"), "secret-t3-data").unwrap();
    fs::set_permissions(&t3_dir, fs::Permissions::from_mode(0o000)).unwrap();

    let plan = write_artifact(
        "fari-overlay",
        "plan",
        "# CANARY overlay plan\n\nCANARY plan prose\n",
    );
    let conclusion = write_artifact(
        "fari-overlay",
        "conclusion",
        "# CANARY overlay conclusion\n\nCANARY conclusion prose\n",
    );

    let view = startup(&repo, &repo.root, &[]);
    let text = stdout(repo.arc(&repo.root).args(["catchup", "--startup"]));

    assert_eq!(view["schema"], "arc-startup/1", "{view}");
    assert_eq!(view["selection"], "no-ledger", "{view}");
    assert_eq!(
        view["safe_read"], "orient",
        "only concluded plans must not claim active planning context: {view}"
    );
    assert_eq!(view["exits"]["open_items"], 1, "{view}");
    assert_eq!(
        view["open_items"],
        serde_json::json!([{
            "kind": "plan",
            "file": plan,
            "concluded_by": conclusion,
        }]),
        "{view}"
    );
    assert_eq!(view["recent_session"]["session"], sess, "{view}");

    let wire = serde_json::to_string(&view).unwrap();
    assert!(wire.len() < 8192 && !wire.contains("CANARY"), "{wire}");
    assert!(text.len() <= 8192 && !text.contains("CANARY"), "{text}");
    for (i, line) in text.lines().enumerate() {
        assert_eq!(
            line,
            line.trim_end(),
            "trailing ws on line {}:\n{text}",
            i + 1
        );
    }
    assert!(
        text.contains(&format!("plan {plan} [concluded: {conclusion}]")),
        "text output must annotate concluded plan:\n{text}"
    );
    assert!(
        !text.contains("active planning context present"),
        "text output must not claim active planning when only concluded plans exist:\n{text}"
    );

    // An older conclusion on a topic must not mark a newer plan on that topic concluded,
    // and non-plan items sharing a concluded topic stay unconcluded.
    let _old_conclusion = write_artifact("next-wave", "conclusion", "# CANARY old conclusion\n");
    let fresh_plan = write_artifact("next-wave", "plan", "# CANARY fresh plan\n");
    let follow_todo = write_artifact("fari-overlay", "todo", "# CANARY follow-up todo\n");

    let view2 = startup(&repo, &repo.root, &[]);
    let text2 = stdout(repo.arc(&repo.root).args(["catchup", "--startup"]));
    fs::set_permissions(&t3_dir, fs::Permissions::from_mode(0o755)).unwrap();

    assert_eq!(view2["safe_read"], "planning", "{view2}");
    let items = view2["open_items"].as_array().unwrap();
    assert_eq!(items.len(), 3, "{view2}");

    // Unconcluded items sort ahead of concluded plans.
    assert!(items[0].get("concluded_by").is_none(), "{view2}");
    assert!(items[1].get("concluded_by").is_none(), "{view2}");
    assert_eq!(items[2]["file"], plan, "{view2}");
    assert_eq!(items[2]["concluded_by"], conclusion, "{view2}");

    let fresh_row = items
        .iter()
        .find(|row| row["file"] == fresh_plan)
        .expect("fresh plan present");
    assert!(
        fresh_row.get("concluded_by").is_none(),
        "older conclusion must not mark newer plan concluded: {view2}"
    );
    let todo_row = items
        .iter()
        .find(|row| row["file"] == follow_todo)
        .expect("follow-up todo present");
    assert!(
        todo_row.get("concluded_by").is_none(),
        "todo sharing concluded topic must not be marked concluded: {view2}"
    );

    assert!(text2.len() <= 8192 && !text2.contains("CANARY"), "{text2}");
    assert!(
        text2.contains(&format!("plan {plan} [concluded: {conclusion}]")),
        "{text2}"
    );
    assert!(
        text2.contains("Context incomplete: no open change; active planning context present"),
        "{text2}"
    );
}

#[test]
fn catchup_startup_preserves_privacy_wall_and_skips_t3_reads() {
    use std::os::unix::fs::PermissionsExt;

    let repo = Repo::new();
    let t3_dir = repo.home.join(".t3");
    fs::create_dir_all(&t3_dir).unwrap();
    fs::set_permissions(&t3_dir, fs::Permissions::from_mode(0o000)).unwrap();

    let wt = repo.home.join(".worktrees/repo-startup-catchup");
    repo.arc(&repo.root)
        .args(["begin", "startup-catchup"])
        .assert()
        .success();
    repo.arc(&wt)
        .args([
            "brief",
            "startup-catchup",
            "--title",
            "CANARY private title",
            "--body",
            "CANARY private body with t3-thread://secret-123",
        ])
        .assert()
        .success();

    let output = repo
        .arc(&wt)
        .env("T3CODE_HOME", &t3_dir)
        .env("ARC_SESSION", "ambient-session-ignored")
        .args(["catchup", "--startup", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    fs::set_permissions(&t3_dir, fs::Permissions::from_mode(0o755)).unwrap();

    assert!(
        output.len() <= 8192,
        "startup exceeded 8192 bytes: {}",
        output.len()
    );
    let text = String::from_utf8(output).unwrap();
    assert!(!text.contains("CANARY"), "prose leaked in startup:\n{text}");
    assert!(
        !text.contains("t3-thread://"),
        "t3-thread link leaked in startup:\n{text}"
    );
    let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(parsed["schema"], "arc-startup/1", "{parsed}");

    for conflict in [
        vec!["catchup", "--startup", "--transcript"],
        vec!["catchup", "--startup", "--workspace"],
        vec!["catchup", "--startup", "--here"],
        vec!["catchup", "--startup", "--session", "abc"],
        vec!["catchup", "--startup", "--thread", "t3:abc"],
        vec!["catchup", "--startup", "--journal"],
        vec!["catchup", "--startup", "--get", "schema"],
        vec!["catchup", "--startup", "--fields", "schema"],
    ] {
        repo.arc(&wt).args(conflict).assert().failure();
    }
}

#[test]
fn catchup_session_surfaces_non_authoritative_t3_thread_context() {
    let repo = Repo::new();
    let env_id = "55555555-2222-4333-8444-555555555555";
    let sess = "sess-ctx-01";
    let thread_id = "t3-session-ctx";
    let link = format!("t3-thread://v2/{env_id}/{thread_id}");
    let t3_home = repo.home.join(".t3");
    let userdata = t3_home.join("userdata");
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
            ('{thread_id}', 'Session Ctx Thread', 'codex', 'pt-1', NULL, '2026-12-20T12:00:00Z', '{{\"branch\":\"feat/ctx\",\"worktreePath\":\"/work/wt-ctx\"}}');
         INSERT INTO orchestration_v2_projection_provider_threads VALUES
            ('pt-1', '{thread_id}', 1, '{{\"nativeThreadRef\":{{\"driver\":\"codex\",\"nativeId\":\"{sess}\"}}}}');
         INSERT INTO orchestration_v2_projection_subagents VALUES
            ('sub-1', '{thread_id}', 'r1', 'pt-1', NULL, 'app_owned', 'running', '2026-12-20T12:00:00Z', NULL, '2026-12-20T12:00:00Z', 'codex', 'inst-1', 'pending'),
            ('sub-2', '{thread_id}', 'r1', 'pt-1', NULL, 'app_owned', 'failed', '2026-12-20T12:00:00Z', '2026-12-20T12:01:00Z', '2026-12-20T12:01:00Z', 'codex', 'inst-1', 'delivered'),
            ('sub-3', '{thread_id}', 'r1', 'pt-1', NULL, 'app_owned', 'completed', '2026-12-20T12:00:00Z', '2026-12-20T12:02:00Z', '2026-12-20T12:02:00Z', 'codex', 'inst-1', 'delivered');"
    );
    let status = std::process::Command::new("sqlite3")
        .arg(&db)
        .arg(&sql)
        .status()
        .unwrap();
    assert!(status.success());

    repo.arc(&repo.root)
        .env("ARC_HARNESS", "codex")
        .env("ARC_SESSION", sess)
        .env("ARC_SESSION_LINK", &link)
        .args(["journal", "note", "ctx-note", "--title", "Ctx Note"])
        .assert()
        .success();

    let json = json_stdout(repo.arc(&repo.root).env("T3CODE_HOME", &t3_home).args([
        "catchup",
        "--session",
        sess,
        "--json",
    ]));
    let t3_ctx = &json["t3_context"];
    assert_eq!(t3_ctx["basis"], "t3-projection", "{json}");
    assert_eq!(t3_ctx["authoritative"], false, "{json}");
    assert_eq!(t3_ctx["title"], "Session Ctx Thread", "{json}");
    assert_eq!(t3_ctx["branch"], "feat/ctx", "{json}");
    assert_eq!(t3_ctx["worktree_path"], "/work/wt-ctx", "{json}");
    assert_eq!(t3_ctx["delegate_counts"]["total"], 3, "{json}");
    assert_eq!(t3_ctx["delegate_counts"]["active"], 1, "{json}");
    assert_eq!(t3_ctx["delegate_counts"]["failed"], 1, "{json}");
    assert_eq!(
        t3_ctx["drill_down_command"],
        format!("tapes exchange --delegates {link}"),
        "{json}"
    );

    let text = stdout(repo.arc(&repo.root).env("T3CODE_HOME", &t3_home).args([
        "catchup",
        "--session",
        sess,
    ]));
    assert!(
        text.contains("## T3 Thread Context (advisory, t3-projection)"),
        "{text}"
    );
    assert!(text.contains("Title: Session Ctx Thread"), "{text}");
    assert!(text.contains("Branch: feat/ctx"), "{text}");
    assert!(text.contains("Worktree: /work/wt-ctx"), "{text}");
    assert!(
        text.contains("Delegates: 3 total (1 active, 1 failed)"),
        "{text}"
    );
    assert!(
        text.contains(&format!("tapes exchange --delegates {link}")),
        "{text}"
    );
}

#[test]
fn catchup_startup_parity_flags_and_t3_privacy_wall() {
    use std::os::unix::fs::PermissionsExt;

    let repo = Repo::new();
    let (id, wt, _head) = change_with_patchset(&repo, "parity-startup");
    let note_out = stdout(repo.arc(&repo.root).args([
        "journal",
        "note",
        "startup-parity-note",
        "--title",
        "Startup Parity Note",
    ]));
    let note_file = Path::new(note_out.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    repo.arc(&repo.root)
        .args([
            "progress",
            "start",
            "parity-series",
            "--title",
            "Parity Series",
            "--item",
            "i1:first parity item",
        ])
        .assert()
        .success();

    // --subject-only parity
    let catchup_so =
        json_stdout(
            repo.arc(&wt)
                .args(["catchup", "--startup", "--subject-only", &id, "--json"]),
        );
    let resume_so =
        json_stdout(
            repo.arc(&wt)
                .args(["catchup", "--startup", "--subject-only", &id, "--json"]),
        );
    assert_eq!(catchup_so["schema"], "arc-startup/1");
    assert_eq!(catchup_so["incomplete"], true);
    assert_eq!(catchup_so["change"], resume_so["change"]);

    // --item parity
    let catchup_item = json_stdout(repo.arc(&repo.root).args([
        "catchup",
        "--startup",
        "--item",
        "parity-series:i1",
        "--json",
    ]));
    let resume_item = json_stdout(repo.arc(&repo.root).args([
        "catchup",
        "--startup",
        "--item",
        "parity-series:i1",
        "--json",
    ]));
    assert_eq!(catchup_item["schema"], "arc-startup/1");
    assert_eq!(catchup_item["items"], resume_item["items"]);

    // --journal <FILE> parity
    let catchup_journal = json_stdout(repo.arc(&repo.root).args([
        "catchup",
        "--startup",
        "--journal",
        &note_file,
        "--json",
    ]));
    let resume_journal = json_stdout(repo.arc(&repo.root).args([
        "catchup",
        "--startup",
        "--journal",
        &note_file,
        "--json",
    ]));
    assert_eq!(catchup_journal["schema"], "arc-startup/1");
    assert_eq!(catchup_journal["sources"], resume_journal["sources"]);

    // --startup-context / --since / --since-sha256 parity
    let identity = [
        "--actor",
        "tester",
        "--harness",
        "test",
        "--session",
        "session-catchup-delta",
    ];
    let prior_out = repo
        .arc(&wt)
        .args(identity)
        .args([
            "catchup",
            "--startup",
            "--startup-context",
            "generation-one",
            &id,
            "--json",
        ])
        .output()
        .unwrap();
    assert!(prior_out.status.success(), "{prior_out:?}");
    let (prior_path, prior_sha) = prior_file(&repo, &prior_out.stdout);
    let delta = json_stdout(
        repo.arc(&wt)
            .args(identity)
            .args([
                "catchup",
                "--startup",
                "--startup-context",
                "generation-one",
                &id,
                "--since",
            ])
            .arg(&prior_path)
            .args(["--since-sha256", &prior_sha, "--json"]),
    );
    assert_eq!(delta["schema"], "arc-startup/1");
    assert_eq!(delta["comparison"]["state"], "observed-only", "{delta}");
    assert_eq!(delta["comparison"]["reader_changed"], false, "{delta}");

    // Usage errors exit 2 when --startup is absent or --journal lacks <FILE> with --startup.
    repo.arc(&repo.root)
        .args(["catchup", "--journal", &note_file])
        .assert()
        .code(2);
    repo.arc(&repo.root)
        .args(["catchup", "--startup", "--journal"])
        .assert()
        .code(2);
    repo.arc(&wt)
        .args(["catchup", "--since"])
        .arg(&prior_path)
        .assert()
        .code(2);

    // I12: zero T3 projection reads on `catchup --startup`.
    let env_id = "44444444-2222-4333-8444-555555555599";
    let native_session = "019f0000-0000-7000-8000-000000000099";
    let thread_id = "t3-catchup-startup-forbidden";
    write_t3_delegate_fixture(
        &repo.home.join(".t3"),
        Some(env_id),
        &[(
            thread_id,
            "Catchup Startup Forbidden",
            "codex",
            native_session,
        )],
        &[T3FixtureDelegate {
            subagent_id: "sub-catchup-startup-1",
            thread_id,
            child_thread_id: Some("t3-child-catchup-startup-1"),
            origin: "app_owned",
            status: "running",
            driver: "codex",
        }],
    );
    let link = format!("t3-thread://v2/{env_id}/{thread_id}");
    let trap_bin = repo.home.join("trap-bin-catchup");
    fs::create_dir_all(&trap_bin).unwrap();
    let marker = repo.home.join("sqlite3-catchup-invoked");
    let trap_script = trap_bin.join("sqlite3");
    fs::write(
        &trap_script,
        format!(
            "#!/bin/sh\necho called > \"{}\"\nexit 99\n",
            marker.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&trap_script, fs::Permissions::from_mode(0o755)).unwrap();
    let trap_path = format!(
        "{}:{}",
        trap_bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    for args in [
        vec!["catchup", "--startup", "--json"],
        vec!["catchup", "--startup", "--subject-only", &id, "--json"],
        vec!["catchup", "--startup", "--journal", &note_file, "--json"],
    ] {
        let output = repo
            .arc(&wt)
            .env("ARC_HARNESS", "codex")
            .env("ARC_SESSION", native_session)
            .env("ARC_SESSION_LINK", &link)
            .env("T3CODE_THREAD_ID", thread_id)
            .env("ARC_TRACE", "1")
            .env("PATH", &trap_path)
            .args(&args)
            .output()
            .unwrap();
        assert!(output.status.success(), "arc {args:?}: {output:?}");
        assert!(!marker.exists(), "arc {args:?} invoked sqlite3");
        let err_text = String::from_utf8_lossy(&output.stderr);
        let out_text = String::from_utf8_lossy(&output.stdout);
        assert!(
            !err_text.contains("t3_advisory_reads"),
            "arc {args:?}: {err_text}"
        );
        assert!(
            !out_text.contains("t3_delegates") && !out_text.contains("t3-thread://"),
            "arc {args:?}: {out_text}"
        );
    }
}
