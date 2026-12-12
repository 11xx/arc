use super::{common::*, progress::sibling_project};
use serde_json::{json, Value};
use std::collections::BTreeMap;

fn report(repo: &Repo, kind: &str, reference: &str) -> Value {
    let report = json_stdout(
        repo.arc(&repo.root)
            .args(["coordinate", kind, reference, "--json"]),
    );
    assert_eq!(report["schema"], "arc-coordination/1");
    report
}

fn dispatch(repo: &Repo, kind: &str, subject: &str) -> String {
    stdout(repo.arc(&repo.root).args([
        "run",
        "dispatch",
        kind,
        subject,
        "--route",
        "local",
        "--worktree",
        "/work/shared",
    ]))
    .lines()
    .find_map(|line| line.strip_prefix("event: "))
    .unwrap()
    .to_string()
}

fn bind(repo: &Repo, id: &str, session: &str) {
    stdout(repo.arc(&repo.root).args([
        "run",
        "bind",
        id,
        "--executor-harness",
        "codex",
        "--executor-session",
        session,
        "--executor-role",
        "reviewer",
        "--forked-from",
        "origin",
    ]));
}

fn files(repo: &Repo) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    let mut dirs = vec![repo.home.clone(), repo.root.join(".git/arc")];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                dirs.push(entry.path());
            } else {
                files.insert(entry.path(), fs::read(entry.path()).unwrap());
            }
        }
    }
    files
}

/// Two journal tracks reference one ledger subject. Every dispatch retains
/// its own binding evidence and ending, even when an executor resumes.
#[test]
fn aliases_conflicts_and_resumed_spans_are_lossless_and_read_only() {
    let repo = Repo::new();
    let other = sibling_project(&repo, "other");
    let change = begin_change(&repo, "shared", None);
    for root in [&repo.root, &other] {
        stdout(repo.arc(root).args([
            "progress", "start", "work", "--title", "Work", "--item", "Slice",
        ]));
    }
    let name = repo.root.file_name().unwrap().to_str().unwrap();
    stdout(
        repo.arc(&repo.root)
            .args(["progress", "link", "work", "i1", &change]),
    );
    stdout(repo.arc(&other).args([
        "progress",
        "link",
        "work",
        "i1",
        &format!("{name}::{change}"),
    ]));
    stdout(
        repo.arc(&repo.root)
            .args(["milestone", "start", "ship", "--title", "Ship"]),
    );
    for track in ["work", "other::work"] {
        stdout(
            repo.arc(&repo.root)
                .args(["milestone", "track", "add", "ship", track]),
        );
    }
    let first = dispatch(&repo, "--change", &change);
    let concurrent = dispatch(&repo, "--change", &change);
    bind(&repo, &first, "worker");
    bind(&repo, &concurrent, "parallel");
    stdout(
        repo.arc(&repo.root)
            .args(["run", "end", &first, "--outcome", "completed"]),
    );
    let resumed = dispatch(&repo, "--change", &change);
    bind(&repo, &resumed, "worker");
    let unbound = dispatch(&repo, "--change", &change);
    dispatch(&repo, "--fork", "unrelated");
    let path = repo.home.join("bundle.json");
    stdout(
        repo.arc(&repo.root)
            .args(["export", &change, "--output", path.to_str().unwrap()]),
    );
    let mut bundle: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let events = bundle["repository_events"].as_array_mut().unwrap();
    let mut imported = events
        .iter()
        .find(|e| e["event_type"] == "run-bound" && e["dispatch_event_id"] == concurrent)
        .unwrap()
        .clone();
    imported["event_id"] = json!("01Z0000000000000000000000Z");
    imported["executor_session"] = json!("conflicting");
    events.push(imported);
    fs::write(&path, serde_json::to_vec(&bundle).unwrap()).unwrap();
    stdout(
        repo.arc(&repo.root)
            .args(["import", path.to_str().unwrap()]),
    );
    let before = files(&repo);
    let doc = report(&repo, "--milestone", "ship");
    assert_eq!(doc["changes"].as_array().unwrap().len(), 1, "{doc}");
    assert_eq!(doc["series"].as_array().unwrap().len(), 2);
    assert_ne!(
        doc["series"][0]["journal_dir"],
        doc["series"][1]["journal_dir"]
    );
    for track in doc["series"].as_array().unwrap() {
        assert_eq!(
            track["items"][0]["repository_id"],
            doc["changes"][0]["repository_id"]
        );
        assert_eq!(track["items"][0]["change"], change);
    }
    let spans = doc["dispatches"].as_array().unwrap();
    assert_eq!(spans.len(), 4, "{doc}");
    assert_eq!(spans[0]["outcome"], "completed");
    assert!(spans[0]["ending_event_id"].is_string());
    assert_eq!(spans[1]["assignment"], "conflict");
    assert_eq!(spans[1]["bindings"].as_array().unwrap().len(), 2);
    assert_eq!(spans[2]["dispatch_event_id"], resumed);
    assert_eq!(spans[2]["round"], 3);
    assert_eq!(spans[2]["bindings"][0]["executor_session"], "worker");
    assert_eq!(spans[2]["bindings"][0]["role"], "reviewer");
    assert_eq!(spans[2]["bindings"][0]["forked_from"], "origin");
    assert_eq!(spans[3]["dispatch_event_id"], unbound);
    assert_eq!(spans[3]["assignment"], "unbound");
    assert!(spans.iter().all(|span| span["liveness"] == "unknown"));
    let single = report(&repo, "--dispatch", &resumed);
    assert_eq!(single["dispatches"], json!([spans[2]]));
    let qualified = report(&repo, "--change", &format!("{name}::{change}"));
    assert_eq!(qualified["dispatches"], doc["dispatches"]);
    let text = stdout(
        repo.arc(&repo.root)
            .args(["coordinate", "--milestone", "ship"]),
    );
    for fact in [
        "conflict",
        "parallel",
        "conflicting",
        "unbound",
        "completed",
        "liveness unknown",
        &resumed,
    ] {
        assert!(text.contains(fact), "{text}");
    }
    assert_eq!(files(&repo), before);
}

/// A foreign prerequisite cannot disappear into readiness. A broken local
/// ledger fails the read even when the milestone reader can represent a gap.
#[test]
fn dependency_coverage_and_milestone_barriers_are_distinct() {
    let repo = Repo::new();
    let other = sibling_project(&repo, "other");
    stdout(repo.arc(&other).args([
        "progress", "start", "foreign", "--title", "Foreign", "--item", "Work",
    ]));
    stdout(repo.arc(&repo.root).args([
        "progress", "start", "local", "--title", "Local", "--wave", "early", "--wave", "late",
        "--item", "One", "--item", "Two", "--item", "Three",
    ]));
    stdout(repo.arc(&repo.root).args([
        "progress",
        "depend",
        "local",
        "i1",
        "--on",
        "other::foreign:i1",
    ]));
    for (item, wave) in [("i1", "early"), ("i2", "late")] {
        stdout(
            repo.arc(&repo.root)
                .args(["progress", "wave", "local", item, wave]),
        );
    }
    stdout(repo.arc(&repo.root).args([
        "milestone",
        "start",
        "ship",
        "--title",
        "Ship",
        "--wave",
        "early",
        "--wave",
        "late",
    ]));
    stdout(
        repo.arc(&repo.root)
            .args(["milestone", "track", "add", "ship", "local"]),
    );
    let dir = PathBuf::from(stdout(repo.arc(&other).args(["journal", "dir"])).trim());
    fs::remove_dir_all(dir).unwrap();
    let doc = report(&repo, "--milestone", "ship");
    let items = &doc["series"][0]["items"];
    assert_eq!(items[0]["readiness"], "blocked", "{doc}");
    assert_eq!(items[0]["series_blockers"][0]["stage"], "unknown");
    assert!(items[0]["series_blockers"][0]["reason"].is_string());
    assert_eq!(items[1]["series_readiness"], "ready");
    assert_eq!(items[1]["readiness"], "blocked");
    assert_eq!(items[1]["milestone_barriers"][0]["item"], "i1");
    let change = begin_change(&repo, "broken", None);
    stdout(
        repo.arc(&repo.root)
            .args(["progress", "link", "local", "i3", &change]),
    );
    stdout(
        repo.arc(&repo.root)
            .args(["progress", "link", "local", "i1", &change]),
    );
    let in_flight = report(&repo, "--series", "local");
    let linked = &in_flight["series"][0]["items"][0];
    assert_eq!(linked["series_readiness"], "in-flight");
    assert_eq!(linked["series_blockers"][0]["stage"], "unknown");
    assert_eq!(in_flight["changes"].as_array().unwrap().len(), 1);
    let event = fs::read_dir(event_dir(&repo, &change))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    fs::write(event, "{").unwrap();
    for (kind, target) in [
        ("--series", "local"),
        ("--milestone", "ship"),
        ("--change", &change),
    ] {
        repo.arc(&repo.root)
            .args(["coordinate", kind, target, "--json"])
            .assert()
            .failure();
    }
}

/// A lane, a source lease and a change lease have independent owners and clocks.
#[test]
fn owners_and_ledger_edges_stay_separate() {
    let repo = Repo::new();
    let (_, todo) = journal_artifact(&repo, "probe", "todo", "# Work\n");
    stdout(repo.arc(&repo.root).args([
        "progress", "start", "plan", "--title", "Plan", "--item", "One", "--item", "Two",
    ]));
    stdout(
        repo.arc(&repo.root)
            .args(["progress", "source", "plan", "i1", &todo]),
    );
    stdout(repo.arc(&repo.root).args([
        "claim",
        &todo,
        "--session",
        "artifact-holder",
        "--harness",
        "codex",
    ]));
    stdout(repo.arc(&repo.root).args([
        "journal",
        "lane",
        "open",
        "probe-lane",
        "--item",
        "plan:i1",
        "--session",
        "lane-holder",
        "--harness",
        "claude",
        "--status",
        "profiling",
    ]));
    let dep = begin_change(&repo, "dependency", None);
    let joint = begin_change(&repo, "joint", None);
    let change = begin_change(&repo, "current", Some(&dep));
    stdout(
        repo.arc(&repo.root)
            .args(["metadata", &change, "--lands-with", &joint]),
    );
    stdout(
        repo.arc(&repo.root)
            .args(["progress", "link", "plan", "i2", &change]),
    );
    stdout(repo.arc(&repo.root).args([
        "claim",
        &change,
        "--session",
        "change-holder",
        "--harness",
        "codex",
    ]));
    let doc = report(&repo, "--series", "plan");
    let project = &doc["projects"][0];
    assert!(project["journal_revision"]
        .as_str()
        .unwrap()
        .starts_with("sha256:"));
    assert_eq!(
        project["lanes"][0]["owner"]["owner_session"], "lane-holder",
        "{doc}"
    );
    assert_eq!(
        project["artifact_claims"][&todo][0]["owner"]["session"],
        "artifact-holder"
    );
    let row = &doc["changes"][0];
    assert_eq!(row["claim"]["owner"]["session"], "change-holder");
    assert_eq!(row["claim"]["stage"], "launch");
    assert!(row["claim"]["expires_at"].is_string());
    assert_eq!(row["blocked_by"], json!([dep]));
    assert_eq!(row["lands_with"], json!([joint]));
    assert_eq!(doc["changes"].as_array().unwrap().len(), 1);
    age_event(&repo, &change, "claim-set", 86400);
    let expired = report(&repo, "--change", &change);
    assert_eq!(expired["changes"][0]["claim"]["expired"], true);
}

#[test]
fn exact_dispatch_preserves_non_change_subjects_and_requires_scope() {
    let repo = Repo::new();
    let (_, todo) = journal_artifact(&repo, "subject", "todo", "# Work\n");
    for (flag, value) in [
        ("--fork", "topic"),
        ("--range", "base..head"),
        ("--journal", todo.as_str()),
    ] {
        let dispatch = dispatch(&repo, flag, value);
        let doc = report(&repo, "--dispatch", &dispatch);
        let span = &doc["dispatches"][0];
        assert_eq!(span["subject"]["kind"], &flag[2..]);
        assert_eq!(doc["dispatches"].as_array().unwrap().len(), 1);
        if flag == "--journal" {
            assert_eq!(span["journal_lineage"], json!([todo]));
            stdout(repo.arc(&repo.root).args([
                "journal",
                "transition",
                &todo,
                "--to",
                "discussion",
            ]));
            let after = report(&repo, "--dispatch", &dispatch);
            let next = &after["dispatches"][0];
            assert_eq!(next["journal_digest"], span["journal_digest"]);
            assert_eq!(next["journal_lineage"][0], todo);
            assert!(next["journal_lineage"][1]
                .as_str()
                .unwrap()
                .ends_with("-discussion.md"));
            assert!(span["journal_digest"]
                .as_str()
                .unwrap()
                .starts_with("sha256:"));
        }
    }
    repo.arc(&repo.root)
        .args(["coordinate", "--json"])
        .assert()
        .failure();
    repo.arc(&repo.root)
        .args(["coordinate", "--series", "a", "--change", "b"])
        .assert()
        .failure();
    repo.arc(&repo.root)
        .args(["coordinate", "--dispatch", "missing"])
        .assert()
        .failure();
}

/// A legacy locator in the selected assignment refuses before any output.
/// An unrelated span stays readable without exposing that locator.
#[test]
fn private_binding_refuses_only_the_selected_assignment() {
    let repo = Repo::new();
    let id = dispatch(&repo, "--fork", "subject");
    bind(&repo, &id, "worker");
    let other = dispatch(&repo, "--fork", "other");
    let before = report(&repo, "--dispatch", &id);
    let binding = before["dispatches"][0]["bindings"][0]["event_id"]
        .as_str()
        .unwrap();
    let path = repo
        .root
        .join(".git/arc/repository/events")
        .join(format!("{binding}.json"));
    let mut event: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    event["forked_from"] = json!("/private/locator");
    fs::write(path, serde_json::to_vec(&event).unwrap()).unwrap();
    let out = repo
        .arc(&repo.root)
        .args(["coordinate", "--dispatch", &id, "--json"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    assert!(!String::from_utf8_lossy(&out.stderr).contains("/private/locator"));
    let scoped = report(&repo, "--dispatch", &other);
    assert_eq!(scoped["dispatches"][0]["dispatch_event_id"], other);
    assert!(!scoped.to_string().contains("/private/locator"));
}

/// A qualified subject still names the selected series. The exact same
/// filename in a different journal cannot select a sibling dispatch.
#[test]
fn series_assignments_match_their_qualified_journal_only() {
    let repo = Repo::new();
    let file = stdout(repo.arc(&repo.root).args([
        "progress", "start", "pilot", "--title", "Pilot", "--item", "Work",
    ]))
    .lines()
    .next()
    .unwrap()
    .to_owned();
    let local = stdout(repo.arc(&repo.root).args(["journal", "dir"]));
    let other = sibling_project(&repo, "other");
    let foreign = stdout(repo.arc(&other).args(["journal", "dir"]));
    let local = Path::new(local.trim());
    let foreign = Path::new(foreign.trim());
    assert_ne!(local, foreign);
    fs::create_dir_all(foreign).unwrap();
    fs::copy(local.join(&file), foreign.join(&file)).unwrap();
    let bare = dispatch(&repo, "--journal", &file);
    let qualified = dispatch(&repo, "--journal", &format!("{}::{file}", local.display()));
    let decoy = dispatch(
        &repo,
        "--journal",
        &format!("{}::{file}", foreign.display()),
    );
    let actual = report(&repo, "--series", "pilot");
    let ids: Vec<_> = actual["dispatches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["dispatch_event_id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&bare.as_str()));
    assert!(ids.contains(&qualified.as_str()), "{actual}");
    assert!(!ids.contains(&decoy.as_str()));
    assert_eq!(ids.len(), 2);
}
