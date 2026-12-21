//! `arc cost evidence` writes the evidence `arc cost show` divides its
//! sessions by as a `tapes-attribution-evidence/1` file. Each test builds a
//! synthetic ledger and Pi recordings, named as Pi names them, and moves the
//! ledger events to fixed instants, so every record's expected content is
//! known.

use super::common::*;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

const EXECUTOR: &str = "019a0000-0000-7000-8000-00000000000e";
const OTHER_EXECUTOR: &str = "019a0000-0000-7000-8000-00000000000f";
const CALLER: &str = "019a0000-0000-7000-8000-0000000000c1";
const REVIEWER: &str = "019a0000-0000-7000-8000-0000000000e1";

fn at(clock: &str) -> String {
    format!("2026-01-01T{clock}Z")
}

fn event_id(output: &str) -> String {
    output
        .lines()
        .find_map(|line| line.strip_prefix("event: "))
        .expect("command output should contain an event id")
        .to_string()
}

/// A Pi recording, named as Pi names one, whose assistant requests each
/// record `input` uncached tokens at their own instant.
fn pi_session(repo: &Repo, id: &str, requests: &[(&str, u64)]) {
    let path = repo
        .home
        .join(".pi/agent/sessions/--fixture-project--")
        .join(format!("2026-01-01T07-00-00-000Z_{id}.jsonl"));
    let mut lines = vec![
        json!({"type": "session", "version": 3, "id": id, "timestamp": at("07:00:00"), "cwd": "/fixture/project"}),
        json!({"type": "message", "id": "user-0", "parentId": null, "timestamp": at("07:00:01"),
            "message": {"role": "user", "timestamp": 1767250801000u64, "content": [{"type": "text", "text": "Work."}]}}),
    ];
    let mut parent = "user-0".to_string();
    for (n, (clock, input)) in requests.iter().enumerate() {
        let entry = format!("assistant-{n}");
        lines.push(json!({"type": "message", "id": entry, "parentId": parent, "timestamp": at(clock),
            "message": {"role": "assistant", "timestamp": 1767250802000u64, "provider": "fixture", "model": "fixture-model",
                "usage": {"input": input, "output": 200, "cacheRead": 400, "cacheWrite": 0, "totalTokens": input + 600,
                    "cost": {"total": *input as f64 / 1000.0}},
                "content": [{"type": "text", "text": "Done."}]}}));
        parent = entry;
    }
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let body: String = lines.iter().map(|line| format!("{line}\n")).collect();
    fs::write(path, body).unwrap();
}

/// Move a ledger event, wherever it is stored, to `instant`.
fn retime(repo: &Repo, id: &str, instant: &str) {
    let name = format!("{id}.json");
    let mut pending = vec![repo.root.join(".git/arc")];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else if path.file_name().is_some_and(|file| file == name.as_str()) {
                let mut event: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                event["created_at"] = json!(instant);
                fs::write(&path, serde_json::to_vec(&event).unwrap()).unwrap();
                return;
            }
        }
    }
    panic!("no ledger event {id}");
}

/// `arc` naming no acting session.
fn anonymous(repo: &Repo, cwd: &Path) -> AssertCommand {
    let mut command = repo.arc(cwd);
    command.env_remove("ARC_HARNESS").env_remove("ARC_SESSION");
    command
}

fn as_pi(repo: &Repo, session: &str) -> AssertCommand {
    let mut command = repo.arc(&repo.root);
    command.env("ARC_HARNESS", "pi").env("ARC_SESSION", session);
    command
}

/// Move every event a change holds to `clock`.
fn settle(repo: &Repo, change: &str, clock: &str) {
    for entry in fs::read_dir(event_dir(repo, change)).unwrap() {
        let path = entry.unwrap().path();
        let id = path.file_stem().unwrap().to_str().unwrap().to_string();
        retime(repo, &id, &at(clock));
    }
}

/// A change opened and snapshotted naming no session, its events moved to
/// 06:00 before any recording begins.
fn change(repo: &Repo, slug: &str) -> String {
    let change = opened_change_id(&stdout(anonymous(repo, &repo.root).args(["begin", slug])));
    let worktree = repo.home.join(".worktrees").join(format!("repo-{slug}"));
    repo.commit(
        &worktree,
        &format!("{slug}.txt"),
        "x\n",
        &format!("feat: {slug}"),
    );
    stdout(anonymous(repo, &worktree).args(["snapshot", slug]));
    settle(repo, &change, "06:00:00");
    change
}

/// A change opened, snapshotted, approved and integrated naming no session.
fn integrated(repo: &Repo, slug: &str) -> String {
    let change = change(repo, slug);
    anonymous(repo, &repo.root)
        .args(["review", slug, "--verdict", "approved"])
        .assert()
        .success();
    anonymous(repo, &repo.root)
        .args(["integrate", slug])
        .assert()
        .success();
    settle(repo, &change, "06:00:00");
    change
}

/// Dispatch a run for `change` at `start`, recorded by `caller`, bind it to
/// `executor`, and end it at `end` unless it stays open.
fn run(
    repo: &Repo,
    change: &str,
    executor: &str,
    start: &str,
    end: Option<&str>,
    caller: Option<&str>,
    handle: Option<&str>,
) -> String {
    let mut dispatch = match caller {
        Some(caller) => {
            let mut command = repo.arc(&repo.root);
            command
                .env("ARC_HARNESS", "claude")
                .env("ARC_SESSION", caller);
            command
        }
        None => anonymous(repo, &repo.root),
    };
    let dispatched = event_id(&stdout(dispatch.args([
        "run",
        "dispatch",
        "--route",
        "fixture-route",
        "--worktree",
        "/work/run",
        "--change",
        change,
    ])));
    retime(repo, &dispatched, &at(start));
    let mut bind = anonymous(repo, &repo.root);
    bind.args([
        "run",
        "bind",
        &dispatched,
        "--executor-harness",
        "pi",
        "--executor-session",
        executor,
    ]);
    if let Some(handle) = handle {
        bind.args(["--handle", handle]);
    }
    stdout(&mut bind);
    if let Some(end) = end {
        let ended = event_id(&stdout(anonymous(repo, &repo.root).args([
            "run",
            "end",
            &dispatched,
            "--outcome",
            "completed",
        ])));
        retime(repo, &ended, &at(end));
    }
    dispatched
}

/// The export of a selection: its standard output and its summary.
fn export(repo: &Repo, args: &[&str]) -> (String, String) {
    let output = repo
        .arc(&repo.root)
        .args(["run", "cost", "evidence"])
        .args(args)
        .assert()
        .success()
        .get_output()
        .clone();
    (
        String::from_utf8(output.stdout).unwrap(),
        String::from_utf8(output.stderr).unwrap(),
    )
}

fn lines(text: &str) -> Vec<Value> {
    text.lines()
        .map(|line| serde_json::from_str(line).expect("every line is a JSON object"))
        .collect()
}

/// The records of one kind that concern `session`, in file order.
fn records<'a>(file: &'a [Value], kind: &str, session: &str) -> Vec<&'a Value> {
    file.iter()
        .skip(1)
        .filter(|record| {
            record["kind"] == kind
                && (record["session"]["id"] == session || record["child"]["id"] == session)
        })
        .collect()
}

fn kinds(file: &[Value]) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for record in file.iter().skip(1) {
        *counts
            .entry(record["kind"].as_str().unwrap().to_string())
            .or_default() += 1;
    }
    counts
}

fn summary_line<'a>(summary: &'a str, prefix: &str) -> &'a str {
    summary
        .lines()
        .find_map(|line| line.strip_prefix(prefix))
        .unwrap_or_else(|| panic!("no `{prefix}` in {summary}"))
}

// Claim: an executor the ledger gives one run exports one binding naming
// its change, with no span, which tapes reads as the whole session. Rejects
// writing the run as a span, which would confine the session to the run's
// window.
#[test]
fn an_executor_with_one_run_exports_a_binding_without_a_span() {
    let repo = Repo::new();
    pi_session(&repo, EXECUTOR, &[("10:05:00", 10), ("10:15:00", 100)]);
    let change = change(&repo, "solo");
    run(
        &repo,
        &change,
        EXECUTOR,
        "10:00:00",
        Some("10:20:00"),
        None,
        None,
    );

    let (out, summary) = export(&repo, &[&change]);
    let file = lines(&out);
    let bindings = records(&file, "binding", EXECUTOR);
    assert_eq!(bindings.len(), 1, "{out}");
    let binding = bindings[0];
    assert!(binding.get("span").is_none(), "{binding}");
    assert_eq!(binding["session"], json!({"harness": "pi", "id": EXECUTOR}));
    assert_eq!(binding["work"]["label"], change.as_str());
    assert_eq!(binding["tier"], "bound");
    assert_eq!(binding["role"], "implementer");
    assert_eq!(kinds(&file), BTreeMap::from([("binding".to_string(), 1)]));
    assert_eq!(summary_line(&summary, "sessions: "), "1", "{summary}");
}

// Claim: an executor with two runs exports one binding per run, each with
// the span from its dispatch to its recorded end, whichever work the view
// selects: the session is divided by every run it served. Rejects exporting
// the session whole, which would hand both changes the entire session.
#[test]
fn an_executor_with_two_runs_exports_a_spanned_binding_per_run() {
    let repo = Repo::new();
    pi_session(
        &repo,
        EXECUTOR,
        &[("10:05:00", 1), ("10:35:00", 10), ("11:05:00", 100)],
    );
    let (first, second) = (change(&repo, "first"), change(&repo, "second"));
    run(
        &repo,
        &first,
        EXECUTOR,
        "10:00:00",
        Some("10:20:00"),
        None,
        None,
    );
    run(
        &repo,
        &second,
        EXECUTOR,
        "10:30:00",
        Some("11:00:00"),
        None,
        None,
    );

    // Selecting one change still writes both runs.
    for selection in [&[first.as_str()][..], &["--all"][..]] {
        let (out, _) = export(&repo, selection);
        let file = lines(&out);
        let bindings = records(&file, "binding", EXECUTOR);
        assert_eq!(bindings.len(), 2, "{out}");
        let spans: Vec<(&str, &str, &str)> = bindings
            .iter()
            .map(|binding| {
                (
                    binding["work"]["label"].as_str().unwrap(),
                    binding["span"]["from"].as_str().unwrap(),
                    binding["span"]["to"].as_str().unwrap(),
                )
            })
            .collect();
        let mut expected = vec![
            (
                first.as_str(),
                "2026-01-01T10:00:00Z",
                "2026-01-01T10:20:00Z",
            ),
            (
                second.as_str(),
                "2026-01-01T10:30:00Z",
                "2026-01-01T11:00:00Z",
            ),
        ];
        expected.sort_by_key(|(_, from, _)| *from);
        assert_eq!(spans, expected, "{out}");
        assert!(bindings
            .iter()
            .all(|binding| binding["role"] == "implementer" && binding["tier"] == "bound"));
    }
}

// Claim: a run that has no recorded end is exported with its span ending at
// the file's `written_at`, and the summary counts it. Rejects an open
// span, which the format has no way to state, and a span ending at its
// dispatch.
#[test]
fn an_open_run_ends_at_the_files_written_at() {
    let repo = Repo::new();
    pi_session(&repo, EXECUTOR, &[("10:05:00", 1), ("10:35:00", 10)]);
    let (first, second) = (change(&repo, "closed"), change(&repo, "open"));
    run(
        &repo,
        &first,
        EXECUTOR,
        "10:00:00",
        Some("10:20:00"),
        None,
        None,
    );
    run(&repo, &second, EXECUTOR, "10:30:00", None, None, None);

    let (out, summary) = export(&repo, &["--all"]);
    let file = lines(&out);
    let written_at = file[0]["written_at"].as_str().unwrap();
    let open = records(&file, "binding", EXECUTOR)
        .into_iter()
        .find(|binding| binding["work"]["label"] == second.as_str())
        .unwrap_or_else(|| panic!("no binding for the open run: {out}"));
    assert_eq!(open["span"]["from"], "2026-01-01T10:30:00Z", "{out}");
    assert_eq!(open["span"]["to"], written_at, "{out}");
    assert_eq!(
        summary_line(&summary, "runs still open: "),
        "1",
        "{summary}"
    );
}

/// A reviewer session that starts reviewing `change` at `start` and records
/// its verdict at `end`.
fn review(repo: &Repo, session: &str, change: &str, start: &str, end: &str) {
    let opened = event_id(&stdout(
        as_pi(repo, session).args(["review", change, "--start"]),
    ));
    retime(repo, &opened, &at(start));
    let verdict = event_id(&stdout(as_pi(repo, session).args([
        "review",
        change,
        "--verdict",
        "comment-only",
    ])));
    retime(repo, &verdict, &at(end));
}

// Claim: a participant acting on two changes exports one event per event it
// recorded, each with the role its kind gives it, and no binding. Rejects
// exporting it whole, which would hand both changes its entire session.
#[test]
fn a_participant_on_two_changes_exports_its_events() {
    let repo = Repo::new();
    pi_session(
        &repo,
        REVIEWER,
        &[("10:05:00", 1), ("10:35:00", 10), ("10:45:00", 100)],
    );
    let (first, second) = (change(&repo, "alpha"), change(&repo, "beta"));
    review(&repo, REVIEWER, &first, "10:00:00", "10:20:00");
    review(&repo, REVIEWER, &second, "10:30:00", "10:50:00");

    let (out, _) = export(&repo, &["--all"]);
    let file = lines(&out);
    assert!(records(&file, "binding", REVIEWER).is_empty(), "{out}");
    let events = records(&file, "event", REVIEWER);
    let seen: Vec<(&str, &str, &str)> = events
        .iter()
        .map(|event| {
            (
                event["work"]["label"].as_str().unwrap(),
                event["at"].as_str().unwrap(),
                event["role"].as_str().unwrap(),
            )
        })
        .collect();
    let mut expected = vec![
        (first.as_str(), "2026-01-01T10:00:00Z", "reviewer"),
        (first.as_str(), "2026-01-01T10:20:00Z", "reviewer"),
        (second.as_str(), "2026-01-01T10:30:00Z", "reviewer"),
        (second.as_str(), "2026-01-01T10:50:00Z", "reviewer"),
    ];
    expected.sort_by_key(|(_, at, _)| *at);
    assert_eq!(seen, expected, "{out}");
    assert!(events.iter().all(|event| event["tier"] == "bound"));
}

// Claim: a participant with one piece of work exports one binding with no
// span, carrying its role when its events give it one. Rejects exporting
// its events, which would let a stretch of its session go unplaced.
#[test]
fn a_participant_on_one_change_exports_a_whole_binding() {
    let repo = Repo::new();
    pi_session(&repo, REVIEWER, &[("10:05:00", 1), ("10:15:00", 10)]);
    let only = change(&repo, "only");
    review(&repo, REVIEWER, &only, "10:00:00", "10:20:00");

    let (out, _) = export(&repo, &["--all"]);
    let file = lines(&out);
    assert!(records(&file, "event", REVIEWER).is_empty(), "{out}");
    let bindings = records(&file, "binding", REVIEWER);
    assert_eq!(bindings.len(), 1, "{out}");
    assert!(bindings[0].get("span").is_none(), "{out}");
    assert_eq!(bindings[0]["work"]["label"], only.as_str());
    assert_eq!(bindings[0]["role"], "reviewer");
}

// Claim: an integrated change's work carries the commits `cost note` finds
// for it, as full object names, and a change with no commits carries its
// label alone. Rejects a commit list on a change that holds none, and
// abbreviated names.
#[test]
fn work_carries_the_commits_of_its_change_and_a_change_without_commits_its_label() {
    let repo = Repo::new();
    pi_session(&repo, EXECUTOR, &[("10:05:00", 1), ("10:35:00", 10)]);
    pi_session(&repo, OTHER_EXECUTOR, &[("10:05:00", 1)]);
    let landed = integrated(&repo, "landed");
    let bare = begin_without_checkout(&repo, "bare", &[]);
    settle(&repo, &bare, "06:00:00");
    run(
        &repo,
        &landed,
        EXECUTOR,
        "10:00:00",
        Some("10:20:00"),
        None,
        None,
    );
    run(
        &repo,
        &bare,
        OTHER_EXECUTOR,
        "10:00:00",
        Some("10:20:00"),
        None,
        None,
    );

    let (out, _) = export(&repo, &["--all"]);
    let file = lines(&out);
    let work_of =
        |session: &str| -> Value { records(&file, "binding", session)[0]["work"].clone() };
    let landed_work = work_of(EXECUTOR);
    let commits: Vec<&str> = landed_work["commits"]
        .as_array()
        .unwrap_or_else(|| panic!("no commits: {landed_work}"))
        .iter()
        .map(|commit| commit.as_str().unwrap())
        .collect();
    assert!(!commits.is_empty());
    assert!(
        commits
            .iter()
            .all(|commit| commit.len() == 40 && commit.bytes().all(|b| b.is_ascii_hexdigit())),
        "{commits:?}"
    );
    let integration = git_out(&repo.root, &["rev-parse", "HEAD"]);
    assert!(commits.contains(&integration.trim()), "{commits:?}");
    for commit in &commits {
        git(&repo.root, &["cat-file", "-e", commit]);
    }
    assert_eq!(work_of(OTHER_EXECUTOR), json!({"label": bare}), "{out}");
}

// Claim: the repository is the `origin` remote URL without any credential
// it carries, in its user information, query or fragment, and is left out
// when there is no origin or it names a place on this machine, whatever the
// scheme's case. Rejects writing a local path or a token.
#[test]
fn the_repository_is_the_origin_url_without_credentials_and_never_a_local_path() {
    let repo = Repo::new();
    pi_session(&repo, EXECUTOR, &[("10:05:00", 1)]);
    let change = change(&repo, "origin");
    run(
        &repo,
        &change,
        EXECUTOR,
        "10:00:00",
        Some("10:20:00"),
        None,
        None,
    );
    let repository = |out: &str| lines(out)[1]["work"].get("repository").cloned();

    let (out, _) = export(&repo, &["--all"]);
    assert_eq!(repository(&out), None, "{out}");

    git(
        &repo.root,
        &[
            "remote",
            "add",
            "origin",
            "https://user:secret-token@example.com/owner/project.git",
        ],
    );
    let (out, _) = export(&repo, &["--all"]);
    assert_eq!(
        repository(&out),
        Some(json!("https://example.com/owner/project.git")),
        "{out}"
    );
    assert!(
        !out.contains("secret-token") && !out.contains("user:"),
        "{out}"
    );

    for (url, kept) in [
        (
            "https://example.com/owner/project.git?access_token=query-token#fragment-token",
            "https://example.com/owner/project.git",
        ),
        (
            "https://example.com?access_token=query-token/owner",
            "https://example.com/",
        ),
    ] {
        git(&repo.root, &["remote", "set-url", "origin", url]);
        let (out, _) = export(&repo, &["--all"]);
        assert_eq!(repository(&out), Some(json!(kept)), "{url}: {out}");
        assert!(
            !out.contains("query-token") && !out.contains("fragment-token"),
            "{out}"
        );
    }

    git(
        &repo.root,
        &[
            "remote",
            "set-url",
            "origin",
            "git@example.com:owner/project.git",
        ],
    );
    let (out, _) = export(&repo, &["--all"]);
    assert_eq!(
        repository(&out),
        Some(json!("git@example.com:owner/project.git")),
        "{out}"
    );

    for local in [
        repo.home.to_str().unwrap(),
        "file:///srv/project.git",
        "FILE://localhost/srv/project.git",
    ] {
        git(&repo.root, &["remote", "set-url", "origin", local]);
        let (out, _) = export(&repo, &["--all"]);
        assert_eq!(repository(&out), None, "{local}: {out}");
        assert!(
            !out.contains(&repo.home.to_string_lossy().to_string()),
            "{out}"
        );
    }
}

// Claim: a dispatch that records the session which made it and the executor
// it bound writes one lineage record per distinct pair, at the earliest
// dispatch, with the run's handle and the work as subject; a resumed run
// repeats no pair. Rejects one record per dispatch, and a record for a
// dispatch that names no caller.
#[test]
fn lineage_is_one_record_per_distinct_pair() {
    let repo = Repo::new();
    pi_session(
        &repo,
        EXECUTOR,
        &[("10:05:00", 1), ("10:35:00", 10), ("11:05:00", 100)],
    );
    pi_session(&repo, OTHER_EXECUTOR, &[("12:05:00", 1)]);
    let (first, second) = (change(&repo, "left"), change(&repo, "right"));
    run(
        &repo,
        &first,
        EXECUTOR,
        "10:00:00",
        Some("10:20:00"),
        Some(CALLER),
        Some("handle-one"),
    );
    run(
        &repo,
        &second,
        EXECUTOR,
        "10:30:00",
        Some("11:00:00"),
        Some(CALLER),
        Some("handle-two"),
    );
    run(
        &repo,
        &first,
        OTHER_EXECUTOR,
        "12:00:00",
        Some("12:20:00"),
        Some(CALLER),
        None,
    );

    let (out, summary) = export(&repo, &["--all"]);
    let file = lines(&out);
    let launches: Vec<&Value> = file
        .iter()
        .skip(1)
        .filter(|record| record["kind"] == "lineage")
        .collect();
    assert_eq!(launches.len(), 2, "{out}");
    let by_child = |child: &str| {
        launches
            .iter()
            .find(|record| record["child"]["id"] == child)
            .copied()
            .unwrap_or_else(|| panic!("no lineage for {child}: {out}"))
    };
    let launch = by_child(EXECUTOR);
    assert_eq!(launch["parent"], json!({"harness": "claude", "id": CALLER}));
    assert_eq!(launch["child"], json!({"harness": "pi", "id": EXECUTOR}));
    assert_eq!(launch["tier"], "bound");
    assert_eq!(launch["at"], "2026-01-01T10:00:00Z");
    assert_eq!(launch["label"], "handle-one");
    assert_eq!(launch["subject"], first.as_str());
    let other = by_child(OTHER_EXECUTOR);
    assert!(other.get("label").is_none(), "{other}");
    assert_eq!(other["at"], "2026-01-01T12:00:00Z");
    // The caller has no recording: it is named without a figure and writes
    // no binding.
    assert!(records(&file, "binding", CALLER).is_empty(), "{out}");
    assert_eq!(summary_line(&summary, "sessions without a figure: "), "1");
    assert_eq!(
        summary_line(&summary, "records: "),
        "3 binding, 0 event, 2 lineage",
        "{summary}"
    );
}

// Claim: a session the view gives no figure writes no record and is counted
// on standard error. Rejects a binding for a session nothing measured.
#[test]
fn a_session_without_a_figure_writes_nothing_and_is_counted() {
    let repo = Repo::new();
    pi_session(&repo, EXECUTOR, &[("10:05:00", 1)]);
    let change = change(&repo, "missing");
    run(
        &repo,
        &change,
        EXECUTOR,
        "10:00:00",
        Some("10:20:00"),
        None,
        None,
    );
    run(
        &repo,
        &change,
        OTHER_EXECUTOR,
        "10:00:00",
        Some("10:20:00"),
        None,
        None,
    );

    let (out, summary) = export(&repo, &["--all"]);
    let file = lines(&out);
    assert!(
        records(&file, "binding", OTHER_EXECUTOR).is_empty(),
        "{out}"
    );
    assert_eq!(records(&file, "binding", EXECUTOR).len(), 1, "{out}");
    assert_eq!(summary_line(&summary, "sessions without a figure: "), "1");
    assert_eq!(summary_line(&summary, "sessions: "), "1");
}

fn rfc3339(text: &str) -> bool {
    chrono::DateTime::parse_from_rfc3339(text).is_ok()
}

fn session_ref(value: &Value) -> bool {
    ["claude", "codex", "pi", "opencode"].contains(&value["harness"].as_str().unwrap_or_default())
        && !value["id"].as_str().unwrap_or_default().is_empty()
}

// Claim: the file is a conformant `tapes-attribution-evidence/1` file: the
// header comes first, every record carries the fields its kind requires, and
// two exports of an unchanged ledger differ only in `written_at`. Rejects a
// missing header, a record lacking a required field, and an export that
// orders or times its records differently on a second run.
#[test]
fn the_export_conforms_to_the_format_and_is_deterministic() {
    let repo = Repo::new();
    pi_session(
        &repo,
        EXECUTOR,
        &[("10:05:00", 1), ("10:35:00", 10), ("11:05:00", 100)],
    );
    pi_session(&repo, REVIEWER, &[("10:05:00", 1), ("10:35:00", 10)]);
    let (first, second, landed) = (
        change(&repo, "one"),
        change(&repo, "two"),
        integrated(&repo, "landed"),
    );
    run(
        &repo,
        &first,
        EXECUTOR,
        "10:00:00",
        Some("10:20:00"),
        Some(CALLER),
        Some("handle"),
    );
    run(
        &repo,
        &landed,
        EXECUTOR,
        "10:30:00",
        Some("11:00:00"),
        Some(CALLER),
        None,
    );
    review(&repo, REVIEWER, &first, "10:00:00", "10:20:00");
    review(&repo, REVIEWER, &second, "10:30:00", "10:50:00");

    let (out, _) = export(&repo, &["--all"]);
    let file = lines(&out);
    let header = &file[0];
    assert_eq!(header["schema"], "tapes-attribution-evidence/1");
    assert_eq!(
        header["producer"],
        format!("arc/{}", env!("CARGO_PKG_VERSION"))
    );
    assert!(rfc3339(header["written_at"].as_str().unwrap()), "{header}");
    assert!(file
        .iter()
        .skip(1)
        .all(|record| record.get("schema").is_none()));
    assert_eq!(
        kinds(&file),
        BTreeMap::from([
            ("binding".to_string(), 2),
            ("event".to_string(), 4),
            ("lineage".to_string(), 1),
        ]),
        "{out}"
    );

    let mut commits: BTreeMap<String, Value> = BTreeMap::new();
    for record in file.iter().skip(1) {
        assert_eq!(record["tier"], "bound", "{record}");
        match record["kind"].as_str().unwrap() {
            "lineage" => {
                assert!(session_ref(&record["parent"]) && session_ref(&record["child"]));
                assert_ne!(record["parent"], record["child"]);
                assert!(rfc3339(record["at"].as_str().unwrap()));
            }
            kind => {
                assert!(session_ref(&record["session"]), "{record}");
                let work = &record["work"];
                let label = work["label"].as_str().unwrap();
                assert!(
                    !label.is_empty() && work.get("commits").is_some(),
                    "{record}"
                );
                // Records naming one label name the same commits.
                let held = commits
                    .entry(label.to_string())
                    .or_insert_with(|| work["commits"].clone());
                assert_eq!(held, &work["commits"], "{record}");
                if kind == "event" {
                    assert!(rfc3339(record["at"].as_str().unwrap()), "{record}");
                } else if let Some(span) = record.get("span") {
                    let (from, to) = (span["from"].as_str().unwrap(), span["to"].as_str().unwrap());
                    assert!(rfc3339(from) && rfc3339(to) && from <= to, "{record}");
                }
            }
        }
    }

    let (again, _) = export(&repo, &["--all"]);
    let strip = |text: &str| {
        let mut file = lines(text);
        file[0].as_object_mut().unwrap().remove("written_at");
        file
    };
    assert_eq!(strip(&out), strip(&again));
    assert_eq!(
        out.lines().skip(1).collect::<Vec<_>>(),
        again.lines().skip(1).collect::<Vec<_>>()
    );
}

/// Every file under `root`, by path, with its bytes' digest.
fn tree(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                files.insert(
                    path.clone(),
                    Sha256::digest(fs::read(&path).unwrap()).to_vec(),
                );
            }
        }
    }
    files
}

// Claim: the export writes no ledger event and changes nothing under the
// ledger or the sandbox. Rejects an export that records its read.
#[test]
fn the_export_leaves_the_ledger_byte_identical() {
    let repo = Repo::new();
    pi_session(&repo, EXECUTOR, &[("10:05:00", 1), ("10:35:00", 10)]);
    pi_session(&repo, REVIEWER, &[("10:05:00", 1), ("10:35:00", 10)]);
    let (first, second) = (change(&repo, "ledger-a"), change(&repo, "ledger-b"));
    run(
        &repo,
        &first,
        EXECUTOR,
        "10:00:00",
        Some("10:20:00"),
        Some(CALLER),
        None,
    );
    run(
        &repo,
        &second,
        EXECUTOR,
        "10:30:00",
        None,
        Some(CALLER),
        None,
    );
    review(&repo, REVIEWER, &first, "10:00:00", "10:20:00");
    review(&repo, REVIEWER, &second, "10:30:00", "10:50:00");

    let ledger = repo.root.join(".git/arc");
    let before = (tree(&ledger), tree(&repo.home.join(".local")));
    let (out, _) = export(&repo, &["--all"]);
    assert!(out.lines().count() > 1);
    let after = (tree(&ledger), tree(&repo.home.join(".local")));
    assert!(
        before == after,
        "the export changed the ledger or the sandbox"
    );
}

// Claim: a journal artifact selects the dispatches made for it, and its work
// is the artifact's filename with no commits. Rejects naming the work by a
// local path or leaving the run out.
#[test]
fn a_journal_artifact_is_named_by_its_file() {
    let repo = Repo::new();
    pi_session(&repo, EXECUTOR, &[("10:05:00", 1)]);
    let (_, file) = journal_artifact(&repo, "plan-topic", "plan", "A plan.\n");
    let mut dispatch = anonymous(&repo, &repo.root);
    let dispatched = event_id(&stdout(dispatch.args([
        "run",
        "dispatch",
        "--route",
        "fixture-route",
        "--worktree",
        "/work/run",
        "--journal",
        &file,
    ])));
    retime(&repo, &dispatched, &at("10:00:00"));
    stdout(anonymous(&repo, &repo.root).args([
        "run",
        "bind",
        &dispatched,
        "--executor-harness",
        "pi",
        "--executor-session",
        EXECUTOR,
    ]));

    let (out, _) = export(&repo, &[&file]);
    let evidence = lines(&out);
    let bindings = records(&evidence, "binding", EXECUTOR);
    assert_eq!(bindings.len(), 1, "{out}");
    assert_eq!(bindings[0]["work"], json!({"label": file}), "{out}");
}

// Claim: the command needs a selection, as `cost show` does. Rejects an
// export of the whole ledger from a bare invocation.
#[test]
fn a_bare_export_is_refused() {
    let repo = Repo::new();
    repo.arc(&repo.root)
        .args(["run", "cost", "evidence"])
        .assert()
        .failure();
}

/// The branch a change was begun on, found by its slug.
fn branch_of(repo: &Repo, slug: &str) -> String {
    git_out(
        &repo.root,
        &["branch", "--list", "--format=%(refname:short)"],
    )
    .lines()
    .find(|branch| branch.contains(slug))
    .unwrap_or_else(|| panic!("no branch for {slug}"))
    .to_string()
}

/// A change begun from the target and snapshotted after its worktree took
/// `below`'s branch, with `own` commits of its own on top: its patchset
/// range holds everything `below` holds.
fn stacked(repo: &Repo, slug: &str, below: &str, own: bool) -> String {
    let change = opened_change_id(&stdout(anonymous(repo, &repo.root).args(["begin", slug])));
    let worktree = repo.home.join(".worktrees").join(format!("repo-{slug}"));
    git(&worktree, &["merge", "--ff-only", &branch_of(repo, below)]);
    if own {
        repo.commit(
            &worktree,
            &format!("{slug}.txt"),
            "x\n",
            &format!("feat: {slug}"),
        );
    }
    stdout(anonymous(repo, &worktree).args(["snapshot", slug]));
    settle(repo, &change, "06:00:00");
    change
}

/// Approve and integrate the change `slug` names.
fn land(repo: &Repo, slug: &str, change: &str) {
    anonymous(repo, &repo.root)
        .args(["review", slug, "--verdict", "approved"])
        .assert()
        .success();
    anonymous(repo, &repo.root)
        .args(["integrate", slug])
        .assert()
        .success();
    settle(repo, change, "06:00:00");
}

fn head_of(repo: &Repo, slug: &str) -> String {
    git_out(&repo.root, &["rev-parse", &branch_of(repo, slug)])
        .trim()
        .to_string()
}

/// The commits a change's work carries in the export, by session.
fn commits_of(file: &[Value], session: &str) -> Vec<String> {
    let mut commits: Vec<String> = records(file, "binding", session)[0]["work"]["commits"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|commit| commit.as_str().unwrap().to_string())
        .collect();
    commits.sort();
    commits
}

/// A lower and an upper change, each with an executor run so both are
/// exported.
fn run_both(repo: &Repo, lower: &str, upper: &str) {
    pi_session(repo, EXECUTOR, &[("10:05:00", 1)]);
    pi_session(repo, OTHER_EXECUTOR, &[("10:05:00", 1)]);
    for (change, executor) in [(lower, EXECUTOR), (upper, OTHER_EXECUTOR)] {
        run(
            repo,
            change,
            executor,
            "10:00:00",
            Some("10:20:00"),
            None,
            None,
        );
    }
}

// Claim: a change built on an integrated change exports its own commits and
// its integration commit, and the lower change its own and its integration
// commit. Rejects the upper change carrying the lower change's commits,
// which tapes would then share the lower change's consumption over.
#[test]
fn a_stacked_integrated_change_exports_only_its_own_commits() {
    let repo = Repo::new();
    let lower = change(&repo, "base-layer");
    let upper = stacked(&repo, "top-layer", "base-layer", true);
    let (lower_head, upper_head) = (head_of(&repo, "base-layer"), head_of(&repo, "top-layer"));
    land(&repo, "base-layer", &lower);
    land(&repo, "top-layer", &upper);
    run_both(&repo, &lower, &upper);

    let (out, summary) = export(&repo, &["--all"]);
    let file = lines(&out);
    let integration = git_out(&repo.root, &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    let mut expected_upper = vec![upper_head.clone(), integration.clone()];
    expected_upper.sort();
    expected_upper.dedup();
    assert_eq!(commits_of(&file, OTHER_EXECUTOR), expected_upper, "{out}");
    assert!(
        !commits_of(&file, OTHER_EXECUTOR).contains(&lower_head),
        "{out}"
    );
    let lower_commits = commits_of(&file, EXECUTOR);
    assert!(lower_commits.contains(&lower_head), "{out}");
    assert!(!lower_commits.contains(&upper_head), "{out}");
    assert_eq!(
        summary_line(&summary, "commits under several labels: "),
        "0",
        "{summary}"
    );
}

// Claim: a change built on an open change excludes that change's commits.
// Rejects the upper change carrying them.
#[test]
fn a_change_stacked_on_an_open_change_excludes_its_commits() {
    let repo = Repo::new();
    let lower = change(&repo, "open-base");
    let upper = stacked(&repo, "open-top", "open-base", true);
    let (lower_head, upper_head) = (head_of(&repo, "open-base"), head_of(&repo, "open-top"));
    run_both(&repo, &lower, &upper);

    let (out, _) = export(&repo, &["--all"]);
    let file = lines(&out);
    assert_eq!(commits_of(&file, OTHER_EXECUTOR), vec![upper_head], "{out}");
    assert_eq!(commits_of(&file, EXECUTOR), vec![lower_head], "{out}");
}

// Claim: a change built on an abandoned change keeps that change's commits,
// since they ship only with it. Rejects excluding commits of a change that
// stands nowhere.
#[test]
fn a_change_stacked_on_an_abandoned_change_keeps_its_commits() {
    let repo = Repo::new();
    let lower = change(&repo, "gone-base");
    let upper = stacked(&repo, "gone-top", "gone-base", true);
    let (lower_head, upper_head) = (head_of(&repo, "gone-base"), head_of(&repo, "gone-top"));
    anonymous(&repo, &repo.root)
        .args(["close", "gone-base", "--abandoned"])
        .assert()
        .success();
    settle(&repo, &lower, "06:00:00");
    run_both(&repo, &lower, &upper);

    let (out, _) = export(&repo, &["--all"]);
    let file = lines(&out);
    let mut expected = vec![lower_head, upper_head];
    expected.sort();
    assert_eq!(commits_of(&file, OTHER_EXECUTOR), expected, "{out}");
}

// Claim: two changes with the same patchset head keep their commits, and the
// summary counts the commits under both labels. Rejects either change
// excluding the other's commits.
#[test]
fn changes_with_the_same_head_keep_their_commits_and_are_counted() {
    let repo = Repo::new();
    let first = change(&repo, "twin-one");
    let second = stacked(&repo, "twin-two", "twin-one", false);
    let head = head_of(&repo, "twin-one");
    run_both(&repo, &first, &second);

    let (out, summary) = export(&repo, &["--all"]);
    let file = lines(&out);
    assert_eq!(commits_of(&file, EXECUTOR), vec![head.clone()], "{out}");
    assert_eq!(commits_of(&file, OTHER_EXECUTOR), vec![head], "{out}");
    assert_eq!(
        summary_line(&summary, "commits under several labels: "),
        "1",
        "{summary}"
    );
}

/// The names of the entries directly inside `dir`, sorted.
fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// An evidence file as JSON lines, its header without `written_at`.
fn without_written_at(text: &str) -> Vec<Value> {
    let mut file = lines(text);
    let written_at = file[0].as_object_mut().unwrap().remove("written_at");
    assert!(
        rfc3339(
            written_at
                .as_ref()
                .and_then(Value::as_str)
                .unwrap_or_default()
        ),
        "{text}"
    );
    file
}

// Claim: `--output-dir` writes the export into a new or empty directory as
// `evidence-0001.jsonl`, holding the header and the records standard output
// carries, leaves standard output empty, and adds the file count to the
// summary; tapes reads that directory to its end. Rejects an export that
// still prints the file, a file whose records differ from the printed ones,
// a name tapes does not read, a file tapes reads only part of, and a staging
// directory left beside the output.
#[test]
fn an_output_directory_holds_the_records_standard_output_carries() {
    let repo = Repo::new();
    pi_session(
        &repo,
        EXECUTOR,
        &[("10:05:00", 1), ("10:35:00", 10), ("11:05:00", 100)],
    );
    pi_session(&repo, REVIEWER, &[("10:05:00", 1), ("10:35:00", 10)]);
    let (first, second) = (change(&repo, "dir-one"), change(&repo, "dir-two"));
    run(
        &repo,
        &first,
        EXECUTOR,
        "10:00:00",
        Some("10:20:00"),
        Some(CALLER),
        Some("handle"),
    );
    run(
        &repo,
        &second,
        EXECUTOR,
        "10:30:00",
        Some("11:00:00"),
        Some(CALLER),
        None,
    );
    review(&repo, REVIEWER, &first, "10:00:00", "10:20:00");
    review(&repo, REVIEWER, &second, "10:30:00", "10:50:00");
    let (printed, printed_summary) = export(&repo, &["--all"]);
    let records = lines(&printed).len() - 1;
    assert!(records > 1, "{printed}");

    let exports = repo.home.join("exports");
    let empty = repo.home.join("empty");
    fs::create_dir(&empty).unwrap();
    for dir in [exports.join("evidence"), empty.clone()] {
        let (out, summary) = export(&repo, &["--all", "--output-dir", dir.to_str().unwrap()]);
        assert_eq!(out, "", "standard output carries nothing");
        assert_eq!(summary_line(&summary, "files: "), "1", "{summary}");
        assert_eq!(
            summary.strip_suffix("files: 1\n"),
            Some(printed_summary.as_str()),
            "{summary}"
        );
        assert_eq!(names(&dir), ["evidence-0001.jsonl"], "{}", dir.display());
        let written = fs::read_to_string(dir.join("evidence-0001.jsonl")).unwrap();
        assert_eq!(
            without_written_at(&written),
            without_written_at(&printed),
            "{written}"
        );

        let read =
            agent_tapes_core::attribution_evidence::read_paths(std::slice::from_ref(&dir)).unwrap();
        assert_eq!(read.len(), 1, "{}", dir.display());
        let report = &read[0].report;
        assert_eq!(report.truncated, None, "{report:?}");
        assert!(report.malformed.is_empty(), "{report:?}");
        assert_eq!(
            report.lineage.read + report.binding.read + report.event.read,
            records,
            "{report:?}"
        );
    }
    assert_eq!(names(&exports), ["evidence"]);
    assert!(
        names(&repo.home)
            .iter()
            .all(|name| !name.contains("staging")),
        "{:?}",
        names(&repo.home)
    );
}

// Claim: an `--output-dir` that exists and is not an empty directory is
// refused before the ledger is read, naming the flag, and is left as it was.
// Rejects reading the ledger first, which spends the whole read before
// refusing, and writing into or beside a location that holds files.
#[test]
fn an_occupied_output_directory_is_refused_before_the_read() {
    let repo = Repo::new();
    let occupied = repo.home.join("occupied");
    fs::create_dir(&occupied).unwrap();
    fs::write(occupied.join("kept.jsonl"), "kept\n").unwrap();
    let file = repo.home.join("file");
    fs::write(&file, "kept\n").unwrap();
    let before = (tree(&occupied), names(&repo.home));

    for (dir, refusal) in [(&occupied, "is not empty"), (&file, "is not a directory")] {
        // `missing` names no work: a read before the check refuses it instead.
        let output = repo
            .arc(&repo.root)
            .args(["run", "cost", "evidence", "missing", "--output-dir"])
            .arg(dir)
            .assert()
            .failure()
            .get_output()
            .clone();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(
            stderr.contains(&format!("--output-dir {} {refusal}", dir.display())),
            "{stderr}"
        );
        assert!(output.stdout.is_empty());
    }
    assert!(before == (tree(&occupied), names(&repo.home)));
    assert_eq!(fs::read_to_string(&file).unwrap(), "kept\n");
}

/// Dispatch a run for journal reference `journal_ref` at `start`, recorded by
/// `caller`, bind it to `executor`, and end it at `end`.
fn run_journal(
    repo: &Repo,
    journal_ref: &str,
    executor: &str,
    start: &str,
    end: &str,
    caller: Option<&str>,
) -> String {
    let mut dispatch = match caller {
        Some(caller) => {
            let mut command = repo.arc(&repo.root);
            command
                .env("ARC_HARNESS", "claude")
                .env("ARC_SESSION", caller);
            command
        }
        None => anonymous(repo, &repo.root),
    };
    let dispatched = event_id(&stdout(dispatch.args([
        "run",
        "dispatch",
        "--route",
        "fixture-route",
        "--worktree",
        "/work/run",
        "--journal",
        journal_ref,
    ])));
    retime(repo, &dispatched, &at(start));
    stdout(anonymous(repo, &repo.root).args([
        "run",
        "bind",
        &dispatched,
        "--executor-harness",
        "pi",
        "--executor-session",
        executor,
    ]));
    let ended = event_id(&stdout(anonymous(repo, &repo.root).args([
        "run",
        "end",
        &dispatched,
        "--outcome",
        "completed",
    ])));
    retime(repo, &ended, &at(end));
    dispatched
}

// Claim: unselected journal dispatches retain distinct dispatch identities in
// cost show membership and spans — including two distinct dispatches against
// the same journal file — while evidence export labels them by their portable
// bare filename without ever exposing a local filesystem path. Rejects
// collapsing distinct dispatches into one membership key, leaving opaque
// `unselected journal dispatch <id>` labels in the export, or leaking local
// journal paths.
#[test]
fn unselected_journal_dispatches_keep_distinct_identities_and_export_portable_filenames() {
    let repo = Repo::new();
    pi_session(
        &repo,
        EXECUTOR,
        &[
            ("10:05:00", 1),
            ("10:35:00", 10),
            ("11:05:00", 100),
            ("11:35:00", 1000),
        ],
    );
    let selected_change = change(&repo, "selected-change");
    let (_, selected_file) = journal_artifact(&repo, "selected-plan", "plan", "Selected plan.\n");
    let (unselected_dir, unselected_file) =
        journal_artifact(&repo, "unselected-plan", "plan", "Unselected plan.\n");
    // Qualify with the absolute local journal directory so the dispatch event
    // itself carries a local path prefix.
    let qualified_unselected = format!("{}::{unselected_file}", unselected_dir.display());
    assert!(qualified_unselected.contains('/'));

    let d_selected = run_journal(
        &repo,
        &selected_file,
        EXECUTOR,
        "10:00:00",
        "10:20:00",
        None,
    );
    let d_unselected_1 = run_journal(
        &repo,
        &qualified_unselected,
        EXECUTOR,
        "10:30:00",
        "10:50:00",
        Some(CALLER),
    );
    let d_unselected_2 = run_journal(
        &repo,
        &qualified_unselected,
        EXECUTOR,
        "11:00:00",
        "11:20:00",
        Some(CALLER),
    );
    assert_ne!(d_unselected_1, d_unselected_2);
    run(
        &repo,
        &selected_change,
        EXECUTOR,
        "11:30:00",
        Some("11:50:00"),
        None,
        None,
    );

    // 1. `cost show --json` with selected change + selected journal artifact:
    //    exact dispatch identities stay distinct and membership is unchanged.
    let show = json_stdout(repo.arc(&repo.root).args([
        "run",
        "cost",
        "show",
        "--json",
        &selected_change,
        &selected_file,
    ]));
    let exec_row = show["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["key"] == format!("pi:{EXECUTOR}"))
        .unwrap_or_else(|| panic!("no executor row: {show:#}"));
    let mut expected_membership = vec![
        format!("change:{selected_change}"),
        format!("journal:{selected_file}"),
        format!("other:unselected journal dispatch {d_unselected_1}"),
        format!("other:unselected journal dispatch {d_unselected_2}"),
    ];
    expected_membership.sort();
    assert_eq!(
        exec_row["membership"],
        json!(expected_membership),
        "{exec_row:#}"
    );
    let share_works: Vec<&str> = exec_row["split"]["shares"]
        .as_array()
        .unwrap()
        .iter()
        .map(|share| share["work"].as_str().unwrap())
        .collect();
    assert!(
        share_works
            .contains(&format!("other:unselected journal dispatch {d_unselected_1}").as_str()),
        "{share_works:?}"
    );
    assert!(
        share_works
            .contains(&format!("other:unselected journal dispatch {d_unselected_2}").as_str()),
        "{share_works:?}"
    );
    let show_text = serde_json::to_string(&show).unwrap();
    assert!(
        !show_text.contains(&unselected_dir.to_string_lossy().to_string()),
        "cost show leaked local journal directory: {show_text}"
    );

    // 2. `cost evidence` selecting both the change and the selected journal
    //    artifact exports selected and unselected journal dispatches alike by
    //    their portable bare filename, with zero local path exposure.
    let (out, _) = export(&repo, &[&selected_change, &selected_file]);
    assert!(
        !out.contains(&unselected_dir.to_string_lossy().to_string())
            && !out.contains(&repo.home.to_string_lossy().to_string())
            && !out.contains("unselected journal dispatch")
            && !out.contains(&d_selected),
        "evidence leaked path or dispatch id:\n{out}"
    );
    let file = lines(&out);
    let bindings = records(&file, "binding", EXECUTOR);
    assert_eq!(bindings.len(), 4, "{out}");
    let labels_and_starts: Vec<(&str, &str)> = bindings
        .iter()
        .map(|binding| {
            (
                binding["work"]["label"].as_str().unwrap(),
                binding["span"]["from"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        labels_and_starts,
        vec![
            (selected_file.as_str(), "2026-01-01T10:00:00Z"),
            (unselected_file.as_str(), "2026-01-01T10:30:00Z"),
            (unselected_file.as_str(), "2026-01-01T11:00:00Z"),
            (selected_change.as_str(), "2026-01-01T11:30:00Z"),
        ],
        "{out}"
    );
    // Lineage from the earliest caller dispatch (on the unselected journal
    // artifact) also carries the portable bare filename as subject.
    let launches = records(&file, "lineage", EXECUTOR);
    assert_eq!(launches.len(), 1, "{out}");
    assert_eq!(launches[0]["subject"], unselected_file.as_str(), "{out}");

    // 3. `cost evidence --all` (where every journal artifact is unselected)
    //    exports all three journal dispatches with their portable bare
    //    filenames and zero local path exposure.
    let (out_all, _) = export(&repo, &["--all"]);
    assert!(
        !out_all.contains(&unselected_dir.to_string_lossy().to_string())
            && !out_all.contains(&repo.home.to_string_lossy().to_string())
            && !out_all.contains("unselected journal dispatch"),
        "evidence --all leaked path or dispatch id:\n{out_all}"
    );
    let all_file = lines(&out_all);
    let all_bindings = records(&all_file, "binding", EXECUTOR);
    assert_eq!(all_bindings.len(), 4, "{out_all}");
    let all_labels: Vec<&str> = all_bindings
        .iter()
        .map(|binding| binding["work"]["label"].as_str().unwrap())
        .collect();
    assert_eq!(
        all_labels,
        vec![
            selected_file.as_str(),
            unselected_file.as_str(),
            unselected_file.as_str(),
            selected_change.as_str(),
        ],
        "{out_all}"
    );
}

/// Begin `slug` on `below`'s branch (when `Some`) or target, create `commits`
/// commits of its own, snapshot, and settle ledger timestamps. Returns
/// `(change_id, worktree, own_commit_shas_oldest_first)`.
fn layered(
    repo: &Repo,
    slug: &str,
    below: Option<&str>,
    count: usize,
) -> (String, PathBuf, Vec<String>) {
    let change = opened_change_id(&stdout(anonymous(repo, &repo.root).args(["begin", slug])));
    let worktree = repo.home.join(".worktrees").join(format!("repo-{slug}"));
    if let Some(below_slug) = below {
        git(
            &worktree,
            &["merge", "--ff-only", &branch_of(repo, below_slug)],
        );
    }
    let mut own = Vec::new();
    for index in 1..=count {
        repo.commit(
            &worktree,
            &format!("{slug}-{index}.txt"),
            &format!("{slug} {index}\n"),
            &format!("feat: {slug} commit {index}"),
        );
        own.push(
            git_out(&worktree, &["rev-parse", "HEAD"])
                .trim()
                .to_string(),
        );
    }
    stdout(anonymous(repo, &worktree).args(["snapshot", slug]));
    settle(repo, &change, "06:00:00");
    (change, worktree, own)
}

fn commit_view_json(repo: &Repo, commit: &str) -> (Value, String) {
    let output = anonymous(repo, &repo.root)
        .args(["run", "cost", "show", "--commit", commit, "--json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "cost show --commit {commit} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    (
        serde_json::from_slice(&output.stdout).unwrap(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn noted_commits(repo: &Repo) -> BTreeSet<String> {
    git_out(&repo.root, &["notes", "--ref=arc-cost", "list"])
        .lines()
        .filter_map(|line| line.split_whitespace().nth(1).map(str::to_string))
        .collect()
}

fn note_body(repo: &Repo, commit: &str) -> String {
    git_out(&repo.root, &["notes", "--ref=arc-cost", "show", commit])
}

fn sibling_shas(view: &Value) -> Vec<String> {
    view["commits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["sha"].as_str().unwrap().to_string())
        .collect()
}

// Claim: in a 2-level and 3-level multi-commit stack (both open and
// integrated), every interior commit, head commit, and integration commit
// resolves uniquely to the layer that made it across `cost show --commit`,
// `cost note`, `cost note --all`, and `cost evidence`. Rejects an upper layer
// claiming lower interior commits or overwriting lower notes.
#[test]
fn stacked_two_and_three_level_open_and_integrated_commits_have_one_owner() {
    let repo = Repo::new();
    let third_executor = "019a0000-0000-7000-8000-0000000000c3";
    let (l1, _, c1) = layered(&repo, "layer-one", None, 2);
    let (l2, _, c2) = layered(&repo, "layer-two", Some("layer-one"), 2);
    let (l3, _, c3) = layered(&repo, "layer-three", Some("layer-two"), 2);

    pi_session(&repo, EXECUTOR, &[("10:05:00", 1)]);
    pi_session(&repo, OTHER_EXECUTOR, &[("10:05:00", 1)]);
    pi_session(&repo, third_executor, &[("10:05:00", 1)]);
    for (change_id, session) in [
        (&l1, EXECUTOR),
        (&l2, OTHER_EXECUTOR),
        (&l3, third_executor),
    ] {
        run(
            &repo,
            change_id,
            session,
            "10:00:00",
            Some("10:20:00"),
            None,
            None,
        );
    }

    // Open 3-level stack: every interior and head commit belongs to its layer alone.
    for (change_id, own) in [(&l1, &c1), (&l2, &c2), (&l3, &c3)] {
        for (index, sha) in own.iter().enumerate() {
            let (view, _) = commit_view_json(&repo, sha);
            assert_eq!(view["change"]["id"], change_id.as_str(), "{view:#}");
            assert_eq!(
                view["position"],
                json!({"index": index + 1, "of": 2}),
                "{view:#}"
            );
            assert_eq!(sibling_shas(&view), *own, "{view:#}");
            assert!(view.get("lookup").is_none(), "{view:#}");
        }
    }

    // `cost note` on the upper change notes only its own commits, never lower layers.
    stdout(anonymous(&repo, &repo.root).args(["run", "cost", "note", &l3]));
    assert_eq!(
        noted_commits(&repo),
        c3.iter().cloned().collect::<BTreeSet<_>>()
    );
    for sha in &c3 {
        let note = note_body(&repo, sha);
        assert!(note.contains(&format!("change {l3}")), "{note}");
        assert!(note.contains("shared by the change's 2 commits"), "{note}");
    }

    // Noting by a lower interior commit resolves to the lower layer and notes only it.
    stdout(anonymous(&repo, &repo.root).args(["run", "cost", "note", &c1[0]]));
    stdout(anonymous(&repo, &repo.root).args(["run", "cost", "note", &l2]));
    let all_six: BTreeSet<String> = c1.iter().chain(&c2).chain(&c3).cloned().collect();
    assert_eq!(noted_commits(&repo), all_six);
    for (change_id, own) in [(&l1, &c1), (&l2, &c2), (&l3, &c3)] {
        for sha in own {
            let note = note_body(&repo, sha);
            assert!(note.contains(&format!("change {change_id}")), "{note}");
            assert!(note.contains("shared by the change's 2 commits"), "{note}");
        }
    }

    // `cost note --all` refreshes every noted commit with zero ambiguity.
    let refresh = stdout(anonymous(&repo, &repo.root).args(["run", "cost", "note", "--all"]));
    assert_eq!(refresh.matches("unchanged: ").count(), 6, "{refresh}");

    // `cost evidence --all` exports each layer's own commits with zero shared labels.
    let (out, summary) = export(&repo, &["--all"]);
    let file = lines(&out);
    for (session, own) in [
        (EXECUTOR, &c1),
        (OTHER_EXECUTOR, &c2),
        (third_executor, &c3),
    ] {
        let mut expected = own.clone();
        expected.sort();
        assert_eq!(commits_of(&file, session), expected, "{out}");
    }
    assert_eq!(
        summary_line(&summary, "commits under several labels: "),
        "0",
        "{summary}"
    );

    // Integrate all three layers in order; every interior, head, and integration
    // commit still belongs uniquely to its layer across all three surfaces.
    land(&repo, "layer-one", &l1);
    let m1 = git_out(&repo.root, &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    land(&repo, "layer-two", &l2);
    let m2 = git_out(&repo.root, &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    land(&repo, "layer-three", &l3);
    let m3 = git_out(&repo.root, &["rev-parse", "HEAD"])
        .trim()
        .to_string();

    for (change_id, own, merge) in [(&l1, &c1, &m1), (&l2, &c2, &m2), (&l3, &c3, &m3)] {
        for (index, sha) in own.iter().enumerate() {
            let (view, _) = commit_view_json(&repo, sha);
            assert_eq!(view["change"]["id"], change_id.as_str(), "{view:#}");
            assert_eq!(
                view["position"],
                json!({"index": index + 1, "of": 2}),
                "{view:#}"
            );
            assert_eq!(sibling_shas(&view), *own, "{view:#}");
        }
        let (merge_view, _) = commit_view_json(&repo, merge);
        assert_eq!(
            merge_view["change"]["id"],
            change_id.as_str(),
            "{merge_view:#}"
        );
        if !own.contains(merge) {
            assert_eq!(
                merge_view["position"],
                json!({"index": null, "of": 2, "role": "integration"}),
                "{merge_view:#}"
            );
        }
    }

    let refresh_after = stdout(anonymous(&repo, &repo.root).args(["run", "cost", "note", "--all"]));
    assert_eq!(
        refresh_after.matches("written: ").count(),
        6,
        "{refresh_after}"
    );

    let (out, summary) = export(&repo, &["--all"]);
    let file = lines(&out);
    for (session, own, merge) in [
        (EXECUTOR, &c1, &m1),
        (OTHER_EXECUTOR, &c2, &m2),
        (third_executor, &c3, &m3),
    ] {
        let mut expected = own.clone();
        if !expected.contains(merge) {
            expected.push(merge.clone());
        }
        expected.sort();
        assert_eq!(commits_of(&file, session), expected, "{out}");
    }
    assert_eq!(
        summary_line(&summary, "commits under several labels: "),
        "0",
        "{summary}"
    );
}

// Claim: when a stacked parent moves forward and the child is rebased via
// `arc rebase --parent`, both before and after the rebase every lower interior
// commit belongs only to the parent, the child's replayed commits belong only
// to the child, and pre-rebase child commits resolve through the recorded
// rewrite map across commit lookup, note refresh, and exported evidence.
fn stacked_from_base(
    repo: &Repo,
    slug: &str,
    base_branch: &str,
    count: usize,
) -> (String, PathBuf, Vec<String>) {
    let change = opened_change_id(&stdout(anonymous(repo, &repo.root).args([
        "begin",
        slug,
        "--base",
        base_branch,
    ])));
    let worktree = repo.home.join(".worktrees").join(format!("repo-{slug}"));
    let mut own = Vec::new();
    for index in 1..=count {
        repo.commit(
            &worktree,
            &format!("{slug}-{index}.txt"),
            &format!("{slug} {index}\n"),
            &format!("feat: {slug} commit {index}"),
        );
        own.push(
            git_out(&worktree, &["rev-parse", "HEAD"])
                .trim()
                .to_string(),
        );
    }
    stdout(anonymous(repo, &worktree).args(["snapshot", slug]));
    settle(repo, &change, "06:00:00");
    (change, worktree, own)
}

#[test]
fn stacked_rebase_parent_and_moved_parent_keep_unique_commit_ownership_and_resolve_rewrites() {
    let repo = Repo::new();
    let (lower, lower_wt, mut lower_commits) = layered(&repo, "parent-layer", None, 2);
    let lower_branch = branch_of(&repo, "parent-layer");
    let (upper, upper_wt, old_upper) = stacked_from_base(&repo, "child-layer", &lower_branch, 2);
    run_both(&repo, &lower, &upper);

    // Note both layers before parent moves so pre-rebase commits hold notes.
    stdout(anonymous(&repo, &repo.root).args(["run", "cost", "note", &lower]));
    stdout(anonymous(&repo, &repo.root).args(["run", "cost", "note", &upper]));

    // Parent moves forward with a third commit while child is not yet rebased.
    repo.commit(
        &lower_wt,
        "parent-layer-3.txt",
        "parent 3\n",
        "feat: parent-layer commit 3",
    );
    lower_commits.push(
        git_out(&lower_wt, &["rev-parse", "HEAD"])
            .trim()
            .to_string(),
    );
    stdout(anonymous(&repo, &lower_wt).args(["snapshot", "parent-layer"]));
    settle(&repo, &lower, "06:00:00");

    // Before child rebases, lower interior commits stay owned by lower alone.
    for (index, sha) in lower_commits.iter().enumerate() {
        let (view, _) = commit_view_json(&repo, sha);
        assert_eq!(view["change"]["id"], lower.as_str(), "{view:#}");
        assert_eq!(
            view["position"],
            json!({"index": index + 1, "of": 3}),
            "{view:#}"
        );
    }
    for (index, sha) in old_upper.iter().enumerate() {
        let (view, _) = commit_view_json(&repo, sha);
        assert_eq!(view["change"]["id"], upper.as_str(), "{view:#}");
        assert_eq!(
            view["position"],
            json!({"index": index + 1, "of": 2}),
            "{view:#}"
        );
    }

    // Rebase child onto moved parent (`snapshot.base` = parent head, `merge_base` = master).
    let rebase_out =
        stdout(anonymous(&repo, &repo.root).args(["rebase", &upper, "--parent", &lower]));
    assert!(
        rebase_out.contains("history rewrite recorded: 2 revisions"),
        "{rebase_out}"
    );
    settle(&repo, &upper, "06:00:00");

    let new_upper: Vec<String> = git_out(
        &upper_wt,
        &[
            "rev-list",
            "--reverse",
            &format!("{}..HEAD", lower_commits[2]),
        ],
    )
    .lines()
    .map(str::to_string)
    .collect();
    assert_eq!(new_upper.len(), 2, "{new_upper:?}");
    assert_ne!(new_upper, old_upper);

    // Lower commits belong solely to lower; rebased child commits belong solely to upper.
    for (index, sha) in lower_commits.iter().enumerate() {
        let (view, _) = commit_view_json(&repo, sha);
        assert_eq!(view["change"]["id"], lower.as_str(), "{view:#}");
        assert_eq!(
            view["position"],
            json!({"index": index + 1, "of": 3}),
            "{view:#}"
        );
        assert_eq!(sibling_shas(&view), lower_commits, "{view:#}");
    }
    for (index, sha) in new_upper.iter().enumerate() {
        let (view, _) = commit_view_json(&repo, sha);
        assert_eq!(view["change"]["id"], upper.as_str(), "{view:#}");
        assert_eq!(
            view["position"],
            json!({"index": index + 1, "of": 2}),
            "{view:#}"
        );
        assert_eq!(sibling_shas(&view), new_upper, "{view:#}");
    }

    // Pre-rebase child commits resolve consistently through the rewrite map.
    for (old, new) in old_upper.iter().zip(&new_upper) {
        let (view, _) = commit_view_json(&repo, old);
        assert_eq!(view["change"]["id"], upper.as_str(), "{view:#}");
        assert_eq!(
            view["position"],
            json!({"index": null, "of": 2, "role": "rewritten", "successor": new}),
            "{view:#}"
        );
        assert_eq!(sibling_shas(&view), new_upper, "{view:#}");
    }

    // `cost note <upper>` writes notes only on the child's own rebased commits.
    let note_upper = stdout(anonymous(&repo, &repo.root).args(["run", "cost", "note", &upper]));
    for sha in &new_upper {
        assert!(note_upper.contains(&sha[..12]), "{note_upper}");
    }
    for sha in &lower_commits {
        assert!(!note_upper.contains(&sha[..12]), "{note_upper}");
    }

    // `cost note --all` refreshes both old rewritten notes and current notes cleanly.
    let refresh = stdout(anonymous(&repo, &repo.root).args(["run", "cost", "note", "--all"]));
    for (old, new) in old_upper.iter().zip(&new_upper) {
        let note = note_body(&repo, old);
        assert!(note.contains(&format!("change {upper}")), "{note}");
        assert!(
            note.contains(&format!("a commit rewritten to {}", &new[..12])),
            "{note}"
        );
    }
    assert!(refresh.contains(&lower_commits[0][..12]), "{refresh}");

    // `cost evidence --all` exports each layer's own current commits with zero overlaps.
    let (out, summary) = export(&repo, &["--all"]);
    let file = lines(&out);
    let mut expected_lower = lower_commits.clone();
    expected_lower.sort();
    let mut expected_upper = new_upper.clone();
    expected_upper.sort();
    assert_eq!(commits_of(&file, EXECUTOR), expected_lower, "{out}");
    assert_eq!(commits_of(&file, OTHER_EXECUTOR), expected_upper, "{out}");
    assert_eq!(
        summary_line(&summary, "commits under several labels: "),
        "0",
        "{summary}"
    );
}

// Claim: genuine non-stacked overlaps (twin changes with the same head, or two
// unrelated peer changes sharing a common non-stacked commit) remain explicitly
// ambiguous in commit lookup, note lookup, and evidence export. Rejects hiding
// genuine ambiguity behind stack exclusion.
#[test]
fn genuine_non_stacked_overlaps_and_shared_heads_stay_ambiguous() {
    // Part A: twin changes with the exact same multi-commit head.
    let repo = Repo::new();
    let (first, _, commits) = layered(&repo, "twin-alpha", None, 2);
    let second = stacked(&repo, "twin-beta", "twin-alpha", false);
    run_both(&repo, &first, &second);

    for sha in &commits {
        let err = anonymous(&repo, &repo.root)
            .args(["run", "cost", "show", "--commit", sha])
            .assert()
            .failure();
        let stderr = String::from_utf8_lossy(&err.get_output().stderr).into_owned();
        assert!(stderr.contains("belongs to several changes"), "{stderr}");
        assert!(stderr.contains(&first), "{stderr}");
        assert!(stderr.contains(&second), "{stderr}");

        let note_err = anonymous(&repo, &repo.root)
            .args(["run", "cost", "note", sha])
            .assert()
            .failure();
        let note_stderr = String::from_utf8_lossy(&note_err.get_output().stderr).into_owned();
        assert!(
            note_stderr.contains("belongs to several changes"),
            "{note_stderr}"
        );
    }
    let (_, summary) = export(&repo, &["--all"]);
    assert_eq!(
        summary_line(&summary, "commits under several labels: "),
        "2",
        "{summary}"
    );

    // Part B: two unrelated peer changes sharing an untracked base commit X
    // (`M -> X -> A1` and `M -> X -> B1`), neither stacked on the other.
    let overlap_repo = Repo::new();
    git(&overlap_repo.root, &["checkout", "-b", "untracked-base"]);
    overlap_repo.commit(
        &overlap_repo.root,
        "shared.txt",
        "shared\n",
        "feat: untracked shared commit",
    );
    let common_x = git_out(&overlap_repo.root, &["rev-parse", "HEAD"])
        .trim()
        .to_string();
    git(&overlap_repo.root, &["checkout", "master"]);

    let pa = opened_change_id(&stdout(
        anonymous(&overlap_repo, &overlap_repo.root).args(["begin", "peer-one"]),
    ));
    let wt_pa = overlap_repo.home.join(".worktrees/repo-peer-one");
    git(&wt_pa, &["merge", "--ff-only", &common_x]);
    overlap_repo.commit(&wt_pa, "a.txt", "a\n", "feat: peer one own");
    let commit_a = git_out(&wt_pa, &["rev-parse", "HEAD"]).trim().to_string();
    stdout(anonymous(&overlap_repo, &wt_pa).args(["snapshot", "peer-one"]));
    settle(&overlap_repo, &pa, "06:00:00");

    let pb = opened_change_id(&stdout(
        anonymous(&overlap_repo, &overlap_repo.root).args(["begin", "peer-two"]),
    ));
    let wt_pb = overlap_repo.home.join(".worktrees/repo-peer-two");
    git(&wt_pb, &["merge", "--ff-only", &common_x]);
    overlap_repo.commit(&wt_pb, "b.txt", "b\n", "feat: peer two own");
    let commit_b = git_out(&wt_pb, &["rev-parse", "HEAD"]).trim().to_string();
    stdout(anonymous(&overlap_repo, &wt_pb).args(["snapshot", "peer-two"]));
    settle(&overlap_repo, &pb, "06:00:00");
    run_both(&overlap_repo, &pa, &pb);

    // The shared non-stacked commit X is genuinely ambiguous.
    let err = anonymous(&overlap_repo, &overlap_repo.root)
        .args(["run", "cost", "show", "--commit", &common_x])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&err.get_output().stderr).into_owned();
    assert!(stderr.contains("belongs to several changes"), "{stderr}");
    assert!(stderr.contains(&pa), "{stderr}");
    assert!(stderr.contains(&pb), "{stderr}");

    // Each peer's own tip still resolves uniquely.
    let (view_a, _) = commit_view_json(&overlap_repo, &commit_a);
    assert_eq!(view_a["change"]["id"], pa.as_str(), "{view_a:#}");
    let (view_b, _) = commit_view_json(&overlap_repo, &commit_b);
    assert_eq!(view_b["change"]["id"], pb.as_str(), "{view_b:#}");

    let (_, summary) = export(&overlap_repo, &["--all"]);
    assert_eq!(
        summary_line(&summary, "commits under several labels: "),
        "1",
        "{summary}"
    );
}

// Claim: when a change's recorded commit history is missing from Git, commit
// lookup reports the missing-history gap (never an authoritative no-match or
// unqualified match), `cost note <change>` refuses rather than silently writing
// no notes, and `cost evidence` warns and reports the count.
#[test]
fn missing_commit_history_is_reported_honestly_across_lookup_notes_and_evidence() {
    let repo = Repo::new();
    let (healthy, _, healthy_commits) = layered(&repo, "healthy-change", None, 1);
    let (missing, missing_wt, missing_commits) = layered(&repo, "missing-change", None, 2);
    run_both(&repo, &healthy, &missing);
    let outside = git_out(&repo.root, &["rev-list", "--max-parents=0", "HEAD"])
        .trim()
        .to_string();

    // Remove the missing change's worktree, branch, and loose head commit object
    // so its recorded head is genuinely absent from Git.
    let missing_branch = branch_of(&repo, "missing-change");
    git(
        &repo.root,
        &[
            "worktree",
            "remove",
            "--force",
            missing_wt.to_str().unwrap(),
        ],
    );
    git(&repo.root, &["branch", "-D", &missing_branch]);
    let missing_head = &missing_commits[1];
    let object_path = repo
        .root
        .join(".git/objects")
        .join(&missing_head[..2])
        .join(&missing_head[2..]);
    assert!(
        object_path.exists(),
        "expected loose object at {object_path:?}"
    );
    fs::remove_file(&object_path).unwrap();

    // Lookup of a healthy commit qualifies the match with `missing_history`.
    let (view, stderr) = commit_view_json(&repo, &healthy_commits[0]);
    assert_eq!(view["change"]["id"], healthy.as_str(), "{view:#}");
    assert_eq!(view["lookup"]["status"], "may-not-be-unique", "{view:#}");
    assert_eq!(
        view["lookup"]["missing_history"],
        json!([missing]),
        "{view:#}"
    );
    assert!(
        stderr.contains(&format!("missing commit history for change {missing}")),
        "{stderr}"
    );

    // Lookup of an unrecorded commit reports `unresolved` rather than a plain no-match.
    let (unmatched, _) = commit_view_json(&repo, &outside);
    assert!(unmatched["change"].is_null(), "{unmatched:#}");
    assert_eq!(unmatched["lookup"]["status"], "unresolved", "{unmatched:#}");
    assert_eq!(
        unmatched["lookup"]["missing_history"],
        json!([missing]),
        "{unmatched:#}"
    );
    assert_ne!(
        unmatched["answer"], "no change records this commit",
        "{unmatched:#}"
    );
    assert!(
        unmatched["answer"].as_str().unwrap().contains(&missing),
        "{unmatched:#}"
    );

    // Looking up the missing recorded commit directly fails naming its change.
    let direct_err = anonymous(&repo, &repo.root)
        .args(["run", "cost", "show", "--commit", missing_head])
        .assert()
        .failure();
    let direct_stderr = String::from_utf8_lossy(&direct_err.get_output().stderr).into_owned();
    assert!(direct_stderr.contains(&missing), "{direct_stderr}");
    assert!(
        direct_stderr.contains("missing from this repository"),
        "{direct_stderr}"
    );

    // `cost note <missing>` refuses explicitly instead of silently succeeding.
    let note_err = anonymous(&repo, &repo.root)
        .args(["run", "cost", "note", &missing])
        .assert()
        .failure();
    let note_stderr = String::from_utf8_lossy(&note_err.get_output().stderr).into_owned();
    assert!(note_stderr.contains(&missing), "{note_stderr}");
    assert!(
        note_stderr.contains("commit history is missing"),
        "{note_stderr}"
    );

    // `cost evidence --all` warns on stderr and reports the missing-history count.
    let (_, summary) = export(&repo, &["--all"]);
    assert!(
        summary.contains(&format!("missing commit history for change {missing}")),
        "{summary}"
    );
    assert_eq!(
        summary_line(&summary, "changes with missing commit history: "),
        "1",
        "{summary}"
    );
}

// Claim: replayed commits from stacked `arc land` and rewritten commits from
// `arc history rewrite` (including an un-rebased stacked child and a pruned
// pre-rewrite commit) resolve consistently to their single owning layer across
// commit lookup, note refresh, and exported evidence.
#[test]
fn stacked_replayed_landing_and_history_rewrite_resolve_consistently() {
    // Part A: stacked 2-level `arc land` replay onto a moved master.
    let repo = Repo::new();
    repo.redeclare_gates("[gates.smoke]\ncommand = \"test -f README.md\"\n");
    let (lower, _, orig_lower) = layered(&repo, "land-lower", None, 2);
    let lower_branch = branch_of(&repo, "land-lower");
    let (upper, _, orig_upper) = stacked_from_base(&repo, "land-upper", &lower_branch, 2);
    run_both(&repo, &lower, &upper);
    for slug in ["land-lower", "land-upper"] {
        anonymous(&repo, &repo.root)
            .args(["review", slug, "--verdict", "approved"])
            .assert()
            .success();
    }
    // Advance master so `arc land` replays both members onto new commits.
    repo.commit(
        &repo.root,
        "master-ahead.txt",
        "ahead\n",
        "chore: master ahead",
    );
    let master_before = git_out(&repo.root, &["rev-parse", "master"])
        .trim()
        .to_string();
    anonymous(&repo, &repo.root)
        .args([
            "integrate",
            "--together",
            &lower,
            &upper,
            "--debt",
            "context unread",
        ])
        .assert()
        .success();
    settle(&repo, &lower, "06:00:00");
    settle(&repo, &upper, "06:00:00");

    let landed: Vec<String> = git_out(
        &repo.root,
        &["rev-list", "--reverse", &format!("{master_before}..master")],
    )
    .lines()
    .map(str::to_string)
    .collect();
    assert_eq!(landed.len(), 4, "{landed:?}");
    let (landed_lower, landed_upper) = (&landed[0..2], &landed[2..4]);

    // Landed commits map to their respective layer; original pre-replay lower
    // interior commits stay uniquely owned by `lower` (role `replayed`), never
    // ambiguous with `upper`'s replayed range.
    for (index, sha) in landed_lower.iter().enumerate() {
        let (view, _) = commit_view_json(&repo, sha);
        assert_eq!(view["change"]["id"], lower.as_str(), "{view:#}");
        assert_eq!(
            view["position"],
            json!({"index": index + 1, "of": 2}),
            "{view:#}"
        );
    }
    for (index, sha) in landed_upper.iter().enumerate() {
        let (view, _) = commit_view_json(&repo, sha);
        assert_eq!(view["change"]["id"], upper.as_str(), "{view:#}");
        assert_eq!(
            view["position"],
            json!({"index": index + 1, "of": 2}),
            "{view:#}"
        );
    }
    for sha in &orig_lower {
        let (view, _) = commit_view_json(&repo, sha);
        assert_eq!(view["change"]["id"], lower.as_str(), "{view:#}");
        assert_eq!(view["position"]["role"], "replayed", "{view:#}");
    }
    for sha in &orig_upper {
        let (view, _) = commit_view_json(&repo, sha);
        assert_eq!(view["change"]["id"], upper.as_str(), "{view:#}");
        assert_eq!(view["position"]["role"], "replayed", "{view:#}");
    }

    // Part B: `arc history rewrite` of the lower layer while upper is not yet
    // rebased, plus a pruned pre-rewrite commit resolved via the rewrite map.
    let rw_repo = Repo::new();
    let (rw_lower, rw_lower_wt, old_lower) = layered(&rw_repo, "rw-lower", None, 2);
    let (rw_upper, _, rw_upper_commits) = layered(&rw_repo, "rw-upper", Some("rw-lower"), 2);
    run_both(&rw_repo, &rw_lower, &rw_upper);

    // Note lower before rewrite so the pre-rewrite commit carries a note.
    stdout(anonymous(&rw_repo, &rw_repo.root).args(["run", "cost", "note", &rw_lower]));

    // Rewrite lower's two commits in place on master (same base, new SHAs) and
    // record the rewrite map while upper still sits on old_lower.
    let base_master = git_out(&rw_repo.root, &["rev-parse", "master"])
        .trim()
        .to_string();
    let rebase_rw = Command::new("git")
        .args([
            "rebase",
            "--force-rebase",
            "--committer-date-is-author-date",
        ])
        .env("GIT_COMMITTER_DATE", "2026-01-02T00:00:00Z")
        .args([
            "-x",
            "git commit --amend --no-edit --date=2026-01-02T00:00:00Z",
        ])
        .arg(&base_master)
        .current_dir(&rw_lower_wt)
        .output()
        .unwrap();
    assert!(
        rebase_rw.status.success(),
        "{}",
        String::from_utf8_lossy(&rebase_rw.stderr)
    );
    let new_lower: Vec<String> = git_out(
        &rw_lower_wt,
        &["rev-list", "--reverse", &format!("{base_master}..HEAD")],
    )
    .lines()
    .map(str::to_string)
    .collect();
    assert_eq!(new_lower.len(), 2, "{new_lower:?}");
    assert_ne!(new_lower, old_lower);

    let map_path = rw_repo.home.join("rewrite.map");
    fs::write(
        &map_path,
        format!(
            "{} {}\n{} {}\n",
            old_lower[0], new_lower[0], old_lower[1], new_lower[1]
        ),
    )
    .unwrap();
    anonymous(&rw_repo, &rw_repo.root)
        .args([
            "history",
            "rewrite",
            "--map",
            map_path.to_str().unwrap(),
            "--reason",
            "rebased lower onto moved master",
        ])
        .assert()
        .success();

    // Lower owns `[new_lower]`, upper owns `[rw_upper_commits]` only (never old_lower).
    for (old, new) in old_lower.iter().zip(&new_lower) {
        let (view, _) = commit_view_json(&rw_repo, old);
        assert_eq!(view["change"]["id"], rw_lower.as_str(), "{view:#}");
        assert_eq!(
            view["position"],
            json!({"index": null, "of": 2, "role": "rewritten", "successor": new}),
            "{view:#}"
        );
    }
    for (index, sha) in rw_upper_commits.iter().enumerate() {
        let (view, _) = commit_view_json(&rw_repo, sha);
        assert_eq!(view["change"]["id"], rw_upper.as_str(), "{view:#}");
        assert_eq!(
            view["position"],
            json!({"index": index + 1, "of": 2}),
            "{view:#}"
        );
        assert_eq!(sibling_shas(&view), rw_upper_commits, "{view:#}");
    }

    // `cost note <rw_upper>` notes only upper's own commits; `cost note --all`
    // refreshes old_lower notes as rewritten to new_lower.
    let upper_note_out =
        stdout(anonymous(&rw_repo, &rw_repo.root).args(["run", "cost", "note", &rw_upper]));
    for sha in &old_lower {
        assert!(!upper_note_out.contains(&sha[..12]), "{upper_note_out}");
    }
    stdout(anonymous(&rw_repo, &rw_repo.root).args(["run", "cost", "note", "--all"]));
    let old_note = note_body(&rw_repo, &old_lower[0]);
    assert!(
        old_note.contains(&format!("change {rw_lower}")),
        "{old_note}"
    );
    assert!(
        old_note.contains(&format!("a commit rewritten to {}", &new_lower[0][..12])),
        "{old_note}"
    );

    // `cost evidence --all` exports only each layer's own commits with 0 overlaps.
    let (out, summary) = export(&rw_repo, &["--all"]);
    let file = lines(&out);
    let mut expected_lower = new_lower.clone();
    expected_lower.sort();
    let mut expected_upper = rw_upper_commits.clone();
    expected_upper.sort();
    assert_eq!(commits_of(&file, EXECUTOR), expected_lower, "{out}");
    assert_eq!(commits_of(&file, OTHER_EXECUTOR), expected_upper, "{out}");
    assert_eq!(
        summary_line(&summary, "commits under several labels: "),
        "0",
        "{summary}"
    );

    // Even when a rewritten commit object is pruned from Git, lookup still
    // follows the admitted rewrite map to its surviving commit and owning change.
    let pruned_repo = Repo::new();
    let (pruned_change, pruned_wt, old_pruned) = layered(&pruned_repo, "pruned-rw", None, 2);
    pi_session(&pruned_repo, EXECUTOR, &[("10:05:00", 1)]);
    run(
        &pruned_repo,
        &pruned_change,
        EXECUTOR,
        "10:00:00",
        Some("10:20:00"),
        None,
        None,
    );
    let base_m = git_out(&pruned_repo.root, &["rev-parse", "master"])
        .trim()
        .to_string();
    let rebase_pruned = Command::new("git")
        .args([
            "rebase",
            "--force-rebase",
            "-x",
            "git commit --amend --no-edit --date=2026-01-02T00:00:00Z",
        ])
        .env("GIT_COMMITTER_DATE", "2026-01-02T00:00:00Z")
        .arg(&base_m)
        .current_dir(&pruned_wt)
        .output()
        .unwrap();
    assert!(
        rebase_pruned.status.success(),
        "{}",
        String::from_utf8_lossy(&rebase_pruned.stderr)
    );
    let new_pruned: Vec<String> = git_out(
        &pruned_wt,
        &["rev-list", "--reverse", &format!("{base_m}..HEAD")],
    )
    .lines()
    .map(str::to_string)
    .collect();
    assert_ne!(new_pruned, old_pruned);
    let pmap = pruned_repo.home.join("pruned.map");
    fs::write(
        &pmap,
        format!(
            "{} {}\n{} {}\n",
            old_pruned[0], new_pruned[0], old_pruned[1], new_pruned[1]
        ),
    )
    .unwrap();
    anonymous(&pruned_repo, &pruned_repo.root)
        .args([
            "history",
            "rewrite",
            "--map",
            pmap.to_str().unwrap(),
            "--reason",
            "prune test rewrite",
        ])
        .assert()
        .success();
    // Delete the loose object of the first old commit (not retained since it
    // wasn't a cited head) so it is genuinely missing from Git.
    let pruned_obj = pruned_repo
        .root
        .join(".git/objects")
        .join(&old_pruned[0][..2])
        .join(&old_pruned[0][2..]);
    if pruned_obj.exists() {
        fs::remove_file(&pruned_obj).unwrap();
    }
    let (pruned_view, pruned_stderr) = commit_view_json(&pruned_repo, &old_pruned[0]);
    assert_eq!(
        pruned_view["change"]["id"],
        pruned_change.as_str(),
        "{pruned_view:#}"
    );
    assert_eq!(
        pruned_view["position"],
        json!({"index": null, "of": 2, "role": "rewritten", "successor": new_pruned[0]}),
        "{pruned_view:#}"
    );
    assert!(
        pruned_stderr.contains("missing from this repository and was rewritten to"),
        "{pruned_stderr}"
    );
}
