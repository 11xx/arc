use super::common::*;

#[test]
fn json_run_list_has_a_versioned_envelope_for_empty_and_populated_lists() {
    let repo = Repo::new();
    let empty = json_stdout(repo.arc(&repo.root).args(["run", "list", "--json"]));
    assert_eq!(empty["schema"], "arc-run-list/1", "{empty}");
    assert_eq!(empty["runs"], serde_json::json!([]), "{empty}");

    let dispatch_id = dispatch_against(&repo, "--change", "envelope-change");
    let populated = json_stdout(repo.arc(&repo.root).args(["run", "list", "--json"]));
    assert_eq!(populated["schema"], "arc-run-list/1", "{populated}");
    assert_eq!(populated["runs"].as_array().unwrap().len(), 1);
    assert_eq!(populated["runs"][0]["dispatch_event_id"], dispatch_id);
    assert_eq!(populated["runs"][0]["correction_gap"], "change-missing");
}

fn run_rows(repo: &Repo) -> serde_json::Value {
    let mut document = json_stdout(repo.arc(&repo.root).args(["run", "list", "--json"]));
    assert_eq!(document["schema"], "arc-run-list/1", "{document}");
    assert!(document["runs"].is_array(), "{document}");
    document["runs"].take()
}

fn event_id(output: &str) -> String {
    output
        .lines()
        .find_map(|line| line.strip_prefix("event: "))
        .expect("command output should contain an event id")
        .to_string()
}

fn first_change_event_id(repo: &Repo, change_id: &str) -> String {
    let output = stdout(repo.arc(&repo.root).args(["events", "--change", change_id]));
    serde_json::from_str::<serde_json::Value>(output.lines().next().unwrap()).unwrap()["event_id"]
        .as_str()
        .unwrap()
        .to_string()
}

#[test]
fn dispatch_stays_open_until_a_terminal_outcome_is_recorded() {
    let repo = Repo::new();
    let dispatched = stdout(repo.arc(&repo.root).args([
        "run",
        "dispatch",
        "--route",
        "codex:gpt-5.6-luna#max",
        "--worktree",
        "/tmp/agent-worktree",
        "--change",
        "agent-change",
    ]));
    let dispatch_id = event_id(&dispatched);

    let open = stdout(repo.arc(&repo.root).args(["run", "list"]));
    assert!(open.contains("open"), "{open}");
    assert!(open.contains("route=codex:gpt-5.6-luna#max"), "{open}");
    assert!(open.contains("worktree=/tmp/agent-worktree"), "{open}");

    let ended =
        stdout(
            repo.arc(&repo.root)
                .args(["run", "end", &dispatch_id, "--outcome", "completed"]),
        );
    let ending_id = event_id(&ended);
    let listed = stdout(repo.arc(&repo.root).args(["run", "list"]));
    assert!(listed.contains("completed"), "{listed}");
    // The dispatch id is the handle `run end` takes, so the row carries it.
    // The ending is a record pointer with no command to hand it to, and it
    // stays in the structured rendering.
    assert!(
        listed.contains(&format!("dispatch={dispatch_id}")),
        "{listed}"
    );
    assert!(!listed.contains(&ending_id), "{listed}");
    let rows = run_rows(&repo);
    assert_eq!(rows[0]["ending_event_id"], ending_id, "{rows}");
}

#[test]
fn ending_a_run_twice_names_the_existing_ending() {
    let repo = Repo::new();
    let dispatch_id = event_id(&stdout(repo.arc(&repo.root).args([
        "run",
        "dispatch",
        "--route",
        "local",
        "--worktree",
        "/tmp/run",
        "--change",
        "run-change",
    ])));
    let ending_id = event_id(&stdout(repo.arc(&repo.root).args([
        "run",
        "end",
        &dispatch_id,
        "--outcome",
        "completed",
    ])));

    let assertion = repo
        .arc(&repo.root)
        .args(["run", "end", &dispatch_id, "--outcome", "stopped"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&assertion.get_output().stderr);
    assert!(stderr.contains("already ended"), "{stderr}");
    assert!(stderr.contains("completed"), "{stderr}");
    assert!(stderr.contains(&ending_id), "{stderr}");
}

#[test]
fn ending_unknown_or_non_dispatch_ids_has_a_distinct_refusal() {
    let repo = Repo::new();
    let change_id = begin_without_checkout(&repo, "not-a-run", &[]);
    let non_dispatch_id = first_change_event_id(&repo, &change_id);

    let non_dispatch = repo
        .arc(&repo.root)
        .args(["run", "end", &non_dispatch_id, "--outcome", "unknown"])
        .assert()
        .failure();
    let non_dispatch_stderr = String::from_utf8_lossy(&non_dispatch.get_output().stderr);
    assert!(
        non_dispatch_stderr.contains("not a repository-scoped run-dispatched event"),
        "{non_dispatch_stderr}"
    );

    let missing_id = "01NOTHINGHAS THIS ID";
    let missing = repo
        .arc(&repo.root)
        .args(["run", "end", missing_id, "--outcome", "unknown"])
        .assert()
        .failure();
    let missing_stderr = String::from_utf8_lossy(&missing.get_output().stderr);
    assert!(
        missing_stderr.contains("no event has id"),
        "{missing_stderr}"
    );
    assert_ne!(non_dispatch_stderr, missing_stderr);
}

#[test]
fn json_lists_optional_dispatch_fields_and_unknown_is_terminal() {
    let repo = Repo::new();
    let dispatch_id = event_id(&stdout(repo.arc(&repo.root).args([
        "run",
        "dispatch",
        "--route",
        "codex:gpt-5.6-luna#max",
        "--worktree",
        "/tmp/json-worktree",
        "--change",
        "change-123",
        "--brief-event",
        "brief-456",
        "--note",
        "started from the brief",
    ])));

    let open = run_rows(&repo);
    assert_eq!(open.as_array().unwrap().len(), 1);
    let row = &open[0];
    assert_eq!(row["dispatch_event_id"], dispatch_id);
    assert_eq!(row["route"], "codex:gpt-5.6-luna#max");
    assert_eq!(row["worktree"], "/tmp/json-worktree");
    assert_eq!(row["change"], "change-123");
    assert_eq!(row["brief_event_id"], "brief-456");
    assert_eq!(row["note"], "started from the brief");
    assert!(row["ending_event_id"].is_null());
    assert!(row["outcome"].is_null());

    stdout(
        repo.arc(&repo.root)
            .args(["run", "end", &dispatch_id, "--outcome", "unknown"]),
    );
    let ended = run_rows(&repo);
    assert_eq!(ended[0]["outcome"], "unknown");
    assert!(ended[0]["ending_event_id"].is_string());
    assert!(ended[0]["ended_at"].is_string());
}

/// A dispatch names exactly one subject. Neither refusal is generic: a caller
/// who named none and a caller who named two made different mistakes.
#[test]
fn dispatch_takes_exactly_one_subject() {
    let repo = Repo::new();
    let none = repo
        .arc(&repo.root)
        .args(["run", "dispatch", "--route", "r", "--worktree", "w"])
        .assert()
        .failure();
    let none_stderr = String::from_utf8_lossy(&none.get_output().stderr);
    assert!(none_stderr.contains("--change"), "{none_stderr}");
    assert!(none_stderr.contains("--fork"), "{none_stderr}");
    assert!(none_stderr.contains("--range"), "{none_stderr}");

    let two = repo
        .arc(&repo.root)
        .args([
            "run",
            "dispatch",
            "--route",
            "r",
            "--worktree",
            "w",
            "--change",
            "c",
            "--fork",
            "f",
        ])
        .assert()
        .failure();
    let two_stderr = String::from_utf8_lossy(&two.get_output().stderr);
    assert!(two_stderr.contains("one subject"), "{two_stderr}");
    assert!(two_stderr.contains("--change and --fork"), "{two_stderr}");

    let malformed = repo
        .arc(&repo.root)
        .args([
            "run",
            "dispatch",
            "--route",
            "r",
            "--worktree",
            "w",
            "--range",
            "justonerev",
        ])
        .assert()
        .failure();
    let malformed_stderr = String::from_utf8_lossy(&malformed.get_output().stderr);
    assert!(
        malformed_stderr.contains("<base>..<head>"),
        "{malformed_stderr}"
    );

    assert!(
        stdout(repo.arc(&repo.root).args(["run", "list"])).contains("no runs"),
        "a refused dispatch records nothing"
    );
}

#[test]
fn a_fork_and_a_range_are_dispatch_subjects_like_a_change() {
    let repo = Repo::new();
    let fork = stdout(repo.arc(&repo.root).args([
        "run",
        "dispatch",
        "--route",
        "r",
        "--worktree",
        "w",
        "--fork",
        "spool-spike",
    ]));
    assert!(fork.contains("round: 1 of fork spool-spike"), "{fork}");
    let range = stdout(repo.arc(&repo.root).args([
        "run",
        "dispatch",
        "--route",
        "r",
        "--worktree",
        "w",
        "--range",
        "abc123..def456",
    ]));
    assert!(
        range.contains("round: 1 of range abc123..def456"),
        "{range}"
    );

    let listed = stdout(repo.arc(&repo.root).args(["run", "list"]));
    assert!(listed.contains("fork spool-spike  1 round(s)"), "{listed}");
    assert!(
        listed.contains("range abc123..def456  1 round(s)"),
        "{listed}"
    );

    let rows = run_rows(&repo);
    let subjects: Vec<&serde_json::Value> = rows
        .as_array()
        .unwrap()
        .iter()
        .map(|r| &r["subject"])
        .collect();
    assert!(
        subjects
            .iter()
            .any(|s| s["kind"] == "fork" && s["slug"] == "spool-spike"),
        "{rows}"
    );
    assert!(
        subjects
            .iter()
            .any(|s| s["kind"] == "range" && s["base"] == "abc123" && s["head"] == "def456"),
        "{rows}"
    );
    assert!(
        rows.as_array().unwrap().iter().all(|r| r["round"] == 1),
        "{rows}"
    );
}

/// The round is the ordinal of a dispatch within its subject, so a second
/// dispatch against the same fork is round 2 while an unrelated subject
/// restarts at 1.
#[test]
fn rounds_are_numbered_within_their_subject() {
    let repo = Repo::new();
    let dispatch = |subject: &str, value: &str| {
        event_id(&stdout(repo.arc(&repo.root).args([
            "run",
            "dispatch",
            "--route",
            "r",
            "--worktree",
            "w",
            subject,
            value,
        ])))
    };
    let first = dispatch("--fork", "loop");
    stdout(
        repo.arc(&repo.root)
            .args(["run", "end", &first, "--outcome", "completed"]),
    );
    let second = dispatch("--fork", "loop");
    dispatch("--fork", "other");

    let listed = stdout(repo.arc(&repo.root).args(["run", "list"]));
    assert!(listed.contains("fork loop  2 round(s)"), "{listed}");
    assert!(listed.contains("fork other  1 round(s)"), "{listed}");

    let rows = run_rows(&repo);
    let round_of = |id: &str| {
        rows.as_array()
            .unwrap()
            .iter()
            .find(|r| r["dispatch_event_id"] == id)
            .unwrap()["round"]
            .as_u64()
            .unwrap()
    };
    assert_eq!(round_of(&first), 1, "{rows}");
    assert_eq!(round_of(&second), 2, "{rows}");
}

#[test]
fn an_ending_records_what_the_round_reviewed_raised_and_deferred() {
    let repo = Repo::new();
    let dispatch_id = event_id(&stdout(repo.arc(&repo.root).args([
        "run",
        "dispatch",
        "--route",
        "r",
        "--worktree",
        "w",
        "--fork",
        "loop",
    ])));
    let raised = repo.root.join("raised.json");
    std::fs::write(
        &raised,
        r#"[{"summary": "the reducer drops the field", "severity": "major"},
            {"summary": "the help text lies"}]"#,
    )
    .unwrap();
    let deferred = repo.root.join("deferred.json");
    std::fs::write(
        &deferred,
        r#"[{"summary": "the listing is O(n^2)", "why": "n is under ten in every real ledger"}]"#,
    )
    .unwrap();

    let ended = stdout(repo.arc(&repo.root).args([
        "run",
        "end",
        &dispatch_id,
        "--outcome",
        "completed",
        "--reviewed-head",
        "0123456789abcdef0123456789abcdef01234567",
        "--raised-json",
        raised.to_str().unwrap(),
        "--deferred-json",
        deferred.to_str().unwrap(),
    ]));
    // An ID is minted for a deferral that named none, and printed, because it
    // is the handle a later round collects by.
    let deferral_id = ended
        .lines()
        .find_map(|line| line.strip_prefix("deferred: "))
        .and_then(|rest| rest.split_whitespace().next())
        .expect("the ending prints each deferral's id")
        .to_string();
    assert!(deferral_id.starts_with("def-"), "{ended}");

    let rows = run_rows(&repo);
    let row = &rows[0];
    assert_eq!(
        row["reviewed_head"],
        "0123456789abcdef0123456789abcdef01234567"
    );
    assert_eq!(row["raised"].as_array().unwrap().len(), 2, "{rows}");
    assert_eq!(row["raised"][0]["severity"], "major", "{rows}");
    assert!(row["raised"][1]["severity"].is_null(), "{rows}");
    assert_eq!(row["deferred"][0]["id"], deferral_id, "{rows}");
    assert_eq!(
        row["deferred"][0]["why"], "n is under ten in every real ledger",
        "{rows}"
    );

    let listed = stdout(repo.arc(&repo.root).args(["run", "list"]));
    assert!(listed.contains("reviewed=0123456"), "{listed}");
    assert!(listed.contains("raised=2"), "{listed}");
    assert!(listed.contains("open-deferrals=1"), "{listed}");
    assert!(
        listed.contains(&format!("open {deferral_id}: the listing is O(n^2)")),
        "{listed}"
    );
}

/// A deferral is open until a later round on the same subject collects it,
/// which is the whole point of recording one: the next round inherits a list
/// instead of a memory.
#[test]
fn a_later_round_collects_a_deferral_and_closes_it() {
    let repo = Repo::new();
    let dispatch = || {
        event_id(&stdout(repo.arc(&repo.root).args([
            "run",
            "dispatch",
            "--route",
            "r",
            "--worktree",
            "w",
            "--fork",
            "loop",
        ])))
    };
    let first = dispatch();
    let deferred = repo.root.join("deferred.json");
    std::fs::write(
        &deferred,
        r#"[{"id": "def-known", "summary": "the O(n^2) listing", "why": "not now"}]"#,
    )
    .unwrap();
    stdout(repo.arc(&repo.root).args([
        "run",
        "end",
        &first,
        "--outcome",
        "completed",
        "--deferred-json",
        deferred.to_str().unwrap(),
    ]));
    assert!(
        stdout(repo.arc(&repo.root).args(["run", "list"])).contains("open def-known"),
        "a deferral nobody collected is still open"
    );

    let second = dispatch();
    stdout(repo.arc(&repo.root).args([
        "run",
        "end",
        &second,
        "--outcome",
        "completed",
        "--collects",
        "def-known",
    ]));

    let listed = stdout(repo.arc(&repo.root).args(["run", "list"]));
    assert!(!listed.contains("open def-known"), "{listed}");
    assert!(listed.contains("collects=def-known"), "{listed}");
    let rows = run_rows(&repo);
    let first_row = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["dispatch_event_id"] == first)
        .unwrap();
    assert_eq!(first_row["deferred"].as_array().unwrap().len(), 1, "{rows}");
    assert!(first_row["open_deferrals"].is_null(), "{rows}");
}

/// Collection is scoped to the subject, and a deferral that was never open on
/// it cannot be reported discharged.
#[test]
fn collecting_refuses_an_id_that_is_not_open_on_this_subject() {
    let repo = Repo::new();
    let deferred = repo.root.join("deferred.json");
    std::fs::write(
        &deferred,
        r#"[{"id": "def-elsewhere", "summary": "a finding", "why": "not now"}]"#,
    )
    .unwrap();
    let elsewhere = event_id(&stdout(repo.arc(&repo.root).args([
        "run",
        "dispatch",
        "--route",
        "r",
        "--worktree",
        "w",
        "--fork",
        "elsewhere",
    ])));
    stdout(repo.arc(&repo.root).args([
        "run",
        "end",
        &elsewhere,
        "--outcome",
        "completed",
        "--deferred-json",
        deferred.to_str().unwrap(),
    ]));

    let here = event_id(&stdout(repo.arc(&repo.root).args([
        "run",
        "dispatch",
        "--route",
        "r",
        "--worktree",
        "w",
        "--fork",
        "here",
    ])));
    let refused = repo
        .arc(&repo.root)
        .args([
            "run",
            "end",
            &here,
            "--outcome",
            "completed",
            "--collects",
            "def-elsewhere",
        ])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&refused.get_output().stderr);
    assert!(
        stderr.contains("no open deferral def-elsewhere"),
        "{stderr}"
    );
    assert!(stderr.contains("fork here"), "{stderr}");
    // The refusal left the dispatch open rather than half-ending it.
    assert!(
        stdout(repo.arc(&repo.root).args(["run", "list"])).contains("round 1  open"),
        "the refused ending recorded nothing"
    );
}

/// A deferral without a reason cannot be told from a finding that was missed,
/// so the reason is required rather than encouraged.
#[test]
fn a_deferral_without_a_reason_is_refused() {
    let repo = Repo::new();
    let dispatch_id = event_id(&stdout(repo.arc(&repo.root).args([
        "run",
        "dispatch",
        "--route",
        "r",
        "--worktree",
        "w",
        "--fork",
        "loop",
    ])));
    let deferred = repo.root.join("deferred.json");
    std::fs::write(&deferred, r#"[{"summary": "a finding"}]"#).unwrap();
    let refused = repo
        .arc(&repo.root)
        .args([
            "run",
            "end",
            &dispatch_id,
            "--outcome",
            "completed",
            "--deferred-json",
            deferred.to_str().unwrap(),
        ])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&refused.get_output().stderr);
    assert!(stderr.contains("needs a why"), "{stderr}");
    assert!(
        stdout(repo.arc(&repo.root).args(["run", "list"])).contains("round 1  open"),
        "a refused ending records nothing"
    );
}

fn dispatch_against(repo: &Repo, subject: &str, value: &str) -> String {
    event_id(&stdout(repo.arc(&repo.root).args([
        "run",
        "dispatch",
        "--route",
        "codex:model-a#high",
        "--worktree",
        "/work/run",
        subject,
        value,
    ])))
}

fn file_todo(repo: &Repo, topic: &str) -> String {
    let path = stdout(
        repo.arc(&repo.root)
            .args(["journal", "todo", topic, "--body-file", "-"])
            .write_stdin("# Work item\n\nBody.\n"),
    );
    Path::new(path.trim())
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_string()
}

fn row_for<'a>(rows: &'a serde_json::Value, dispatch_id: &str) -> &'a serde_json::Value {
    rows.as_array()
        .unwrap()
        .iter()
        .find(|row| row["dispatch_event_id"] == dispatch_id)
        .unwrap_or_else(|| panic!("no row for {dispatch_id}: {rows}"))
}

fn bind(repo: &Repo, dispatch_id: &str, extra: &[&str]) -> AssertCommand {
    let mut command = repo.arc(&repo.root);
    command.args(["run", "bind", dispatch_id]).args(extra);
    command
}

#[test]
fn a_dispatch_against_a_change_is_listed_unbound() {
    let repo = Repo::new();
    let dispatch_id = dispatch_against(&repo, "--change", "bound-change");
    let rows = run_rows(&repo);
    let row = row_for(&rows, &dispatch_id);
    assert_eq!(row["subject"]["kind"], "change", "{rows}");
    assert_eq!(row["subject"]["id"], "bound-change", "{rows}");
    assert!(row["binding"].is_null(), "{rows}");
    assert!(row.get("journal").is_none(), "{rows}");
    let listed = stdout(repo.arc(&repo.root).args(["run", "list"]));
    assert!(listed.contains("unbound"), "{listed}");
}

#[test]
fn a_dispatch_against_a_journal_artifact_names_it_as_the_subject() {
    let repo = Repo::new();
    let file = file_todo(&repo, "journal-subject");
    let dispatched = stdout(repo.arc(&repo.root).args([
        "run",
        "dispatch",
        "--route",
        "r",
        "--worktree",
        "w",
        "--journal",
        &file,
    ]));
    assert!(
        dispatched.contains(&format!("round: 1 of journal {file}")),
        "{dispatched}"
    );
    let dispatch_id = event_id(&dispatched);
    let second = dispatch_against(&repo, "--journal", &file);

    let rows = run_rows(&repo);
    let row = row_for(&rows, &dispatch_id);
    assert_eq!(row["subject"]["kind"], "journal", "{rows}");
    assert_eq!(row["subject"]["file"], file.as_str(), "{rows}");
    assert_eq!(row["journal"]["file"], file.as_str(), "{rows}");
    assert!(
        row["journal"]["digest"]
            .as_str()
            .is_some_and(|digest| digest.starts_with("sha256:")),
        "{rows}"
    );
    assert!(row["change"].is_null(), "{rows}");
    assert_eq!(row_for(&rows, &second)["round"], 2, "{rows}");
    let listed = stdout(repo.arc(&repo.root).args(["run", "list"]));
    assert!(
        listed.contains(&format!("journal {file}  2 round(s)")),
        "{listed}"
    );

    // Still one subject per dispatch, and only an artifact resolves.
    let two = repo
        .arc(&repo.root)
        .args([
            "run",
            "dispatch",
            "--route",
            "r",
            "--worktree",
            "w",
            "--change",
            "c",
            "--journal",
            &file,
        ])
        .assert()
        .failure();
    let two_stderr = String::from_utf8_lossy(&two.get_output().stderr);
    assert!(
        two_stderr.contains("--change and --journal"),
        "{two_stderr}"
    );
    for missing in [
        "20260101T000000Z-absent-todo.md",
        "notes/20260101T000000Z-absent-todo.md",
    ] {
        repo.arc(&repo.root)
            .args([
                "run",
                "dispatch",
                "--route",
                "r",
                "--worktree",
                "w",
                "--journal",
                missing,
            ])
            .assert()
            .failure();
    }
    let none = repo
        .arc(&repo.root)
        .args(["run", "dispatch", "--route", "r", "--worktree", "w"])
        .assert()
        .failure();
    let none_stderr = String::from_utf8_lossy(&none.get_output().stderr);
    assert!(none_stderr.contains("--journal"), "{none_stderr}");
    let after = run_rows(&repo);
    assert_eq!(after.as_array().unwrap().len(), 2, "{after}");
}

#[test]
fn a_binding_written_after_launch_and_after_the_ending_is_listed() {
    let repo = Repo::new();
    let dispatch_id = dispatch_against(&repo, "--change", "late-binding");
    let ending = event_id(&stdout(repo.arc(&repo.root).args([
        "run",
        "end",
        &dispatch_id,
        "--outcome",
        "completed",
    ])));
    let bound = stdout(&mut bind(
        &repo,
        &dispatch_id,
        &[
            "--executor-harness",
            "codex",
            "--executor-session",
            "exec-session-1",
            "--handle",
            "delegate-handle-1",
        ],
    ));
    let binding_id = event_id(&bound);
    assert_ne!(binding_id, ending);

    let rows = run_rows(&repo);
    let row = row_for(&rows, &dispatch_id);
    assert_eq!(row["binding"]["event_id"], binding_id.as_str(), "{rows}");
    assert_eq!(row["binding"]["executor_harness"], "codex", "{rows}");
    assert_eq!(
        row["binding"]["executor_session"], "exec-session-1",
        "{rows}"
    );
    assert_eq!(row["binding"]["handle"], "delegate-handle-1", "{rows}");
    assert!(row["binding"]["bound_at"].is_string(), "{rows}");
    assert_eq!(row["outcome"], "completed", "{rows}");
    let listed = stdout(repo.arc(&repo.root).args(["run", "list"]));
    assert!(
        listed.contains("executor=codex session=exec-session-1 handle=delegate-handle-1"),
        "{listed}"
    );

    // A binding to anything but a dispatch refuses, as an ending does.
    let refused = bind(
        &repo,
        &ending,
        &["--executor-harness", "codex", "--executor-session", "s"],
    )
    .assert()
    .failure();
    let stderr = String::from_utf8_lossy(&refused.get_output().stderr);
    assert!(stderr.contains("not a run-dispatched event"), "{stderr}");
    bind(
        &repo,
        "01NOTHINGHASTHISID",
        &["--executor-harness", "codex", "--executor-session", "s"],
    )
    .assert()
    .failure();
}

#[test]
fn rebinding_identical_values_records_nothing_and_different_values_refuse() {
    let repo = Repo::new();
    let dispatch_id = dispatch_against(&repo, "--fork", "rebind");
    let values = [
        "--executor-harness",
        "claude",
        "--executor-session",
        "exec-session-2",
    ];
    let first = event_id(&stdout(&mut bind(&repo, &dispatch_id, &values)));
    let repeated = stdout(&mut bind(&repo, &dispatch_id, &values));
    assert_eq!(event_id(&repeated), first, "{repeated}");
    assert!(repeated.contains("already bound"), "{repeated}");

    for different in [
        &[
            "--executor-harness",
            "claude",
            "--executor-session",
            "exec-session-3",
        ][..],
        &[
            "--executor-harness",
            "codex",
            "--executor-session",
            "exec-session-2",
        ][..],
        &[
            "--executor-harness",
            "claude",
            "--executor-session",
            "exec-session-2",
            "--handle",
            "added-later",
        ][..],
        &[
            "--executor-harness",
            "claude",
            "--executor-session",
            "exec-session-2",
            "--forked-from",
            "origin-added-later",
        ][..],
    ] {
        let refused = bind(&repo, &dispatch_id, different).assert().failure();
        let stderr = String::from_utf8_lossy(&refused.get_output().stderr);
        assert!(stderr.contains("already bound"), "{stderr}");
        assert!(stderr.contains(&first), "{stderr}");
    }
    let events = stdout(repo.arc(&repo.root).args(["events", "--repository"]));
    assert_eq!(
        events.matches("\"run-bound\"").count(),
        1,
        "exactly one binding is recorded: {events}"
    );
}

#[test]
fn imported_binding_tuples_expose_conflicts_and_equal_observations_are_harmless() {
    for field in [
        "executor_session",
        "executor_harness",
        "handle",
        "forked_from",
        "equal",
    ] {
        let repo = Repo::new();
        let change = begin_without_checkout(&repo, "binding-import", &[]);
        let dispatch = dispatch_against(&repo, "--change", &change);
        stdout(&mut bind(
            &repo,
            &dispatch,
            &[
                "--executor-harness",
                "codex",
                "--executor-session",
                "executor-one",
                "--handle",
                "handle-one",
            ],
        ));
        let path = repo.home.join("bundle.json");
        stdout(repo.arc(&repo.root).args([
            "replica",
            "bundle",
            "export",
            &change,
            "--output",
            path.to_str().unwrap(),
        ]));
        let mut bundle: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let events = bundle["repository_events"].as_array_mut().unwrap();
        let mut imported = events
            .iter()
            .find(|e| e["event_type"] == "run-bound")
            .unwrap()
            .clone();
        imported["event_id"] = serde_json::json!("01Z0000000000000000000000Z");
        if field != "equal" {
            imported[field] = serde_json::json!("different");
        }
        events.push(imported);
        fs::write(&path, serde_json::to_vec(&bundle).unwrap()).unwrap();
        stdout(
            repo.arc(&repo.root)
                .args(["replica", "bundle", "import", path.to_str().unwrap()]),
        );
        let rows = run_rows(&repo);
        let binding = &row_for(&rows, &dispatch)["binding"];
        let text = stdout(repo.arc(&repo.root).args(["run", "list"]));
        if field == "equal" {
            assert!(binding["conflicts"].is_null(), "{rows}");
            assert!(!text.contains("binding conflict"), "{text}");
        } else {
            assert_eq!(
                binding["conflicts"].as_array().map(Vec::len),
                Some(1),
                "{rows}"
            );
            assert!(text.contains("binding conflict"), "{text}");
            assert!(text.contains("different"), "{text}");
            bind(
                &repo,
                &dispatch,
                &[
                    "--executor-harness",
                    "codex",
                    "--executor-session",
                    "executor-one",
                    "--handle",
                    "handle-one",
                ],
            )
            .assert()
            .failure();
        }
        let events = stdout(repo.arc(&repo.root).args(["events", "--repository"]));
        assert_eq!(events.matches("\"run-bound\"").count(), 2, "{events}");
    }
}

#[test]
fn binding_private_locators_are_refused_without_echoing_them() {
    let repo = Repo::new();
    let dispatch = dispatch_against(&repo, "--change", "private-binding");
    for flag in ["--executor-harness", "--executor-session", "--handle"] {
        for locator in [
            "/fixture/private/session.jsonl",
            "~/private/session.jsonl",
            "private/session.jsonl",
        ] {
            let mut args = vec![
                "--executor-harness",
                "codex",
                "--executor-session",
                "session-one",
            ];
            if flag == "--handle" {
                args.extend([flag, locator]);
            } else {
                let index = args.iter().position(|value| *value == flag).unwrap();
                args[index + 1] = locator;
            }
            let output = bind(&repo, &dispatch, &args).output().unwrap();
            assert!(!output.status.success(), "{flag} accepted a locator");
            assert!(!String::from_utf8_lossy(&output.stderr).contains(locator));
        }
    }
    let rows = run_rows(&repo);
    assert!(row_for(&rows, &dispatch)["binding"].is_null());
}

#[test]
fn imported_binding_locators_refuse_transport_without_echoing_them() {
    for field in [
        "executor_harness",
        "executor_session",
        "handle",
        "forked_from",
    ] {
        let repo = Repo::new();
        let change = begin_without_checkout(&repo, "private-import", &[]);
        let dispatch = dispatch_against(&repo, "--change", &change);
        stdout(&mut bind(
            &repo,
            &dispatch,
            &[
                "--executor-harness",
                "codex",
                "--executor-session",
                "executor-one",
            ],
        ));
        let path = repo.home.join("bundle.json");
        stdout(repo.arc(&repo.root).args([
            "replica",
            "bundle",
            "export",
            &change,
            "--output",
            path.to_str().unwrap(),
        ]));
        let mut bundle: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let event = bundle["repository_events"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|event| event["event_type"] == "run-bound")
            .unwrap();
        let locator = repo
            .home
            .join("private/session.jsonl")
            .display()
            .to_string();
        event["event_id"] = serde_json::json!("01Z0000000000000000000000Z");
        event[field] = serde_json::json!(locator);
        fs::write(&path, serde_json::to_vec(&bundle).unwrap()).unwrap();
        let output = repo
            .arc(&repo.root)
            .args(["replica", "bundle", "import", path.to_str().unwrap()])
            .output()
            .unwrap();
        assert!(!output.status.success(), "{field} accepted a locator");
        assert!(!String::from_utf8_lossy(&output.stderr).contains(&locator));
        let events = stdout(repo.arc(&repo.root).args(["events", "--repository"]));
        assert_eq!(events.matches("\"run-bound\"").count(), 1);
    }
}

#[test]
fn legacy_binding_locators_refuse_views_and_transport_without_echoing_them() {
    let repo = Repo::new();
    let change = begin_without_checkout(&repo, "legacy-binding", &[]);
    let dispatch = dispatch_against(&repo, "--change", &change);
    let binding = event_id(&stdout(&mut bind(
        &repo,
        &dispatch,
        &[
            "--executor-harness",
            "codex",
            "--executor-session",
            "executor-one",
        ],
    )));
    let path = repo
        .root
        .join(".git/arc/repository/events")
        .join(format!("{binding}.json"));
    let mut event: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let locator = repo
        .home
        .join("private/session.jsonl")
        .display()
        .to_string();
    event["forked_from"] = serde_json::json!(locator);
    fs::write(path, serde_json::to_vec(&event).unwrap()).unwrap();
    for args in [
        vec!["run", "list", "--json"],
        vec!["replica", "bundle", "export", &change, "--output", "-"],
    ] {
        let output = repo.arc(&repo.root).args(args).output().unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&output.stderr).contains(&locator));
    }
    let view = json_stdout(
        repo.arc(&repo.root)
            .args(["run", "cost", "show", &change, "--json"]),
    );
    assert_eq!(view["coverage"]["selection"]["status"], "incomplete");
    assert!(!view.to_string().contains(&locator));
    let retained = stdout(
        repo.arc(&repo.root)
            .args(["run", "cost", "retain", &change]),
    );
    assert!(retained.contains("coverage incomplete"));
    assert!(!retained.contains(&locator));
}

/// A follow-up or resume is its own dispatch with its own binding, so two
/// dispatches bound to one executor session are two spans of one scope.
#[test]
fn a_follow_up_opens_a_second_span_on_the_same_session() {
    let repo = Repo::new();
    let first = dispatch_against(&repo, "--change", "follow-up");
    let values = [
        "--executor-harness",
        "codex",
        "--executor-session",
        "shared-session",
        "--handle",
        "h-1",
    ];
    stdout(&mut bind(&repo, &first, &values));
    stdout(
        repo.arc(&repo.root)
            .args(["run", "end", &first, "--outcome", "completed"]),
    );
    let second = dispatch_against(&repo, "--change", "follow-up");
    stdout(&mut bind(&repo, &second, &values));

    let rows = run_rows(&repo);
    let (first_row, second_row) = (row_for(&rows, &first), row_for(&rows, &second));
    assert_eq!(first_row["round"], 1, "{rows}");
    assert_eq!(second_row["round"], 2, "{rows}");
    for row in [first_row, second_row] {
        assert_eq!(
            row["binding"]["executor_session"], "shared-session",
            "{rows}"
        );
    }
    assert_ne!(
        first_row["binding"]["event_id"], second_row["binding"]["event_id"],
        "{rows}"
    );
}

#[test]
fn a_placeholder_or_malformed_binding_refuses_and_records_nothing() {
    let repo = Repo::new();
    let dispatch_id = dispatch_against(&repo, "--change", "placeholder-binding");
    let cases: [(&[&str], &str); 9] = [
        (
            &["--executor-harness", "unknown", "--executor-session", "s"],
            "placeholder",
        ),
        (
            &["--executor-harness", "codex", "--executor-session", "None"],
            "placeholder",
        ),
        (
            &[
                "--executor-harness",
                "codex",
                "--executor-session",
                "<synthetic>",
            ],
            "placeholder",
        ),
        (
            &[
                "--executor-harness",
                "codex",
                "--executor-session",
                "s",
                "--handle",
                "?",
            ],
            "placeholder",
        ),
        (
            &["--executor-harness", "", "--executor-session", "s"],
            "empty",
        ),
        (
            &[
                "--executor-harness",
                "codex",
                "--executor-session",
                "two words",
            ],
            "whitespace",
        ),
        (
            &[
                "--executor-harness",
                "codex:model",
                "--executor-session",
                "s",
            ],
            "':'",
        ),
        (
            &[
                "--executor-harness",
                "019f0000-0000-7000-8000-00000000000a",
                "--executor-session",
                "s",
            ],
            "session id",
        ),
        (
            &[
                "--executor-harness",
                "codex",
                "--executor-session",
                "s",
                "--handle",
                " ",
            ],
            "empty",
        ),
    ];
    for (args, reason) in cases {
        let refused = bind(&repo, &dispatch_id, args).assert().failure();
        let stderr = String::from_utf8_lossy(&refused.get_output().stderr);
        assert!(stderr.contains("run bind refused"), "{args:?}: {stderr}");
        assert!(stderr.contains(reason), "{args:?}: {stderr}");
    }
    let rows = run_rows(&repo);
    assert!(row_for(&rows, &dispatch_id)["binding"].is_null(), "{rows}");
}

#[test]
fn a_journal_subject_stays_resolvable_through_supersedes_after_transition() {
    let repo = Repo::new();
    let file = file_todo(&repo, "transitioning-subject");
    let dispatch_id = dispatch_against(&repo, "--journal", &file);
    repo.arc(&repo.root)
        .args(["journal", "transition", &file, "--to", "discussion"])
        .assert()
        .success();
    let successor = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "show",
        "--latest",
        "transitioning-subject",
        "--kind",
        "discussion",
        "--json",
    ]))["file"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(successor, file);

    let rows = run_rows(&repo);
    let row = row_for(&rows, &dispatch_id);
    assert_eq!(row["subject"]["file"], file.as_str(), "{rows}");
    assert_eq!(
        row["journal_lineage"],
        serde_json::json!([file, successor]),
        "{rows}"
    );
    let listed = stdout(repo.arc(&repo.root).args(["run", "list"]));
    assert!(
        listed.contains(&format!("journal {file} (now {successor})")),
        "{listed}"
    );
}

#[test]
fn fork_origin_is_listed_and_participates_in_binding_retry_rules() {
    let repo = Repo::new();
    let dispatch_id = dispatch_against(&repo, "--change", "fork-binding");
    let values = [
        "--executor-harness",
        "claude",
        "--executor-session",
        "fork-session",
        "--forked-from",
        "origin-session",
    ];
    let first = event_id(&stdout(&mut bind(&repo, &dispatch_id, &values)));
    let repeated = stdout(&mut bind(&repo, &dispatch_id, &values));
    assert_eq!(event_id(&repeated), first);
    assert!(repeated.contains("already bound"));
    for changed in [Some("different-origin"), None] {
        let mut values = vec![
            "--executor-harness",
            "claude",
            "--executor-session",
            "fork-session",
        ];
        if let Some(origin) = changed {
            values.extend(["--forked-from", origin]);
        }
        let refused = bind(&repo, &dispatch_id, &values).assert().failure();
        let stderr = String::from_utf8_lossy(&refused.get_output().stderr);
        assert!(stderr.contains("already bound"), "{stderr}");
        assert!(stderr.contains("forked-from origin-session"), "{stderr}");
    }
    let rows = run_rows(&repo);
    assert_eq!(
        row_for(&rows, &dispatch_id)["binding"]["forked_from"],
        "origin-session"
    );
    let listed = stdout(repo.arc(&repo.root).args(["run", "list"]));
    assert!(listed.contains("forked-from=origin-session"), "{listed}");
    let events = stdout(repo.arc(&repo.root).args(["events", "--repository"]));
    assert_eq!(events.matches("\"run-bound\"").count(), 1);
}

#[test]
fn fork_origin_is_validated_like_an_executor_session() {
    let repo = Repo::new();
    let dispatch_id = dispatch_against(&repo, "--change", "invalid-origin");
    for (origin, reason) in [
        ("", "empty"),
        ("None", "placeholder"),
        ("two words", "whitespace"),
    ] {
        let refused = bind(
            &repo,
            &dispatch_id,
            &[
                "--executor-harness",
                "claude",
                "--executor-session",
                "fork-session",
                "--forked-from",
                origin,
            ],
        )
        .assert()
        .failure();
        let stderr = String::from_utf8_lossy(&refused.get_output().stderr);
        assert!(stderr.contains("--forked-from"), "{stderr}");
        assert!(stderr.contains(reason), "{stderr}");
    }
    let rows = run_rows(&repo);
    assert!(row_for(&rows, &dispatch_id)["binding"].is_null());
}

fn operator_answer(repo: &Repo, file: &str, q: &str, dir: &Path) -> String {
    stdout(
        repo.arc(&repo.root)
            .args([
                "--on-behalf-of",
                "operator",
                "journal",
                "answer",
                file,
                "--question",
                q,
                "--option",
                "b",
                "--body-file",
                "-",
            ])
            .write_stdin("private-ruling-canary\n"),
    );
    journal_event_log(dir)
        .into_iter()
        .rev()
        .find(|e| e["event"] == "answer")
        .unwrap()["digest"]
        .as_str()
        .unwrap()
        .into()
}

fn correction_question(repo: &Repo) -> (PathBuf, String, String) {
    let (dir, file) = journal_artifact(repo, "private-topic-canary", "discussion", "# Ruling\n");
    stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "question",
                &file,
                "--placement",
                "opening",
                "--option",
                "a",
                "--option",
                "b",
                "--body-file",
                "-",
            ])
            .write_stdin("Choose scope\n"),
    );
    let q = journal_event_log(&dir)
        .into_iter()
        .find(|e| e["event"] == "question")
        .unwrap()["question_id"]
        .as_str()
        .unwrap()
        .to_string();
    (dir, file, q)
}

fn initial_contract(repo: &Repo, id: &str) -> String {
    event_id(&stdout(repo.arc(&repo.root).args([
        "brief",
        id,
        "--body",
        "shared original",
    ])))
}

fn assigned(repo: &Repo, id: &str, brief: &str) -> String {
    event_id(&stdout(repo.arc(&repo.root).args([
        "run",
        "dispatch",
        "--change",
        id,
        "--brief-event",
        brief,
        "--route",
        "test",
        "--worktree",
        "private-tree-canary",
    ])))
}

fn bind_assignment(repo: &Repo, dispatch: &str, session: &str) -> String {
    event_id(&stdout(repo.arc(&repo.root).args([
        "run",
        "bind",
        dispatch,
        "--executor-harness",
        "test",
        "--executor-session",
        session,
    ])))
}

#[test]
fn operator_correction_tracks_only_exact_assignments_across_harnesses() {
    let repo = Repo::new();
    let a = begin_change(&repo, "affected", None);
    let b = begin_change(&repo, "sibling", None);
    let old = initial_contract(&repo, &a);
    let sibling = initial_contract(&repo, &b);
    let unaffected = assigned(&repo, &b, &sibling);
    let sibling_before = run_rows(&repo)[0].clone();
    let live = assigned(&repo, &a, &old);
    let binding = bind_assignment(&repo, &live, "worker");
    let queued = assigned(&repo, &a, &old);
    let (dir, file, q) = correction_question(&repo);
    let digest = operator_answer(&repo, &file, &q, &dir);
    let cause = format!("operator:{old}:{file}:{q}:{digest}");
    let new = event_id(&stdout(repo.arc(&repo.root).args([
        "brief",
        &a,
        "--body",
        "private-brief-canary",
        "--caused-by",
        &cause,
    ])));
    let report = || {
        json_stdout(
            repo.arc(&repo.root)
                .env("ARC_HARNESS", "other")
                .env("ARC_SESSION", "new-lead")
                .args(["status", &a, "--get", "operator_corrections"]),
        )
    };
    let pending = report();
    assert_eq!(pending[0]["standing"], "operative", "{pending}");
    assert_eq!(pending[0]["assignments"][0]["delivery"], "pending");
    assert_eq!(pending[0]["assignments"][1]["delivery"], "unbound");
    let record = |dispatch: &str, kind: &str, proof: &str| {
        let mut cmd = repo.arc(&repo.root);
        cmd.args([
            "run",
            "correction",
            &a,
            dispatch,
            kind,
            "--brief-event",
            &new,
            "--binding-event",
            &binding,
            "--evidence",
            proof,
        ]);
        cmd
    };
    record(&queued, "acknowledged", "receipt-0")
        .assert()
        .failure();
    record(&live, "delivered", "unknown").assert().failure();
    stdout(&mut record(&live, "delivered", "send-1"));
    record(&live, "delivered", "send-2").assert().failure();
    assert_eq!(report()[0]["assignments"][0]["delivery"], "unconfirmed");
    stdout(&mut record(&live, "acknowledged", "receipt-1"));
    let ending = event_id(&stdout(repo.arc(&repo.root).args([
        "run",
        "end",
        &live,
        "--outcome",
        "completed",
    ])));
    let stale = report();
    assert_eq!(stale[0]["assignments"][0]["delivery"], "acknowledged");
    assert_eq!(stale[0]["assignments"][0]["result"], "stale");
    record(&live, "acknowledged", "receipt-2")
        .assert()
        .failure();
    record(&live, "result", "receipt-1")
        .args(["--ending-event", &ending])
        .assert()
        .failure();
    record(&live, "result", "work-1")
        .args(["--ending-event", &binding])
        .assert()
        .failure();
    stdout(record(&live, "result", "work-1").args(["--ending-event", &ending]));
    let completed = report();
    assert_eq!(completed[0]["assignments"][0]["result"], "reported-current");
    assert_eq!(completed[0]["assignments"][0]["result_brief"], new);
    let resumed = assigned(&repo, &a, &new);
    bind_assignment(&repo, &resumed, "worker");
    record(&resumed, "acknowledged", "receipt-2")
        .assert()
        .failure();
    let stale_dispatch = stdout(repo.arc(&repo.root).args([
        "run",
        "dispatch",
        "--change",
        &a,
        "--brief-event",
        &old,
        "--route",
        "other",
        "--worktree",
        "w",
    ]));
    assert!(
        stale_dispatch.contains("brief mismatch") && stale_dispatch.contains("receipt unknown")
    );
    let rows = run_rows(&repo);
    let resumed_row = &row_for(&rows, &resumed)["operator_corrections"][0];
    assert_eq!(resumed_row["delivery"], "assigned");
    assert_eq!(resumed_row["reports"], serde_json::json!([]));
    assert_eq!(
        row_for(&rows, &queued)["operator_corrections"][0]["delivery"],
        "unbound"
    );
    assert_eq!(
        rows.as_array()
            .unwrap()
            .iter()
            .find(|r| r["dispatch_event_id"] == unaffected)
            .unwrap(),
        &sibling_before
    );
}

#[test]
fn operator_correction_distinguishes_suggestions_retractions_and_stale_evidence() {
    let repo = Repo::new();
    let id = begin_change(&repo, "ruling", None);
    let old = initial_contract(&repo, &id);
    let dispatch = assigned(&repo, &id, &old);
    let binding = bind_assignment(&repo, &dispatch, "private-session-canary");
    let (dir, file, q) = correction_question(&repo);
    stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "suggest",
                &file,
                "--question",
                &q,
                "--option",
                "b",
                "--body-file",
                "-",
            ])
            .write_stdin("private-advice-canary\n"),
    );
    let revise = |event: &str, digest: &str| {
        let mut cmd = repo.arc(&repo.root);
        cmd.args([
            "brief",
            &id,
            "--body",
            "private-contract-canary",
            "--caused-by",
            &format!("operator:{event}:{file}:{q}:{digest}"),
        ]);
        cmd
    };
    let false_digest = format!("sha256:{}", "a".repeat(64));
    revise(&old, &false_digest).assert().failure();
    let digest = operator_answer(&repo, &file, &q, &dir);
    revise(&old, &false_digest).assert().failure();
    revise(&dispatch, &digest).assert().failure();
    revise(&old, &digest)
        .env("ARC_ROLE", "implementer")
        .assert()
        .code(9);
    revise(&old, &digest)
        .arg("--on-behalf-of")
        .arg("operator")
        .assert()
        .failure();
    let new = event_id(&stdout(&mut revise(&old, &digest)));
    let acknowledge = || {
        let mut cmd = repo.arc(&repo.root);
        cmd.args([
            "run",
            "correction",
            &id,
            &dispatch,
            "acknowledged",
            "--brief-event",
            &new,
            "--binding-event",
            &binding,
            "--evidence",
            "private-evidence-canary",
        ]);
        cmd
    };
    for role in ["implementer", "reviewer"] {
        acknowledge().env("ARC_ROLE", role).assert().code(9);
    }
    let status = || {
        json_stdout(
            repo.arc(&repo.root)
                .args(["status", &id, "--get", "operator_corrections"]),
        )
    };
    let shown = json_stdout(repo.arc(&repo.root).args(["show", &id, "--json"]));
    assert_eq!(shown["operator_corrections"], status());
    assert_eq!(
        json_stdout(repo.arc(&repo.root).args([
            "catchup",
            &id,
            "--get",
            "status.operator_corrections"
        ])),
        status()
    );
    let scoped =
        json_stdout(
            repo.arc(&repo.root)
                .args(["coordinate", "--dispatch", &dispatch, "--json"]),
        );
    assert_eq!(
        scoped["dispatches"][0]["operator_corrections"][0]["delivery"], "pending",
        "{scoped}"
    );
    stdout(&mut acknowledge());
    let count = event_count(&repo, &id);
    for json in [true, false] {
        let mut cmd = repo.arc(&repo.root);
        cmd.env("ARC_HARNESS", "other")
            .env("ARC_SESSION", "successor")
            .args(["catchup", "--startup", &id]);
        if json {
            cmd.arg("--json");
        }
        let output = cmd.assert().success();
        let out = output.get_output();
        assert!(out.stdout.len() <= 8192 && out.stderr.is_empty());
        let body = String::from_utf8_lossy(&out.stdout);
        assert!(
            !body.contains("canary") && body.contains("acknowledged") && body.contains("operative"),
            "{body}"
        );
    }
    assert_eq!(count, event_count(&repo, &id));
    let source = dir.join(&file);
    let original = fs::read_to_string(&source).unwrap();
    fs::write(&source, original.replace("private-ruling-canary", "edited")).unwrap();
    assert_eq!(status()[0]["standing"], "unavailable");
    let startup = json_stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--startup", &id, "--json"]),
    );
    assert!(startup["gaps"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == "operator-ruling-unconfirmed"));
    assert!(!startup.to_string().contains("canary"));
    fs::write(source, original).unwrap();
    stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "retract",
                &file,
                "--target",
                &format!("answer:{q}"),
                "--body-file",
                "-",
            ])
            .write_stdin("withdraw\n"),
    );
    assert_eq!(status()[0]["standing"], "withdrawn-or-changed");
    acknowledge().assert().failure();
    let reopened = operator_answer(&repo, &file, &q, &dir);
    assert_ne!(digest, reopened);
    assert_eq!(status()[0]["standing"], "withdrawn-or-changed");
    revise(&old, &reopened).assert().failure();
    let replacement = event_id(&stdout(&mut revise(&new, &reopened)));
    let replaced = status();
    assert_eq!(replaced[0]["brief"], replacement);
    assert_eq!(replaced[0]["standing"], "operative");
    assert_eq!(replaced[1]["standing"], "superseded");
    acknowledge().assert().failure();
    stdout(
        repo.arc(&repo.root)
            .args(["journal", "consume", &file, "--outcome", "discarded"]),
    );
    stdout(repo.arc(&repo.root).args(["journal", "archive", &file]));
    assert_eq!(status()[0]["standing"], "operative");
    let archived = json_stdout(repo.arc(&repo.root).args([
        "catchup",
        "--startup",
        "--journal",
        &file,
        "--json",
    ]));
    assert_eq!(archived["operator_corrections"][0]["brief"], replacement);
    // Validated bare source filenames (<= 96 B) are allowed on local source
    // rows; every other field must remain free of private payload canaries.
    let mut sanitized = archived.clone();
    if let Some(sources) = sanitized
        .get_mut("sources")
        .and_then(serde_json::Value::as_array_mut)
    {
        for row in sources {
            if let Some(obj) = row.as_object_mut() {
                if obj.get("file").and_then(serde_json::Value::as_str) == Some(file.as_str()) {
                    obj.remove("file");
                }
            }
        }
    }
    assert!(!sanitized.to_string().contains("canary"), "{sanitized}");
    let history = json_stdout(
        repo.arc(&repo.root)
            .args(["show", &id, "--at", &new, "--json"]),
    );
    assert_eq!(history["operator_corrections"][0]["standing"], "historical");
    assert_eq!(history["operator_corrections"].as_array().unwrap().len(), 1);
}

#[test]
fn operator_correction_import_requires_exact_change_brief_dispatch_binding_and_actor() {
    let repo = Repo::new();
    let id = begin_change(&repo, "import-ruling", None);
    let old = initial_contract(&repo, &id);
    let dispatch = assigned(&repo, &id, &old);
    let binding = bind_assignment(&repo, &dispatch, "executor");
    let (dir, file, q) = correction_question(&repo);
    let digest = operator_answer(&repo, &file, &q, &dir);
    let new = event_id(&stdout(repo.arc(&repo.root).args([
        "brief",
        &id,
        "--body",
        "new",
        "--caused-by",
        &format!("operator:{old}:{file}:{q}:{digest}"),
    ])));
    stdout(repo.arc(&repo.root).args([
        "run",
        "correction",
        &id,
        &dispatch,
        "acknowledged",
        "--brief-event",
        &new,
        "--binding-event",
        &binding,
        "--evidence",
        "receipt",
    ]));
    let path = repo.home.join("bundle.json");
    let path = path.to_str().unwrap();
    stdout(
        repo.arc(&repo.root)
            .args(["replica", "bundle", "export", &id, "--output", path]),
    );
    let original: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert!(!original.to_string().contains("private-ruling-canary"));
    let receiver = Repo::new();
    deliver_git_objects(&repo, &receiver);
    for (pointer, bad) in [
        ("/events/2/caused_by/0/source/previous", dispatch.as_str()),
        (
            "/events/2/caused_by/0/source/file",
            "../other-discussion.md",
        ),
        ("/events/2/caused_by/0/source/change", "other"),
        ("/events/3/report/brief", old.as_str()),
        ("/events/3/report/dispatch", binding.as_str()),
        ("/events/3/report/binding", dispatch.as_str()),
        ("/events/3/actor", ""),
    ] {
        let mut invalid = original.clone();
        *invalid
            .pointer_mut(pointer)
            .unwrap_or_else(|| panic!("{pointer}: {original}")) = bad.into();
        refresh_bundle_checksum(&mut invalid);
        fs::write(path, json_file_bytes(&invalid)).unwrap();
        receiver
            .arc(&receiver.root)
            .args(["replica", "bundle", "import", path])
            .assert()
            .failure();
        assert!(!receiver.root.join(".git/arc/imports").exists());
    }
    let mut conflict = original.clone();
    let events = conflict["repository_events"].as_array_mut().unwrap();
    let mut other = events
        .iter()
        .find(|e| e["event_type"] == "run-bound")
        .unwrap()
        .clone();
    other["event_id"] = "01Z0000000000000000000000Z".into();
    other["executor_session"] = "second".into();
    events.push(other);
    fs::write(path, json_file_bytes(&conflict)).unwrap();
    stdout(
        repo.arc(&repo.root)
            .args(["replica", "bundle", "import", path]),
    );
    let disputed = run_rows(&repo);
    assert_eq!(
        row_for(&disputed, &dispatch)["operator_corrections"][0]["delivery"],
        "conflict"
    );
    fs::write(path, json_file_bytes(&original)).unwrap();
    stdout(
        receiver
            .arc(&receiver.root)
            .args(["replica", "bundle", "import", path]),
    );
    let history = json_stdout(receiver.arc(&receiver.root).args(["show", &id, "--json"]));
    assert_eq!(
        history["operator_corrections"][0]["standing"], "imported",
        "{history}"
    );
    assert_eq!(
        history["operator_corrections"][0]["assignments"][0]["delivery"],
        "imported"
    );
}

#[test]
fn startup_delta_tracks_ruling_delivery_and_completed_result_independently() {
    use super::context::compared;
    let repo = Repo::new();
    let id = begin_change(&repo, "affected", None);
    let old = initial_contract(&repo, &id);
    let live = assigned(&repo, &id, &old);
    let binding = bind_assignment(&repo, &live, "worker-canary");
    let (dir, file, q) = correction_question(&repo);
    let digest = operator_answer(&repo, &file, &q, &dir);
    let read = |prior| compared(&repo, &repo.root, &[&id], "session-a", prior);
    let initial = read(None);
    let new = event_id(&stdout(repo.arc(&repo.root).args([
        "brief",
        &id,
        "--body",
        "private-brief-canary",
        "--caused-by",
        &format!("operator:{old}:{file}:{q}:{digest}"),
    ])));
    let pending = read(Some(&initial));
    assert!(pending["comparison"]["invalidated"]
        .to_string()
        .contains("brief"));
    assert_eq!(pending["operator_corrections"][0]["standing"], "operative");
    let record = |kind: &str, receipt: &str| {
        let mut cmd = repo.arc(&repo.root);
        cmd.args([
            "run",
            "correction",
            &id,
            &live,
            kind,
            "--brief-event",
            &new,
            "--binding-event",
            &binding,
            "--evidence",
            receipt,
        ]);
        cmd
    };
    let check = |prior: &serde_json::Value, changed: &str, delivery: &str, result: &str| {
        for session in ["session-a", "replacement-canary"] {
            let view = compared(&repo, &repo.root, &[&id], session, Some(prior));
            let changes = view["comparison"]["invalidated"].as_array().unwrap();
            for name in [
                "correction-standing",
                "correction-delivery",
                "correction-result",
            ] {
                assert_eq!(changes.iter().any(|v| v == name), name == changed, "{view}");
            }
            let link = &view["runs"][0]["operator_correction"];
            assert_eq!(link["brief"], new);
            assert_eq!(link["delivery"], delivery);
            assert_eq!(link["result"], result);
        }
    };
    stdout(&mut record("delivered", "send-1"));
    check(&pending, "correction-delivery", "unconfirmed", "open");
    let sent = read(None);
    stdout(&mut record("acknowledged", "ack-1"));
    check(&sent, "correction-delivery", "acknowledged", "open");
    let acknowledged = read(None);
    let ending = event_id(&stdout(repo.arc(&repo.root).args([
        "run",
        "end",
        &live,
        "--outcome",
        "completed",
    ])));
    check(&acknowledged, "correction-result", "acknowledged", "stale");
    let stale = read(None);
    assert!(stale["gaps"].to_string().contains("correction-follow-up"));
    stdout(record("result", "completed-1").args(["--ending-event", &ending]));
    check(
        &stale,
        "correction-result",
        "acknowledged",
        "reported-current",
    );
    let operative = read(None);
    stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "retract",
                &file,
                "--target",
                &format!("answer:{q}"),
                "--body-file",
                "-",
            ])
            .write_stdin("withdraw\n"),
    );
    for session in ["session-a", "replacement-canary"] {
        let view = compared(&repo, &repo.root, &[&id], session, Some(&operative));
        let changes = view["comparison"]["invalidated"].to_string();
        assert!(
            changes.contains("correction-standing")
                && changes.contains("correction-result")
                && !changes.contains("correction-delivery"),
            "{view}"
        );
        assert_eq!(
            view["operator_corrections"][0]["standing"],
            "withdrawn-or-changed"
        );
        assert_eq!(
            view["runs"][0]["operator_correction"]["result"],
            "historical"
        );
        assert!(view["gaps"]
            .to_string()
            .contains("operator-ruling-unconfirmed"));
    }
    let scoped = compared(
        &repo,
        &repo.root,
        &["--subject-only", &id],
        "session-a",
        None,
    );
    assert!(scoped["gaps"]
        .to_string()
        .contains("operator-corrections-unchecked"));
    assert!(!scoped["observation"]["facts"]
        .to_string()
        .contains("correction"));
}

#[test]
fn history_rewrite_grouped_subcommands_preserve_map_mode_and_dispatch() {
    let repo = Repo::new();
    let history_map = stdout(repo.arc(&repo.root).args(["history"]));
    assert!(history_map.lines().count() <= 30, "{history_map}");
    for name in ["rewrite", "resolve", "withdraw"] {
        assert!(
            history_map.contains(name),
            "history map missing {name}:\n{history_map}"
        );
    }

    // Bare `arc history rewrite` still requires either --map/--reason or a subcommand.
    repo.arc(&repo.root)
        .args(["history", "rewrite"])
        .assert()
        .code(2);

    // Mixing map flags with a subcommand is rejected cleanly.
    repo.arc(&repo.root)
        .args([
            "history", "rewrite", "--map", "m.txt", "--reason", "why", "sign",
        ])
        .assert()
        .code(2);

    let opened = stdout(repo.arc(&repo.root).args(["begin", "hist-rw"]));
    let wt = PathBuf::from(
        opened
            .lines()
            .find_map(|line| line.strip_prefix("worktree: "))
            .expect("begin should print worktree path")
            .trim(),
    );
    repo.commit(&wt, "a.txt", "one\n", "feat: one");
    let old_head = repo.head(&wt);
    let grouped_sign = repo
        .arc(&wt)
        .args(["history", "rewrite", "sign", "--dry-run", "--no-sign"])
        .output()
        .unwrap();
    assert!(grouped_sign.status.success(), "{grouped_sign:?}");

    let grouped_trailers = repo
        .arc(&wt)
        .args([
            "history",
            "rewrite",
            "trailers",
            "--sync",
            "--dry-run",
            "--no-sign",
        ])
        .output()
        .unwrap();
    assert!(grouped_trailers.status.success(), "{grouped_trailers:?}");

    // Existing map mode remains intact.
    repo.commit(&wt, "a.txt", "two\n", "feat: two");
    let new_head = repo.head(&wt);
    let map_file = repo.home.join("map.txt");
    fs::write(&map_file, format!("{old_head} {new_head}\n")).unwrap();
    repo.arc(&repo.root)
        .args([
            "history",
            "rewrite",
            "--map",
            map_file.to_str().unwrap(),
            "--reason",
            "preserve map mode",
        ])
        .assert()
        .success();
    let resolved = stdout(repo.arc(&repo.root).args(["history", "resolve", &old_head]));
    assert_eq!(resolved.trim(), format!("{old_head} → {new_head}"));
}

fn write_t3_bind_fixture(t3_home: &Path, env_id: &str) {
    let userdata = t3_home.join("userdata");
    fs::create_dir_all(&userdata).unwrap();
    fs::write(userdata.join("environment-id"), format!("{env_id}\n")).unwrap();
    let db = userdata.join("statev2.sqlite");
    let _ = fs::remove_file(&db);
    let sql = "
        CREATE TABLE orchestration_v2_projection_threads (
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
            ('lead-1', 'Lead thread', 'codex', 'pt-lead', NULL, '2026-12-20T00:00:00Z', '{}'),
            ('child:delegated%3A1', 'Child task', 'codex', 'pt-child', NULL, '2026-12-20T00:01:00Z', '{}'),
            ('child-fork', 'Forked child', 'codex', 'pt-fork', NULL, '2026-12-20T00:02:00Z', '{\"forkedFrom\":{\"driver\":\"codex\",\"nativeId\":\"lead-sess\"}}'),
            ('child-unproj', 'Unprojected child', 'codex', NULL, NULL, '2026-12-20T00:03:00Z', '{}'),
            ('child-ambig', 'Ambiguous child', 'codex', 'pt-ambig-1', NULL, '2026-12-20T00:04:00Z', '{}');

        INSERT INTO orchestration_v2_projection_provider_threads VALUES
            ('pt-lead', 'lead-1', 1, '{\"nativeThreadRef\":{\"driver\":\"codex\",\"nativeId\":\"lead-sess\"}}'),
            ('pt-child', 'child:delegated%3A1', 1, '{\"nativeThreadRef\":{\"driver\":\"codex\",\"nativeId\":\"child-sess\"}}'),
            ('pt-fork', 'child-fork', 1, '{\"nativeThreadRef\":{\"driver\":\"codex\",\"nativeId\":\"fork-sess\"}}'),
            ('pt-ambig-1', 'child-ambig', 1, '{\"nativeThreadRef\":{\"driver\":\"codex\",\"nativeId\":\"ambig-a\"}}'),
            ('pt-ambig-2', 'child-ambig', 2, '{\"nativeThreadRef\":{\"driver\":\"claudeAgent\",\"nativeId\":\"ambig-b\"}}');

        INSERT INTO orchestration_v2_projection_subagents VALUES
            ('sub-child', 'lead-1', 'run-1', 'pt-lead', 'child:delegated%3A1', 'app_owned', 'running', '2026-12-20T00:01:00Z', NULL, '2026-12-20T00:01:00Z', 'codex', 'inst-1', 'pending'),
            ('sub-fork', 'lead-1', 'run-2', 'pt-lead', 'child-fork', 'app_owned', 'completed', '2026-12-20T00:02:00Z', '2026-12-20T00:02:30Z', '2026-12-20T00:02:30Z', 'codex', 'inst-1', 'delivered');
    ";
    let status = Command::new("sqlite3")
        .arg(&db)
        .arg(sql)
        .status()
        .expect("sqlite3 must be installed for T3 bind tests");
    assert!(status.success(), "failed to seed T3 bind fixture");
}

#[test]
fn t3_run_bind_resolves_child_writes_ordinary_run_bound_and_lists_advisory_hints() {
    let repo = Repo::new();
    let t3_home = repo.home.join("t3-store");
    let env_id = "11111111-2222-4333-8444-555555555555";
    write_t3_bind_fixture(&t3_home, env_id);

    let (change, wt, _) = change_with_patchset(&repo, "t3-bind-change");
    let d1 = dispatch_against(&repo, "--change", &change);
    let child_link = format!("t3-thread://v2/{env_id}/child:delegated%3A1");

    // Associate the change with lead-1 by dispatching from lead-sess.
    let d_lead = event_id(&stdout(
        repo.arc(&wt)
            .env("ARC_HARNESS", "codex")
            .env("ARC_SESSION", "lead-sess")
            .args([
                "run",
                "dispatch",
                "--route",
                "codex:gpt-5.6-luna#high",
                "--worktree",
                wt.to_str().unwrap(),
                "--change",
                &change,
            ]),
    ));
    let _ = stdout(repo.arc(&repo.root).env("T3CODE_HOME", &t3_home).args([
        "run",
        "bind",
        &d_lead,
        "--t3",
        &format!("t3-thread://v2/{env_id}/lead-1"),
    ]));

    // Outside T3, run list emits no advisory delegate noise.
    let no_t3_json = json_stdout(repo.arc(&repo.root).args(["run", "list", "--json"]));
    assert!(no_t3_json.get("t3_delegates").is_none(), "{no_t3_json}");
    let no_t3_text = stdout(repo.arc(&repo.root).args(["run", "list"]));
    assert!(!no_t3_text.contains("t3 delegates"), "{no_t3_text}");

    // With T3 store present, run list surfaces advisory unbound delegates and exact bind hint.
    let expected_hint = format!("arc run bind {d1} --t3 {child_link}");
    let with_t3_json = json_stdout(
        repo.arc(&repo.root)
            .env("T3CODE_HOME", &t3_home)
            .args(["run", "list", "--json"]),
    );
    let delegates = with_t3_json["t3_delegates"].as_array().unwrap();
    assert_eq!(delegates.len(), 2, "{with_t3_json}");
    let child_adv = delegates
        .iter()
        .find(|d| d["subagent_id"] == "sub-child")
        .expect("sub-child advisory present");
    assert_eq!(child_adv["authoritative"], false);
    assert_eq!(child_adv["basis"], "t3-projection");
    assert_eq!(child_adv["bind_hint"], expected_hint);

    let with_t3_text = stdout(
        repo.arc(&repo.root)
            .env("T3CODE_HOME", &t3_home)
            .args(["run", "list"]),
    );
    assert!(
        with_t3_text.contains("t3 delegates (advisory, t3-projection, authoritative: false):"),
        "{with_t3_text}"
    );
    assert!(with_t3_text.contains(&expected_hint), "{with_t3_text}");

    // Flag conflicts are rejected before any ledger read/write.
    for bad_args in [
        vec![
            "run",
            "bind",
            &d1,
            "--t3",
            &child_link,
            "--executor-harness",
            "codex",
        ],
        vec![
            "run",
            "bind",
            &d1,
            "--t3",
            &child_link,
            "--executor-session",
            "x",
        ],
        vec!["run", "bind", &d1, "--t3", &child_link, "--handle", "h"],
    ] {
        repo.arc(&repo.root)
            .env("T3CODE_HOME", &t3_home)
            .args(&bad_args)
            .assert()
            .failure();
    }

    // Explicit refusals for invalid/missing/mismatched/unprojected/ambiguous inputs.
    let empty_home = repo.home.join("empty-t3");
    let empty_bin = repo.home.join("empty-bin");
    fs::create_dir_all(&empty_home).unwrap();
    fs::create_dir_all(&empty_bin).unwrap();
    let cases = [
        (
            "child:delegated%3A1",
            t3_home.as_path(),
            None,
            "bare thread ids",
        ),
        (
            "t3-thread://v1/child:delegated%3A1",
            t3_home.as_path(),
            None,
            "v1 links",
        ),
        (
            &child_link,
            empty_home.as_path(),
            None,
            "no T3 store exists",
        ),
        (&child_link, t3_home.as_path(), Some(&empty_bin), "sqlite3"),
        (
            "t3-thread://v2/wrong-env/child:delegated%3A1",
            t3_home.as_path(),
            None,
            "environment mismatch",
        ),
        (
            &format!("t3-thread://v2/{env_id}/missing-child"),
            t3_home.as_path(),
            None,
            "not found",
        ),
        (
            &format!("t3-thread://v2/{env_id}/child-unproj"),
            t3_home.as_path(),
            None,
            "no native session projected",
        ),
        (
            &format!("t3-thread://v2/{env_id}/child-ambig"),
            t3_home.as_path(),
            None,
            "ambiguous",
        ),
    ];
    for (link, home, path_override, expected) in cases {
        let mut cmd = repo.arc(&repo.root);
        cmd.env("T3CODE_HOME", home);
        if let Some(bin) = path_override {
            cmd.env("PATH", bin);
        }
        let out = cmd
            .args(["run", "bind", &d1, "--t3", link])
            .output()
            .unwrap();
        assert!(
            !out.status.success(),
            "expected refusal for {link} ({expected})"
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains(expected),
            "expected {expected:?} in stderr for {link}, got: {stderr}"
        );
    }

    // Bind the child via --t3: writes an ordinary RunBound event, no extra RunDispatched.
    let bound_out = stdout(repo.arc(&repo.root).env("T3CODE_HOME", &t3_home).args([
        "run",
        "bind",
        &d1,
        "--t3",
        &child_link,
    ]));
    assert!(
        bound_out.contains("run bound: codex session child-sess"),
        "{bound_out}"
    );
    assert!(
        bound_out.contains(&format!("handle: {child_link}")),
        "{bound_out}"
    );
    let bound_id = event_id(&bound_out);

    // Repeating the same --t3 bind converges idempotently.
    let retry_out = stdout(repo.arc(&repo.root).env("T3CODE_HOME", &t3_home).args([
        "run",
        "bind",
        &d1,
        "--t3",
        &child_link,
    ]));
    assert!(
        retry_out.contains("run already bound: codex session child-sess"),
        "{retry_out}"
    );
    assert_eq!(event_id(&retry_out), bound_id);

    // Verify stored event payload is an ordinary run-bound event with no new fields.
    let raw_path = repo
        .root
        .join(format!(".git/arc/repository/events/{bound_id}.json"));
    let raw_event: serde_json::Value =
        serde_json::from_slice(&fs::read(raw_path).unwrap()).unwrap();
    assert_eq!(raw_event["event_type"], "run-bound");
    assert_eq!(raw_event["executor_harness"], "codex");
    assert_eq!(raw_event["executor_session"], "child-sess");
    assert_eq!(raw_event["handle"], child_link);
    assert!(raw_event.get("parent_session").is_none() || raw_event["parent_session"].is_null());

    // Binding the forked child via short t3:<child> populates forked_from and canonical handle.
    let d_fork = dispatch_against(&repo, "--change", &change);
    let fork_out = stdout(repo.arc(&repo.root).env("T3CODE_HOME", &t3_home).args([
        "run",
        "bind",
        &d_fork,
        "--t3",
        "t3:child-fork",
    ]));
    assert!(
        fork_out.contains("run bound: codex session fork-sess"),
        "{fork_out}"
    );
    let fork_event_id = event_id(&fork_out);
    let fork_event: serde_json::Value = serde_json::from_slice(
        &fs::read(
            repo.root
                .join(format!(".git/arc/repository/events/{fork_event_id}.json")),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(fork_event["event_type"], "run-bound");
    assert_eq!(
        fork_event["handle"],
        format!("t3-thread://v2/{env_id}/child-fork")
    );
    assert_eq!(fork_event["forked_from"], "lead-sess");

    // Once both delegates are bound, run list carries zero extra dispatches and omits t3_delegates.
    let after_json = json_stdout(
        repo.arc(&repo.root)
            .env("T3CODE_HOME", &t3_home)
            .args(["run", "list", "--json"]),
    );
    assert_eq!(
        after_json["runs"].as_array().unwrap().len(),
        3,
        "{after_json}"
    );
    assert!(after_json.get("t3_delegates").is_none(), "{after_json}");
}
