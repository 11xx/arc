use crate::common::*;
use crate::model_resolution::{acting, assistant, prompt, recording};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;

const CODEX_SESSION: &str = "019f0000-0000-7000-8000-000000000002";
const UNRESOLVED_MODEL: &str =
    "# export ARC_MODEL=<model[#effort]>  # unavailable: the session store could not resolve or read this id: ";
const UNRESOLVED_SESSION: &str = "# session unresolved: the codex session store could not establish whether this id has a readable recording: ";

/// `arc env` in a process whose Codex thread is `session`.
fn codex_env(repo: &Repo, session: &str) -> String {
    stdout(
        repo.arc(&repo.root)
            .arg("env")
            .env("CODEX_HOME", repo.home.join("codex-state"))
            .env("CODEX_THREAD_ID", session),
    )
}

/// The opening event of `slug`, read back from the ledger.
fn opened(repo: &Repo, slug: &str) -> Value {
    let events =
        stdout(
            repo.arc(&repo.root)
                .args(["events", "--change", slug, "--type", "change-opened"]),
        );
    serde_json::from_str(events.trim()).unwrap()
}

/// Open `slug` with the Codex harness and `session` declared, not detected.
fn begin_declared_codex(repo: &Repo, slug: &str, session: &str) -> Value {
    stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "codex")
            .env("ARC_SESSION", session)
            .env("CODEX_HOME", repo.home.join("codex-state"))
            .args(["begin", slug]),
    );
    opened(repo, slug)
}

/// Open `slug` with identity detection supplying the Codex session.
fn begin_detected_codex(repo: &Repo, slug: &str, session: &str) -> Value {
    stdout(
        repo.arc(&repo.root)
            .env_remove("ARC_HARNESS")
            .env_remove("ARC_SESSION")
            .env("CODEX_HOME", repo.home.join("codex-state"))
            .env("CODEX_THREAD_ID", session)
            .args(["begin", slug]),
    );
    opened(repo, slug)
}

/// The text after `prefix` on the one `arc env` line that starts with it.
fn reason_after<'a>(output: &'a str, prefix: &str) -> &'a str {
    let lines: Vec<&str> = output
        .lines()
        .filter_map(|line| line.strip_prefix(prefix))
        .collect();
    assert_eq!(lines.len(), 1, "one line starts with {prefix:?}:\n{output}");
    lines[0]
}

#[test]
fn an_unreadable_recording_names_its_permission_error_in_env_and_on_events() {
    let repo = Repo::new();
    enable_identity_detection(&repo);
    let path = codex_recording(&repo, CODEX_SESSION, "gpt-fixture");

    let readable = codex_env(&repo, CODEX_SESSION);
    assert!(readable.contains("# session corroborated"), "{readable}");
    for event in [
        begin_declared_codex(&repo, "readable-declared", CODEX_SESSION),
        begin_detected_codex(&repo, "readable-detected", CODEX_SESSION),
    ] {
        assert_eq!(event["session_resolution"], "corroborated", "{event}");
        assert!(event.get("session_resolution_reason").is_none(), "{event}");
        assert_eq!(event["model"], "gpt-fixture#high", "{event}");
    }

    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    let unreadable = codex_env(&repo, CODEX_SESSION);
    let reason = reason_after(&unreadable, UNRESOLVED_SESSION);
    assert!(
        reason.ends_with("open file failed (PermissionDenied)"),
        "{unreadable}"
    );
    assert!(
        !reason.contains("incomplete harness stores:"),
        "coverage must stay separate from the bounded cause: {unreadable}"
    );
    assert_eq!(reason_after(&unreadable, UNRESOLVED_MODEL), reason);
    assert_eq!(
        reason_after(&unreadable, "# lookup coverage: "),
        "incomplete stores: codex"
    );
    assert!(!unreadable.contains("gpt-fixture"), "{unreadable}");
    for event in [
        begin_declared_codex(&repo, "unreadable-declared", CODEX_SESSION),
        begin_detected_codex(&repo, "unreadable-detected", CODEX_SESSION),
    ] {
        assert_eq!(event["session_resolution"], "unresolved", "{event}");
        assert_eq!(event["session_resolution_reason"], reason, "{event}");
        assert!(event.get("model").is_none(), "{event}");
    }
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
}

#[test]
fn a_prefix_match_is_unresolved_and_names_both_ids() {
    let repo = Repo::new();
    let prefix = "019f0000";
    codex_recording(&repo, CODEX_SESSION, "gpt-fixture");
    let expected =
        format!("session {prefix} resolves to the recording of a different id, {CODEX_SESSION}");

    let output = codex_env(&repo, prefix);
    assert_eq!(reason_after(&output, UNRESOLVED_SESSION), expected);
    assert_eq!(reason_after(&output, UNRESOLVED_MODEL), expected);
    assert!(!output.contains("uncorroborated"), "{output}");
    assert!(!output.contains("gpt-fixture"), "{output}");

    let event = begin_declared_codex(&repo, "prefix-declared", prefix);
    assert_eq!(event["session"], prefix, "{event}");
    assert_eq!(event["session_resolution"], "unresolved", "{event}");
    assert_eq!(event["session_resolution_reason"], expected, "{event}");
    assert!(event.get("model").is_none(), "{event}");
}

#[test]
fn a_recording_named_for_another_session_is_unresolved_and_names_both_ids() {
    let repo = Repo::new();
    let other = "019f0000-0000-7000-8000-00000000000b";
    let path = codex_recording(&repo, CODEX_SESSION, "gpt-fixture");
    let text = fs::read_to_string(&path).unwrap();
    fs::write(&path, text.replacen(CODEX_SESSION, other, 1)).unwrap();

    let output = codex_env(&repo, CODEX_SESSION);
    let reason = reason_after(&output, UNRESOLVED_SESSION);
    assert!(
        reason.contains(&format!("named for session {CODEX_SESSION}"))
            && reason.contains(&format!("records session {other}")),
        "{output}"
    );
    assert_eq!(reason_after(&output, UNRESOLVED_MODEL), reason);
    assert_eq!(
        reason_after(&output, "# lookup coverage: "),
        "complete stores: codex"
    );
    assert!(!output.contains("no recording"), "{output}");
    assert!(!output.contains("gpt-fixture"), "{output}");

    let event = begin_declared_codex(&repo, "mismatched-recording", CODEX_SESSION);
    assert_eq!(event["session_resolution"], "unresolved", "{event}");
    assert_eq!(event["session_resolution_reason"], reason, "{event}");
    assert!(event.get("model").is_none(), "{event}");
}

#[test]
fn declared_identity_records_the_store_verdict_on_every_write() {
    let repo = Repo::new();

    // The fixture declares a harness arc reads no store for.
    stdout(repo.arc(&repo.root).args(["begin", "storeless-harness"]));
    let event = opened(&repo, "storeless-harness");
    assert_eq!(event["harness"], "test", "{event}");
    assert_eq!(event["session_resolution"], "uncorroborated", "{event}");
    assert_eq!(
        event["session_resolution_reason"], "arc reads no session store for the test harness",
        "{event}"
    );

    let event = begin_declared_codex(&repo, "missing-recording", CODEX_SESSION);
    assert_eq!(event["session_resolution"], "uncorroborated", "{event}");
    assert_eq!(
        event["session_resolution_reason"], "no recording for this session in the configured store",
        "{event}"
    );

    recording(
        &repo,
        &[
            prompt("u1", "2026-01-01T10:00:00Z"),
            assistant("a1", "2026-01-01T10:00:01Z", "high"),
        ],
    );
    let opened_claude = stdout(acting(&repo).args(["begin", "corroborated-claude"]));
    let change = opened_change_id(&opened_claude);
    acting(&repo)
        .args(["comment", &change, "--body", "declared and corroborated"])
        .assert()
        .success();
    let events: Vec<Value> = stdout(acting(&repo).args(["events", "--change", &change]))
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(events.len(), 2, "{events:?}");
    for event in events {
        assert_eq!(event["harness"], "claude", "{event}");
        assert_eq!(event["session_resolution"], "corroborated", "{event}");
        assert!(event.get("session_resolution_reason").is_none(), "{event}");
        assert_eq!(event["model"], "m#high", "{event}");
    }
}

#[test]
fn a_broken_config_warns_once_and_continues_without_detection() {
    let repo = Repo::new();
    codex_recording(&repo, CODEX_SESSION, "gpt-fixture");
    let change = opened_change_id(&stdout(
        repo.arc(&repo.root).args(["begin", "broken-config"]),
    ));
    fs::write(
        repo.home.join(".local/ai/arc/config.toml"),
        "[identity]\ndetect = tru\n",
    )
    .unwrap();

    let output = repo
        .arc(&repo.root)
        .env_remove("ARC_HARNESS")
        .env_remove("ARC_SESSION")
        .env("ARC_DATA_DIR", repo.root.join(".git/arc"))
        .env("CODEX_HOME", repo.home.join("codex-state"))
        .env("CODEX_THREAD_ID", CODEX_SESSION)
        .args(["events", "--change", &change])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(
        stderr.matches("warning: identity detection is off").count(),
        1,
        "{stderr}"
    );
    assert!(stderr.contains("config.toml"), "{stderr}");
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("change-opened"),
        "{output:?}"
    );

    // A policy that settles the Git identity mode lets a write proceed
    // without the configuration; detection stays off for it as well.
    fs::write(
        repo.root.join(".git/arc/operator-policy.toml"),
        "[provenance]\ngit_identity = \"shared\"\n",
    )
    .unwrap();
    let output = repo
        .arc(&repo.root)
        .env_remove("ARC_HARNESS")
        .env_remove("ARC_SESSION")
        .env("ARC_DATA_DIR", repo.root.join(".git/arc"))
        .env("CODEX_HOME", repo.home.join("codex-state"))
        .env("CODEX_THREAD_ID", CODEX_SESSION)
        .args([
            "comment",
            &change,
            "--body",
            "written without a configuration",
        ])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert_eq!(
        stderr.matches("warning: identity detection is off").count(),
        1,
        "{stderr}"
    );
    let events = stdout(
        repo.arc(&repo.root)
            .env("ARC_DATA_DIR", repo.root.join(".git/arc"))
            .args(["events", "--change", &change, "--type", "comment-added"]),
    );
    let event: Value = serde_json::from_str(events.trim()).unwrap();
    assert!(event.get("harness").is_none(), "{event}");
    assert!(event.get("session").is_none(), "{event}");
    assert!(event.get("session_resolution").is_none(), "{event}");

    // `arc env` detects whatever the configuration says, so it has nothing
    // to warn about.
    let output = repo
        .arc(&repo.root)
        .env("CODEX_HOME", repo.home.join("codex-state"))
        .env("CODEX_THREAD_ID", CODEX_SESSION)
        .arg("env")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    assert!(!stderr.contains("warning"), "{stderr}");
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("# session corroborated"),
        "{output:?}"
    );
}

#[test]
fn an_unsearchable_config_directory_reports_the_filesystem_error() {
    let repo = Repo::new();
    let change = opened_change_id(&stdout(
        repo.arc(&repo.root).args(["begin", "config-access"]),
    ));
    let directory = repo.home.join(".local/ai/arc");
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o600)).unwrap();
    let config = repo.arc(&repo.root).arg("config").output().unwrap();
    let read = repo
        .arc(&repo.root)
        .env_remove("ARC_HARNESS")
        .env_remove("ARC_SESSION")
        .env("ARC_DATA_DIR", repo.root.join(".git/arc"))
        .args(["events", "--change", &change])
        .output()
        .unwrap();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();

    let stderr = String::from_utf8_lossy(&config.stderr);
    assert!(!config.status.success(), "{config:?}");
    assert!(
        stderr.contains("config.toml") && stderr.contains("Permission denied"),
        "{stderr}"
    );
    let stderr = String::from_utf8_lossy(&read.stderr);
    assert!(read.status.success(), "{stderr}");
    assert_eq!(
        stderr.matches("warning: identity detection is off").count(),
        1,
        "{stderr}"
    );
    assert!(stderr.contains("Permission denied"), "{stderr}");
}

#[test]
fn a_config_path_that_is_a_directory_is_not_default_settings() {
    let repo = Repo::new();
    let path = repo.home.join(".local/ai/arc/config.toml");
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    repo.arc(&repo.root)
        .arg("config")
        .assert()
        .failure()
        .stderr(predicates::str::contains("config.toml"));
}

#[test]
fn unreadable_claude_subagent_enumeration_names_no_parent_model() {
    let uid = std::process::Command::new("id").arg("-u").output().unwrap();
    assert!(uid.status.success(), "{uid:?}");
    if String::from_utf8_lossy(&uid.stdout).trim() == "0" {
        eprintln!("skipping unreadable subagent enumeration: root bypasses directory permissions");
        return;
    }
    let repo = Repo::new();
    let path = recording(
        &repo,
        &[
            prompt("u1", "2026-01-01T10:00:00Z"),
            assistant("a1", "2026-01-01T10:00:01Z", "high"),
        ],
    );
    let children = path.with_extension("").join("subagents");
    fs::create_dir_all(&children).unwrap();
    fs::set_permissions(&children, fs::Permissions::from_mode(0o000)).unwrap();
    let env = acting(&repo).arg("env").output().unwrap();
    let begin = acting(&repo)
        .args(["begin", "unreadable-lineage"])
        .output()
        .unwrap();
    fs::set_permissions(&children, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(env.status.success(), "{env:?}");
    assert!(begin.status.success(), "{begin:?}");
    let output = String::from_utf8_lossy(&env.stdout);
    let event = opened(&repo, "unreadable-lineage");
    assert_eq!(event["session_resolution"], "unresolved", "{event}");
    assert!(event.get("model").is_none(), "{event}");
    assert!(
        output.contains("subagent lineage") && output.contains("Permission denied"),
        "{output}"
    );
    assert!(!output.contains("# model: m#high"), "{output}");
}

fn plugin_child(repo: &Repo) -> PathBuf {
    let path = recording(
        repo,
        &[
            prompt("u1", "2026-01-01T10:00:00Z"),
            assistant("a1", "2026-01-01T10:00:01Z", "high"),
        ],
    );
    let children = path.with_extension("").join("subagents");
    fs::create_dir_all(&children).unwrap();
    fs::write(
        children.join("agent-child.meta.json"),
        json!({"agentType":"fixture", "pluginSteered":true}).to_string(),
    )
    .unwrap();
    children.join("agent-child.jsonl")
}

#[test]
fn foreign_plugin_child_ending_names_no_parent_model() {
    let repo = Repo::new();
    let path = plugin_child(&repo);
    let foreign = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
    fs::write(
        path,
        format!(
            "{}\n",
            json!({"type":"assistant", "sessionId":foreign, "uuid":"child-a1",
                "timestamp":"2026-01-01T10:00:02Z",
                "message":{"role":"assistant", "model":"child-model",
                    "content":"answer", "stop_reason":"end_turn"}})
        ),
    )
    .unwrap();
    let output = stdout(acting(&repo).arg("env"));
    assert!(!output.contains("# model: m#high"), "{output}");
    assert!(output.contains("subagent lineage"), "{output}");
    assert!(
        output.contains("different or invalid native parent ID"),
        "{output}"
    );
    stdout(acting(&repo).args(["begin", "foreign-lineage"]));
    let event = opened(&repo, "foreign-lineage");
    assert_eq!(event["session_resolution"], "unresolved", "{event}");
    assert!(event.get("model").is_none(), "{event}");
    let reason = event["session_resolution_reason"].as_str().unwrap();
    assert!(reason.contains("subagent lineage"), "{event}");
    assert!(
        reason.contains("different or invalid native parent ID"),
        "{event}"
    );
}

#[test]
fn fifo_child_transcript_does_not_block_identity_resolution() {
    let repo = Repo::new();
    let path = plugin_child(&repo);
    let fifo = Command::new("mkfifo").arg(&path).output().unwrap();
    assert!(fifo.status.success(), "{fifo:?}");
    let output = stdout(acting(&repo).arg("env").timeout(Duration::from_secs(5)));
    assert!(!output.contains("# model: m#high"), "{output}");
    assert!(output.contains("subagent lineage"), "{output}");
    assert!(output.contains("regular file"), "{output}");
}

#[test]
fn an_unreadable_recording_with_long_non_ascii_path_bounds_the_reason_and_keeps_coverage_separate()
{
    let repo = Repo::new();
    let non_ascii_home = repo
        .home
        .join("日本語-café-🦀")
        .join("セッション記録-".repeat(10))
        .join("保管庫-é-🚀".repeat(8));
    let day = non_ascii_home.join("sessions/2026/07/20");
    fs::create_dir_all(&day).unwrap();
    let path = day.join(format!("rollout-2026-07-20T00-00-00-{CODEX_SESSION}.jsonl"));
    fs::write(
        &path,
        format!(
            "{}\n{}\n",
            json!({"type":"session_meta","payload":{"id":CODEX_SESSION}}),
            json!({"type":"turn_context","payload":{"model":"gpt-fixture","effort":"high"}}),
        ),
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();

    let output = stdout(
        repo.arc(&repo.root)
            .arg("env")
            .env("CODEX_HOME", &non_ascii_home)
            .env("CODEX_THREAD_ID", CODEX_SESSION),
    );
    let reason = reason_after(&output, UNRESOLVED_SESSION);
    assert_eq!(reason.chars().count(), 240, "{reason}");
    assert!(reason.contains('…'), "{reason}");
    assert!(
        reason.ends_with("open file failed (PermissionDenied)"),
        "{reason}"
    );
    assert_eq!(reason_after(&output, UNRESOLVED_MODEL), reason);
    assert_eq!(
        reason_after(&output, "# lookup coverage: "),
        "incomplete stores: codex"
    );

    stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "codex")
            .env("ARC_SESSION", CODEX_SESSION)
            .env("CODEX_HOME", &non_ascii_home)
            .args(["begin", "long-non-ascii-unreadable"]),
    );
    let event = opened(&repo, "long-non-ascii-unreadable");
    assert_eq!(event["session_resolution"], "unresolved", "{event}");
    assert_eq!(event["session_resolution_reason"], reason, "{event}");
    assert!(event.get("model").is_none(), "{event}");

    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
}
