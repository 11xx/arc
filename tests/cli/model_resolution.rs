use crate::common::*;
use serde_json::{json, Value};

pub(crate) const SESSION: &str = "11111111-2222-3333-4444-555555555555";

pub(crate) fn recording(repo: &Repo, rows: &[Value]) -> PathBuf {
    let project = repo.home.join(".claude/projects/-fixture");
    fs::create_dir_all(&project).unwrap();
    let path = project.join(format!("{SESSION}.jsonl"));
    fs::write(
        &path,
        rows.iter()
            .map(|row| format!("{row}\n"))
            .collect::<String>(),
    )
    .unwrap();
    path
}

pub(crate) fn prompt(id: &str, ts: &str) -> Value {
    json!({"type":"user", "promptSource":"typed", "uuid":id, "timestamp":ts,
        "message":{"role":"user", "content":"operator prompt"}})
}

pub(crate) fn assistant(id: &str, ts: &str, effort: &str) -> Value {
    json!({"type":"assistant", "uuid":id, "timestamp":ts, "perTurnEffort":effort,
        "message":{"role":"assistant", "model":"m", "content":"answer"}})
}

pub(crate) fn acting(repo: &Repo) -> AssertCommand {
    let mut cmd = repo.arc(&repo.root);
    cmd.env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", SESSION)
        .env("CLAUDE_SESSION_ID", SESSION)
        .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"));
    cmd
}

fn begin(repo: &Repo) -> String {
    let out = stdout(acting(repo).args(["begin", "model-evidence"]));
    out.lines()
        .find_map(|line| line.strip_prefix("change: "))
        .unwrap()
        .to_string()
}

#[test]
fn writes_resolve_the_newest_selection_each_time_and_render_its_coordinate() {
    let repo = Repo::new();
    let mut rows = vec![
        prompt("u1", "2026-01-01T10:00:00Z"),
        assistant("a1", "2026-01-01T10:00:01Z", "low"),
    ];
    recording(&repo, &rows);
    let change = begin(&repo);
    rows.push(assistant("a2", "2026-01-01T10:00:02Z", "high"));
    recording(&repo, &rows);
    acting(&repo)
        .args(["comment", &change, "--body", "model switched"])
        .assert()
        .success();
    let events: Vec<Value> = stdout(acting(&repo).args(["events", "--change", &change]))
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(events[0]["model"], "m#low");
    let event = events.last().unwrap();
    assert_eq!(event["schema_version"], 7);
    assert_eq!(event["model"], "m#high");
    assert_eq!(event["model_source"], "resolved");
    assert_eq!(
        event["model_observation"]["timestamp"],
        "2026-01-01T10:00:02+00:00"
    );
    assert_eq!(event["model_observation"]["native_id"], "a2");
    assert_eq!(event["model_observation"]["turn_relation"], "inside");
    assert_eq!(event["model_observation"]["head_read"], true);
    let shown: Value =
        serde_json::from_str(&stdout(acting(&repo).args(["show", &change, "--json"]))).unwrap();
    assert_eq!(shown["schema"], "arc-state/3");
    assert_eq!(
        shown["model_attributions"][event["event_id"].as_str().unwrap()]["model_observation"],
        event["model_observation"]
    );
    let explained = stdout(acting(&repo).args(["log", &change]));
    assert!(explained.contains("source: resolved"), "{explained}");
    assert!(
        explained.contains("id a2 (inside the acting turn)"),
        "{explained}"
    );
    let config: Value =
        serde_json::from_slice(&fs::read(repo.root.join(".git/arc/config.json")).unwrap()).unwrap();
    assert_eq!(config["schema_version"], 1);
}

#[test]
fn env_compares_selection_with_the_operator_prompt_and_ignores_tool_results() {
    let repo = Repo::new();
    let mut rows = vec![
        prompt("u1", "2026-01-01T10:00:00Z"),
        assistant("a1", "2026-01-01T10:00:01Z", "high"),
        prompt("u2", "2026-01-01T10:01:00Z"),
    ];
    recording(&repo, &rows);
    let earlier = stdout(acting(&repo).arg("env"));
    assert!(
        earlier.contains("from an earlier turn; effort may have changed since"),
        "{earlier}"
    );
    assert!(earlier.contains("10:00:01+00:00 id a1"), "{earlier}");
    rows.push(assistant("a2", "2026-01-01T10:01:01Z", "high"));
    rows.push(json!({"type":"user", "uuid":"tool-result", "timestamp":"2026-01-01T10:01:02Z", "message":{"role":"user", "content":[{"type":"tool_result", "tool_use_id":"tool", "content":"done"}]}}));
    recording(&repo, &rows);
    let inside = stdout(acting(&repo).arg("env"));
    assert!(
        inside.contains("id a2 (inside the acting turn)"),
        "{inside}"
    );
}

#[test]
fn declarations_keep_both_values_in_ledger_journal_and_replica_events() {
    let repo = Repo::new();
    recording(
        &repo,
        &[
            prompt("u1", "2026-01-01T10:00:00Z"),
            assistant("a1", "2026-01-01T10:00:01Z", "high"),
        ],
    );
    let change = begin(&repo);
    acting(&repo)
        .env("ARC_MODEL", "m#low")
        .args(["comment", &change, "--body", "declared"])
        .assert()
        .success();
    let events: Vec<Value> = stdout(acting(&repo).args(["events", "--change", &change]))
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let declared = events.last().unwrap();
    assert_eq!(declared["model_source"], "env");
    assert_eq!(declared["model"], "m#low");
    assert_eq!(
        declared["model_disagreement"],
        json!({"declared":"m#low", "observed":"m#high"})
    );
    acting(&repo)
        .env("ARC_MODEL", "m#low")
        .args([
            "comment",
            &change,
            "--body",
            "flag wins",
            "--model",
            "m#high",
        ])
        .assert()
        .success();
    let events: Vec<Value> = stdout(acting(&repo).args(["events", "--change", &change]))
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(events.last().unwrap()["model_source"], "flag");
    assert_eq!(events.last().unwrap()["model"], "m#high");
    assert!(events.last().unwrap().get("model_disagreement").is_none());
    let explained = stdout(acting(&repo).args(["log", &change]));
    assert!(
        explained.contains("declared: m#low, observed: m#high"),
        "{explained}"
    );
    let body = repo.home.join("body.md");
    fs::write(&body, "fixture note").unwrap();
    acting(&repo)
        .env("ARC_MODEL", "m#low")
        .args([
            "journal",
            "note",
            "declared",
            "--body-file",
            body.to_str().unwrap(),
        ])
        .assert()
        .success();
    acting(&repo)
        .args([
            "journal",
            "note",
            "resolved",
            "--body-file",
            body.to_str().unwrap(),
        ])
        .assert()
        .success();
    let journal: Vec<Value> = stdout(acting(&repo).args(["journal", "events"]))
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let declared = journal
        .iter()
        .find(|event| event["topic"] == "declared")
        .unwrap();
    let resolved = journal
        .iter()
        .find(|event| event["topic"] == "resolved")
        .unwrap();
    assert_eq!(declared["schema"], "journal-events/2");
    assert_eq!(declared["model_source"], "env");
    assert_eq!(
        declared["model_disagreement"],
        json!({"declared":"m#low", "observed":"m#high"})
    );
    assert_eq!(resolved["model_source"], "resolved");
    assert_eq!(resolved["model_observation"]["native_id"], "a1");
    acting(&repo)
        .env("ARC_MODEL", "m#low")
        .args(["replica", "init", "fixture"])
        .assert()
        .success();
    let replica: Value = serde_json::from_str(&stdout(
        acting(&repo).args(["replica", "export", "--output", "-"]),
    ))
    .unwrap();
    assert_eq!(replica["schema"], "arc-replica-bundle/3");
    assert_eq!(replica["events"][0]["schema"], "arc-replica-event/3");
    assert_eq!(replica["events"][0]["model_source"], "env");
    assert_eq!(
        replica["events"][0]["model_disagreement"],
        json!({"declared":"m#low", "observed":"m#high"})
    );
}

#[test]
fn a_selection_outside_the_source_bound_is_not_borrowed_from_the_listing() {
    let repo = Repo::new();
    recording(
        &repo,
        &[
            prompt("u1", "2026-01-01T10:00:00Z"),
            assistant("a1", "2026-01-01T10:00:01Z", "high"),
            json!({"type":"progress", "padding":"x".repeat(5 * 1024 * 1024)}),
            json!({"type":"progress", "timestamp":"2026-01-01T10:00:02Z"}),
        ],
    );
    let env = stdout(acting(&repo).arg("env"));
    assert!(env.contains("unset ARC_MODEL"), "{env}");
    assert!(
        env.contains("recording head not read; an earlier model selection may be outside the read"),
        "{env}"
    );
}

#[test]
fn the_operator_inside_the_source_window_survives_a_long_turn() {
    let repo = Repo::new();
    let mut rows = vec![prompt("u1", "2026-01-01T10:00:00Z")];
    rows.extend((0..4200).map(|n| assistant(&format!("a{n}"), "2026-01-01T10:00:01Z", "high")));
    recording(&repo, &rows);
    let env = stdout(acting(&repo).arg("env"));
    assert!(env.contains("id a4199 (inside the acting turn)"), "{env}");
}

#[test]
fn a_boundary_outside_the_source_window_stays_unknown() {
    let repo = Repo::new();
    recording(
        &repo,
        &[
            prompt("u1", "2026-01-01T10:00:00Z"),
            json!({"type":"progress", "padding":"x".repeat(5 * 1024 * 1024)}),
            assistant("a2", "2026-01-01T10:00:02Z", "high"),
        ],
    );
    let env = stdout(acting(&repo).arg("env"));
    assert!(
        env.contains("acting turn boundary unavailable in the bounded read"),
        "{env}"
    );
    assert!(
        env.contains("recording head not read; earlier selections may be outside the read"),
        "{env}"
    );
}

#[test]
fn pi_live_selection_keeps_the_stores_observation_for_declaration_comparison() {
    let repo = Repo::new();
    let session = "019f0000-0000-7000-8000-000000000001";
    let sessions = repo.home.join("pi-sessions");
    fs::create_dir_all(&sessions).unwrap();
    let rows = [
        json!({"type":"session", "version":3, "id":session, "timestamp":"2026-01-01T10:00:00Z", "cwd":"/fixture"}),
        json!({"type":"thinking_level_change", "id":"thinking-1", "parentId":null, "timestamp":"2026-01-01T10:00:01Z", "thinkingLevel":"low"}),
        json!({"type":"message", "id":"assistant-1", "parentId":"thinking-1", "timestamp":"2026-01-01T10:00:02Z", "message":{"role":"assistant", "model":"m", "provider":"openai", "content":[{"type":"text", "text":"answer"}]}}),
    ];
    fs::write(
        sessions.join(format!("2026-01-01T10-00-00Z_{session}.jsonl")),
        rows.map(|row| format!("{row}\n")).concat(),
    )
    .unwrap();
    let mut cmd = repo.arc(&repo.root);
    cmd.env("ARC_HARNESS", "pi")
        .env("ARC_SESSION", session)
        .env("PI_SESSION_ID", session)
        .env("PI_MODEL", "m")
        .env("PI_REASONING_LEVEL", "high")
        .env("PI_CODING_AGENT_SESSION_DIR", &sessions)
        .env("ARC_MODEL", "m#high")
        .args(["begin", "pi-observed"])
        .assert()
        .success();
    let events: Vec<Value> = stdout(repo.arc(&repo.root).args(["events"]))
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(events[0]["model"], "m#high");
    assert_eq!(
        events[0]["model_disagreement"],
        json!({"declared":"m#high", "observed":"m#low"})
    );
    assert_eq!(events[0]["model_observation"]["native_id"], "assistant-1");
}

#[test]
fn reattribution_keeps_model_provenance_consistent_with_the_repaired_identity() {
    let repo = Repo::new();
    recording(
        &repo,
        &[
            prompt("u1", "2026-01-01T10:00:00Z"),
            assistant("a1", "2026-01-01T10:00:01Z", "high"),
        ],
    );
    let body = repo.home.join("body.md");
    fs::write(&body, "fixture note").unwrap();
    let path = stdout(acting(&repo).args([
        "journal",
        "note",
        "repair",
        "--body-file",
        body.to_str().unwrap(),
    ]));
    let filename = Path::new(path.trim())
        .file_name()
        .unwrap()
        .to_str()
        .unwrap();
    acting(&repo)
        .args(["journal", "reattribute", filename, "--set-model", "m#low"])
        .assert()
        .success();
    let events: Vec<Value> = stdout(acting(&repo).args(["journal", "events"]))
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let event = events
        .iter()
        .find(|event| event["topic"] == "repair")
        .unwrap();
    assert_eq!(event["model_source"], "flag");
    assert_eq!(event["model_observation"]["native_id"], "a1");
    assert_eq!(
        event["model_disagreement"],
        json!({"declared":"m#low", "observed":"m#high"})
    );
    acting(&repo)
        .args([
            "journal",
            "reattribute",
            filename,
            "--set-session",
            "different-session",
        ])
        .assert()
        .success();
    let events: Vec<Value> = stdout(acting(&repo).args(["journal", "events"]))
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let event = events
        .iter()
        .find(|event| event["topic"] == "repair")
        .unwrap();
    assert!(event.get("model_observation").is_none());
    assert!(event.get("model_disagreement").is_none());
}

#[test]
fn model_provenance_leaves_the_explain_projection_unchanged() {
    let repo = Repo::new();
    recording(
        &repo,
        &[
            prompt("u1", "2026-01-01T10:00:00Z"),
            assistant("a1", "2026-01-01T10:00:01Z", "high"),
        ],
    );
    let change = begin(&repo);
    acting(&repo).args(["snapshot", &change]).assert().success();
    let project = |args: &[&str]| {
        let output = acting(&repo).args(args).output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    let json = project(&["explain", &change, "--json"]);
    let view: Value = serde_json::from_str(&json).unwrap();
    assert_eq!(view["schema"], "arc-explain/2");
    let markdown = project(&["explain", &change]);
    let events = event_dir(&repo, &change);
    let at = fs::read_dir(&events)
        .unwrap()
        .map(|entry| {
            entry
                .unwrap()
                .path()
                .file_stem()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .max()
        .unwrap();
    let historical_json = project(&["explain", &change, "--at", &at, "--json"]);
    let historical_markdown = project(&["explain", &change, "--at", &at]);
    for entry in fs::read_dir(events).unwrap() {
        let path = entry.unwrap().path();
        let mut event: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert!(event.get("model_source").is_some());
        let object = event.as_object_mut().unwrap();
        object.remove("model_source");
        object.remove("model_observation");
        object.remove("model_disagreement");
        fs::write(path, serde_json::to_vec(&event).unwrap()).unwrap();
    }
    assert_eq!(project(&["explain", &change, "--json"]), json);
    assert_eq!(project(&["explain", &change]), markdown);
    assert_eq!(
        project(&["explain", &change, "--at", &at, "--json"]),
        historical_json
    );
    assert_eq!(
        project(&["explain", &change, "--at", &at]),
        historical_markdown
    );
}

#[test]
fn env_leaves_model_resolution_to_writes_after_shell_evaluation() {
    let repo = Repo::new();
    recording(
        &repo,
        &[
            prompt("u1", "2026-01-01T10:00:00Z"),
            assistant("a1", "2026-01-01T10:00:01Z", "high"),
        ],
    );
    let env = stdout(acting(&repo).env("ARC_MODEL", "stale-model").arg("env"));
    assert!(env.contains("# model: m#high\n# observed:"), "{env}");
    assert!(
        !env.lines()
            .any(|line| line.starts_with("export ") && line.contains("ARC_MODEL")),
        "{env}"
    );
    AssertCommand::new("sh")
        .args([
            "-c",
            "eval \"$1\"; test \"${ARC_MODEL+x}\" != x",
            "fixture",
            &env,
        ])
        .env("ARC_MODEL", "stale-model")
        .env("GIT_CONFIG_GLOBAL", repo.home.join(".gitconfig"))
        .env("XDG_CONFIG_HOME", repo.home.join(".config"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .assert()
        .success();
}

#[test]
fn snapshot_and_verification_share_one_invocations_model_observation() {
    for declaration in [None, Some("m#medium")] {
        let repo = Repo::new();
        let initial = [
            prompt("u1", "2026-01-01T10:00:00Z"),
            assistant("a1", "2026-01-01T10:00:01Z", "low"),
        ];
        let path = recording(&repo, &initial);
        let change = begin(&repo);
        let next = repo.home.join("next-recording.jsonl");
        let updated = [
            initial[0].clone(),
            assistant("a2", "2026-01-01T10:00:02Z", "high"),
        ];
        fs::write(
            &next,
            updated
                .iter()
                .map(|row| format!("{row}\n"))
                .collect::<String>(),
        )
        .unwrap();
        repo.declare_gates_locally(
            "[gates.switch]\ncommand = 'cat \"$MODEL_NEXT\" > \"$MODEL_PATH\"'\n",
        );
        let mut cmd = acting(&repo);
        cmd.env("MODEL_NEXT", &next)
            .env("MODEL_PATH", &path)
            .args(["snapshot", &change, "--verify", "--all"]);
        if let Some(model) = declaration {
            cmd.env("ARC_MODEL", model);
        }
        cmd.assert().success();
        let events: Vec<Value> = stdout(acting(&repo).args(["events", "--change", &change]))
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let snapshot = events
            .iter()
            .find(|event| event["event_type"] == "patchset-added")
            .unwrap();
        let verified = events
            .iter()
            .find(|event| event["event_type"] == "verification-recorded")
            .unwrap();
        assert_eq!(snapshot["model_observation"]["native_id"], "a1");
        assert_eq!(verified["model_observation"], snapshot["model_observation"]);
        assert_eq!(verified["model"], snapshot["model"]);
        if let Some(model) = declaration {
            assert_eq!(snapshot["model"], model);
            assert_eq!(
                verified["model_disagreement"],
                json!({"declared":model, "observed":"m#low"})
            );
        }
        acting(&repo)
            .args(["comment", &change, "--body", "next invocation"])
            .assert()
            .success();
        let events: Vec<Value> = stdout(acting(&repo).args(["events", "--change", &change]))
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(
            events.last().unwrap()["model_observation"]["native_id"],
            "a2"
        );
    }
}

#[test]
fn env_explains_headless_startup_evidence_and_resolves_a_recorded_model() {
    let repo = Repo::new();
    let absent = stdout(acting(&repo).arg("env"));
    assert!(
        absent.contains("unavailable: no recording for this session in the configured store"),
        "{absent}"
    );
    recording(&repo, &[prompt("u1", "2026-01-01T10:00:00Z")]);
    let pending = stdout(acting(&repo).arg("env"));
    assert!(
        pending.contains("unavailable: the recording names no model for this session after waiting up to 1 second for a model-bearing record"),
        "{pending}"
    );
    recording(
        &repo,
        &[
            prompt("u1", "2026-01-01T10:00:00Z"),
            assistant("a1", "2026-01-01T10:00:01Z", "medium"),
        ],
    );
    let ready = stdout(acting(&repo).arg("env"));
    assert!(ready.contains("# model: m#medium"), "{ready}");
    assert!(!ready.contains("unavailable:"), "{ready}");
}

#[test]
#[cfg(debug_assertions)]
fn writes_wait_for_the_acting_claude_recording_to_flush_its_model() {
    use std::io::Write;

    let repo = Repo::new();
    let path = recording(&repo, &[prompt("u1", "2026-01-01T10:00:00Z")]);
    let mut invocation = acting(&repo);
    invocation
        .args(["begin", "model-evidence"])
        .env("ARC_TEST_CLAUDE_MODEL_WAIT_TRACE", "1");
    let mut command = Command::new(invocation.get_program());
    command.args(invocation.get_args());
    command.current_dir(invocation.get_current_dir().unwrap());
    for (key, value) in invocation.get_envs() {
        match value {
            Some(value) => command.env(key, value),
            None => command.env_remove(key),
        };
    }
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = child.stderr.take().unwrap();
    let writer = thread::spawn(move || {
        let mut saw_model_less_lookup = false;
        let mut diagnostics = String::new();
        for line in BufReader::new(stderr).lines() {
            let line = line.unwrap();
            diagnostics.push_str(&line);
            diagnostics.push('\n');
            if line == "arc test: Claude model lookup has no model; retrying"
                && !saw_model_less_lookup
            {
                saw_model_less_lookup = true;
                let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
                writeln!(
                    file,
                    "{}",
                    assistant("a1", "2026-01-01T10:00:01Z", "medium")
                )
                .unwrap();
            }
        }
        (saw_model_less_lookup, diagnostics)
    });
    let status = wait_for_exit(&mut child);
    let output = child_stdout(&mut child);
    let (saw_model_less_lookup, diagnostics) = writer.join().unwrap();
    assert!(saw_model_less_lookup, "no model-less lookup: {diagnostics}");
    assert!(status.success(), "{status}: {diagnostics}");
    let change = opened_change_id(&output);
    let events: Vec<Value> = stdout(acting(&repo).args(["events", "--change", &change]))
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(events[0]["model"], "m#medium");
    assert_eq!(events[0]["model_source"], "resolved");
    assert_eq!(events[0]["model_observation"]["native_id"], "a1");
}

#[test]
fn writes_give_up_when_the_acting_claude_recording_has_no_model() {
    let repo = Repo::new();
    recording(&repo, &[prompt("u1", "2026-01-01T10:00:00Z")]);
    let started = Instant::now();
    let change = begin(&repo);
    assert!(started.elapsed() >= Duration::from_secs(1));
    let events: Vec<Value> = stdout(acting(&repo).args(["events", "--change", &change]))
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(events[0].get("model").is_none());
    assert!(events[0].get("model_source").is_none());
}

#[test]
fn sessionless_subject_declares_only_the_workers_model() {
    let repo = Repo::new();
    enable_identity_detection(&repo);
    recording(
        &repo,
        &[
            prompt("u1", "2026-01-01T10:00:00Z"),
            assistant("a1", "2026-01-01T10:00:01Z", "high"),
        ],
    );
    let change = begin(&repo);
    let subject = "agent:worker.7#high";
    for (detected, flag) in [(false, None), (true, None), (true, Some("other#low"))] {
        let mut cmd = acting(&repo);
        if detected {
            cmd.env_remove("ARC_HARNESS").env_remove("ARC_SESSION");
        } else {
            cmd.env("ARC_MODEL", "recorder#low");
        }
        if let Some(model) = flag {
            cmd.args(["--model", model]);
        }
        stdout(cmd.args([
            "comment",
            &change,
            "--body",
            "work",
            "--on-behalf-of",
            subject,
        ]));
        let events = stdout(acting(&repo).args(["events", "--change", &change]));
        let event: Value = serde_json::from_str(events.lines().last().unwrap()).unwrap();
        assert_eq!(event["model"], flag.unwrap_or("worker.7#high"), "{event}");
        assert_eq!(event["model_source"], "flag");
        assert_eq!(event["on_behalf_of"], subject);
        assert_eq!(event["actor"], "tester");
        assert_eq!(event["harness"], "claude");
        assert_eq!(event["session"], SESSION);
        assert_eq!(event["session_resolution"], "corroborated");
        assert_eq!(
            event["recorder_model"],
            if detected { "m#high" } else { "recorder#low" }
        );
        assert!(event.get("model_observation").is_none());
        assert!(event.get("model_disagreement").is_none());
    }
}

#[test]
fn journal_subject_declarations_respect_flag_session_and_label_boundaries() {
    let repo = Repo::new();
    for (subject, flag, expected, source) in [
        ("agent:worker.7", None, "worker.7", "flag"),
        ("agent:worker#high", None, "worker#high", "flag"),
        (
            "agent:worker.7#high",
            Some("other#low"),
            "other#low",
            "flag",
        ),
        ("agent:id_1-a", None, "", ""),
        ("agent:id_1-a (label)", None, "", ""),
        ("agent:worker.7:label", None, "recorder#low", "env"),
        (
            "agent:id_1-a:worker.7#high (reader)",
            None,
            "worker.7#high",
            "flag",
        ),
        ("agent:team lead", None, "recorder#low", "env"),
        ("", None, "recorder#low", "env"),
    ] {
        let mut cmd = repo.arc(&repo.root);
        cmd.env("ARC_MODEL", "recorder#low")
            .env("ARC_ON_BEHALF_OF", subject);
        if let Some(model) = flag {
            cmd.args(["--model", model]);
        }
        stdout(cmd.args(["journal", "log", "subject", "entry"]));
        let events = stdout(repo.arc(&repo.root).args(["journal", "events"]));
        let event: Value = serde_json::from_str(events.lines().last().unwrap()).unwrap();
        let present = |s: &str| (!s.is_empty()).then(|| json!(s));
        assert_eq!(event.get("model"), present(expected).as_ref(), "{event}");
        assert_eq!(event.get("model_source"), present(source).as_ref());
        assert_eq!(event.get("on_behalf_of"), present(subject).as_ref());
        assert_eq!(event["harness"], "test");
        assert_eq!(event["session"], "session-a");
    }
}

#[test]
fn sessionless_snapshot_keeps_worker_and_recorder_coordinates_distinct() {
    let repo = Repo::new();
    let change = begin(&repo);
    let tree = repo.home.join(".worktrees/repo-model-evidence");
    repo.commit(&tree, "work.txt", "work\n", "feat: work");
    stdout(repo.arc(&tree).env("ARC_MODEL", "recorder.2#low").args([
        "snapshot",
        &change,
        "--on-behalf-of",
        "agent:worker.7#high",
    ]));
    let events = stdout(repo.arc(&repo.root).args(["events", "--change", &change]));
    let event: Value = serde_json::from_str(events.lines().last().unwrap()).unwrap();
    assert_eq!(event["model"], "worker.7#high");
    assert_eq!(event["recorder_model"], "recorder.2#low");
    let shown = json_stdout(repo.arc(&repo.root).args(["show", &change, "--json"]));
    let attribution = &shown["model_attributions"][event["event_id"].as_str().unwrap()];
    assert_eq!(attribution["model"], "worker.7#high");
    assert_eq!(attribution["recorder_model"], "recorder.2#low");
    assert_eq!(shown["patchsets"][0]["model"], "recorder.2#low");
}
