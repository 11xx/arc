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

fn write_subagent_files(
    repo: &Repo,
    agent_id: &str,
    rows: &[Value],
    meta: Option<&Value>,
) -> (PathBuf, PathBuf) {
    let dir = repo
        .home
        .join(".claude/projects/-fixture")
        .join(SESSION)
        .join("subagents");
    fs::create_dir_all(&dir).unwrap();
    let transcript = dir.join(format!("agent-{agent_id}.jsonl"));
    fs::write(
        &transcript,
        rows.iter()
            .map(|row| format!("{row}\n"))
            .collect::<String>(),
    )
    .unwrap();
    let meta_path = dir.join(format!("agent-{agent_id}.meta.json"));
    if let Some(meta) = meta {
        fs::write(&meta_path, meta.to_string()).unwrap();
    }
    (transcript, meta_path)
}

fn agent_call_rows(call_id: &str, agent_id: &str, role: &str, status: &str) -> [Value; 2] {
    [
        json!({
            "type": "assistant",
            "sessionId": SESSION,
            "uuid": format!("{call_id}-call"),
            "timestamp": "2026-10-14T01:00:02Z",
            "perTurnEffort": "high",
            "message": {
                "role": "assistant",
                "model": "m",
                "content": [{
                    "type": "tool_use",
                    "id": call_id,
                    "name": "Agent",
                    "input": {"subagent_type": role, "run_in_background": status == "async_launched"}
                }]
            }
        }),
        json!({
            "type": "user",
            "sessionId": SESSION,
            "uuid": format!("{call_id}-result"),
            "timestamp": "2026-10-14T01:00:03Z",
            "toolUseResult": {
                "isAsync": status == "async_launched",
                "status": status,
                "agentId": agent_id,
                "agentType": role
            },
            "message": {
                "role": "user",
                "content": [{
                    "type": "tool_result",
                    "tool_use_id": call_id,
                    "content": "Agent response."
                }]
            }
        }),
    ]
}

fn task_notification_user(
    session: &str,
    task_id: &str,
    call_id: &str,
    status: &str,
    uuid: &str,
    at: &str,
) -> Value {
    let content = format!(
        "<task-notification>\n<task-id>{task_id}</task-id>\n<tool-use-id>{call_id}</tool-use-id>\n<status>{status}</status>\n<summary>Agent stopped</summary>\n</task-notification>"
    );
    json!({
        "type": "user",
        "sessionId": session,
        "uuid": uuid,
        "timestamp": at,
        "origin": {"kind": "task-notification", "producer": "session-task"},
        "message": {"role": "user", "content": content}
    })
}

fn task_notification_attachment(
    session: &str,
    task_id: &str,
    call_id: &str,
    status: &str,
    uuid: &str,
    at: &str,
) -> Value {
    let prompt = format!(
        "<task-notification>\n<task-id>{task_id}</task-id>\n<tool-use-id>{call_id}</tool-use-id>\n<status>{status}</status>\n<summary>Agent stopped</summary>\n</task-notification>"
    );
    json!({
        "type": "attachment",
        "sessionId": session,
        "uuid": uuid,
        "timestamp": at,
        "isSidechain": false,
        "attachment": {
            "type": "queued_command",
            "commandMode": "task-notification",
            "prompt": prompt,
            "timestamp": at
        }
    })
}

/// Claim `change` under the fixture Claude session so `arc rescue --transcript`
/// inspects its parent recording and subagent lineage.
fn claim_under_claude_session(repo: &Repo, change: &str) {
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "claimed-claude")
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", SESSION)
        .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
        .args(["claim", change, "--stage-budget", "launch=1s"])
        .assert()
        .success();
}

fn latest_change_event(repo: &Repo, change: &str, kind: &str) -> Value {
    let raw = stdout(
        repo.arc(&repo.root)
            .args(["events", "--change", change, "--type", kind]),
    );
    serde_json::from_str(raw.lines().last().unwrap()).unwrap()
}

fn latest_journal_event(repo: &Repo, topic: &str) -> Value {
    let raw = stdout(repo.arc(&repo.root).args(["journal", "events"]));
    raw.lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .rfind(|event| event["topic"] == topic)
        .unwrap()
}

fn assert_matrix_ambiguous(
    repo: &Repo,
    slug: &str,
    expected_child: &str,
    expected_evidence: &str,
    extra_env: &[(&str, &str)],
) {
    // 1. arc env
    let mut env_cmd = acting(repo);
    env_cmd.arg("env");
    for (k, v) in extra_env {
        env_cmd.env(k, v);
    }
    let env_out = stdout(&mut env_cmd);
    assert!(
        !env_out.contains("# model:"),
        "{slug}: env must withhold model:\n{env_out}"
    );
    assert!(env_out.contains("unset ARC_MODEL"), "{slug}: {env_out}");
    assert!(
        env_out.contains(expected_child),
        "{slug}: env must name child:\n{env_out}"
    );
    assert!(
        env_out.contains(expected_evidence),
        "{slug}: env must name missing stop evidence:\n{env_out}"
    );
    assert!(
        env_out.contains("declare explicitly with --model <model[#effort]> (or ARC_MODEL) and --actor <name> (recorded as declared, not observed)"),
        "{slug}: env must name explicit declaration route:\n{env_out}"
    );
    assert!(
        env_out.contains("# session corroborated:"),
        "{slug}: {env_out}"
    );

    // 2. Ledger write (arc begin)
    let mut begin_cmd = acting(repo);
    for (k, v) in extra_env {
        begin_cmd.env(k, v);
    }
    let begin_out = begin_cmd.args(["begin", slug]).output().unwrap();
    assert!(begin_out.status.success(), "{slug}: {begin_out:?}");
    let begin_stderr = String::from_utf8_lossy(&begin_out.stderr);
    assert_eq!(
        begin_stderr
            .matches("warning: model attribution withheld:")
            .count(),
        1,
        "{slug}: expected one withheld warning on stderr:\n{begin_stderr}"
    );
    assert!(
        begin_stderr.contains(expected_child),
        "{slug}: {begin_stderr}"
    );
    assert!(
        begin_stderr.contains(expected_evidence),
        "{slug}: {begin_stderr}"
    );
    assert!(
        begin_stderr.contains("--model <model[#effort]>"),
        "{slug}: {begin_stderr}"
    );
    let change = opened_change_id(&String::from_utf8_lossy(&begin_out.stdout));
    let ledger_event = latest_change_event(repo, &change, "change-opened");
    assert_eq!(
        ledger_event["session_resolution"], "corroborated",
        "{ledger_event}"
    );
    assert!(
        ledger_event.get("model").is_none(),
        "{slug}: {ledger_event}"
    );
    assert!(
        ledger_event.get("model_source").is_none(),
        "{slug}: {ledger_event}"
    );
    assert!(
        ledger_event.get("model_observation").is_none(),
        "{slug}: {ledger_event}"
    );

    // 3. Journal write (arc journal note)
    let body = repo.home.join(format!("{slug}-note.md"));
    fs::write(&body, format!("note for {slug}")).unwrap();
    let mut j_cmd = acting(repo);
    for (k, v) in extra_env {
        j_cmd.env(k, v);
    }
    let j_out = j_cmd
        .args([
            "journal",
            "note",
            slug,
            "--body-file",
            body.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(j_out.status.success(), "{slug}: {j_out:?}");
    let j_stderr = String::from_utf8_lossy(&j_out.stderr);
    assert_eq!(
        j_stderr
            .matches("warning: model attribution withheld:")
            .count(),
        1,
        "{slug}: journal write must warn once on stderr:\n{j_stderr}"
    );
    assert!(j_stderr.contains(expected_evidence), "{slug}: {j_stderr}");
    let journal_event = latest_journal_event(repo, slug);
    assert!(
        journal_event.get("model").is_none(),
        "{slug}: {journal_event}"
    );
    assert!(
        journal_event.get("model_source").is_none(),
        "{slug}: {journal_event}"
    );
    assert!(
        journal_event.get("model_observation").is_none(),
        "{slug}: {journal_event}"
    );

    // 4. arc rescue --transcript (text and JSON)
    claim_under_claude_session(repo, &change);
    let rescue_text = stdout(
        repo.arc(&repo.root)
            .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
            .args(["rescue", &change, "--transcript"]),
    );
    assert!(
        rescue_text.contains("Source: tapes"),
        "{slug}: {rescue_text}"
    );
    assert!(
        rescue_text.contains("- Subagents:")
            && rescue_text.contains(expected_child)
            && rescue_text.contains(expected_evidence)
            && rescue_text.contains("recorded as declared, not observed"),
        "{slug}: rescue text must report missing stop evidence:\n{rescue_text}"
    );
    let rescue_json: Value = serde_json::from_str(&stdout(
        repo.arc(&repo.root)
            .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
            .args(["rescue", &change, "--transcript", "--json"]),
    ))
    .unwrap();
    let diag = rescue_json["transcript"]["lineage_diagnostic"]
        .as_str()
        .expect("rescue JSON must carry lineage_diagnostic");
    assert!(diag.contains(expected_child), "{slug}: {diag}");
    assert!(diag.contains(expected_evidence), "{slug}: {diag}");
    assert!(
        rescue_json["transcript"]["count"].as_u64().unwrap() >= 1,
        "{slug}: parent transcript turns remain readable: {rescue_json}"
    );
}

fn assert_matrix_permitted(repo: &Repo, slug: &str) {
    // 1. arc env
    let env_out = stdout(acting(repo).arg("env"));
    assert!(env_out.contains("# model: m#high"), "{slug}: {env_out}");
    assert!(!env_out.contains("unavailable:"), "{slug}: {env_out}");

    // 2. Ledger write
    let begin_out = acting(repo).args(["begin", slug]).output().unwrap();
    assert!(begin_out.status.success(), "{slug}: {begin_out:?}");
    let begin_stderr = String::from_utf8_lossy(&begin_out.stderr);
    assert!(
        !begin_stderr.contains("model attribution withheld"),
        "{slug}: unexpected warning:\n{begin_stderr}"
    );
    let change = opened_change_id(&String::from_utf8_lossy(&begin_out.stdout));
    let ledger_event = latest_change_event(repo, &change, "change-opened");
    assert_eq!(ledger_event["model"], "m#high", "{slug}: {ledger_event}");
    assert_eq!(
        ledger_event["model_source"], "resolved",
        "{slug}: {ledger_event}"
    );
    assert_eq!(
        ledger_event["model_observation"]["observed"], "m#high",
        "{slug}: {ledger_event}"
    );

    // 3. Journal write
    let body = repo.home.join(format!("{slug}-note.md"));
    fs::write(&body, format!("note for {slug}")).unwrap();
    let j_out = acting(repo)
        .args([
            "journal",
            "note",
            slug,
            "--body-file",
            body.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(j_out.status.success(), "{slug}: {j_out:?}");
    let j_stderr = String::from_utf8_lossy(&j_out.stderr);
    assert!(
        !j_stderr.contains("model attribution withheld"),
        "{slug}: unexpected journal warning:\n{j_stderr}"
    );
    let journal_event = latest_journal_event(repo, slug);
    assert_eq!(journal_event["model"], "m#high", "{slug}: {journal_event}");
    assert_eq!(
        journal_event["model_source"], "resolved",
        "{slug}: {journal_event}"
    );
    assert_eq!(
        journal_event["model_observation"]["observed"], "m#high",
        "{slug}: {journal_event}"
    );

    // 4. arc rescue --transcript
    claim_under_claude_session(repo, &change);
    let rescue_text = stdout(
        repo.arc(&repo.root)
            .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
            .args(["rescue", &change, "--transcript"]),
    );
    assert!(
        !rescue_text.contains("- Subagents:"),
        "{slug}: {rescue_text}"
    );
    let rescue_json: Value = serde_json::from_str(&stdout(
        repo.arc(&repo.root)
            .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
            .args(["rescue", &change, "--transcript", "--json"]),
    ))
    .unwrap();
    assert!(
        rescue_json["transcript"]
            .get("lineage_diagnostic")
            .is_none(),
        "{slug}: {rescue_json}"
    );
}

#[test]
fn stopped_children_matrix_quiet_completed_killed_and_newer_parent() {
    // A. Quiet live child (including ARC_ROLE=lead) and later parent activity stay ambiguous.
    {
        let repo = Repo::new();
        let mut parent = vec![
            prompt("u1", "2026-10-14T01:00:00Z"),
            assistant("a1", "2026-10-14T01:00:01Z", "high"),
        ];
        parent.extend(agent_call_rows(
            "toolu_live_1",
            "alive1",
            "Explore",
            "async_launched",
        ));
        let parent_path = recording(&repo, &parent);
        let (child_path, meta_path) = write_subagent_files(
            &repo,
            "alive1",
            &[json!({
                "type": "assistant",
                "sessionId": SESSION,
                "agentId": "alive1",
                "uuid": "live-a1",
                "timestamp": "2026-10-14T01:00:04Z",
                "message": {"role": "assistant", "model": "child-model", "stop_reason": "tool_use", "content": "working"}
            })],
            Some(&json!({"agentType": "Explore", "toolUseId": "toolu_live_1"})),
        );
        let parent_before = fs::read(&parent_path).unwrap();
        let child_before = fs::read(&child_path).unwrap();
        let meta_before = fs::read(&meta_path).unwrap();

        assert_matrix_ambiguous(
            &repo,
            "quiet-live-lead",
            "agent alive1, role Explore",
            "missing stop evidence: no completion timestamp",
            &[("ARC_ROLE", "lead")],
        );

        // Newer parent activity after the unfinished child still stays ambiguous.
        parent.push(assistant("a2", "2026-10-14T06:00:00Z", "high"));
        recording(&repo, &parent);
        assert_matrix_ambiguous(
            &repo,
            "newer-parent-activity",
            "agent alive1, role Explore",
            "missing stop evidence: no completion timestamp",
            &[],
        );

        // Recordings are never rewritten by Arc.
        assert_eq!(fs::read(&child_path).unwrap(), child_before);
        assert_eq!(fs::read(&meta_path).unwrap(), meta_before);
        assert_ne!(parent_before.len(), 0);
    }

    // B. Verified completed child (parent result) permits parent attribution cleanly.
    {
        let repo = Repo::new();
        let mut parent = vec![
            prompt("u1", "2026-10-14T01:00:00Z"),
            assistant("a1", "2026-10-14T01:00:01Z", "high"),
        ];
        parent.extend(agent_call_rows(
            "toolu_done_1",
            "adone1",
            "Explore",
            "completed",
        ));
        recording(&repo, &parent);
        write_subagent_files(
            &repo,
            "adone1",
            &[json!({
                "type": "assistant",
                "sessionId": SESSION,
                "agentId": "adone1",
                "uuid": "done-a1",
                "timestamp": "2026-10-14T01:00:04Z",
                "message": {"role": "assistant", "model": "child-model", "content": "done"}
            })],
            Some(&json!({"agentType": "Explore", "toolUseId": "toolu_done_1"})),
        );
        assert_matrix_permitted(&repo, "verified-completed");
    }

    // C. Killed-task notification: mismatched child or mismatched parent stays ambiguous;
    //    exact matching killed notification (user or attachment) permits parent attribution.
    {
        let repo = Repo::new();
        let mut parent = vec![
            prompt("u1", "2026-10-14T01:00:00Z"),
            assistant("a1", "2026-10-14T01:00:01Z", "high"),
        ];
        parent.extend(agent_call_rows(
            "toolu_kill_1",
            "akill1",
            "Explore",
            "async_launched",
        ));
        parent.push(task_notification_user(
            SESSION,
            "aother",
            "toolu_other_call",
            "killed",
            "kill-mismatch",
            "2026-10-14T01:01:00Z",
        ));
        recording(&repo, &parent);
        // Also write a matching tool-use-id notification into a different parent session.
        let other_parent = "22222222-2222-3333-4444-555555555555";
        fs::write(
            repo.home
                .join(".claude/projects/-fixture")
                .join(format!("{other_parent}.jsonl")),
            format!(
                "{}\n",
                task_notification_user(
                    other_parent,
                    "akill1",
                    "toolu_kill_1",
                    "killed",
                    "kill-other-parent",
                    "2026-10-14T01:01:05Z",
                )
            ),
        )
        .unwrap();
        write_subagent_files(
            &repo,
            "akill1",
            &[json!({
                "type": "assistant",
                "sessionId": SESSION,
                "agentId": "akill1",
                "uuid": "kill-a1",
                "timestamp": "2026-10-14T01:00:04Z",
                "message": {"role": "assistant", "model": "child-model", "stop_reason": "tool_use", "content": "working"}
            })],
            Some(&json!({"agentType": "Explore", "toolUseId": "toolu_kill_1"})),
        );
        assert_matrix_ambiguous(
            &repo,
            "mismatched-killed",
            "agent akill1, role Explore",
            "missing stop evidence: no completion timestamp",
            &[],
        );

        // Matching killed notification on user record permits attribution.
        parent.push(task_notification_user(
            SESSION,
            "akill1",
            "toolu_kill_1",
            "killed",
            "kill-match-user",
            "2026-10-14T01:02:00Z",
        ));
        recording(&repo, &parent);
        assert_matrix_permitted(&repo, "matched-killed-user");

        // Matching killed notification on queued_command attachment record permits attribution.
        let mut parent_att = vec![
            prompt("u1", "2026-10-14T01:00:00Z"),
            assistant("a1", "2026-10-14T01:00:01Z", "high"),
        ];
        parent_att.extend(agent_call_rows(
            "toolu_kill_1",
            "akill1",
            "Explore",
            "async_launched",
        ));
        parent_att.push(task_notification_attachment(
            SESSION,
            "akill1",
            "toolu_kill_1",
            "killed",
            "kill-match-att",
            "2026-10-14T01:03:00Z",
        ));
        recording(&repo, &parent_att);
        assert_matrix_permitted(&repo, "matched-killed-attachment");
    }
}

#[test]
fn stopped_children_matrix_truncated_legacy_mirror_unreadable_and_explicit_declaration() {
    // D. Truncated / out-of-tail notification history (> 4 MiB parent recording) stays ambiguous.
    {
        let repo = Repo::new();
        let mut parent = vec![
            prompt("u1", "2026-10-14T01:00:00Z"),
            assistant("a1", "2026-10-14T01:00:01Z", "high"),
        ];
        parent.extend(agent_call_rows(
            "toolu_trunc_1",
            "atrunc1",
            "Explore",
            "async_launched",
        ));
        parent.push(task_notification_user(
            SESSION,
            "atrunc1",
            "toolu_trunc_1",
            "completed",
            "trunc-stop",
            "2026-10-14T01:01:00Z",
        ));
        parent.push(json!({
            "type": "progress",
            "sessionId": SESSION,
            "uuid": "big-pad",
            "timestamp": "2026-10-14T01:02:00Z",
            "padding": "x".repeat(5 * 1024 * 1024)
        }));
        parent.push(assistant("a2", "2026-10-14T01:03:00Z", "high"));
        recording(&repo, &parent);
        write_subagent_files(
            &repo,
            "atrunc1",
            &[json!({
                "type": "assistant",
                "sessionId": SESSION,
                "agentId": "atrunc1",
                "uuid": "trunc-a1",
                "timestamp": "2026-10-14T01:00:04Z",
                "message": {"role": "assistant", "model": "child-model", "stop_reason": "tool_use", "content": "working"}
            })],
            Some(&json!({"agentType": "Explore", "toolUseId": "toolu_trunc_1"})),
        );
        assert_matrix_ambiguous(
            &repo,
            "truncated-history",
            "agent atrunc1, role Explore",
            "parent notification history truncated outside the bounded read window",
            &[],
        );
    }

    // E. Legacy delegated-agents:run mirror (B105):
    //    - Attachment-ending WITH finished:true + usable timestamp permits parent attribution.
    //    - Attachment-ending WITH finished:true WITHOUT timestamp stays ambiguous.
    //    - Expired attachment-ending WITHOUT finished metadata stays ambiguous (even with ARC_ROLE=lead).
    {
        let repo = Repo::new();
        recording(
            &repo,
            &[
                prompt("u1", "2026-10-14T01:00:00Z"),
                assistant("a1", "2026-10-14T01:00:01Z", "high"),
                assistant("a2", "2026-10-14T06:30:00Z", "high"),
            ],
        );
        let brief = json!({
            "type": "user",
            "sessionId": SESSION,
            "agentId": "amirror1",
            "uuid": "mirror-brief",
            "timestamp": "2026-10-14T01:00:05Z",
            "isSidechain": true,
            "message": {"role": "user", "content": "Mirror delegated run"}
        });
        let att_with_ts = json!({
            "type": "attachment",
            "sessionId": SESSION,
            "agentId": "amirror1",
            "uuid": "mirror-att",
            "timestamp": "2026-10-14T01:05:00Z",
            "isSidechain": true,
            "attachment": {"type": "delegated_run_status", "status": "completed"}
        });
        let att_no_ts = json!({
            "type": "attachment",
            "sessionId": SESSION,
            "agentId": "amirror1",
            "uuid": "mirror-att-nots",
            "isSidechain": true,
            "attachment": {"type": "delegated_run_status", "status": "completed"}
        });

        // E1: finished:true + usable timestamp -> permitted.
        write_subagent_files(
            &repo,
            "amirror1",
            &[brief.clone(), att_with_ts.clone()],
            Some(&json!({
                "agentType": "delegated-agents:run",
                "pluginSteered": true,
                "requestNonInteractive": true,
                "finished": true
            })),
        );
        assert_matrix_permitted(&repo, "mirror-finished-ts");

        // E2: finished:true WITHOUT timestamp -> ambiguous.
        write_subagent_files(
            &repo,
            "amirror1",
            &[brief.clone(), att_no_ts],
            Some(&json!({
                "agentType": "delegated-agents:run",
                "pluginSteered": true,
                "requestNonInteractive": true,
                "finished": true
            })),
        );
        assert_matrix_ambiguous(
            &repo,
            "mirror-finished-no-ts",
            "agent amirror1, role delegated-agents:run",
            "legacy delegated-agents:run mirror has no recorded completion metadata or timestamped ending",
            &[],
        );

        // E3: expired stale attachment-ending WITHOUT finished metadata (even with ARC_ROLE=lead) -> ambiguous.
        let (child_path, meta_path) = write_subagent_files(
            &repo,
            "amirror1",
            &[brief, att_with_ts],
            Some(&json!({
                "agentType": "delegated-agents:run",
                "pluginSteered": true,
                "requestNonInteractive": true
            })),
        );
        let child_before = fs::read(&child_path).unwrap();
        let meta_before = fs::read(&meta_path).unwrap();
        assert_matrix_ambiguous(
            &repo,
            "mirror-expired-stale",
            "agent amirror1, role delegated-agents:run",
            "legacy delegated-agents:run mirror has no recorded completion metadata or timestamped ending",
            &[("ARC_ROLE", "lead")],
        );

        // F. Explicit declaration route under ambiguous legacy mirror:
        //    Preserved strictly as declared (flag / env), NEVER as observed (no model_observation)!
        let body = repo.home.join("explicit-route.md");
        fs::write(&body, "explicit declaration note").unwrap();

        // F1: --actor + --model (flag) on ledger write, journal write, and rescue --take.
        let declared_begin = acting(&repo)
            .args([
                "--actor",
                "Lead Operator",
                "--model",
                "m#high",
                "begin",
                "explicit-flag-declared",
            ])
            .output()
            .unwrap();
        assert!(declared_begin.status.success(), "{declared_begin:?}");
        let declared_stderr = String::from_utf8_lossy(&declared_begin.stderr);
        assert!(
            !declared_stderr.contains("model attribution withheld"),
            "explicit --model needs no withheld warning:\n{declared_stderr}"
        );
        let declared_change = opened_change_id(&String::from_utf8_lossy(&declared_begin.stdout));
        let declared_event = latest_change_event(&repo, &declared_change, "change-opened");
        assert_eq!(declared_event["actor"], "Lead Operator", "{declared_event}");
        assert_eq!(declared_event["actor_source"], "flag", "{declared_event}");
        assert_eq!(declared_event["model"], "m#high", "{declared_event}");
        assert_eq!(declared_event["model_source"], "flag", "{declared_event}");
        assert!(
            declared_event.get("model_observation").is_none(),
            "declared model must never be recorded as store observed: {declared_event}"
        );
        assert!(
            declared_event.get("model_disagreement").is_none(),
            "{declared_event}"
        );

        let declared_journal = acting(&repo)
            .env("ARC_ACTOR", "Lead Operator")
            .env("ARC_MODEL", "m#high")
            .args([
                "journal",
                "note",
                "explicit-env-declared",
                "--body-file",
                body.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert!(declared_journal.status.success(), "{declared_journal:?}");
        let je = latest_journal_event(&repo, "explicit-env-declared");
        assert_eq!(je["actor"], "Lead Operator", "{je}");
        assert_eq!(je["model"], "m#high", "{je}");
        assert_eq!(je["model_source"], "env", "{je}");
        assert!(
            je.get("model_observation").is_none(),
            "journal declaration must never be recorded as observed: {je}"
        );

        // F2: --actor alone (without --model) still withholds model and warns on stderr.
        let actor_only = acting(&repo)
            .args([
                "--actor",
                "Lead Operator",
                "comment",
                &declared_change,
                "--body",
                "actor only without model",
            ])
            .output()
            .unwrap();
        assert!(actor_only.status.success(), "{actor_only:?}");
        let actor_only_stderr = String::from_utf8_lossy(&actor_only.stderr);
        assert!(
            actor_only_stderr.contains("warning: model attribution withheld:")
                && actor_only_stderr.contains("agent amirror1, role delegated-agents:run"),
            "{actor_only_stderr}"
        );
        let comment_event = latest_change_event(&repo, &declared_change, "comment-added");
        assert_eq!(comment_event["actor"], "Lead Operator", "{comment_event}");
        assert!(comment_event.get("model").is_none(), "{comment_event}");
        assert!(
            comment_event.get("model_source").is_none(),
            "{comment_event}"
        );

        // F3: arc rescue --take under ambiguous session withholds model and warns, while
        //     --model records strictly as flag without observation.
        repo.arc(&repo.root)
            .env("ARC_ACTOR", "stale-worker")
            .env("ARC_HARNESS", "dead-harness")
            .env("ARC_SESSION", "dead-session")
            .args(["claim", &declared_change, "--stage-budget", "launch=1s"])
            .assert()
            .success();
        age_event(&repo, &declared_change, "claim-set", 5);
        let rescue_take = acting(&repo)
            .args(["rescue", &declared_change, "--take"])
            .output()
            .unwrap();
        assert!(rescue_take.status.success(), "{rescue_take:?}");
        let take_stderr = String::from_utf8_lossy(&rescue_take.stderr);
        assert_eq!(
            take_stderr
                .matches("warning: model attribution withheld:")
                .count(),
            1,
            "rescue --take writes both claim-set and auto-log but warns once:\n{take_stderr}"
        );
        let take_event = latest_change_event(&repo, &declared_change, "claim-set");
        assert!(take_event.get("model").is_none(), "{take_event}");
        assert!(
            take_event.get("model_observation").is_none(),
            "{take_event}"
        );

        // Child recordings stay byte-identical throughout.
        assert_eq!(fs::read(&child_path).unwrap(), child_before);
        assert_eq!(fs::read(&meta_path).unwrap(), meta_before);
    }

    // G. Unreadable lineage (unreadable subagents directory & corrupt child metadata):
    //    env, rescue --transcript, ledger write, and journal write stay unresolved/ambiguous.
    {
        use std::os::unix::fs::PermissionsExt;
        let repo = Repo::new();
        let parent_path = recording(
            &repo,
            &[
                prompt("u1", "2026-10-14T01:00:00Z"),
                assistant("a1", "2026-10-14T01:00:01Z", "high"),
            ],
        );
        let (child_path, meta_path) = write_subagent_files(
            &repo,
            "abadmeta",
            &[json!({
                "type": "assistant",
                "sessionId": SESSION,
                "agentId": "abadmeta",
                "uuid": "bm-1",
                "timestamp": "2026-10-14T01:00:05Z",
                "message": {"role": "assistant", "model": "child-model", "stop_reason": "end_turn", "content": "done"}
            })],
            None,
        );
        fs::write(&meta_path, "{corrupt json").unwrap();
        assert_matrix_ambiguous(
            &repo,
            "corrupt-child-meta",
            "agent abadmeta",
            "child metadata unreadable",
            &[],
        );

        // Now make the subagents directory unreadable to test full unreadable lineage across all surfaces.
        let subagents_dir = parent_path.with_extension("").join("subagents");
        let uid = Command::new("id").arg("-u").output().unwrap();
        if String::from_utf8_lossy(&uid.stdout).trim() != "0" {
            let change_for_rescue = opened_change_id(&stdout(
                repo.arc(&repo.root)
                    .args(["begin", "unreadable-rescue-target"]),
            ));
            claim_under_claude_session(&repo, &change_for_rescue);

            fs::set_permissions(&subagents_dir, fs::Permissions::from_mode(0o000)).unwrap();
            let env_out = acting(&repo).arg("env").output().unwrap();
            let begin_out = acting(&repo)
                .args(["begin", "unreadable-lineage-matrix"])
                .output()
                .unwrap();
            let rescue_json_out = repo
                .arc(&repo.root)
                .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
                .args(["rescue", &change_for_rescue, "--transcript", "--json"])
                .output()
                .unwrap();
            let rescue_text_out = repo
                .arc(&repo.root)
                .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
                .args(["rescue", &change_for_rescue, "--transcript"])
                .output()
                .unwrap();
            fs::set_permissions(&subagents_dir, fs::Permissions::from_mode(0o700)).unwrap();

            assert!(env_out.status.success(), "{env_out:?}");
            let env_stdout = String::from_utf8_lossy(&env_out.stdout);
            assert!(!env_stdout.contains("# model:"), "{env_stdout}");
            assert!(
                env_stdout.contains("cannot read the recording's subagent lineage:"),
                "{env_stdout}"
            );

            assert!(begin_out.status.success(), "{begin_out:?}");
            let begin_stderr = String::from_utf8_lossy(&begin_out.stderr);
            assert!(
                begin_stderr.contains("warning: model attribution withheld:")
                    && begin_stderr.contains("cannot read the recording's subagent lineage:")
                    && begin_stderr.contains("--model <model[#effort]>"),
                "{begin_stderr}"
            );
            let change = opened_change_id(&String::from_utf8_lossy(&begin_out.stdout));
            let event = latest_change_event(&repo, &change, "change-opened");
            assert_eq!(event["session_resolution"], "unresolved", "{event}");
            assert!(event.get("model").is_none(), "{event}");

            assert!(rescue_json_out.status.success(), "{rescue_json_out:?}");
            let rj: Value = serde_json::from_slice(&rescue_json_out.stdout).unwrap();
            let diag = rj["transcript"]["lineage_diagnostic"]
                .as_str()
                .expect("unreadable lineage must appear in rescue JSON");
            assert!(
                diag.contains("cannot read the recording's subagent lineage:"),
                "{diag}"
            );
            let rt = String::from_utf8_lossy(&rescue_text_out.stdout);
            assert!(
                rt.contains("- Subagents: cannot read the recording's subagent lineage:"),
                "{rt}"
            );
        }
        assert!(child_path.is_file());
    }
}

#[test]
fn corroborated_missing_model_records_unavailable_cause_warns_once_and_recovers_on_next_write() {
    let repo = Repo::new();
    // Enable journal auto-log so `arc begin` appends both a ledger event and a
    // journal event in one invocation, verifying the stderr warning fires once.
    fs::write(
        repo.home.join(".local/ai/arc/config.toml"),
        "[journal]\nauto_log = true\n",
    )
    .unwrap();
    recording(&repo, &[prompt("u1", "2026-01-01T10:00:00Z")]);

    let opened = acting(&repo)
        .args(["begin", "missing-model-cause"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&opened.stderr);
    assert!(opened.status.success(), "{stderr}");
    assert_eq!(
        stderr
            .matches("warning: model unavailable (not-recorded-after-wait):")
            .count(),
        1,
        "one multi-event invocation should warn once: {stderr}"
    );
    let change = opened_change_id(&String::from_utf8_lossy(&opened.stdout));

    let events: Vec<Value> = stdout(acting(&repo).args(["events", "--change", &change]))
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let first = &events[0];
    assert_eq!(first["session_resolution"], "corroborated", "{first}");
    assert!(first.get("session_resolution_reason").is_none(), "{first}");
    assert!(first.get("model").is_none(), "{first}");
    assert!(first.get("model_source").is_none(), "{first}");
    assert_eq!(
        first["model_unavailable"]["kind"], "not-recorded-after-wait",
        "{first}"
    );
    assert_eq!(first["model_unavailable"]["source"], "recording", "{first}");
    assert_eq!(first["model_unavailable"]["harness"], "claude", "{first}");
    assert!(
        first["model_unavailable"]["reason"]
            .as_str()
            .unwrap()
            .contains("after waiting up to 1 second"),
        "{first}"
    );

    let shown = json_stdout(acting(&repo).args(["show", &change, "--json"]));
    assert_eq!(
        shown["model_attributions"][first["event_id"].as_str().unwrap()]["model_unavailable"],
        first["model_unavailable"]
    );
    let logged = stdout(acting(&repo).args(["log", &change]));
    assert!(
        logged.contains("model unavailable (not-recorded-after-wait):"),
        "{logged}"
    );

    // Journal note & evidence writes retain the same typed cause and warn once.
    let body = repo.home.join("missing-body.md");
    fs::write(&body, "# Note without model\n\nBody.\n").unwrap();
    let note_out = acting(&repo)
        .args([
            "journal",
            "note",
            "missing-note",
            "--body-file",
            body.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    let note_stderr = String::from_utf8_lossy(&note_out.stderr);
    assert!(note_out.status.success(), "{note_stderr}");
    assert_eq!(
        note_stderr
            .matches("warning: model unavailable (not-recorded-after-wait):")
            .count(),
        1,
        "{note_stderr}"
    );
    let note_path = String::from_utf8_lossy(&note_out.stdout).trim().to_string();
    let note_file = Path::new(&note_path)
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    let journal_events: Vec<Value> = stdout(acting(&repo).args(["journal", "events"]))
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let note_event = journal_events
        .iter()
        .find(|ev| ev["topic"] == "missing-note")
        .unwrap();
    assert!(note_event.get("model").is_none(), "{note_event}");
    assert_eq!(
        note_event["model_unavailable"], first["model_unavailable"],
        "{note_event}"
    );
    let shown_note = json_stdout(acting(&repo).args(["journal", "show", &note_file, "--json"]));
    assert_eq!(shown_note["recorded_by"]["model_recorded"], false);
    assert_eq!(
        shown_note["recorded_by"]["model_unavailable"],
        first["model_unavailable"]
    );

    // As soon as the recording flushes a model, the very next ledger and
    // journal writes record the model cleanly with no stale unavailable cause.
    recording(
        &repo,
        &[
            prompt("u1", "2026-01-01T10:00:00Z"),
            assistant("a1", "2026-01-01T10:00:01Z", "medium"),
        ],
    );
    let next_ledger = acting(&repo)
        .args(["comment", &change, "--body", "model now flushed"])
        .output()
        .unwrap();
    assert!(next_ledger.status.success(), "{next_ledger:?}");
    assert!(
        String::from_utf8_lossy(&next_ledger.stderr)
            .trim()
            .is_empty(),
        "successful lookup should not warn: {:?}",
        String::from_utf8_lossy(&next_ledger.stderr)
    );
    let events: Vec<Value> = stdout(acting(&repo).args(["events", "--change", &change]))
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let second = events.last().unwrap();
    assert_eq!(second["model"], "m#medium", "{second}");
    assert_eq!(second["model_source"], "resolved", "{second}");
    assert!(second.get("model_unavailable").is_none(), "{second}");

    let next_journal = acting(&repo)
        .args(["journal", "log", "recovered", "model flushed"])
        .output()
        .unwrap();
    assert!(next_journal.status.success(), "{next_journal:?}");
    assert!(
        String::from_utf8_lossy(&next_journal.stderr)
            .trim()
            .is_empty(),
        "{:?}",
        String::from_utf8_lossy(&next_journal.stderr)
    );
    let journal_events: Vec<Value> = stdout(acting(&repo).args(["journal", "events"]))
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let recovered = journal_events
        .iter()
        .find(|ev| ev["topic"] == "recovered")
        .unwrap();
    assert_eq!(recovered["model"], "m#medium", "{recovered}");
    assert_eq!(recovered["model_source"], "resolved", "{recovered}");
    assert!(recovered.get("model_unavailable").is_none(), "{recovered}");

    // Reattributing a model onto the earlier unavailable journal event clears
    // its stale `model_unavailable` provenance.
    acting(&repo)
        .args([
            "journal",
            "reattribute",
            &note_file,
            "--set-model",
            "m#medium",
        ])
        .assert()
        .success();
    let repaired: Vec<Value> = stdout(acting(&repo).args(["journal", "events"]))
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let repaired_note = repaired
        .iter()
        .find(|ev| ev["topic"] == "missing-note")
        .unwrap();
    assert_eq!(repaired_note["model"], "m#medium", "{repaired_note}");
    assert_eq!(repaired_note["model_source"], "flag", "{repaired_note}");
    assert!(
        repaired_note.get("model_unavailable").is_none(),
        "{repaired_note}"
    );
}

#[test]
fn unreadable_source_records_bounded_unavailable_cause_and_keeps_json_stdout_clean() {
    use std::os::unix::fs::PermissionsExt;

    let repo = Repo::new();
    let codex_session = "019f0000-0000-7000-8000-000000000002";
    let non_ascii_home = repo
        .home
        .join("日本語-café-🦀")
        .join("セッション記録-".repeat(10))
        .join("保管庫-é-🚀".repeat(8));
    let day = non_ascii_home.join("sessions/2026/07/20");
    fs::create_dir_all(&day).unwrap();
    let path = day.join(format!("rollout-2026-07-20T00-00-00-{codex_session}.jsonl"));
    fs::write(
        &path,
        format!(
            "{}\n{}\n",
            json!({"type":"session_meta","payload":{"id":codex_session}}),
            json!({"type":"turn_context","payload":{"model":"gpt-fixture","effort":"high"}}),
        ),
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();

    // Ledger write + stale claim setup for a JSON-emitting write (`rescue --take --json`).
    let begin_out = repo
        .arc(&repo.root)
        .env("ARC_HARNESS", "codex")
        .env("ARC_SESSION", codex_session)
        .env("CODEX_HOME", &non_ascii_home)
        .args(["begin", "unreadable-write"])
        .output()
        .unwrap();
    let begin_stderr = String::from_utf8_lossy(&begin_out.stderr);
    assert!(begin_out.status.success(), "{begin_stderr}");
    assert_eq!(
        begin_stderr
            .matches("warning: model unavailable (lookup-unresolved):")
            .count(),
        1,
        "{begin_stderr}"
    );
    assert!(
        begin_stderr.contains("lookup coverage: incomplete stores: codex"),
        "{begin_stderr}"
    );
    let change = opened_change_id(&String::from_utf8_lossy(&begin_out.stdout));
    let events: Vec<Value> = stdout(repo.arc(&repo.root).args(["events", "--change", &change]))
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let opened = &events[0];
    assert_eq!(opened["session_resolution"], "unresolved", "{opened}");
    assert_eq!(
        opened["model_unavailable"]["kind"], "lookup-unresolved",
        "{opened}"
    );
    assert_eq!(
        opened["model_unavailable"]["source"], "session-store",
        "{opened}"
    );
    assert_eq!(opened["model_unavailable"]["harness"], "codex", "{opened}");
    assert_eq!(
        opened["model_unavailable"]["lookup_coverage"], "incomplete stores: codex",
        "{opened}"
    );
    let reason = opened["model_unavailable"]["reason"].as_str().unwrap();
    assert_eq!(reason.chars().count(), 240, "{reason}");
    assert!(reason.contains('…'), "{reason}");
    assert!(!reason.contains('\n'), "{reason}");
    assert_eq!(opened["session_resolution_reason"], reason, "{opened}");

    // Journal write carries the same bounded cause and lookup coverage.
    let journal_out = repo
        .arc(&repo.root)
        .env("ARC_HARNESS", "codex")
        .env("ARC_SESSION", codex_session)
        .env("CODEX_HOME", &non_ascii_home)
        .args(["journal", "log", "unreadable-journal", "entry"])
        .output()
        .unwrap();
    assert!(journal_out.status.success(), "{journal_out:?}");
    let journal_stderr = String::from_utf8_lossy(&journal_out.stderr);
    assert_eq!(
        journal_stderr
            .matches("warning: model unavailable (lookup-unresolved):")
            .count(),
        1,
        "{journal_stderr}"
    );
    let journal_events: Vec<Value> = stdout(repo.arc(&repo.root).args(["journal", "events"]))
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let j_event = journal_events
        .iter()
        .find(|ev| ev["topic"] == "unreadable-journal")
        .unwrap();
    assert_eq!(j_event["model_unavailable"], opened["model_unavailable"]);

    // A write command with `--json` stdout keeps stdout 100% clean JSON while
    // explaining the unavailable model once on stderr.
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "stale-owner")
        .env("ARC_HARNESS", "dead-harness")
        .env("ARC_SESSION", "dead-session")
        .args(["claim", &change, "--stage-budget", "launch=1s"])
        .assert()
        .success();
    age_event(&repo, &change, "claim-set", 5);
    let rescue_out = repo
        .arc(&repo.root)
        .env("ARC_HARNESS", "codex")
        .env("ARC_SESSION", codex_session)
        .env("CODEX_HOME", &non_ascii_home)
        .args(["rescue", &change, "--take", "--json"])
        .output()
        .unwrap();
    let rescue_stderr = String::from_utf8_lossy(&rescue_out.stderr);
    assert!(rescue_out.status.success(), "{rescue_stderr}");
    assert_eq!(
        rescue_stderr
            .matches("warning: model unavailable (lookup-unresolved):")
            .count(),
        1,
        "{rescue_stderr}"
    );
    let parsed: Value = serde_json::from_slice(&rescue_out.stdout)
        .expect("JSON stdout must remain uncontaminated by stderr warnings");
    assert_eq!(parsed["schema"], "arc-rescue/5");
    assert_eq!(parsed["change_id"], change);

    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
}

#[test]
fn unfinished_claude_subagent_records_typed_unavailable_cause_on_writes() {
    let repo = Repo::new();
    let path = recording(
        &repo,
        &[
            prompt("u1", "2026-01-01T10:00:00Z"),
            assistant("a1", "2026-01-01T10:00:01Z", "high"),
        ],
    );
    let subagents = path.with_extension("").join("subagents");
    fs::create_dir_all(&subagents).unwrap();
    fs::write(
        subagents.join("agent-child-1.meta.json"),
        json!({"agentType":"Explore","description":"Active child."}).to_string(),
    )
    .unwrap();
    fs::write(
        subagents.join("agent-child-1.jsonl"),
        format!(
            "{}\n",
            json!({"type":"user","uuid":"cu1","timestamp":"2026-01-01T10:00:02Z","message":{"role":"user","content":"work"}})
        ),
    )
    .unwrap();

    let begin_out = acting(&repo)
        .args(["begin", "ambiguous-child-write"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&begin_out.stderr);
    assert!(begin_out.status.success(), "{stderr}");
    assert_eq!(
        stderr
            .matches("warning: model unavailable (subagent-activity):")
            .count(),
        1,
        "{stderr}"
    );
    assert!(stderr.contains("agent child-1, role Explore"), "{stderr}");
    let change = opened_change_id(&String::from_utf8_lossy(&begin_out.stdout));
    let events: Vec<Value> = stdout(acting(&repo).args(["events", "--change", &change]))
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(events[0]["session_resolution"], "corroborated");
    assert!(events[0].get("model").is_none());
    assert_eq!(
        events[0]["model_unavailable"]["kind"], "subagent-activity",
        "{}",
        events[0]
    );
    assert_eq!(events[0]["model_unavailable"]["source"], "recording");
    assert_eq!(events[0]["model_unavailable"]["harness"], "claude");
    assert!(events[0]["model_unavailable"]["reason"]
        .as_str()
        .unwrap()
        .contains("agent child-1, role Explore"));

    let j_out = acting(&repo)
        .args(["journal", "log", "child-active", "during subagent"])
        .output()
        .unwrap();
    assert!(j_out.status.success(), "{j_out:?}");
    let j_stderr = String::from_utf8_lossy(&j_out.stderr);
    assert_eq!(
        j_stderr
            .matches("warning: model unavailable (subagent-activity):")
            .count(),
        1,
        "{j_stderr}"
    );
    let journal_events: Vec<Value> = stdout(acting(&repo).args(["journal", "events"]))
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let j_event = journal_events
        .iter()
        .find(|ev| ev["topic"] == "child-active")
        .unwrap();
    assert_eq!(j_event["model_unavailable"], events[0]["model_unavailable"]);
}

#[test]
fn represented_subject_model_unavailability_stays_separate_from_recorder_corroboration() {
    let repo = Repo::new();
    let codex_session = "019f0000-0000-7000-8000-000000000002";
    codex_recording(&repo, codex_session, "gpt-fixture");
    let subject = "claude:22222222-2222-3333-4444-555555555555";

    let out = repo
        .arc(&repo.root)
        .env("ARC_HARNESS", "codex")
        .env("ARC_SESSION", codex_session)
        .env("CODEX_HOME", repo.home.join("codex-state"))
        .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
        .args([
            "begin",
            "delegated-missing-subject",
            "--on-behalf-of",
            subject,
        ])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert_eq!(
        stderr
            .matches(&format!(
                "warning: model unavailable for {subject} (no-recording):"
            ))
            .count(),
        1,
        "{stderr}"
    );
    let change = opened_change_id(&String::from_utf8_lossy(&out.stdout));
    let events: Vec<Value> = stdout(repo.arc(&repo.root).args(["events", "--change", &change]))
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let ev = &events[0];
    // Recorder corroboration, recording actor, represented subject, and model
    // unavailability remain strictly separate facts.
    assert_eq!(ev["actor"], "tester", "{ev}");
    assert_eq!(ev["harness"], "codex", "{ev}");
    assert_eq!(ev["session"], codex_session, "{ev}");
    assert_eq!(ev["session_resolution"], "corroborated", "{ev}");
    assert!(ev.get("session_resolution_reason").is_none(), "{ev}");
    assert_eq!(ev["on_behalf_of"], subject, "{ev}");
    assert!(ev.get("model").is_none(), "{ev}");
    assert_eq!(ev["model_unavailable"]["kind"], "no-recording", "{ev}");
    assert_eq!(ev["model_unavailable"]["source"], "session-store", "{ev}");
    assert_eq!(ev["model_unavailable"]["harness"], "claude", "{ev}");
}

#[test]
fn unreadable_live_pi_env_records_typed_unavailable_cause_on_writes() {
    use std::os::unix::ffi::OsStrExt;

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
    let unreadable = std::ffi::OsStr::from_bytes(b"secret-live-\xff-value");

    let out = repo
        .arc(&repo.root)
        .env("ARC_HARNESS", "pi")
        .env("ARC_SESSION", session)
        .env("PI_SESSION_ID", session)
        .env("PI_MODEL", unreadable)
        .env("PI_CODING_AGENT_SESSION_DIR", &sessions)
        .args(["begin", "pi-unreadable-live"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert_eq!(
        stderr
            .matches("warning: model unavailable (live-env-unreadable):")
            .count(),
        1,
        "{stderr}"
    );
    assert!(stderr.contains("PI_MODEL is not valid Unicode"), "{stderr}");
    assert!(!stderr.contains("secret-live"), "{stderr}");

    let change = opened_change_id(&String::from_utf8_lossy(&out.stdout));
    let events: Vec<Value> = stdout(repo.arc(&repo.root).args(["events", "--change", &change]))
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let ev = &events[0];
    assert_eq!(ev["session_resolution"], "corroborated", "{ev}");
    assert!(ev.get("model").is_none(), "{ev}");
    assert_eq!(ev["model_unavailable"]["kind"], "live-env-unreadable");
    assert_eq!(ev["model_unavailable"]["source"], "live-env");
    assert_eq!(ev["model_unavailable"]["harness"], "pi");
    let reason = ev["model_unavailable"]["reason"].as_str().unwrap();
    assert!(reason.contains("PI_MODEL is not valid Unicode"), "{reason}");
    assert!(!reason.contains("secret-live"), "{reason}");
}

#[test]
fn model_unavailable_round_trips_and_historical_events_without_it_replay_cleanly() {
    let alpha = Repo::new();
    let beta = Repo::new();
    super::journal_exchange::pair(&alpha, &beta, "alpha", "beta");

    recording(&alpha, &[prompt("u1", "2026-01-01T10:00:00Z")]);
    let change = begin(&alpha);
    let body = alpha.home.join("roundtrip.md");
    fs::write(&body, "# Round-trip unavailable\n\nBody.\n").unwrap();
    let note_path = stdout(acting(&alpha).args([
        "journal",
        "note",
        "roundtrip-unavailable",
        "--body-file",
        body.to_str().unwrap(),
    ]));
    let note_file = Path::new(note_path.trim())
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    // 1. Ledger export/import preserves `model_unavailable`.
    let ledger_bundle = alpha.home.join("change-bundle.json");
    stdout(acting(&alpha).args([
        "export",
        &change,
        "--output",
        ledger_bundle.to_str().unwrap(),
    ]));
    let ledger_recipient = Repo::new();
    ledger_recipient
        .arc(&ledger_recipient.root)
        .args(["import", ledger_bundle.to_str().unwrap()])
        .assert()
        .success();
    let imported_events: Vec<Value> = stdout(
        ledger_recipient
            .arc(&ledger_recipient.root)
            .args(["events", "--change", &change]),
    )
    .lines()
    .map(|line| serde_json::from_str(line).unwrap())
    .collect();
    assert_eq!(
        imported_events[0]["model_unavailable"]["kind"],
        "not-recorded-after-wait"
    );
    assert_eq!(
        imported_events[0]["model_unavailable"]["source"],
        "recording"
    );

    // 2. Historical ledger event without `model_unavailable` imports & re-exports
    // cleanly without inventing the field.
    let legacy_recipient = Repo::new();
    let mut legacy_bundle: Value =
        serde_json::from_slice(&fs::read(&ledger_bundle).unwrap()).unwrap();
    for event in legacy_bundle["events"].as_array_mut().unwrap() {
        event.as_object_mut().unwrap().remove("model_unavailable");
    }
    let checksum = {
        use sha2::{Digest, Sha256};
        let mut digest = Sha256::new();
        for event in legacy_bundle["events"].as_array().unwrap() {
            digest.update(serde_json::to_vec(event).unwrap());
            digest.update(b"\n");
        }
        hex::encode(digest.finalize())
    };
    legacy_bundle["events_sha256"] = json!(checksum);
    let legacy_path = alpha.home.join("legacy-no-unavailable.json");
    fs::write(&legacy_path, serde_json::to_vec(&legacy_bundle).unwrap()).unwrap();
    legacy_recipient
        .arc(&legacy_recipient.root)
        .args(["import", legacy_path.to_str().unwrap()])
        .assert()
        .success();
    let reexported = json_stdout(
        legacy_recipient
            .arc(&legacy_recipient.root)
            .args(["export", &change, "--output", "-"]),
    );
    assert!(reexported["events"][0].get("model_unavailable").is_none());
    let legacy_show = json_stdout(
        legacy_recipient
            .arc(&legacy_recipient.root)
            .args(["show", &change, "--json"]),
    );
    assert_eq!(legacy_show["model_attributions"], json!({}));

    // 3. Journal export/import preserves `model_unavailable` losslessly.
    let j_bundle = alpha.home.join("journal-bundle.json");
    stdout(acting(&alpha).args([
        "journal",
        "export",
        &note_file,
        "--output",
        j_bundle.to_str().unwrap(),
    ]));
    beta.arc(&beta.root)
        .args(["journal", "import", j_bundle.to_str().unwrap()])
        .assert()
        .success();
    let beta_shown = json_stdout(
        beta.arc(&beta.root)
            .args(["journal", "show", &note_file, "--json"]),
    );
    assert_eq!(
        beta_shown["recorded_by"]["model_unavailable"]["kind"],
        "not-recorded-after-wait"
    );

    // 4. Replica export/import preserves `model_unavailable`.
    let gamma = Repo::new();
    recording(&gamma, &[prompt("u1", "2026-01-01T10:00:00Z")]);
    let replica_out = acting(&gamma)
        .args(["replica", "init", "gamma"])
        .output()
        .unwrap();
    assert!(replica_out.status.success(), "{replica_out:?}");
    let replica_bundle = json_stdout(acting(&gamma).args(["replica", "export", "--output", "-"]));
    assert_eq!(
        replica_bundle["events"][0]["model_unavailable"]["kind"],
        "not-recorded-after-wait"
    );
}
