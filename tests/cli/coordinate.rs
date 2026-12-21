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
    stdout(repo.arc(&repo.root).args([
        "replica",
        "bundle",
        "export",
        &change,
        "--output",
        path.to_str().unwrap(),
    ]));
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
            .args(["replica", "bundle", "import", path.to_str().unwrap()]),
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

fn intent(entries: Value) -> String {
    json!({"schema":"arc-work-intent/1","entries":entries}).to_string()
}

fn dispatch_intent(repo: &Repo, change: &str, declaration: &str) -> String {
    stdout(repo.arc(&repo.root).args([
        "run",
        "dispatch",
        "--change",
        change,
        "--route",
        "local",
        "--worktree",
        "checkout",
        "--intent",
        declaration,
    ]))
    .lines()
    .find_map(|line| line.strip_prefix("event: "))
    .unwrap()
    .to_string()
}

#[test]
fn overlap_separates_paths_contracts_and_resources_and_expires_dispatches() {
    let repo = Repo::new();
    let change = begin_change(&repo, "compare", None);
    let first = dispatch_intent(
        &repo,
        &change,
        &intent(json!([
            {"kind":"directory","name":"src/app","mode":"write"},
            {"kind":"contract","name":"api:wire","mode":"write"},
            {"kind":"path","name":"common","mode":"read"},
            {"kind":"resource","name":"account:builder","mode":"exclusive"}
        ])),
    );
    let proposal = intent(json!([
        {"kind":"path","name":"src/apple/file","mode":"write"},
        {"kind":"path","name":"src/app/file","mode":"write"},
        {"kind":"contract","name":"api:wire","mode":"read"},
        {"kind":"path","name":"common","mode":"read"},
        {"kind":"resource","name":"account:builder","mode":"shared"},
        {"kind":"resource","name":"host:builder","mode":"shared"}
    ]));
    let compare = || {
        json_stdout(repo.arc(&repo.root).args([
            "coordinate",
            "--change",
            &change,
            "--overlap",
            "--propose",
            &proposal,
            "--json",
        ]))
    };
    let before = files(&repo);
    let doc = compare();
    assert_eq!(doc["schema"], "arc-overlap/1");
    let mut reasons: Vec<_> = doc["pairs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|pair| pair["reason"].as_str().unwrap())
        .collect();
    reasons.sort();
    assert_eq!(
        reasons,
        [
            "exclusive-contention",
            "producer-consumer",
            "shared-read",
            "write-write"
        ]
    );
    assert_eq!(files(&repo), before);
    assert!(report(&repo, "--change", &change)["dispatches"][0]
        .get("intent")
        .is_none());
    stdout(
        repo.arc(&repo.root)
            .args(["run", "end", &first, "--outcome", "completed"]),
    );
    let ended = compare();
    assert_eq!(ended["pairs"], json!([]));
    assert_eq!(ended["rows"][0]["status"], "ended");
}

fn overlap(repo: &Repo, kind: &str, id: &str) -> Value {
    json_stdout(
        repo.arc(&repo.root)
            .args(["coordinate", kind, id, "--overlap", "--json"]),
    )
}

#[test]
fn separate_projects_share_a_wire_and_account_lock_without_touching_the_pool() {
    let repo = Repo::new();
    let other = sibling_project(&repo, "other");
    for root in [&repo.root, &other] {
        fs::create_dir_all(root.join(".arc")).unwrap();
        fs::write(
            root.join(".arc/gates.toml"),
            "[gates.test]\ncommand='false'\nexclusive='builder'\n",
        )
        .unwrap();
        stdout(repo.arc(root).args([
            "progress", "start", "work", "--title", "Work", "--item", "One",
        ]));
    }
    let change = begin_change(&repo, "local", None);
    git(&other, &["branch", "arc/remote"]);
    let remote = opened_change_id(&stdout(repo.arc(&other).args([
        "begin",
        "remote",
        "--adopt",
        "arc/remote",
    ])));
    stdout(
        repo.arc(&repo.root)
            .args(["progress", "link", "work", "i1", &change]),
    );
    stdout(
        repo.arc(&other)
            .args(["progress", "link", "work", "i1", &remote]),
    );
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
    let marker = repo.home.join("ran");
    let pool = repo.home.join(".worktrees/repo-slots");
    fs::create_dir_all(&pool).unwrap();
    fs::write(
        repo.root.join(".arc/worktrees.toml"),
        format!("[slots]\nsize=3\nidentity='touch {}'\n", marker.display()),
    )
    .unwrap();
    fs::write(pool.join("pool.json"),json!({"schema":"arc-slot-pool/1","repository":repo.root.join(".git").canonicalize().unwrap(),"id":ulid::Ulid::new().to_string(),"size":3}).to_string()).unwrap();
    let token = ulid::Ulid::new().to_string();
    let mut slot = json!({"schema":"arc-slot/1","name":"slot-01","phase":"recorded","lease":{"change_id":change,"branch":"arc/local","target":"master","token":token,"leased_at":"2020-01-01T00:00:00Z"}});
    fs::write(pool.join("slot-01.json"), slot.to_string()).unwrap();
    slot["name"] = json!("slot-02");
    slot["phase"] = json!("warming");
    slot["lease"]["change_id"] = Value::Null;
    slot["lease"]["branch"] = Value::Null;
    fs::write(pool.join("slot-02.json"), slot.to_string()).unwrap();
    fs::write(
        pool.join("slot-03.json"),
        r#"{"schema":"arc-slot/1","name":"slot-03","phase":"free"}"#,
    )
    .unwrap();
    dispatch_intent(
        &repo,
        &change,
        &intent(json!([
            {"kind":"path","name":"src/producer","mode":"write"},
            {"kind":"contract","name":"api:wire","mode":"write"}
        ])),
    );
    let lane = |name: &str| {
        let declared = intent(json!([
            {"kind":"path","name":"src/client","mode":"write"},
            {"kind":"contract","name":name,"mode":"read"}
        ]));
        stdout(repo.arc(&other).args([
            "journal", "lane", "open", "reader", "--item", "work:i1", "--intent", &declared,
        ]));
    };
    lane("api:wire");
    let before = files(&repo);
    let doc = overlap(&repo, "--milestone", "ship");
    let reasons = |doc: &Value| {
        doc["pairs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|pair| pair["reason"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        reasons(&doc),
        ["producer-consumer", "exclusive-contention"],
        "{doc}"
    );
    let pool_status = |doc: &Value| {
        doc["pressure"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["pool"].clone())
            .find(|p| p["status"] != "undeclared")
            .unwrap()
    };
    let observed = pool_status(&doc);
    assert_eq!(observed["capacity"], 3);
    assert_eq!(observed["slots"][0]["holder_change"], change);
    assert_eq!(observed["slots"][0]["reason"], "slot-leased");
    assert_eq!(doc["candidate_pairs"], 6);
    assert!(observed["slots"][0]["age_seconds"].is_number());
    assert_eq!(observed["slots"][1]["phase"], "warming");
    assert_eq!(observed["slots"][2]["phase"], "unleased");
    assert!(!doc.to_string().contains(&token));
    let plain =
        stdout(
            repo.arc(&repo.root)
                .args(["coordinate", "--milestone", "ship", "--overlap"]),
        );
    for text in [
        "producer-consumer",
        "exclusive-contention",
        "account:builder",
        "slot-01",
        "api:wire",
        "warming",
    ] {
        assert!(plain.contains(text), "{plain}");
    }
    assert!(!plain.contains(&token));
    assert_eq!(files(&repo), before);
    lane("api:other");
    let changed = overlap(&repo, "--milestone", "ship");
    assert_eq!(reasons(&changed), ["exclusive-contention"]);
    assert_eq!(pool_status(&changed)["slots"][0]["holder_change"], change);
    fs::write(pool.join("slot-01.json"), "broken").unwrap();
    assert_eq!(
        pool_status(&overlap(&repo, "--milestone", "ship"))["slots"][0]["phase"],
        "unknown"
    );
    fs::rename(&pool, repo.home.join("hidden")).unwrap();
    let hidden = overlap(&repo, "--milestone", "ship");
    assert_eq!(pool_status(&hidden)["status"], "missing");
    assert_eq!(reasons(&hidden), ["exclusive-contention"]);
    assert!(!marker.exists() && !pool.exists());
    repo.arc(&repo.root)
        .args([
            "coordinate",
            "--milestone",
            "ship",
            "--overlap",
            "--propose",
            &intent(json!([{"kind":"path","name":"x","mode":"read"}])),
        ])
        .assert()
        .failure();
}

#[test]
fn recorded_edits_distinguish_missing_ambiguous_and_historical_footprints() {
    let repo = Repo::new();
    repo.redeclare_gates("[gates.unit]\ncommand='true'\nexclusive='local'\n");
    let (change, worktree, head) = change_with_patchset(&repo, "tracked");
    stdout(repo.arc(&worktree).args(["verify", &change, "--all"]));
    dispatch_intent(
        &repo,
        &change,
        &intent(json!([{"kind":"path","name":"other.txt","mode":"write"}])),
    );
    let undeclared = dispatch(&repo, "--change", &change);
    let doc = overlap(&repo, "--change", &change);
    assert_eq!(doc["undeclared"], 1);
    assert_eq!(doc["pairs"][0]["reason"], "out-of-intent", "{doc}");
    assert!(doc["pairs"][0]["left"]["entry"].is_null());
    let proposed = intent(json!([{"kind":"path","name":"tracked.txt","mode":"read"}]));
    let read = json_stdout(repo.arc(&repo.root).args([
        "coordinate",
        "--change",
        &change,
        "--overlap",
        "--propose",
        &proposed,
        "--json",
    ]));
    assert_eq!(read["pairs"][1]["reason"], "read-write");
    assert_eq!(doc["history"][0]["revision"], head);
    assert!(doc["history"][0]["run_ms"].is_number(), "{doc}");
    assert!(doc["history"][0]["admission_ms"].is_number());
    let footprint = |doc: &Value| {
        doc["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["source"]["kind"] == "footprint")
            .unwrap()
            .clone()
    };
    let first = footprint(&doc);
    assert_eq!(first["entries"][0]["name"], "tracked.txt");
    let pin = format!(
        "{}::{}={}",
        first["repository_id"].as_str().unwrap(),
        change,
        first["source"]["patchset"].as_str().unwrap()
    );
    repo.commit(&worktree, "new.txt", "more", "test: extend");
    stdout(repo.arc(&worktree).args(["snapshot", &change]));
    let old = json_stdout(repo.arc(&repo.root).args([
        "coordinate",
        "--change",
        &change,
        "--overlap",
        "--at-patchset",
        &pin,
        "--json",
    ]));
    assert_eq!(footprint(&old)["status"], "historical");
    assert_eq!(footprint(&old)["source"]["head"], head);
    assert_eq!(old["pairs"], json!([]));
    rewrite_event(&repo, &change, "patchset-added", |e| {
        e["footprint"]["paths"] = json!(["bad\u{fffd}", "tracked.txt"])
    });
    let bad = overlap(&repo, "--change", &change);
    assert_eq!(footprint(&bad)["status"], "ambiguous-footprint");
    assert_eq!(bad["pairs"], json!([]));
    rewrite_event(&repo, &change, "patchset-added", |e| {
        e.as_object_mut().unwrap().remove("footprint");
    });
    let missing = overlap(&repo, "--dispatch", &undeclared);
    assert_eq!(footprint(&missing)["status"], "missing-footprint");
    assert_eq!(missing["pairs"], json!([]));
}

#[test]
fn advisory_input_rejects_private_paths_bad_modes_and_unscoped_lanes() {
    let repo = Repo::new();
    let change = begin_change(&repo, "input", None);
    let good = intent(json!([{"kind":"directory","name":"lib/é","mode":"write"}]));
    repo.arc(&repo.root)
        .args(["journal", "lane", "open", "topic", "--intent", &good])
        .assert()
        .failure();
    let mut cases = vec![
        intent(json!([])),
        intent(json!([{"kind":"resource","name":"pool:local","mode":"shared"}])),
        intent(json!([{"kind":"contract","name":"plain","mode":"read"}])),
        intent(json!([{"kind":"contract","name":"api:wire","mode":"exclusive"}])),
        intent(json!([{"kind":"path","name":"x","mode":"write","authority":true}])),
        intent(
            json!([{"kind":"path","name":"x","mode":"read"},{"kind":"path","name":"x","mode":"write"}]),
        ),
        good.replace("/1", "/2"),
        intent(Value::Array(
            (0..65)
                .map(|i| json!({"kind":"path","name":i.to_string(),"mode":"read"}))
                .collect(),
        )),
    ];
    for name in [
        "../private",
        "~/private",
        "/private",
        "C:/private",
        "file:///private",
        "./private",
        "a//private",
        "a/../private",
        "a\\private",
        ".git/config",
        "a\u{fffd}",
        "a\nprivate",
    ] {
        cases.push(intent(json!([{"kind":"path","name":name,"mode":"write"}])));
    }
    for bad in cases {
        for args in [
            vec![
                "run",
                "dispatch",
                "--route",
                "local",
                "--change",
                &change,
                "--worktree",
                "tree",
                "--intent",
                &bad,
            ],
            vec![
                "coordinate",
                "--change",
                &change,
                "--overlap",
                "--propose",
                &bad,
            ],
        ] {
            let output = repo.arc(&repo.root).args(args).output().unwrap();
            assert!(!output.status.success(), "{bad}");
            assert!(!String::from_utf8_lossy(&output.stderr).contains("private"));
        }
    }
    assert_eq!(report(&repo, "--change", &change)["dispatches"], json!([]));
}

#[test]
fn dispatch_transport_preserves_intent_and_refuses_malformed_evidence_before_writing() {
    let repo = Repo::new();
    let change = begin_change(&repo, "transport", None);
    let declared = intent(json!([{"kind":"directory","name":"lib/é","mode":"write"}]));
    let id = dispatch_intent(&repo, &change, &declared);
    let path = repo.home.join("bundle.json");
    stdout(repo.arc(&repo.root).args([
        "replica",
        "bundle",
        "export",
        &change,
        "--output",
        path.to_str().unwrap(),
    ]));
    let mut bundle: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let receiver = Repo::new();
    deliver_git_objects(&repo, &receiver);
    let origin = bundle["repository_id"].as_str().unwrap();
    let enroll = |role: &str| {
        receiver.declare_gates_locally(&format!("[[replica.publishers]]\nprincipal='channel'\nsource_replica_id='{origin}'\n[[replica.publishers.origins]]\nreplica_id='{origin}'\nroles=['{role}']\nactors=['tester']\n"))
    };
    let received = || {
        let digest = hex::encode(Sha256::digest(fs::read(&path).unwrap()));
        let mut cmd = receiver.arc(&receiver.root);
        cmd.args([
            "replica",
            "bundle",
            "import",
            path.to_str().unwrap(),
            "--publisher",
            "channel",
            "--received-sha256",
            &digest,
        ]);
        cmd
    };
    enroll("review-input");
    received().assert().failure();
    assert!(!receiver.root.join(".git/arc/changes").exists());
    enroll("facts");
    stdout(&mut received());
    let read = overlap(&receiver, "--dispatch", &id);
    assert_eq!(read["rows"][0]["entries"][0]["name"], "lib/é", "{read}");
    assert_eq!(read["rows"][0]["status"], "foreign-replica");
    assert_eq!(read["rows"][0]["repository_id"], origin);
    let event = bundle["repository_events"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|event| event["event_id"] == id)
        .unwrap();
    assert_eq!(
        event["work_intent"],
        serde_json::from_str::<Value>(&declared).unwrap()
    );
    event["event_id"] = json!("01Z0000000000000000000000Z");
    event["work_intent"]["entries"][0]["name"] = json!("/private/canary");
    fs::write(&path, serde_json::to_vec(&bundle).unwrap()).unwrap();
    let before = files(&receiver);
    for preview in [false, true] {
        let mut cmd = received();
        if preview {
            cmd.arg("--dry-run");
        }
        let output = cmd.output().unwrap();
        assert!(!output.status.success());
        assert!(!String::from_utf8_lossy(&output.stderr).contains("canary"));
    }
    assert_eq!(files(&receiver), before);
    let local = repo
        .root
        .join(".git/arc/repository/events")
        .join(format!("{id}.json"));
    let mut event: Value = serde_json::from_slice(&fs::read(&local).unwrap()).unwrap();
    let mut ambiguous = event.clone();
    ambiguous["fork"] = json!("unrelated");
    fs::write(&local, ambiguous.to_string()).unwrap();
    repo.arc(&repo.root)
        .args(["coordinate", "--dispatch", &id, "--overlap"])
        .assert()
        .failure();
    event["work_intent"]["entries"][0]["name"] = json!("../../private/canary");
    fs::write(local, event.to_string()).unwrap();
    for args in [
        vec!["coordinate", "--change", &change, "--overlap"],
        vec![
            "replica",
            "bundle",
            "export",
            &change,
            "--output",
            path.to_str().unwrap(),
        ],
    ] {
        let output = repo.arc(&repo.root).args(args).output().unwrap();
        assert!(!output.status.success());
        assert!(!String::from_utf8_lossy(&output.stderr).contains("canary"));
    }
}

#[test]
fn stale_lane_and_superseded_round_never_supply_active_writes() {
    let repo = Repo::new();
    let change = begin_change(&repo, "bounded", None);
    stdout(repo.arc(&repo.root).args([
        "progress", "start", "work", "--title", "Work", "--item", "One",
    ]));
    stdout(
        repo.arc(&repo.root)
            .args(["progress", "link", "work", "i1", &change]),
    );
    let declared = intent(json!([{"kind":"path","name":"a","mode":"write"}]));
    stdout(repo.arc(&repo.root).args([
        "journal",
        "lane",
        "open",
        "writer",
        "--session",
        "writer",
        "--item",
        "work:i1",
        "--intent",
        &declared,
    ]));
    stdout(repo.arc(&repo.root).args([
        "run",
        "dispatch",
        "--change",
        &change,
        "--route",
        "local",
        "--worktree",
        "tree",
        "--brief-event",
        "unverified",
        "--intent",
        &declared,
    ]));
    let with_proposal = || {
        json_stdout(repo.arc(&repo.root).args([
            "coordinate",
            "--series",
            "work",
            "--overlap",
            "--propose",
            &declared,
            "--json",
        ]))
    };
    let doc = with_proposal();
    assert_eq!(doc["pairs"].as_array().unwrap().len(), 1, "{doc}");
    assert_eq!(doc["rows"][1]["status"], "unknown-brief");
    let dir = stdout(repo.arc(&repo.root).args(["journal", "dir"]));
    let log = Path::new(dir.trim()).join("events.jsonl");
    let mut lines = journal_event_log(log.parent().unwrap());
    let item = lines
        .iter_mut()
        .find(|e| e["event"] == "lane-opened")
        .unwrap();
    item["ts"] = json!("2020-01-01T00:00:00Z");
    fs::write(
        &log,
        lines.iter().map(|e| format!("{e}\n")).collect::<String>(),
    )
    .unwrap();
    let expired = with_proposal();
    assert_eq!(expired["rows"][0]["status"], "expired");
    assert_eq!(expired["pairs"], json!([]));
}

#[test]
fn brief_pins_and_proposal_qualifiers_are_exact_and_roles_still_apply() {
    let repo = Repo::new();
    let change = begin_change(&repo, "pin", None);
    repo.arc(&repo.root)
        .args(["brief", &change, "--body-file", "-"])
        .write_stdin("Own a\n")
        .assert()
        .success();
    let read = overlap(&repo, "--change", &change);
    let pin = read["rows"][0]["source"]["current_brief"].as_str().unwrap();
    let root = read["rows"][0]["repository_id"].as_str().unwrap();
    let declared = intent(json!([{"kind":"path","name":"a","mode":"write"}]));
    let dispatch = || {
        let mut cmd = repo.arc(&repo.root);
        cmd.args([
            "run",
            "dispatch",
            "--change",
            &change,
            "--route",
            "local",
            "--worktree",
            "tree",
            "--intent",
            &declared,
            "--brief-event",
            pin,
        ]);
        cmd
    };
    dispatch().env("ARC_ROLE", "invented").assert().failure();
    assert_eq!(report(&repo, "--change", &change)["dispatches"], json!([]));
    stdout(dispatch().env("ARC_ROLE", "implementer"));
    let proposed = |id: &str| {
        let mut cmd = repo.arc(&repo.root);
        cmd.args([
            "coordinate",
            "--change",
            &change,
            "--overlap",
            "--json",
            "--propose",
            &format!("{id}={declared}"),
        ]);
        cmd
    };
    proposed("elsewhere").assert().failure();
    let active = json_stdout(&mut proposed(root));
    assert_eq!(active["pairs"][0]["reason"], "write-write");
    repo.arc(&repo.root)
        .args([
            "brief",
            &change,
            "--body-file",
            "-",
            "--cause-note",
            "narrow scope",
        ])
        .write_stdin("Own b\n")
        .assert()
        .success();
    let revised = json_stdout(&mut proposed(root));
    assert_eq!(revised["rows"][0]["status"], "noncurrent-brief");
    assert_eq!(revised["pairs"], json!([]));
}

#[test]
fn only_typed_lane_openings_supply_intent_and_unknown_metadata_is_never_a_free_slot() {
    let repo = Repo::new();
    begin_change(&repo, "root", None);
    stdout(repo.arc(&repo.root).args([
        "progress", "start", "work", "--title", "Work", "--item", "One",
    ]));
    let good = intent(json!([{"kind":"contract","name":"schema:alpha","mode":"read"}]));
    let bad = intent(json!([{"kind":"directory","name":"../private","mode":"write"}]));
    repo.arc(&repo.root)
        .args([
            "journal", "lane", "open", "topic", "--item", "work:i1", "--intent", &bad,
        ])
        .assert()
        .failure();
    stdout(repo.arc(&repo.root).args([
        "journal", "lane", "open", "topic", "--item", "work:i1", "--intent", &good,
    ]));
    let dir = stdout(repo.arc(&repo.root).args(["journal", "dir"]));
    let log = Path::new(dir.trim()).join("events.jsonl");
    let mut records = journal_event_log(log.parent().unwrap());
    let opening = records
        .iter_mut()
        .find(|e| e["event"] == "lane-opened")
        .unwrap();
    assert_eq!(opening["work_intent"]["entries"][0]["name"], "schema:alpha");
    opening["work_intent"] = serde_json::from_str(&bad).unwrap();
    fs::write(
        &log,
        records.iter().map(|e| format!("{e}\n")).collect::<String>(),
    )
    .unwrap();
    let pool = repo.home.join(".worktrees/repo-slots");
    fs::create_dir_all(&pool).unwrap();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(repo.root.join(".arc/worktrees.toml"), "[slots]\nsize=2\n").unwrap();
    fs::write(pool.join("pool.json"),json!({"schema":"arc-slot-pool/1","repository":repo.root.join(".git").canonicalize().unwrap(),"id":ulid::Ulid::new().to_string(),"size":2}).to_string()).unwrap();
    std::os::unix::fs::symlink(pool.join("pool.json"), pool.join("slot-01.json")).unwrap();
    let read = overlap(&repo, "--series", "work");
    assert!(!read.to_string().contains("../private"));
    assert!(read["rows"].as_array().unwrap().is_empty());
    let slots = &read["pressure"][0]["pool"]["slots"];
    assert_eq!(slots[0]["reason"], "unreadable-or-invalid");
    assert_eq!(slots[1]["reason"], "missing-record");
    assert!(slots
        .as_array()
        .unwrap()
        .iter()
        .all(|slot| slot["phase"] == "unknown"));
    fs::write(pool.join("pool.json"), "broken").unwrap();
    assert_eq!(
        overlap(&repo, "--series", "work")["pressure"][0]["pool"]["status"],
        "unreadable-or-invalid"
    );
    assert!(!pool.join("pool.lock").exists());
}

#[test]
fn pre_change_lane_compares_a_contract_without_creating_a_ledger() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args([
        "progress", "start", "work", "--title", "Work", "--item", "One",
    ]));
    let producer = intent(json!([{"kind":"contract","name":"api:wire","mode":"write"}]));
    stdout(repo.arc(&repo.root).args([
        "journal", "lane", "open", "producer", "--item", "work:i1", "--intent", &producer,
    ]));
    let proposal = intent(json!([{"kind":"contract","name":"api:wire","mode":"read"}]));
    let log = Path::new(stdout(repo.arc(&repo.root).args(["journal", "dir"])).trim())
        .join("events.jsonl");
    let before = fs::read(&log).unwrap();
    let ledger = repo.root.join(".git/arc/config.json");
    assert!(!ledger.exists());
    let doc = json_stdout(repo.arc(&repo.root).args([
        "coordinate",
        "--series",
        "work",
        "--overlap",
        "--propose",
        &proposal,
        "--json",
    ]));
    assert_eq!(doc["pairs"][0]["reason"], "producer-consumer", "{doc}");
    assert_eq!(fs::read(&log).unwrap(), before);
    assert!(!ledger.exists());
}

/// Claim: `arc coordinate --series` text output shows open/in-flight/blocked
/// changes and collapses integrated/closed changes to one summary line
/// (`N integrated — pass --all to show`) by default, expands all changes with
/// `--all`, and keeps `arc-coordination/1` JSON full and unchanged.
#[test]
fn series_coordinate_collapses_integrated_changes_by_default_and_keeps_json_full() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args([
        "progress", "start", "ship", "--title", "Ship", "--item", "Landed", "--item", "Active",
    ]));

    // Landed change linked to i1, with a completed dispatch.
    let landed = opened_change_id(&stdout(
        repo.arc(&repo.root)
            .args(["begin", "landed", "--item", "ship:i1"]),
    ));
    let landed_wt = repo.home.join(".worktrees/repo-landed");
    repo.commit(&landed_wt, "landed.txt", "done\n", "feat: landed");
    stdout(repo.arc(&landed_wt).args(["snapshot", "landed"]));
    let ended_dispatch = dispatch(&repo, "--change", &landed);
    stdout(
        repo.arc(&repo.root)
            .args(["run", "end", &ended_dispatch, "--outcome", "completed"]),
    );
    stdout(
        repo.arc(&repo.root)
            .args(["review", "landed", "--verdict", "approved"]),
    );
    stdout(repo.arc(&repo.root).args(["integrate", "landed"]));
    git(
        &repo.root,
        &["worktree", "remove", landed_wt.to_str().unwrap()],
    );
    git(&repo.root, &["branch", "-d", "arc/landed"]);

    // Active change linked to i2, with an active (unended) dispatch.
    let active = opened_change_id(&stdout(
        repo.arc(&repo.root)
            .args(["begin", "active", "--item", "ship:i2"]),
    ));
    let active_dispatch = dispatch(&repo, "--change", &active);

    // Default text collapses the integrated change (and its ended dispatch)
    // while showing the open change and its active dispatch.
    let default_text = stdout(
        repo.arc(&repo.root)
            .args(["coordinate", "--series", "ship"]),
    );
    assert!(
        default_text.contains("1 integrated — pass --all to show"),
        "{default_text}"
    );
    assert!(
        default_text
            .lines()
            .any(|line| { line.starts_with("change ") && line.contains(&active) }),
        "active change missing:\n{default_text}"
    );
    assert!(
        !default_text
            .lines()
            .any(|line| { line.starts_with("change ") && line.contains(&landed) }),
        "integrated change should be collapsed by default:\n{default_text}"
    );
    assert!(
        default_text.contains(&active_dispatch),
        "active dispatch should stay visible:\n{default_text}"
    );
    assert!(
        !default_text.contains(&ended_dispatch),
        "ended dispatch on collapsed integrated change should be omitted:\n{default_text}"
    );

    // `--all` expands integrated changes and their dispatches in full.
    let expanded_text =
        stdout(
            repo.arc(&repo.root)
                .args(["coordinate", "--series", "ship", "--all"]),
        );
    assert!(
        !expanded_text.contains("pass --all to show"),
        "{expanded_text}"
    );
    assert!(
        expanded_text
            .lines()
            .any(|line| { line.starts_with("change ") && line.contains(&landed) }),
        "integrated change missing with --all:\n{expanded_text}"
    );
    assert!(
        expanded_text.contains(&ended_dispatch),
        "ended dispatch missing with --all:\n{expanded_text}"
    );

    // `arc-coordination/1` JSON remains full without `--all`.
    let json = report(&repo, "--series", "ship");
    assert_eq!(json["schema"], "arc-coordination/1", "{json}");
    let changes = json["changes"].as_array().unwrap();
    assert_eq!(changes.len(), 2, "{json}");
    assert!(
        changes.iter().any(|c| c["change_id"] == landed),
        "integrated change missing from JSON:\n{json}"
    );
    assert!(
        changes.iter().any(|c| c["change_id"] == active),
        "active change missing from JSON:\n{json}"
    );
    assert_eq!(json["dispatches"].as_array().unwrap().len(), 2, "{json}");
}

/// Claim: `arc coordinate --series` surfaces non-authoritative running T3
/// host-projected delegates matched by child title or child session (plus any
/// unmatched running delegates on the originating T3 thread) without altering
/// `liveness == "unknown"` or the `liveness unknown` banner.
#[test]
fn series_coordinate_projects_advisory_running_t3_delegates_without_altering_liveness() {
    let repo = Repo::new();
    let env_id = "44444444-2222-4333-8444-555555555555";
    let lead_thread = "t3-series-lead";
    let lead_session = "11111111-2222-4333-8444-000000000010";
    let child_s2_session = "019f0000-0000-7000-8000-000000000052";
    let lead_link = format!("t3-thread://v2/{env_id}/{lead_thread}");

    stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "reporting",
        "--title",
        "Extension Reporting Fixes",
        "--item",
        "Slice 1",
        "--item",
        "Slice 2",
        "--item",
        "Slice 3",
    ]));

    let open_slice = |slug: &str, item: &str| -> String {
        let out = stdout(
            repo.arc(&repo.root)
                .env("ARC_HARNESS", "claude")
                .env("ARC_SESSION", lead_session)
                .env("ARC_SESSION_LINK", &lead_link)
                .args(["begin", slug, "--item", &format!("reporting:{item}")]),
        );
        opened_change_id(&out)
    };
    let c1 = open_slice("ext-report-s1", "i1");
    let c2 = open_slice("ext-report-s2", "i2");
    let c3 = open_slice("ext-report-s3", "i3");

    // Child delegate claims c2 under its own native session.
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "worker-s2")
        .env("ARC_HARNESS", "codex")
        .env("ARC_SESSION", child_s2_session)
        .args(["claim", &c2])
        .assert()
        .success();

    // Seed T3 SQLite DB with child threads (titles + child provider thread for s2) and subagents.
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
            ('{lead_thread}', 'Lead Thread', 'claudeAgent', 'pt-lead', NULL, '2026-12-13T00:00:00Z', '{{}}'),
            ('child-s1', 'Implement ext-report-s1 reporting fix', 'antigravity', 'pt-c1', NULL, '2026-12-13T00:01:00Z', '{{}}'),
            ('child-s2', 'Generic worker title', 'codex', 'pt-c2', NULL, '2026-12-13T00:01:00Z', '{{}}'),
            ('child-unmatched', 'Investigate unrelated metrics', 'antigravity', 'pt-cu', NULL, '2026-12-13T00:01:00Z', '{{}}'),
            ('child-done', 'Completed ext-report-s3 run', 'antigravity', 'pt-cd', NULL, '2026-12-13T00:01:00Z', '{{}}');
         INSERT INTO orchestration_v2_projection_provider_threads VALUES
            ('pt-lead', '{lead_thread}', 1, '{{\"nativeThreadRef\":{{\"driver\":\"claudeAgent\",\"nativeId\":\"{lead_session}\"}}}}'),
            ('pt-c2', 'child-s2', 1, '{{\"nativeThreadRef\":{{\"driver\":\"codex\",\"nativeId\":\"{child_s2_session}\"}}}}');
         INSERT INTO orchestration_v2_projection_subagents VALUES
            ('sub-s1', '{lead_thread}', 'r1', 'pt-lead', 'child-s1', 'app_owned', 'running', '2026-12-13T00:01:00Z', NULL, '2026-12-13T00:02:00Z', 'antigravity', 'inst-1', 'pending'),
            ('sub-s2', '{lead_thread}', 'r1', 'pt-lead', 'child-s2', 'app_owned', 'running', '2026-12-13T00:01:00Z', NULL, '2026-12-13T00:02:00Z', 'codex', 'inst-2', 'pending'),
            ('sub-unmatched', '{lead_thread}', 'r1', 'pt-lead', 'child-unmatched', 'app_owned', 'running', '2026-12-13T00:01:00Z', NULL, '2026-12-13T00:02:00Z', 'antigravity', 'inst-1', 'pending'),
            ('sub-done', '{lead_thread}', 'r1', 'pt-lead', 'child-done', 'app_owned', 'completed', '2026-12-13T00:01:00Z', '2026-12-13T00:03:00Z', '2026-12-13T00:03:00Z', 'antigravity', 'inst-1', 'delivered');"
    );
    let status = Command::new("sqlite3").arg(&db).arg(&sql).status().unwrap();
    assert!(status.success());

    let doc = report(&repo, "--series", "reporting");
    let changes = doc["changes"].as_array().unwrap();
    let find_change = |id: &str| changes.iter().find(|c| c["change_id"] == id).unwrap();

    let ch1 = find_change(&c1);
    assert_eq!(ch1["t3_delegates"].as_array().unwrap().len(), 1, "{ch1}");
    assert_eq!(ch1["t3_delegates"][0]["subagent_id"], "sub-s1", "{ch1}");
    assert_eq!(ch1["t3_delegates"][0]["matched_by"], "title_match", "{ch1}");

    let ch2 = find_change(&c2);
    assert_eq!(ch2["t3_delegates"].as_array().unwrap().len(), 1, "{ch2}");
    assert_eq!(ch2["t3_delegates"][0]["subagent_id"], "sub-s2", "{ch2}");
    assert_eq!(
        ch2["t3_delegates"][0]["matched_by"], "child_session",
        "{ch2}"
    );

    let ch3 = find_change(&c3);
    assert!(
        ch3.get("t3_delegates").is_none(),
        "completed delegate must not project as running: {ch3}"
    );

    let threads = doc["t3_delegates"].as_array().unwrap();
    assert_eq!(threads.len(), 1, "{doc}");
    assert_eq!(threads[0]["basis"], "t3-projection");
    assert_eq!(threads[0]["authoritative"], false);
    assert_eq!(threads[0]["thread_id"], lead_thread);
    assert_eq!(threads[0]["running_count"], 3);
    let unmatched = threads[0]["unmatched"].as_array().unwrap();
    assert_eq!(unmatched.len(), 1, "{threads:?}");
    assert_eq!(unmatched[0]["subagent_id"], "sub-unmatched");
    assert_eq!(
        threads[0]["drill_down_command"],
        format!("tapes exchange --delegates {lead_link}")
    );

    let text = stdout(
        repo.arc(&repo.root)
            .args(["coordinate", "--series", "reporting"]),
    );
    assert!(text.contains("liveness unknown"), "{text}");
    assert!(
        text.contains("t3 delegate (advisory, t3-projection): running antigravity \"Implement ext-report-s1 reporting fix\""),
        "{text}"
    );
    assert!(
        text.contains(
            "t3 delegate (advisory, t3-projection): running codex \"Generic worker title\""
        ),
        "{text}"
    );
    assert!(
        text.contains("t3 delegates (advisory, t3-projection): 3 running on thread t3-series-lead"),
        "{text}"
    );
    assert!(text.contains("Investigate unrelated metrics"), "{text}");
    assert!(
        text.contains(&format!("tapes exchange --delegates {lead_link}")),
        "{text}"
    );
}
