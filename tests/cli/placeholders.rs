//! A fresh write never records a placeholder or a session id where a model
//! coordinate or an identity belongs. Each write site refuses before anything
//! is written, under `--dry-run` too, and names the remedy; historical
//! records stay readable as they are.

use crate::common::*;

const UUID: &str = "019f0000-0000-7000-8000-00000000000a";

fn open(repo: &Repo, slug: &str) -> (String, PathBuf) {
    let out = stdout(repo.arc(&repo.root).args(["begin", slug]));
    (
        opened_change_id(&out),
        repo.home.join(".worktrees").join(format!("repo-{slug}")),
    )
}

fn journal_dir(repo: &Repo) -> PathBuf {
    PathBuf::from(stdout(repo.arc(&repo.root).args(["journal", "dir"])).trim())
}

fn journal_events(repo: &Repo) -> Vec<u8> {
    fs::read(journal_dir(repo).join("events.jsonl")).unwrap_or_default()
}

fn journal_files(repo: &Repo) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(journal_dir(repo))
        .map(|entries| {
            entries
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .filter(|name| name.ends_with(".md"))
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

fn refused(cmd: &mut AssertCommand) -> String {
    let output = cmd.output().unwrap();
    assert!(
        !output.status.success(),
        "{:?} succeeded\nstdout:\n{}",
        cmd.get_args().collect::<Vec<_>>(),
        String::from_utf8_lossy(&output.stdout)
    );
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Claim: declared actors and represented subjects need a nonempty session.
/// Rejects writing a harness-only identity supplied by a flag or environment.
#[test]
fn empty_session_actors_refuse_declared_identity_before_writes() {
    let repo = Repo::new();
    let (change, _) = open(&repo, "empty-identity");
    let before = event_count(&repo, &change);
    let journal_before = journal_events(&repo);
    for (variable, flag) in [
        ("ARC_ACTOR", "--actor"),
        ("ARC_ON_BEHALF_OF", "--on-behalf-of"),
    ] {
        for value in ["codex:", "claude:   "] {
            for from_env in [false, true] {
                for journal in [false, true] {
                    let mut command = repo.arc(&repo.root);
                    if from_env {
                        command.env(variable, value);
                    } else {
                        command.args([flag, value]);
                    }
                    if journal {
                        command.args(["journal", "log", "empty-identity", "unrecorded"]);
                    } else {
                        command.args(["roles", &change, "--planned-by", "lead:planner"]);
                    }
                    let stderr = refused(&mut command);
                    assert!(stderr.contains(value.trim()), "{stderr}");
                    assert!(stderr.contains("nonempty"), "{stderr}");
                    assert_eq!(event_count(&repo, &change), before);
                    assert_eq!(journal_events(&repo), journal_before);
                }
            }
        }
    }
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "codex:")
        .args(["status", &change])
        .assert()
        .success();
}

/// Claim: every patchset entry point refuses an empty-session contributor.
/// Rejects recording or rewriting work under a harness-only contributor,
/// including a sole contributor taken from the Git identity fallback.
#[test]
fn empty_session_actors_refuse_patchset_contributors_before_mutation() {
    let repo = Repo::new();
    let (change, worktree) = open(&repo, "empty-contributor");
    repo.commit(&worktree, "one.txt", "one\n", "feat: one");
    stdout(repo.arc(&worktree).args(["snapshot", &change]));
    let head = repo.head(&worktree);
    let before = event_count(&repo, &change);
    let commands: &[&[&str]] = &[
        &["snapshot", &change],
        &["snapshot", &change, "--amend", "ps-01"],
        &["done", &change],
        &["review", &change, "--snapshot", "--verdict", "comment-only"],
        &["rebase", &change],
        &["snapshot", &change, "--squash", "-m", "feat: one"],
    ];
    for args in commands {
        for value in ["codex:", "claude:   "] {
            let stderr = refused(
                repo.arc(&worktree)
                    .args(*args)
                    .args(["--contributors", value]),
            );
            assert!(stderr.contains(value.trim()), "{args:?}: {stderr}");
            assert!(stderr.contains("nonempty"), "{args:?}: {stderr}");
            assert_eq!(repo.head(&worktree), head);
            assert_eq!(event_count(&repo, &change), before);
        }
    }
    git(&worktree, &["config", "user.name", "codex:"]);
    let stderr = refused(
        repo.arc(&worktree)
            .env_remove("ARC_ACTOR")
            .env_remove("ARC_HARNESS")
            .args(["snapshot", &change, "--solo"]),
    );
    assert!(stderr.contains("--solo"), "{stderr}");
    assert!(stderr.contains("codex:"), "{stderr}");
    assert!(stderr.contains("nonempty"), "{stderr}");
    assert_eq!(event_count(&repo, &change), before);
}

/// Claim: plan metadata cannot credit an empty-session actor.
/// Rejects accepting that actor through either planner JSON or a body header.
#[test]
fn empty_session_actors_refuse_planner_metadata_before_writes() {
    let repo = Repo::new();
    let before = journal_events(&repo);
    let files_before = journal_files(&repo);
    for from_header in [false, true] {
        let mut command = repo.arc(&repo.root);
        command.args(["journal", "plan", "empty-planner", "--body-file", "-"]);
        let body = if from_header {
            "# Plan\n\nplanned-by: {\"actor\":\"codex:\"}\n\nBody\n"
        } else {
            command.args(["--planned-by", r#"{"actor":"codex:"}"#]);
            "# Plan\n\nBody\n"
        };
        let stderr = refused(command.write_stdin(body));
        assert!(stderr.contains("codex:"), "{stderr}");
        assert!(stderr.contains("nonempty"), "{stderr}");
        assert_eq!(journal_events(&repo), before);
        assert_eq!(journal_files(&repo), files_before);
    }
}

/// Claim: journal identity corrections and provenance repairs need a session.
/// Rejects persisting a harness-only actor through either repair command,
/// including a provenance repair requested with --dry-run.
#[test]
fn empty_session_actors_refuse_journal_repairs_before_writes() {
    let repo = Repo::new();
    let (dir, file) = journal_artifact(&repo, "empty-repair", "discussion", "# Repair\n");
    let path = dir.join(&file);
    stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "position",
                &file,
                "--stance",
                "for",
                "--body-file",
                "-",
            ])
            .write_stdin("An argument.\n"),
    );
    let position = journal_event_log(&dir)
        .into_iter()
        .find(|event| event["event"] == "position")
        .unwrap()["position_id"]
        .as_str()
        .unwrap()
        .to_string();
    let before = journal_events(&repo);
    let body = fs::read(&path).unwrap();
    let stderr = refused(repo.arc(&repo.root).args([
        "journal", "correct", &file, "--target", &position, "--field", "actor", "--value", "codex:",
    ]));
    assert!(stderr.contains("codex:"), "{stderr}");
    assert!(stderr.contains("nonempty"), "{stderr}");
    for dry_run in [false, true] {
        let mut command = repo.arc(&repo.root);
        command.args(["journal", "reattribute", &file, "--set-actor", "codex:"]);
        if dry_run {
            command.arg("--dry-run");
        }
        let stderr = refused(&mut command);
        assert!(stderr.contains("codex:"), "{stderr}");
        assert!(stderr.contains("nonempty"), "{stderr}");
    }
    assert_eq!(journal_events(&repo), before);
    assert_eq!(fs::read(&path).unwrap(), body);
}

#[test]
fn placeholder_declared_identity_refuses_every_write_before_it_records() {
    let repo = Repo::new();
    let (change, _) = open(&repo, "declared");
    let before = event_count(&repo, &change);
    let journal_before = journal_events(&repo);

    // (environment, flag, value, words the refusal must carry)
    let cases: &[(&str, &str, &str, &[&str])] = &[
        (
            "ARC_MODEL",
            "",
            "unknown",
            &["unset ARC_MODEL", "observed model"],
        ),
        ("ARC_MODEL", "", "None#high", &["unset ARC_MODEL"]),
        ("ARC_MODEL", "", "gpt-6#unknown", &["unset ARC_MODEL"]),
        ("ARC_MODEL", "", UUID, &["session id", "unset ARC_MODEL"]),
        ("ARC_MODEL", "", "session-a", &["session id"]),
        ("ARC_MODEL", "", "#high", &["unset ARC_MODEL"]),
        ("ARC_MODEL", "", "fixture-model#", &["unset ARC_MODEL"]),
        (
            "",
            "--model",
            "<synthetic>",
            &["drop --model", "observed model"],
        ),
        ("ARC_HARNESS", "", "unknown", &["ARC_HARNESS"]),
        ("", "--harness", "N/A", &["--harness"]),
        ("ARC_SESSION", "", "none", &["ARC_SESSION"]),
        ("", "--session", "?", &["--session"]),
        ("ARC_ACTOR", "", "unknown", &["ARC_ACTOR"]),
        ("", "--actor", "pi:unknown", &["--actor"]),
        ("ARC_ACTOR", "", "claude:<synthetic>", &["ARC_ACTOR"]),
        ("ARC_ON_BEHALF_OF", "", "tbd", &["--on-behalf-of"]),
        ("", "--on-behalf-of", "pi:unknown", &["--on-behalf-of"]),
    ];
    for (variable, flag, value, words) in cases {
        let mut command = repo.arc(&repo.root);
        if !variable.is_empty() {
            command.env(variable, value);
        } else {
            command.args([flag, value]);
        }
        command.args(["roles", &change, "--planned-by", "lead:planner"]);
        let stderr = refused(&mut command);
        assert!(stderr.contains(value), "{variable}{flag}={value}: {stderr}");
        for word in *words {
            assert!(
                stderr.contains(word),
                "{variable}{flag}={value} lacks {word:?}: {stderr}"
            );
        }

        // A journal write refuses the same declaration.
        let mut command = repo.arc(&repo.root);
        if !variable.is_empty() {
            command.env(variable, value);
        } else {
            command.args([flag, value]);
        }
        refused(command.args(["journal", "log", "declared", "never recorded"]));
    }
    assert_eq!(event_count(&repo, &change), before);
    assert_eq!(journal_events(&repo), journal_before);

    // `begin` refuses before it creates a branch.
    refused(
        repo.arc(&repo.root)
            .env("ARC_MODEL", "unknown")
            .args(["begin", "never-opened"]),
    );
    assert!(git_out(&repo.root, &["branch", "--list", "arc/never-opened"]).is_empty());
}

/// Claim: a session subject with an empty declared model or effort refuses
/// before writing. Rejects discarding the declaration and recording the
/// invoker's model instead, even when an explicit model flag is supplied.
#[test]
fn malformed_subject_models_refuse_before_invoker_fallback() {
    let repo = Repo::new();
    let (change, _) = open(&repo, "subject-model");
    let before = event_count(&repo, &change);
    for model in [
        "",
        "#high",
        "   #high",
        "fixture-model#",
        "fixture-model#  ",
    ] {
        for label in ["", " (executor)"] {
            let subject = format!("codex:{UUID}:{model}{label}");
            for flag in [false, true] {
                let mut command = repo.arc(&repo.root);
                command.env("ARC_MODEL", "invoker-model#high");
                if flag {
                    command.args(["--on-behalf-of", &subject, "--model", "invoker-model#high"]);
                } else {
                    command.env("ARC_ON_BEHALF_OF", &subject);
                }
                let stderr =
                    refused(command.args(["roles", &change, "--planned-by", "lead:planner"]));
                assert!(
                    stderr.contains("--on-behalf-of/ARC_ON_BEHALF_OF declares model"),
                    "{stderr}"
                );
                assert!(
                    stderr.contains("expected harness:model[#effort]"),
                    "{stderr}"
                );
                assert_eq!(event_count(&repo, &change), before);
            }
        }
    }
}

#[test]
fn placeholder_declared_identity_refuses_under_dry_run() {
    let repo = Repo::new();
    let (change, worktree) = open(&repo, "dry");
    repo.commit(&worktree, "one.txt", "one\n", "feat: one");
    let head = repo.head(&worktree);
    let before = event_count(&repo, &change);

    let stderr = refused(repo.arc(&worktree).env("ARC_MODEL", "unknown").args([
        "history",
        "rewrite",
        "trailers",
        "--from",
        "HEAD",
        "--append",
        "Planned-by: lead:planner",
        "--no-sign",
        "--dry-run",
    ]));
    assert!(stderr.contains("unset ARC_MODEL"), "{stderr}");
    refused(
        repo.arc(&worktree)
            .env("ARC_SESSION", "unknown")
            .args(["land", "dry", "--dry-run"]),
    );
    assert_eq!(repo.head(&worktree), head);
    assert_eq!(event_count(&repo, &change), before);
}

#[test]
fn fresh_declarations_and_session_form_actors_are_recorded() {
    let repo = Repo::new();
    let (change, _) = open(&repo, "accepted");
    let before = event_count(&repo, &change);
    for (variable, value) in [
        ("ARC_MODEL", "gpt-6.1-sol#xhigh"),
        ("ARC_MODEL", "unknown-harness#low"),
        ("ARC_ACTOR", &format!("codex:{UUID}")),
        ("ARC_ON_BEHALF_OF", &format!("codex:{UUID}")),
        ("ARC_ACTOR", "Ada Lovelace <ada@example.org>"),
    ] {
        repo.arc(&repo.root)
            .env(variable, value)
            .args(["roles", &change, "--planned-by", "lead:planner"])
            .assert()
            .success();
    }
    assert_eq!(event_count(&repo, &change), before + 5);
    let events = stdout(repo.arc(&repo.root).args(["events", "--change", &change]));
    assert!(events.contains("gpt-6.1-sol#xhigh"), "{events}");
}

#[test]
fn reads_succeed_under_a_placeholder_declaration() {
    let repo = Repo::new();
    let (change, _) = open(&repo, "readable");
    for args in [
        vec!["show", change.as_str()],
        vec!["status", change.as_str()],
        vec!["events", "--change", change.as_str()],
        vec!["trailers", change.as_str()],
        vec!["journal", "list"],
        vec!["instructions", "git"],
    ] {
        repo.arc(&repo.root)
            .env("ARC_MODEL", "unknown")
            .env("ARC_SESSION", "unknown")
            .env("ARC_ACTOR", "pi:unknown")
            .args(&args)
            .assert()
            .success();
    }
}

#[test]
fn role_assertions_refuse_values_that_are_not_fresh_coordinates() {
    let repo = Repo::new();
    let (change, worktree) = open(&repo, "roles");
    let before = event_count(&repo, &change);
    let session_form = format!("codex:{UUID}");
    for (flag, value) in [
        ("--planned-by", "codex:unknown"),
        ("--planned-by", session_form.as_str()),
        ("--orchestrated-by", "claude:<synthetic>"),
        ("--orchestrated-by", "codex:gpt-6#none"),
        ("--planned-by", "Ada <ada>"),
        ("--planned-by", "test:session-a"),
        ("--planned-by", "codex:#high<fixture>"),
        ("--planned-by", ":model<fixture>"),
    ] {
        let stderr = refused(repo.arc(&repo.root).args(["roles", &change, flag, value]));
        assert!(stderr.contains(value), "{value}: {stderr}");
        assert!(stderr.contains("omit"), "{value}: {stderr}");
    }
    let brief = repo.home.join("brief.md");
    fs::write(&brief, "Implement the bounded task.\n").unwrap();
    refused(repo.arc(&worktree).args([
        "brief",
        "roles",
        "--planned-by",
        "codex:unknown",
        "--body-file",
        brief.to_str().unwrap(),
    ]));
    assert_eq!(event_count(&repo, &change), before);

    refused(
        repo.arc(&repo.root)
            .args(["begin", "unopened", "--planned-by", "pi:unknown"]),
    );
    assert!(git_out(&repo.root, &["branch", "--list", "arc/unopened"]).is_empty());

    // Accepted controls.
    for value in [
        "codex:gpt-6.1-sol#xhigh",
        "claude:claude-haiku-5-5#high",
        "Ada Lovelace <ada@example.org>",
    ] {
        repo.arc(&repo.root)
            .args(["roles", &change, "--planned-by", value])
            .assert()
            .success();
    }
    assert_eq!(event_count(&repo, &change), before + 3);
}

#[test]
fn a_historical_placeholder_assertion_can_still_be_withdrawn() {
    let repo = Repo::new();
    let (change, _) = open(&repo, "withdraw");
    // Seed an assertion recorded before fresh coordinates were required by
    // rewriting the value of an accepted one in the ledger.
    stdout(
        repo.arc(&repo.root)
            .args(["roles", &change, "--planned-by", "pi:seed-model"]),
    );
    let dir = event_dir(&repo, &change);
    let mut seeded = false;
    for entry in fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        let text = fs::read_to_string(&path).unwrap();
        if text.contains("pi:seed-model") {
            fs::write(&path, text.replace("pi:seed-model", "pi:unknown")).unwrap();
            seeded = true;
        }
    }
    assert!(seeded);
    let projection = json_stdout(repo.arc(&repo.root).args(["trailers", &change, "--json"]));
    assert_eq!(
        projection["trailers"],
        serde_json::json!([]),
        "{projection}"
    );
    assert!(
        projection["notes"][0]
            .as_str()
            .unwrap()
            .contains("--withdraw 'Planned-by=pi:unknown'"),
        "{projection}"
    );

    repo.arc(&repo.root)
        .args(["roles", &change, "--withdraw", "Planned-by=pi:unknown"])
        .assert()
        .success();
    let trailers = stdout(repo.arc(&repo.root).args(["trailers", &change]));
    assert!(!trailers.contains("pi:unknown"), "{trailers}");
}

#[test]
fn an_omitted_role_value_refuses_a_placeholder_observed_model() {
    let repo = Repo::new();
    codex_recording(&repo, UUID, "unknown");
    let stderr = refused(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "codex")
            .env("ARC_SESSION", UUID)
            .env("CODEX_HOME", repo.home.join("codex-state"))
            .args(["begin", "observed", "--orchestrated-by"]),
    );
    assert!(stderr.contains("unresolved harness or model"), "{stderr}");
    assert!(!stderr.contains("codex:unknown"), "{stderr}");
    assert!(git_out(&repo.root, &["branch", "--list", "arc/observed"]).is_empty());
}

/// `arc env` run inside the fixture as the given harness session, with every
/// other harness's session variable cleared.
fn env_as(repo: &Repo, variable: &str, session: &str) -> String {
    let mut command = repo.arc(&repo.root);
    command.arg("env");
    for other in [
        "CLAUDE_SESSION_ID",
        "CODEX_THREAD_ID",
        "OPENCODE_SESSION",
        "PI_SESSION_ID",
    ] {
        command.env_remove(other);
    }
    command
        .env(variable, session)
        .env("CODEX_HOME", repo.home.join("codex-state"))
        .env("PI_CODING_AGENT_SESSION_DIR", repo.home.join("pi-sessions"));
    stdout(&mut command)
}

#[test]
fn an_observed_placeholder_model_is_unavailable_in_env() {
    let repo = Repo::new();
    for (session, model) in [
        (UUID, "unknown"),
        ("019f0000-0000-7000-8000-00000000000b", "<synthetic>"),
    ] {
        codex_recording(&repo, session, model);
        let env = env_as(&repo, "CODEX_THREAD_ID", session);
        assert!(!env.contains("# model:"), "{model}: {env}");
        assert!(
            env.contains(&format!(
                "# export ARC_MODEL=<model[#effort]>  # unavailable: the recording names \"{model}#high\""
            )),
            "{model}: {env}"
        );
        assert!(env.contains("a placeholder is not a coordinate"), "{env}");
        assert!(env.contains("session corroborated"), "{env}");
    }
}

#[test]
fn an_observed_placeholder_model_is_never_recorded() {
    let repo = Repo::new();
    codex_recording(&repo, UUID, "unknown");
    let out = stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "codex")
            .env("ARC_SESSION", UUID)
            .env("CODEX_HOME", repo.home.join("codex-state"))
            .args(["begin", "observed"]),
    );
    let change = opened_change_id(&out);
    let events = stdout(repo.arc(&repo.root).args(["events", "--change", &change]));
    assert!(!events.trim().is_empty());
    for line in events.lines() {
        let event: serde_json::Value = serde_json::from_str(line).unwrap();
        assert!(event.get("model").is_none(), "{event}");
        assert!(event.get("model_observation").is_none(), "{event}");
        assert!(event.get("model_source").is_none(), "{event}");
        assert_eq!(event["session_resolution"], "corroborated", "{event}");
    }

    // A fresh recorded model is still observed and recorded.
    let session = "019f0000-0000-7000-8000-00000000000c";
    codex_recording(&repo, session, "gpt-6.1-sol");
    let out = stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "codex")
            .env("ARC_SESSION", session)
            .env("CODEX_HOME", repo.home.join("codex-state"))
            .args(["begin", "observed-control"]),
    );
    let change = opened_change_id(&out);
    let events = stdout(repo.arc(&repo.root).args(["events", "--change", &change]));
    assert!(
        events.contains("\"model\":\"gpt-6.1-sol#high\""),
        "{events}"
    );
}

#[test]
fn a_live_placeholder_pi_model_leaves_the_recording_to_answer() {
    let repo = Repo::new();
    let session = "019f0000-0000-7000-8000-00000000000d";
    pi_recording(&repo, session, "gpt-5.6-recorded", "low");
    let mut command = repo.arc(&repo.root);
    command
        .arg("env")
        .env_remove("CLAUDE_SESSION_ID")
        .env_remove("CODEX_THREAD_ID")
        .env_remove("OPENCODE_SESSION")
        .env("PI_SESSION_ID", session)
        .env("PI_CODING_AGENT_SESSION_DIR", repo.home.join("pi-sessions"))
        .env("PI_MODEL", "unknown")
        .env("PI_REASONING_LEVEL", "high");
    let env = stdout(&mut command);
    assert!(env.contains("# model: gpt-5.6-recorded#low\n"), "{env}");
    assert!(!env.contains("unknown#"), "{env}");
}

#[test]
fn contributors_refuse_placeholder_actors_and_keep_session_forms() {
    let repo = Repo::new();
    let (change, worktree) = open(&repo, "contrib");
    repo.commit(&worktree, "one.txt", "one\n", "feat: one");
    let before = event_count(&repo, &change);
    for value in ["unknown", "pi:unknown", "claude:<synthetic>", "lead,N/A"] {
        let stderr =
            refused(
                repo.arc(&worktree)
                    .args(["snapshot", "contrib", "--contributors", value]),
            );
        assert!(stderr.contains("contributor"), "{value}: {stderr}");
    }
    assert_eq!(event_count(&repo, &change), before);

    // The checkout's Git identity is the fallback actor `--solo` records.
    git(&worktree, &["config", "user.name", "unknown"]);
    let stderr = refused(
        repo.arc(&worktree)
            .env_remove("ARC_ACTOR")
            .env_remove("ARC_HARNESS")
            .args(["snapshot", "contrib", "--solo"]),
    );
    assert!(stderr.contains("--solo"), "{stderr}");
    git(&worktree, &["config", "user.name", "Tester"]);
    assert_eq!(event_count(&repo, &change), before);

    repo.arc(&worktree)
        .args([
            "snapshot",
            "contrib",
            "--contributors",
            &format!("codex:{UUID}"),
        ])
        .assert()
        .success();
    assert!(event_count(&repo, &change) > before);
}

#[test]
fn planner_json_refuses_placeholders_and_session_id_models() {
    let repo = Repo::new();
    let body = repo.home.join("plan.md");
    fs::write(&body, "# Plan\n\nBody\n").unwrap();
    let journal_before = journal_events(&repo);
    let files_before = journal_files(&repo);
    let session_model = format!(r#"{{"harness":"codex","model":"{UUID}#high"}}"#);
    let refusals = [
        r#"{"model":"unknown"}"#,
        r#"{"harness":"codex","model":"gpt-6#none"}"#,
        session_model.as_str(),
        r#"{"model":"sess-1","session":"sess-1"}"#,
        r#"{"harness":"unknown","model":"gpt-6"}"#,
        r#"{"session":"N/A"}"#,
        r#"{"actor":"pi:unknown"}"#,
        r#"{"actor":"tbd"}"#,
    ];
    for planner in refusals {
        let stderr = refused(repo.arc(&repo.root).args([
            "journal",
            "plan",
            "credit",
            "--planned-by",
            planner,
            "--body-file",
            body.to_str().unwrap(),
        ]));
        assert!(stderr.contains("planner"), "{planner}: {stderr}");
    }

    // A planner header in the body is a planner this write records.
    let headed = repo.home.join("headed.md");
    fs::write(
        &headed,
        "# Plan\n\nplanned-by: {\"harness\":\"pi\",\"model\":\"unknown\"}\n\nBody\n",
    )
    .unwrap();
    refused(repo.arc(&repo.root).args([
        "journal",
        "plan",
        "headed",
        "--body-file",
        headed.to_str().unwrap(),
    ]));
    assert_eq!(journal_events(&repo), journal_before);
    assert_eq!(journal_files(&repo), files_before);

    let path = stdout(repo.arc(&repo.root).args([
        "journal",
        "plan",
        "credit",
        "--planned-by",
        r#"{"harness":"codex","model":"gpt-6.1-sol#xhigh"}"#,
        "--body-file",
        body.to_str().unwrap(),
    ]));
    let file = Path::new(path.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();

    // The correction path refuses the same values.
    let before = journal_events(&repo);
    for planner in refusals {
        refused(repo.arc(&repo.root).args([
            "journal",
            "correct",
            &file,
            "--target",
            "artifact",
            "--field",
            "planners",
            "--value",
            &format!("[{planner}]"),
            "--note",
            "fix",
        ]));
    }
    assert_eq!(journal_events(&repo), before);
    repo.arc(&repo.root)
        .args([
            "journal",
            "correct",
            &file,
            "--target",
            "artifact",
            "--field",
            "planners",
            "--value",
            r#"[{"harness":"claude","model":"claude-haiku-5-5#high"}]"#,
            "--note",
            "fix",
        ])
        .assert()
        .success();
}

#[test]
fn a_plan_successor_refuses_placeholder_planners_under_dry_run_too() {
    let repo = Repo::new();
    let (_, file) = journal_artifact(&repo, "successor", "todo", "# Successor\n");
    let before = journal_events(&repo);
    let files_before = journal_files(&repo);
    for dry_run in [true, false] {
        let mut command = repo.arc(&repo.root);
        command.args([
            "journal",
            "transition",
            &file,
            "--to",
            "plan",
            "--planned-by",
            r#"{"harness":"codex","model":"unknown"}"#,
        ]);
        if dry_run {
            command.arg("--dry-run");
        }
        let stderr = refused(&mut command);
        assert!(stderr.contains("planner"), "{stderr}");
    }
    assert_eq!(journal_events(&repo), before);
    assert_eq!(journal_files(&repo), files_before);

    repo.arc(&repo.root)
        .args([
            "journal",
            "transition",
            &file,
            "--to",
            "plan",
            "--planned-by",
            r#"{"harness":"codex","model":"gpt-6.1-sol#xhigh"}"#,
        ])
        .assert()
        .success();
}

#[test]
fn appended_role_trailers_refuse_placeholders_before_any_commit_moves() {
    let repo = Repo::new();
    let (change, worktree) = open(&repo, "append");
    repo.commit(&worktree, "one.txt", "one\n", "feat: one");
    let head = repo.head(&worktree);
    let before = event_count(&repo, &change);
    let session_line = format!("Implemented-by: codex:{UUID}");
    for line in [
        "Planned-by: codex:unknown",
        session_line.as_str(),
        "Orchestrated-by: claude:<synthetic>",
        "reviewed-by: Ada <ada>",
        "Implemented-by: fixture",
        "Planned-by: codex:",
        "Implemented-by: opencode:session-a",
        "Implemented-by: opencode:session-a#high",
        "Implemented-by: codex:#high<fixture>",
        "Implemented-by: :model<fixture>",
        "Assisted-by: pi:unknown",
        "Assisted-by: opencode:session-a (planner)",
        "Assisted-by: opencode:session-a",
        "Assisted-by: codex: (planner)",
        "Assisted-by: fixture",
    ] {
        for dry_run in [true, false] {
            let mut command = repo.arc(&worktree);
            command.args([
                "history",
                "rewrite",
                "trailers",
                "--from",
                "HEAD",
                "--append",
                line,
                "--no-sign",
            ]);
            if dry_run {
                command.arg("--dry-run");
            }
            let stderr = refused(&mut command);
            assert!(stderr.contains(line), "{stderr}");
            assert!(stderr.contains("omit the line"), "{stderr}");
        }
    }
    assert_eq!(repo.head(&worktree), head);
    assert_eq!(event_count(&repo, &change), before);

    // A key outside the roles travels as written.
    repo.arc(&worktree)
        .args([
            "history",
            "rewrite",
            "trailers",
            "--from",
            "HEAD",
            "--append",
            "Assisted-by: pi:gpt-6.1-sol#xhigh (planner)",
            "--append",
            "Reviewed-by: Ada Lovelace <ada@example.test>",
            "--append",
            "Signed-off-by: x",
            "--no-sign",
            "--dry-run",
        ])
        .assert()
        .success();
    repo.arc(&worktree)
        .args([
            "history",
            "rewrite",
            "trailers",
            "--from",
            "HEAD",
            "--append",
            "Planned-by: codex:gpt-6.1-sol#xhigh",
            "--no-sign",
        ])
        .assert()
        .success();
    let message = git_out(&worktree, &["log", "-1", "--format=%B"]);
    assert!(
        message.contains("Planned-by: codex:gpt-6.1-sol#xhigh"),
        "{message}"
    );
}

#[test]
fn reattribution_refuses_replacement_values_that_are_not_fresh() {
    let repo = Repo::new();
    let (_, file) = journal_artifact(&repo, "repair", "todo", "# Repair\n");
    let before = journal_events(&repo);
    for (flag, value) in [
        ("--set-model", "unknown"),
        ("--set-model", "gpt-6#none"),
        ("--set-model", UUID),
        ("--set-harness", "none"),
        ("--set-session", "unknown"),
        ("--set-actor", "pi:unknown"),
        ("--set-actor", "N/A"),
    ] {
        for dry_run in [true, false] {
            let mut command = repo.arc(&repo.root);
            command.args(["journal", "reattribute", &file, flag, value]);
            if dry_run {
                command.arg("--dry-run");
            }
            let stderr = refused(&mut command);
            assert!(stderr.contains(flag), "{flag} {value}: {stderr}");
            assert!(stderr.contains(value), "{flag} {value}: {stderr}");
        }
    }
    assert_eq!(journal_events(&repo), before);

    repo.arc(&repo.root)
        .args([
            "journal",
            "reattribute",
            &file,
            "--set-model",
            "gpt-6.1-sol#xhigh",
            "--set-actor",
            &format!("codex:{UUID}"),
        ])
        .assert()
        .success();
}

#[test]
fn trailer_edits_refuse_the_acting_session_as_a_model() {
    let repo = Repo::new();
    let (change, worktree) = open(&repo, "edit-session");
    repo.commit(
        &worktree,
        "one.txt",
        "one\n",
        "feat: one\n\nPlanned-by: fixture:model\nAssisted-by: fixture:model (planner)\n",
    );
    let head = repo.head(&worktree);
    let before = event_count(&repo, &change);
    let edits = repo.home.join("edits.tsv");
    for (old, new) in [
        (
            "Planned-by: fixture:model",
            "Planned-by: opencode:session-a",
        ),
        (
            "Assisted-by: fixture:model (planner)",
            "Assisted-by: opencode:session-a#high (planner)",
        ),
    ] {
        fs::write(&edits, format!("{head}\treplace\t{old}\t{new}\n")).unwrap();
        for dry_run in [true, false] {
            let mut command = repo.arc(&worktree);
            command.args([
                "history",
                "rewrite",
                "trailers",
                "--from",
                "HEAD",
                "--no-sign",
                "--edits",
                edits.to_str().unwrap(),
            ]);
            if dry_run {
                command.arg("--dry-run");
            }
            let stderr = refused(&mut command);
            assert!(stderr.contains("session id is not a model"), "{stderr}");
        }
    }
    assert_eq!(repo.head(&worktree), head);
    assert_eq!(event_count(&repo, &change), before);
}

#[test]
fn standalone_trailer_checks_do_not_use_the_invoking_session() {
    let repo = Repo::new();
    repo.arc(&repo.root)
        .args(["instructions", "git", "--check", "-"])
        .write_stdin("feat: fixture\n\nImplemented-by: opencode:session-a\n")
        .assert()
        .success();
}

#[test]
fn standalone_trailer_checks_refuse_empty_agent_segments_in_mixed_grammar() {
    let repo = Repo::new();
    for value in ["codex:#high<fixture>", ":model<fixture>"] {
        repo.arc(&repo.root)
            .args(["instructions", "git", "--check", "-"])
            .write_stdin(format!("feat: fixture\n\nImplemented-by: {value}\n"))
            .assert()
            .failure()
            .stdout(predicates::str::contains("malformed"));
    }
}

#[test]
fn identity_corrections_refuse_values_that_are_not_fresh() {
    let repo = Repo::new();
    let (_, file) = journal_artifact(
        &repo,
        "argued",
        "discussion",
        "# Discussion\n\n## Positions\n",
    );
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &file,
            "--stance",
            "for",
            "--body-file",
            "-",
        ])
        .write_stdin("An argument.\n")
        .assert()
        .success();
    let position = String::from_utf8(journal_events(&repo))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .find(|event| event["event"] == "position")
        .unwrap()["position_id"]
        .as_str()
        .unwrap()
        .to_string();
    let before = journal_events(&repo);
    for (field, value) in [
        ("model", "unknown"),
        ("model", UUID),
        ("actor", "pi:unknown"),
        ("actor", "none"),
    ] {
        let stderr = refused(repo.arc(&repo.root).args([
            "journal", "correct", &file, "--target", &position, "--field", field, "--value", value,
        ]));
        assert!(stderr.contains(value), "{field} {value}: {stderr}");
    }
    assert_eq!(journal_events(&repo), before);
    for (field, value) in [("model", "gpt-6.1-sol#xhigh"), ("actor", "the-real-author")] {
        repo.arc(&repo.root)
            .args([
                "journal", "correct", &file, "--target", &position, "--field", field, "--value",
                value,
            ])
            .assert()
            .success();
    }
}

#[test]
fn reattribution_models_are_checked_against_the_effective_record_session() {
    let repo = Repo::new();
    let (_, file) = journal_artifact(&repo, "record-session", "todo", "# Record\n");
    let before = journal_events(&repo);
    for replacement in [None, Some("replacement-session")] {
        for dry_run in [false, true] {
            let model = replacement.unwrap_or("session-a");
            let mut command = repo.arc(&repo.root);
            command.env("ARC_SESSION", "repair-session").args([
                "journal",
                "reattribute",
                &file,
                "--set-model",
                model,
            ]);
            if let Some(session) = replacement {
                command.args(["--set-session", session]);
            }
            if dry_run {
                command.arg("--dry-run");
            }
            let stderr = refused(&mut command);
            assert!(stderr.contains("session id is not a model"), "{stderr}");
            assert_eq!(journal_events(&repo), before);
        }
    }
    repo.arc(&repo.root)
        .env("ARC_SESSION", "repair-session")
        .args([
            "journal",
            "reattribute",
            &file,
            "--set-model",
            "fixture-model",
            "--set-session",
            "replacement-session",
        ])
        .assert()
        .success();
    let before = journal_events(&repo);
    let stderr = refused(
        repo.arc(&repo.root)
            .env("ARC_SESSION", "repair-session")
            .args([
                "journal",
                "reattribute",
                &file,
                "--set-session",
                "fixture-model",
            ]),
    );
    assert!(stderr.contains("session id is not a model"), "{stderr}");
    assert_eq!(journal_events(&repo), before);
}

#[test]
fn reattribution_keeps_an_untouched_historical_session_id_model() {
    let repo = Repo::new();
    let (dir, file) = journal_artifact(&repo, "historical-model", "todo", "# Historical\n");
    let mut events = journal_event_log(&dir);
    let event = events
        .iter_mut()
        .find(|event| event["event"] == "note" && event["file"] == file)
        .unwrap();
    event["model"] = serde_json::json!(UUID);
    fs::write(
        dir.join("events.jsonl"),
        events
            .iter()
            .map(|event| format!("{event}\n"))
            .collect::<String>(),
    )
    .unwrap();
    repo.arc(&repo.root)
        .args([
            "journal",
            "reattribute",
            &file,
            "--set-session",
            "replacement-session",
        ])
        .assert()
        .success();
    let events = journal_event_log(&dir);
    let event = events
        .iter()
        .find(|event| event["event"] == "note" && event["file"] == file)
        .unwrap();
    assert_eq!(event["session"], "replacement-session");
    assert_eq!(event["model"], UUID);
}

#[test]
fn model_corrections_use_each_target_records_session() {
    let repo = Repo::new();
    let (dir, file) = journal_artifact(&repo, "target-sessions", "discussion", "# Discussion\n");
    repo.arc(&repo.root)
        .env("ARC_SESSION", "position-session")
        .args([
            "journal",
            "position",
            &file,
            "--stance",
            "for",
            "--body-file",
            "-",
        ])
        .write_stdin("An argument.\n")
        .assert()
        .success();
    repo.arc(&repo.root)
        .env("ARC_SESSION", "question-session")
        .args([
            "journal",
            "question",
            &file,
            "--placement",
            "closing",
            "--option",
            "yes",
            "--option",
            "no",
            "--settle-by",
            "anyone",
            "--body-file",
            "-",
        ])
        .write_stdin("Choose an option.\n")
        .assert()
        .success();
    let events = journal_event_log(&dir);
    let position = events
        .iter()
        .find(|event| event["event"] == "position")
        .unwrap()["position_id"]
        .as_str()
        .unwrap();
    let question = events
        .iter()
        .find(|event| event["event"] == "question")
        .unwrap()["question_id"]
        .as_str()
        .unwrap();
    repo.arc(&repo.root)
        .env("ARC_SESSION", "answer-session")
        .args([
            "journal",
            "answer",
            &file,
            "--question",
            question,
            "--option",
            "yes",
            "--body-file",
            "-",
        ])
        .write_stdin("Choose yes.\n")
        .assert()
        .success();
    let answer = format!("answer:{question}");
    let before = journal_events(&repo);
    let body_before = fs::read(dir.join(&file)).unwrap();
    for (target, session) in [
        (position, "position-session"),
        (question, "question-session"),
        (answer.as_str(), "answer-session"),
    ] {
        let stderr = refused(
            repo.arc(&repo.root)
                .env("ARC_SESSION", "repair-session")
                .args([
                    "journal",
                    "correct",
                    &file,
                    "--target",
                    target,
                    "--field",
                    "model",
                    "--value",
                    &format!("{session}#high"),
                ]),
        );
        assert!(stderr.contains("session id is not a model"), "{stderr}");
    }
    assert_eq!(journal_events(&repo), before);
    assert_eq!(fs::read(dir.join(&file)).unwrap(), body_before);
    for target in [position, question, answer.as_str()] {
        repo.arc(&repo.root)
            .env("ARC_SESSION", "repair-session")
            .args([
                "journal",
                "correct",
                &file,
                "--target",
                target,
                "--field",
                "model",
                "--value",
                "fixture-model#high",
            ])
            .assert()
            .success();
    }
    repo.arc(&repo.root)
        .args([
            "journal",
            "retract",
            &file,
            "--target",
            &answer,
            "--body-file",
            "-",
        ])
        .write_stdin("Reconsider the answer.\n")
        .assert()
        .success();
    repo.arc(&repo.root)
        .env("ARC_SESSION", "later-answer-session")
        .args([
            "journal",
            "answer",
            &file,
            "--question",
            question,
            "--option",
            "no",
            "--body-file",
            "-",
        ])
        .write_stdin("Choose no.\n")
        .assert()
        .success();
    let before = journal_events(&repo);
    let stderr = refused(
        repo.arc(&repo.root)
            .env("ARC_SESSION", "repair-session")
            .args([
                "journal",
                "correct",
                &file,
                "--target",
                &answer,
                "--field",
                "model",
                "--value",
                "later-answer-session",
            ]),
    );
    assert!(stderr.contains("session id is not a model"), "{stderr}");
    assert_eq!(journal_events(&repo), before);
}

#[test]
fn a_plan_successor_refuses_an_inherited_placeholder_planner() {
    let repo = Repo::new();
    let (dir, file) = journal_artifact(&repo, "inherited", "todo", "# Inherited\n\nBody\n");
    // An older body carries the header a write now refuses.
    fs::write(
        dir.join(&file),
        "# Inherited\n\nplanned-by: {\"harness\":\"pi\",\"model\":\"unknown\"}\n\nBody\n",
    )
    .unwrap();
    let before = journal_events(&repo);
    let stderr = refused(repo.arc(&repo.root).args([
        "journal",
        "transition",
        &file,
        "--to",
        "plan",
        "--dry-run",
    ]));
    assert!(stderr.contains("--no-planner"), "{stderr}");
    assert!(stderr.contains("journal correct"), "{stderr}");
    assert_eq!(journal_events(&repo), before);

    repo.arc(&repo.root)
        .args([
            "journal",
            "transition",
            &file,
            "--to",
            "plan",
            "--no-planner",
        ])
        .assert()
        .success();
}

#[test]
fn a_hook_records_no_identity_and_runs_under_a_placeholder_declaration() {
    let repo = Repo::new();
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "hooked", "--no-worktree"]),
    );
    git(&repo.root, &["checkout", "-q", "arc/hooked"]);
    let message = repo.home.join("COMMIT_EDITMSG");
    fs::write(&message, "feat: work\n").unwrap();
    repo.arc(&repo.root)
        .env("ARC_MODEL", "unknown")
        .args(["hook-run", "prepare-commit-msg", message.to_str().unwrap()])
        .assert()
        .success();
    let written = fs::read_to_string(&message).unwrap();
    assert!(written.contains("Arc-Change: "), "{written}");
}

#[test]
fn invalid_sessionless_subject_models_refuse_even_with_a_flag() {
    let repo = Repo::new();
    let (change, worktree) = open(&repo, "worker-model");
    let before = event_count(&repo, &change);
    for model in [
        "worker.7#",
        "#high",
        "worker.7#unknown",
        "session-a#high",
        &format!("{UUID}#high"),
    ] {
        let stderr = refused(repo.arc(&repo.root).args([
            "rounds",
            "comment",
            &change,
            "--body",
            "invalid",
            "--on-behalf-of",
            &format!("agent:{model}"),
            "--model",
            "other#high",
        ]));
        assert!(stderr.contains("--on-behalf-of"), "{stderr}");
    }
    // A subject naming its own session can still carry the caller's as model.
    let stderr = refused(repo.arc(&repo.root).args([
        "rounds",
        "comment",
        &change,
        "--body",
        "invalid",
        "--on-behalf-of",
        "agent:worker-abc:session-a#high",
    ]));
    assert!(stderr.contains("--on-behalf-of"), "{stderr}");
    repo.commit(&worktree, "work.txt", "work\n", "feat: work");
    let stderr = refused(repo.arc(&worktree).args([
        "snapshot",
        &change,
        "--contributors",
        "agent:worker.7#",
    ]));
    assert!(stderr.contains("--contributors"), "{stderr}");
    assert_eq!(event_count(&repo, &change), before);
}
