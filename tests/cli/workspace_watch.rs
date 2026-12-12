use crate::common::{
    git, journal_artifact, json_stdout_any_status, opened_change_id, stdout, Repo,
};
use serde_json::Value;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

/// How long a test waits for a line the watch owes. Generous: the debug
/// binary reads slowly on a loaded machine.
const OWED: Duration = Duration::from_secs(60);
/// How long a test waits to conclude the watch printed nothing.
const QUIET: Duration = Duration::from_secs(3);

/// A report without the times it was observed at, which differ between any
/// two reads.
fn bare(mut report: Value) -> Value {
    report.as_object_mut().unwrap().remove("observation");
    report
}

/// What `arc workspace report --json` prints now, bar its observation.
fn fresh_report(repo: &Repo, previous: Option<&std::path::Path>) -> Value {
    let mut report = repo.arc(&repo.root);
    report.args(["workspace", "report", "--json"]);
    if let Some(previous) = previous {
        report.arg("--previous").arg(previous);
    }
    bare(json_stdout_any_status(&mut report))
}

fn request(stdin: &mut std::process::ChildStdin, request: Value) {
    writeln!(stdin, "{request}").unwrap();
    stdin.flush().unwrap();
}

/// Claim: `arc workspace watch` prints the report as one line, then again,
/// equal to a fresh `arc workspace report --json` bar its observation, after
/// each arc write that changes it, whether a journal write or one change's
/// event, including in a project it holds read from the write before; a
/// request to compare with an earlier report is answered with that
/// comparison; a refresh that changes nothing prints nothing; a malformed
/// request is refused on stderr without ending the watch; and the watch
/// exits 0 once its input closes.
/// Rejects a watch that misses the feed, one that keeps a written change's
/// earlier state or a written journal's earlier projection, one that prints
/// an unchanged report again, and one that outlives its consumer.
#[test]
fn watch_follows_writes_and_requests_with_the_report() {
    let repo = Repo::new();
    let change = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "watched",
        "--no-worktree",
    ])));

    let mut watch = repo.spawn_arc_piped(&repo.root, &["workspace", "watch"]);
    let mut stdin = watch.stdin.take().unwrap();
    let (lines, reports) = mpsc::channel::<String>();
    let output = BufReader::new(watch.stdout.take().unwrap());
    let reader = std::thread::spawn(move || {
        for line in output.lines() {
            if lines.send(line.unwrap()).is_err() {
                break;
            }
        }
    });
    let next_report = |what: &str| -> Value {
        let line = reports
            .recv_timeout(OWED)
            .unwrap_or_else(|_| panic!("the watch printed no report {what}"));
        serde_json::from_str(&line).expect("each report is one JSON line")
    };

    let first = next_report("at start");
    assert_eq!(first["schema"], "arc-workspace-report/3");
    assert_eq!(bare(first.clone()), fresh_report(&repo, None));

    // The first write leaves the project held read for the writes after it.
    let (_, noted_file) = journal_artifact(&repo, "noted", "todo", "# Noted\n");
    let noted = next_report("after a journal write");
    assert_eq!(bare(noted.clone()), fresh_report(&repo, None));
    assert_ne!(bare(noted.clone()), bare(first), "the note changed nothing");

    repo.arc(&repo.root)
        .args(["close", &change, "--abandoned"])
        .assert()
        .success();
    let closed = next_report("after a change event");
    assert_eq!(bare(closed.clone()), fresh_report(&repo, None));
    assert_ne!(bare(closed.clone()), bare(noted), "closing changed nothing");

    // What a journal event alone records, as consuming an artifact does,
    // shows only through a projection read again.
    repo.arc(&repo.root)
        .args(["journal", "consume", &noted_file, "--outcome", "done"])
        .assert()
        .success();
    let consumed = next_report("after a journal write to a held journal");
    assert_eq!(bare(consumed.clone()), fresh_report(&repo, None));
    assert_ne!(
        bare(consumed.clone()),
        bare(closed),
        "consuming changed nothing"
    );
    let closed = consumed;

    let baseline = repo.home.join("baseline.json");
    std::fs::write(&baseline, serde_json::to_string(&closed).unwrap()).unwrap();
    request(
        &mut stdin,
        serde_json::json!({"schema": "arc-workspace-watch-request/1", "refresh": true}),
    );
    request(&mut stdin, serde_json::json!({"refresh": true}));
    request(
        &mut stdin,
        serde_json::json!({"schema": "arc-workspace-watch-request/1", "previous": baseline}),
    );
    // A refresh that printed the unchanged report would be read here first.
    let compared = next_report("after a previous request");
    assert_eq!(compared["previous"], closed["observation"]["finished_at"]);
    assert_eq!(bare(compared), fresh_report(&repo, Some(&baseline)));
    assert!(
        reports.recv_timeout(QUIET).is_err(),
        "the watch printed a report nothing changed"
    );

    drop(stdin);
    let deadline = std::time::Instant::now() + OWED;
    let status = loop {
        if let Some(status) = watch.try_wait().unwrap() {
            break status;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the watch outlived its input"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    let mut stderr = String::new();
    watch
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert_eq!(status.code(), Some(0), "{stderr}");
    assert!(
        stderr.contains("request refused") && stderr.contains("arc-workspace-watch-request/1"),
        "{stderr}"
    );
    reader.join().unwrap();
}

/// A test owns its watch even when an assertion fails.
struct RunningWatch(std::process::Child);

impl Drop for RunningWatch {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Claim: a watch follows a registered project's first ledger write and later
/// events across Git layouts and configured store paths. Unrelated ledger
/// writes and comparison requests leave retained project reads alone.
/// Rejects a watch that needs a binding notice or refresh to see a first ledger,
/// loses later events, or rereads projects on unrelated notices.
#[test]
fn watch_discovers_a_registered_projects_first_ledger() {
    for layout in [
        "default",
        "linked",
        "separate",
        "data-root",
        "exact",
        "journal-first",
    ] {
        let repo = Repo::new();
        let mut cwd = repo.root.clone();
        let mut environment: Vec<(&str, &Path)> = Vec::new();
        let store_parent = repo.home.join("stores");
        let store_alias = repo.home.join("store-alias");
        let store_path = store_alias.join("missing/ledgers");
        match layout {
            "journal-first" => {
                cwd = repo.home.join("journal-first");
                std::fs::create_dir(&cwd).unwrap();
                stdout(repo.arc(&cwd).args(["journal", "bind"]));
            }
            "linked" => {
                cwd = repo.home.join("linked");
                git(
                    &repo.root,
                    &["worktree", "add", "--detach", cwd.to_str().unwrap()],
                );
            }
            "separate" => git(
                &repo.root,
                &[
                    "init",
                    "--separate-git-dir",
                    repo.home.join("git-admin").to_str().unwrap(),
                ],
            ),
            "data-root" | "exact" => {
                std::fs::create_dir(&store_parent).unwrap();
                std::os::unix::fs::symlink(&store_parent, &store_alias).unwrap();
                let setting = if layout == "exact" {
                    "ARC_DATA_DIR"
                } else {
                    "ARC_DATA_ROOT"
                };
                environment.push((setting, &store_path));
            }
            _ => {}
        }
        let arc = || {
            let mut command = repo.arc(&cwd);
            command.envs(environment.iter().copied());
            command
        };
        let fresh = || {
            bare(json_stdout_any_status(arc().args([
                "workspace",
                "report",
                "--json",
            ])))
        };
        arc()
            .args(["journal", "log", "registered", "Journal only"])
            .assert()
            .success();

        let mut watch = RunningWatch(repo.spawn_arc_piped_with_env(
            &cwd,
            &["workspace", "watch"],
            &environment,
        ));
        let (lines, reports) = mpsc::channel();
        let output = BufReader::new(watch.0.stdout.take().unwrap());
        let reader = std::thread::spawn(move || {
            for line in output.lines() {
                if lines.send(line.unwrap()).is_err() {
                    break;
                }
            }
        });
        let next = |what: &str| -> Value {
            let line = reports
                .recv_timeout(OWED)
                .unwrap_or_else(|_| panic!("{layout}: the watch printed no report {what}"));
            serde_json::from_str(&line).unwrap()
        };
        let initial = next("at start");
        assert_eq!(initial["projects"].as_array().unwrap().len(), 1, "{layout}");
        assert_eq!(
            initial["sections"]["in_flight"],
            serde_json::json!([]),
            "{layout}"
        );
        assert_eq!(bare(initial.clone()), fresh());

        if layout == "journal-first" {
            git(&cwd, &["init", "-b", "master"]);
            git(
                &cwd,
                &[
                    "-c",
                    "user.name=Tester",
                    "-c",
                    "user.email=tester@example.invalid",
                    "commit",
                    "--allow-empty",
                    "-m",
                    "First",
                ],
            );
        }
        let change = opened_change_id(&stdout(arc().args([
            "begin",
            "first-ledger",
            "--no-worktree",
            "--target",
            "master",
        ])));
        let opened = fresh();
        assert_eq!(
            opened["sections"]["in_flight"][0]["change_id"], change,
            "{layout}"
        );
        assert_eq!(
            bare(next("after the first ledger write")),
            opened,
            "{layout}"
        );

        arc()
            .args(["close", &change, "--abandoned"])
            .assert()
            .success();
        let closed = bare(next("after closing the change"));
        assert_eq!(
            closed["sections"]["in_flight"],
            serde_json::json!([]),
            "{layout}"
        );
        assert_eq!(closed, fresh());

        if layout == "default" {
            let unrelated = Repo::new();
            let other_change = opened_change_id(&stdout(unrelated.arc(&unrelated.root).args([
                "begin",
                "unregistered-here",
                "--no-worktree",
            ])));
            let journal_dir = Path::new(initial["projects"][0]["journal_dir"].as_str().unwrap());
            let silent_file = "20261101T000000Z-unannounced-todo.md";
            std::fs::write(journal_dir.join(silent_file), "# Unannounced\n").unwrap();
            repo.arc(&unrelated.root)
                .args(["close", &other_change, "--abandoned"])
                .assert()
                .success();
            assert!(
                reports.recv_timeout(QUIET).is_err(),
                "unrelated ledger invalidated the registered project"
            );

            let baseline = repo.home.join("initial.json");
            std::fs::write(&baseline, initial.to_string()).unwrap();
            let stdin = watch.0.stdin.as_mut().unwrap();
            request(
                stdin,
                serde_json::json!({"schema": "arc-workspace-watch-request/1", "previous": baseline}),
            );
            let compared = next("after a comparison request");
            assert_eq!(compared["previous"], initial["observation"]["finished_at"]);
            assert_eq!(compared["sections"]["work"], serde_json::json!([]));
            request(
                stdin,
                serde_json::json!({"schema": "arc-workspace-watch-request/1", "refresh": true}),
            );
            assert_eq!(
                next("after a refresh")["sections"]["work"][0]["file"],
                silent_file
            );
        }

        drop(watch.0.stdin.take());
        assert!(watch.0.wait().unwrap().success());
        reader.join().unwrap();
    }
}

/// Claim: a report and its watch attach each library to its own journal,
/// including a library-only update to one of two projects with the same label.
/// Rejects either library being shared with or overwritten by its namesake.
#[test]
fn report_and_watch_keep_same_label_libraries_separate() {
    let first = Repo::new();
    let second = Repo::new();
    let (first_dir, first_file) = journal_artifact(&first, "first", "conclusion", "# First\n");
    let second_body = first.home.join("second.md");
    std::fs::write(&second_body, "# Second\n").unwrap();
    let second_path = stdout(first.arc(&second.root).args([
        "journal",
        "note",
        "second",
        "--kind",
        "conclusion",
        "--body-file",
        second_body.to_str().unwrap(),
    ]));
    let second_path = std::path::Path::new(second_path.trim());
    let second_file = second_path.file_name().unwrap().to_str().unwrap();
    let fresh = || {
        bare(json_stdout_any_status(first.arc(&first.root).args([
            "workspace",
            "report",
            "--library",
            "--json",
        ])))
    };
    let check_libraries = |report: &Value, second_pinned: bool| {
        let projects = report["projects"].as_array().unwrap();
        assert_eq!(projects.len(), 2);
        for (dir, file, pinned) in [
            (first_dir.as_path(), first_file.as_str(), false),
            (second_path.parent().unwrap(), second_file, second_pinned),
        ] {
            let project = projects
                .iter()
                .find(|project| project["journal_dir"] == dir.to_str().unwrap())
                .unwrap();
            assert_eq!(project["project"], "repo");
            let library = project["library"].as_array().unwrap();
            assert_eq!(library.len(), 1);
            assert_eq!(library[0]["file"], file, "library for {}", dir.display());
            assert_eq!(library[0]["path"], dir.join(file).to_str().unwrap());
            assert_eq!(
                library[0].get("pinned").and_then(Value::as_bool),
                pinned.then_some(true)
            );
        }
    };
    let initial = fresh();
    check_libraries(&initial, false);

    let mut watch =
        RunningWatch(first.spawn_arc_piped(&first.root, &["workspace", "watch", "--library"]));
    let (lines, reports) = mpsc::channel();
    let output = BufReader::new(watch.0.stdout.take().unwrap());
    let reader = std::thread::spawn(move || {
        for line in output.lines() {
            if lines.send(line.unwrap()).is_err() {
                break;
            }
        }
    });
    let next = || bare(serde_json::from_str(&reports.recv_timeout(OWED).unwrap()).unwrap());
    assert_eq!(next(), initial);

    first
        .arc(&second.root)
        .args(["journal", "pin", second_file])
        .assert()
        .success();
    let pinned = next();
    check_libraries(&pinned, true);
    assert_eq!(pinned, fresh());
    drop(watch.0.stdin.take());
    assert!(watch.0.wait().unwrap().success());
    reader.join().unwrap();
}

/// Claim: --library emits a report for non-actionable filings and amendments,
/// including repeated writes to a held journal, identical to a fresh library
/// report apart from observation. Pinning and unpinning a consumed artifact
/// each emit its current mark, including within one recorded second.
/// A refresh with no change stays silent.
/// Rejects comparisons that omit the library, cached libraries that are not
/// invalidated on notices, missed pin changes, stale marks,
/// stale event projections and unconditional emissions.
#[test]
fn watch_library_emits_non_actionable_writes_and_held_updates() {
    let repo = Repo::new();
    journal_artifact(&repo, "reference", "note", "# Reference\n");
    let mut watch =
        RunningWatch(repo.spawn_arc_piped(&repo.root, &["workspace", "watch", "--library"]));
    let mut stdin = watch.0.stdin.take().unwrap();
    let (lines, reports) = mpsc::channel::<String>();
    let output = BufReader::new(watch.0.stdout.take().unwrap());
    let reader = std::thread::spawn(move || {
        for line in output.lines() {
            if lines.send(line.unwrap()).is_err() {
                break;
            }
        }
    });
    let fresh = || {
        bare(json_stdout_any_status(repo.arc(&repo.root).args([
            "workspace",
            "report",
            "--library",
            "--json",
        ])))
    };
    let next = |what: &str| -> Value {
        let line = reports
            .recv_timeout(OWED)
            .unwrap_or_else(|_| panic!("the library watch printed no report {what}"));
        bare(serde_json::from_str(&line).expect("one JSON report per line"))
    };
    assert_eq!(next("at start"), fresh());
    let (_, conclusion) = journal_artifact(&repo, "finished", "conclusion", "# Finished\n");
    let filed = next("after a non-actionable conclusion");
    assert_eq!(filed, fresh());
    assert!(filed["sections"]["work"].as_array().unwrap().is_empty());
    repo.arc(&repo.root)
        .args([
            "journal",
            "correct",
            &conclusion,
            "--target",
            "artifact",
            "--field",
            "title",
            "--value",
            "Corrected conclusion",
        ])
        .assert()
        .success();
    let corrected = next("after a title correction in a held journal");
    assert_eq!(corrected, fresh());
    assert_ne!(corrected, filed);
    let row = corrected["projects"][0]["library"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["file"] == conclusion)
        .unwrap();
    assert_eq!(row["title"], "Corrected conclusion");
    repo.arc(&repo.root)
        .args(["journal", "consume", &conclusion, "--outcome", "done"])
        .assert()
        .success();
    let consumed = next("after consumption in a held journal");
    assert_eq!(consumed, fresh());
    assert_eq!(
        consumed["projects"][0]["library"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["file"] == conclusion)
            .unwrap()["status"],
        "consumed"
    );
    let mut previous = consumed;
    for (verb, mark) in [("pin", Some(true)), ("unpin", None)] {
        repo.arc(&repo.root)
            .args(["journal", verb, &conclusion])
            .assert()
            .success();
        let changed = next(&format!("after {verb} in a held journal"));
        assert_eq!(changed, fresh());
        let row = changed["projects"][0]["library"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["file"] == conclusion)
            .unwrap();
        assert_eq!(row.get("pinned").and_then(Value::as_bool), mark);
        assert_ne!(changed, previous);
        previous = changed;
    }
    request(
        &mut stdin,
        serde_json::json!({"schema": "arc-workspace-watch-request/1", "refresh": true}),
    );
    assert!(
        reports.recv_timeout(QUIET).is_err(),
        "unchanged library emitted again"
    );
    drop(stdin);
    assert!(watch.0.wait().unwrap().success());
    reader.join().unwrap();
}

/// Claim: a watch given `--progress` prints the report again when an item of
/// a series changes and when a linked change's ledger does, each time equal
/// to a fresh report. Rejects a page left showing a stage the ledger has
/// moved past, and an item edit that reaches no reader until another write.
#[test]
fn watch_progress_emits_item_edits_and_linked_ledger_writes() {
    let repo = Repo::new();
    repo.arc(&repo.root)
        .args(["progress", "start", "watched", "--title", "Watched"])
        .args(["--item", "Linked", "--item", "By hand"])
        .assert()
        .success();
    let begun =
        stdout(
            repo.arc(&repo.root)
                .args(["begin", "watched-work", "--item", "watched:i1"]),
        );
    let change = opened_change_id(&begun);
    let mut watch =
        RunningWatch(repo.spawn_arc_piped(&repo.root, &["workspace", "watch", "--progress"]));
    let stdin = watch.0.stdin.take().unwrap();
    let (lines, reports) = mpsc::channel::<String>();
    let output = BufReader::new(watch.0.stdout.take().unwrap());
    let reader = std::thread::spawn(move || {
        for line in output.lines() {
            if lines.send(line.unwrap()).is_err() {
                break;
            }
        }
    });
    let fresh = || {
        bare(json_stdout_any_status(repo.arc(&repo.root).args([
            "workspace",
            "report",
            "--progress",
            "--json",
        ])))
    };
    let next = |what: &str| -> Value {
        let line = reports
            .recv_timeout(OWED)
            .unwrap_or_else(|_| panic!("the progress watch printed no report {what}"));
        bare(serde_json::from_str(&line).expect("one JSON report per line"))
    };
    let items = |report: &Value| report["projects"][0]["progress"][0]["items"].clone();
    let started = next("at start");
    assert_eq!(started, fresh());
    assert_eq!(items(&started)[0]["change"], change.as_str());
    assert_eq!(items(&started)[0]["stage"], "opened");
    assert_eq!(items(&started)[1]["stage"], "open");

    repo.arc(&repo.root)
        .args(["progress", "done", "watched", "i2"])
        .assert()
        .success();
    let edited = next("after an item was marked done");
    assert_eq!(edited, fresh());
    assert_eq!(items(&edited)[1]["stage"], "done");

    let worktree = repo.home.join(".worktrees").join("repo-watched-work");
    repo.commit(&worktree, "watched.txt", "one\n", "feat: watched");
    stdout(repo.arc(&worktree).args(["snapshot", "watched-work"]));
    let snapshotted = next("after the linked change recorded a patchset");
    assert_eq!(snapshotted, fresh());
    assert_eq!(items(&snapshotted)[0]["stage"], "snapshotted");

    drop(stdin);
    drop(watch);
    reader.join().unwrap();
}

/// Claim: a watch given `--progress` re-reads a project whose series item is
/// linked into another project's ledger when that ledger is written, so the
/// item's stage in the next report equals a fresh report's. Rejects a watch
/// that re-reads only the project whose ledger was written and keeps the
/// linking project's earlier stage.
#[test]
fn watch_progress_follows_an_item_linked_into_another_project() {
    let repo = Repo::new();
    let other = repo.root.parent().unwrap().join("other");
    std::fs::create_dir_all(&other).unwrap();
    for args in [
        &["init", "-b", "master"][..],
        &["config", "user.name", "Tester"],
        &["config", "user.email", "tester@example.invalid"],
        &["config", "commit.gpgsign", "false"],
    ] {
        git(&other, args);
    }
    repo.commit(&other, "README.md", "other\n", "init");
    let other = std::fs::canonicalize(other).unwrap();
    git(&other, &["branch", "arc/remote", "HEAD"]);
    let change = opened_change_id(&stdout(repo.arc(&other).args([
        "begin",
        "remote",
        "--adopt",
        "arc/remote",
    ])));
    repo.arc(&repo.root)
        .args(["progress", "start", "linked", "--title", "Linked"])
        .args(["--item", "Remote"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["progress", "link", "linked", "i1"])
        .arg(format!("other::{change}"))
        .assert()
        .success();

    let mut watch =
        RunningWatch(repo.spawn_arc_piped(&repo.root, &["workspace", "watch", "--progress"]));
    let stdin = watch.0.stdin.take().unwrap();
    let (lines, reports) = mpsc::channel::<String>();
    let output = BufReader::new(watch.0.stdout.take().unwrap());
    let reader = std::thread::spawn(move || {
        for line in output.lines() {
            if lines.send(line.unwrap()).is_err() {
                break;
            }
        }
    });
    let next = |what: &str| -> Value {
        let line = reports
            .recv_timeout(OWED)
            .unwrap_or_else(|_| panic!("the progress watch printed no report {what}"));
        bare(serde_json::from_str(&line).expect("one JSON report per line"))
    };
    let stage = |report: &Value| -> Value {
        report["projects"]
            .as_array()
            .unwrap()
            .iter()
            .map(|project| &project["progress"][0]["items"][0])
            .find(|item| item.get("project_slug").is_some())
            .map(|item| item["stage"].clone())
            .unwrap_or_else(|| panic!("no linked item in {report}"))
    };
    assert_eq!(stage(&next("at start")), "opened");

    git(&other, &["checkout", "arc/remote"]);
    repo.commit(&other, "remote.txt", "one\n", "feat: remote");
    stdout(repo.arc(&other).args(["snapshot", "remote"]));
    let snapshotted = next("after the other project's change recorded a patchset");
    assert_eq!(stage(&snapshotted), "snapshotted");

    drop(stdin);
    drop(watch);
    reader.join().unwrap();
}

/// A foreign prerequisite can change readiness without any change link.
/// The owner must follow its journal even after the blocker disappears.
#[test]
fn watch_progress_tracks_foreign_prerequisites_without_change_links() {
    let repo = Repo::new();
    let other = super::progress::sibling_project(&repo, "upstream");
    let upstream = stdout(repo.arc(&other).args([
        "progress", "start", "up", "--title", "Upstream", "--item", "First",
    ]));
    let file = upstream.lines().next().unwrap().trim();
    stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "down",
        "--title",
        "Downstream",
        "--item",
        "Second",
    ]));
    stdout(repo.arc(&repo.root).args([
        "progress",
        "depend",
        "down",
        "i1",
        "--on",
        &format!("upstream::{file}:i1"),
    ]));
    let mut watch =
        RunningWatch(repo.spawn_arc_piped(&repo.root, &["workspace", "watch", "--progress"]));
    let (mut lines, _) = PipeReader::new(watch.0.stdout.take().unwrap(), None);
    let mut check = |expected: &str| {
        let line = bare(lines.next_line(OWED).unwrap().unwrap());
        let mut fresh = repo.arc(&repo.root);
        fresh.args(["workspace", "report", "--json", "--progress"]);
        assert_eq!(line, bare(json_stdout_any_status(&mut fresh)));
        let local = line["projects"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["project"] == "repo")
            .unwrap();
        assert_eq!(local["progress"][0]["items"][0]["readiness"], expected);
    };
    check("blocked");
    stdout(repo.arc(&other).args(["progress", "done", file, "i1"]));
    check("ready");
    stdout(repo.arc(&other).args(["progress", "reopen", file, "i1"]));
    check("blocked");
}

/// Claim: `arc workspace watch --milestones` invalidates a milestone owner's
/// row when a foreign project referenced only through an item's `depends_on`
/// prerequisite completes that prerequisite, so the milestone's derived
/// readiness updates without needing a write in the owner project.
#[test]
fn watch_milestones_invalidates_on_foreign_prerequisite_completion() {
    let repo = Repo::new();
    let other = repo.root.parent().unwrap().join("other-ms");
    std::fs::create_dir_all(&other).unwrap();
    for args in [
        &["init", "-b", "master"][..],
        &["config", "user.name", "Tester"],
        &["config", "user.email", "tester@example.invalid"],
        &["config", "commit.gpgsign", "false"],
    ] {
        git(&other, args);
    }
    repo.commit(&other, "README.md", "other\n", "init");
    let other = std::fs::canonicalize(other).unwrap();

    let remote_series = stdout(repo.arc(&other).args([
        "progress",
        "start",
        "upstream",
        "--title",
        "Upstream",
        "--item",
        "Upstream blocker",
    ]))
    .lines()
    .next()
    .unwrap()
    .trim()
    .to_string();

    let local_series = stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "downstream",
        "--title",
        "Downstream",
        "--wave",
        "w0",
        "--item",
        "Waits on upstream",
        "--item-wave",
        "i1=w0",
    ]))
    .lines()
    .next()
    .unwrap()
    .trim()
    .to_string();

    // Local track item depends on a foreign series item; the milestone itself
    // attaches ONLY the local track.
    repo.arc(&repo.root)
        .args([
            "progress",
            "depend",
            &local_series,
            "i1",
            "--on",
            &format!("other-ms::{remote_series}:i1"),
        ])
        .assert()
        .success();

    let ms = stdout(repo.arc(&repo.root).args([
        "milestone",
        "start",
        "dep-watch",
        "--title",
        "Dependency Watch",
        "--wave",
        "w0",
    ]))
    .trim()
    .to_string();
    repo.arc(&repo.root)
        .args(["milestone", "track", "add", &ms, &local_series])
        .assert()
        .success();

    let mut watch =
        RunningWatch(repo.spawn_arc_piped(&repo.root, &["workspace", "watch", "--milestones"]));
    let stdin = watch.0.stdin.take().unwrap();
    let (lines, reports) = mpsc::channel::<String>();
    let output = BufReader::new(watch.0.stdout.take().unwrap());
    let reader = std::thread::spawn(move || {
        for line in output.lines() {
            if lines.send(line.unwrap()).is_err() {
                break;
            }
        }
    });
    let next = |what: &str| -> Value {
        let line = reports
            .recv_timeout(OWED)
            .unwrap_or_else(|_| panic!("the milestone watch printed no report {what}"));
        bare(serde_json::from_str(&line).expect("one JSON report per line"))
    };
    let readiness = |report: &Value| -> String {
        report["projects"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|p| p.get("milestones").and_then(|m| m.as_array()))
            .flatten()
            .find(|m| m["file"] == ms)
            .and_then(|m| m["tracks"][0]["items"][0]["readiness"].as_str())
            .map(str::to_string)
            .unwrap_or_else(|| panic!("no milestone {ms} in {report}"))
    };

    assert_eq!(readiness(&next("at start")), "blocked");

    // Completing the foreign prerequisite in `other-ms` must invalidate the
    // owner project's milestone row and emit a fresh report with readiness=ready.
    repo.arc(&other)
        .args(["progress", "done", &remote_series, "i1"])
        .assert()
        .success();
    let updated = next("after foreign prerequisite completed");
    assert_eq!(readiness(&updated), "ready");

    drop(stdin);
    drop(watch);
    reader.join().unwrap();
}

/// Claim: `arc workspace watch --milestones` invalidates an owner's milestone
/// row when a previously unregistered foreign journal registers and writes, so
/// an initially `unavailable` track resolves in the next emitted watch report.
#[test]
fn watch_milestones_resolves_track_when_foreign_journal_registers() {
    let repo = Repo::new();
    let other = repo.root.parent().unwrap().join("late-upstream");
    std::fs::create_dir_all(&other).unwrap();
    for args in [
        &["init", "-b", "master"][..],
        &["config", "user.name", "Tester"],
        &["config", "user.email", "tester@example.invalid"],
        &["config", "commit.gpgsign", "false"],
    ] {
        git(&other, args);
    }
    repo.commit(&other, "README.md", "other\n", "init");
    let other = std::fs::canonicalize(other).unwrap();

    // Start the foreign series once to attach it, then park its journal so the
    // project is unregistered when the watch opens.
    let remote_series = stdout(repo.arc(&other).args([
        "progress",
        "start",
        "restored",
        "--title",
        "Restored track",
        "--item",
        "Item one",
    ]))
    .lines()
    .next()
    .unwrap()
    .trim()
    .to_string();
    let other_journal = std::path::PathBuf::from(
        crate::common::json_stdout(repo.arc(&other).args(["progress", "--json"]))["journal_dir"]
            .as_str()
            .unwrap(),
    );

    let ms = stdout(repo.arc(&repo.root).args([
        "milestone",
        "start",
        "late-reg",
        "--title",
        "Late Registration",
    ]))
    .trim()
    .to_string();
    repo.arc(&repo.root)
        .args([
            "milestone",
            "track",
            "add",
            &ms,
            &format!("late-upstream::{remote_series}"),
        ])
        .assert()
        .success();

    let parked = other_journal.with_extension("parked");
    std::fs::rename(&other_journal, &parked).unwrap();

    let mut watch =
        RunningWatch(repo.spawn_arc_piped(&repo.root, &["workspace", "watch", "--milestones"]));
    let stdin = watch.0.stdin.take().unwrap();
    let (lines, reports) = mpsc::channel::<String>();
    let output = BufReader::new(watch.0.stdout.take().unwrap());
    let reader = std::thread::spawn(move || {
        for line in output.lines() {
            if lines.send(line.unwrap()).is_err() {
                break;
            }
        }
    });
    let next = |what: &str| -> Value {
        let line = reports
            .recv_timeout(OWED)
            .unwrap_or_else(|_| panic!("the milestone watch printed no report {what}"));
        bare(serde_json::from_str(&line).expect("one JSON report per line"))
    };
    let track = |report: &Value| -> Value {
        report["projects"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|p| p.get("milestones").and_then(|m| m.as_array()))
            .flatten()
            .find(|m| m["file"] == ms)
            .map(|m| m["tracks"][0].clone())
            .unwrap_or_else(|| panic!("no milestone {ms} in {report}"))
    };

    let initial = track(&next("at start"));
    assert!(
        initial["unavailable"]
            .as_str()
            .is_some_and(|s| s.contains("no journal is registered")),
        "expected unavailable track initially, got: {initial}"
    );

    // Restore the foreign journal and append a journal write so the feed
    // announces the newly registered journal.
    std::fs::rename(&parked, &other_journal).unwrap();
    repo.arc(&other)
        .args(["progress", "add", &remote_series, "Second item"])
        .assert()
        .success();

    let resolved = track(&next("after foreign journal registered and wrote"));
    assert!(
        resolved["unavailable"].is_null(),
        "expected track to resolve after registration, got: {resolved}"
    );
    assert_eq!(resolved["title"], "Restored track");

    drop(stdin);
    drop(watch);
    reader.join().unwrap();
}

/// Recursive read-only snapshot of a fixture tree: relative path to `(mode, sha256)`.
fn tree_snapshot(
    root: &Path,
) -> std::collections::BTreeMap<std::path::PathBuf, (u32, Option<Vec<u8>>)> {
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::MetadataExt;

    fn walk(
        base: &Path,
        dir: &Path,
        out: &mut std::collections::BTreeMap<std::path::PathBuf, (u32, Option<Vec<u8>>)>,
    ) {
        let mut entries: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        entries.sort();
        for path in entries {
            let meta = std::fs::symlink_metadata(&path).unwrap();
            let rel = path.strip_prefix(base).unwrap().to_path_buf();
            let digest = if meta.is_file() {
                Some(Sha256::digest(std::fs::read(&path).unwrap()).to_vec())
            } else {
                None
            };
            out.insert(rel, (meta.mode(), digest));
            if meta.is_dir() {
                walk(base, &path, out);
            }
        }
    }

    let mut out = std::collections::BTreeMap::new();
    walk(root, root, &mut out);
    out
}

/// Bounded raw reader over a child watch stdout pipe that supports holding
/// backpressure on the initial oversized line.
struct PipeReader {
    stdout: std::process::ChildStdout,
    buffer: Vec<u8>,
}

impl PipeReader {
    fn new(stdout: std::process::ChildStdout, request_pipesize: Option<i32>) -> (Self, usize) {
        use std::os::fd::AsRawFd;
        let fd = stdout.as_raw_fd();
        if let Some(size) = request_pipesize {
            // SAFETY: `fd` is owned by `stdout`.
            let _ = unsafe { libc::fcntl(fd, libc::F_SETPIPE_SZ, size) };
        }
        // SAFETY: `fd` is owned by `stdout`.
        let capacity = unsafe { libc::fcntl(fd, libc::F_GETPIPE_SZ) };
        assert!(capacity > 0, "F_GETPIPE_SZ failed");
        (
            Self {
                stdout,
                buffer: Vec::new(),
            },
            capacity as usize,
        )
    }

    fn read_chunk(&mut self, max: usize, timeout: Duration) -> Option<usize> {
        use std::os::fd::AsRawFd;
        let mut pfd = libc::pollfd {
            fd: self.stdout.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let millis = libc::c_int::try_from(timeout.as_millis()).unwrap_or(libc::c_int::MAX);
        // SAFETY: `pfd` is valid and `stdout` owns the descriptor.
        let ready = unsafe { libc::poll(&mut pfd, 1, millis) };
        if ready <= 0 {
            return None;
        }
        let mut chunk = vec![0u8; max];
        let count = self.stdout.read(&mut chunk).unwrap();
        self.buffer.extend_from_slice(&chunk[..count]);
        Some(count)
    }

    fn hold_initial(&mut self, timeout: Duration) {
        let count = self
            .read_chunk(64, timeout)
            .expect("initial report prefix did not become ready");
        assert!(
            count > 0 && self.buffer.starts_with(b"{"),
            "initial report prefix was not JSON: {:?}",
            String::from_utf8_lossy(&self.buffer)
        );
    }

    fn next_line(&mut self, timeout: Duration) -> Option<Result<Value, &'static str>> {
        let deadline = std::time::Instant::now() + timeout;
        while !self.buffer.contains(&b'\n') {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                return None;
            }
            match self.read_chunk(65536, remaining) {
                None => return None,
                Some(0) => return Some(Err("eof")),
                Some(_) => {}
            }
        }
        let newline = self.buffer.iter().position(|byte| *byte == b'\n').unwrap();
        let line: Vec<u8> = self.buffer.drain(..=newline).collect();
        let report: Value =
            serde_json::from_slice(&line[..line.len() - 1]).expect("each watch line is valid JSON");
        assert_eq!(report["schema"], "arc-workspace-report/3");
        Some(Ok(report))
    }

    fn finish(mut self, mut watch: RunningWatch) -> (std::process::ExitStatus, usize, String) {
        drop(watch.0.stdin.take());
        let deadline = std::time::Instant::now() + OWED;
        let status = loop {
            if let Some(status) = watch.0.try_wait().unwrap() {
                break status;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "watch outlived closed stdin"
            );
            std::thread::sleep(Duration::from_millis(25));
        };
        let mut tail = Vec::new();
        self.stdout.read_to_end(&mut tail).unwrap();
        let remaining = self.buffer.len() + tail.len();
        let mut stderr = String::new();
        watch
            .0
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut stderr)
            .unwrap();
        (status, remaining, stderr)
    }
}

fn padded_feed_line(unregistered_dir: &Path, existing_len: u64) -> Vec<u8> {
    const ROTATE_AT: u64 = 1 << 20;
    let template = serde_json::json!({
        "schema": "arc-workspace-feed/1",
        "source": "journal",
        "dir": unregistered_dir.to_str().unwrap(),
        "at": "2000-01-01T00:00:00.000Z",
        "padding": "",
    })
    .to_string();
    let split = template.rfind("\"\"").unwrap();
    let prefix = &template.as_bytes()[..split];
    let suffix = &template.as_bytes()[split + 2..];
    let target = (ROTATE_AT - 1 - existing_len) as usize;
    let pad_len = target - prefix.len() - suffix.len() - 3;
    let mut line = Vec::with_capacity(target);
    line.extend_from_slice(prefix);
    line.push(b'"');
    line.resize(line.len() + pad_len, b'x');
    line.push(b'"');
    line.extend_from_slice(suffix);
    line.push(b'\n');
    assert_eq!(line.len(), target);
    line
}

/// Claim: a workspace watch whose feed had no active inode at startup still
/// delivers genuine writes that land in a rotated generation — both when the
/// replacement active file is absent and when it carries only another
/// project's notice — matching a fresh report without a refresh request, while
/// preserving normal no-rotation and single held-inode rotation delivery.
/// Rejects a follower that ignores `events.jsonl.1` generation changes when no
/// inode is held.
#[test]
fn watch_delivers_notices_across_missing_inode_rotations_and_controls() {
    for case in [
        "normal",
        "held-inode-rotated",
        "missing-inode-rotated",
        "missing-inode-replaced",
    ] {
        let repo = Repo::new();
        let projects = repo.home.join("projects");
        let target = projects.join("target");
        let sibling = projects.join("sibling");
        for dir in [&target, &sibling] {
            std::fs::create_dir_all(dir).unwrap();
            for args in [
                &["init", "-q", "-b", "master"][..],
                &["config", "user.name", "Tester"],
                &["config", "user.email", "tester@example.invalid"],
                &["config", "commit.gpgsign", "false"],
            ] {
                git(dir, args);
            }
            git(dir, &["commit", "-qm", "Seed fixture", "--allow-empty"]);
        }
        let file_fr = |project: &Path, topic: &str, title: &str| {
            repo.arc(project)
                .args(["fr", topic, "--no-scaffold", "--body-file", "-"])
                .write_stdin(format!("# {title}\n\nSynthetic witness.\n"))
                .assert()
                .success();
        };
        let fresh = || {
            bare(json_stdout_any_status(repo.arc(&projects).args([
                "workspace",
                "report",
                "--here",
                "--library",
                "--json",
            ])))
        };

        file_fr(&target, "initial-target", "initial-target");
        file_fr(&sibling, "initial-sibling", "initial-sibling");
        file_fr(&target, "large-initial-report", &"x".repeat(65536));
        let before = fresh();

        let feed_dir = repo.home.join(".local/ai/arc/feed");
        let current = feed_dir.join("events.jsonl");
        let previous = feed_dir.join("events.jsonl.1");
        let held_inode = case == "held-inode-rotated";
        let rotate = case != "normal";
        let replaced = case == "missing-inode-replaced";
        if !held_inode {
            std::fs::rename(&current, &previous).unwrap();
        }
        assert_eq!(current.exists(), held_inode, "{case}");

        let mut watch = RunningWatch(
            repo.spawn_arc_piped(&projects, &["workspace", "watch", "--here", "--library"]),
        );
        let (mut reader, capacity) = PipeReader::new(watch.0.stdout.take().unwrap(), Some(4096));
        let min_bytes = serde_json::to_vec(&before).unwrap().len();
        assert!(
            min_bytes > capacity + 64,
            "{case}: initial report ({min_bytes} B) must exceed pipe ({capacity} B)"
        );

        reader.hold_initial(OWED);

        if rotate {
            let existing = std::fs::metadata(&current).map_or(0, |meta| meta.len());
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&current)
                .unwrap();
            file.write_all(&padded_feed_line(&repo.home.join("unregistered"), existing))
                .unwrap();
            assert_eq!(
                std::fs::metadata(&current).unwrap().len(),
                (1 << 20) - 1,
                "{case}"
            );
        }

        file_fr(&target, "rotation-target", "rotation-target");
        assert_eq!(
            current.exists(),
            !rotate,
            "{case}: unexpected current generation state after target write"
        );
        if replaced {
            file_fr(&sibling, "replacement-sibling", "replacement-sibling");
            assert!(
                current.is_file(),
                "{case}: expected replacement current file"
            );
        }
        let after = fresh();

        let initial = reader
            .next_line(OWED)
            .expect("initial report timed out")
            .expect("unexpected EOF before initial report");
        assert_eq!(bare(initial), before, "{case}: initial parity mismatch");

        let updated = reader
            .next_line(Duration::from_secs(10))
            .unwrap_or_else(|| panic!("{case}: watch missed feed update after rotation"))
            .unwrap_or_else(|err| panic!("{case}: unexpected {err} waiting for updated report"));
        assert_eq!(
            bare(updated),
            after,
            "{case}: updated report differs from fresh report"
        );

        let (status, remaining, stderr) = reader.finish(watch);
        assert_eq!(status.code(), Some(0), "{case}: stderr={stderr}");
        assert_eq!(remaining, 0, "{case}: unexpected trailing stdout bytes");
        assert!(stderr.is_empty(), "{case}: unexpected stderr: {stderr}");
    }
}

/// Restores directory permissions on drop so temporary fixture cleanup succeeds.
struct RestoreMode {
    path: std::path::PathBuf,
    mode: u32,
}

impl Drop for RestoreMode {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(self.mode));
    }
}

/// Claim: `arc workspace watch` starts read-only when the feed directory is
/// absent beneath both writable and mode-0555 readable parents — emitting the
/// initial report matching a fresh report, leaving the fixture untouched, and
/// exiting cleanly on stdin EOF — and wakes once a writer creates the feed and
/// publishes its first notice.
/// Rejects eager feed directory creation at startup or a watch that fails to
/// reattach from an ancestor directory when the first writer arrives.
#[test]
fn watch_starts_read_only_without_feed_dir_and_wakes_on_first_writer() {
    use std::os::unix::fs::PermissionsExt;

    for case in ["writable-parent", "unwritable-parent", "first-writer"] {
        let repo = Repo::new();
        let projects = repo.home.join("projects");
        let target = projects.join("target");
        std::fs::create_dir_all(&target).unwrap();
        for args in [
            &["init", "-q", "-b", "master"][..],
            &["config", "user.name", "Tester"],
            &["config", "user.email", "tester@example.invalid"],
            &["config", "commit.gpgsign", "false"],
        ] {
            git(&target, args);
        }
        git(&target, &["commit", "-qm", "Seed fixture", "--allow-empty"]);
        repo.arc(&target)
            .args(["fr", "initial-target", "--no-scaffold", "--body-file", "-"])
            .write_stdin("# initial-target\n\nSynthetic witness.\n")
            .assert()
            .success();

        let feed_dir = repo.home.join(".local/ai/arc/feed");
        let parent = feed_dir.parent().unwrap().to_path_buf();
        std::fs::remove_dir_all(&feed_dir).unwrap();
        assert!(!feed_dir.exists(), "{case}");

        let _restore = if case == "unwritable-parent" {
            std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o555)).unwrap();
            let cparent = std::ffi::CString::new(parent.as_os_str().as_encoded_bytes()).unwrap();
            // SAFETY: `cparent` is a valid NUL-terminated path.
            assert_ne!(
                unsafe { libc::access(cparent.as_ptr(), libc::W_OK) },
                0,
                "permission witness requires an unprivileged user"
            );
            Some(RestoreMode {
                path: parent.clone(),
                mode: 0o755,
            })
        } else {
            None
        };

        let fresh = || {
            bare(json_stdout_any_status(repo.arc(&projects).args([
                "workspace",
                "report",
                "--here",
                "--library",
                "--json",
            ])))
        };
        let before_tree = tree_snapshot(&repo.home);
        let expected = fresh();
        assert_eq!(
            tree_snapshot(&repo.home),
            before_tree,
            "{case}: one-shot report modified fixture"
        );

        let mut watch = RunningWatch(
            repo.spawn_arc_piped(&projects, &["workspace", "watch", "--here", "--library"]),
        );
        let (mut reader, _) = PipeReader::new(watch.0.stdout.take().unwrap(), None);
        let initial = reader
            .next_line(OWED)
            .expect("initial report timed out")
            .unwrap_or_else(|err| panic!("{case}: unexpected {err} on initial report"));
        assert_eq!(bare(initial), expected, "{case}: initial parity mismatch");
        assert!(
            !feed_dir.exists(),
            "{case}: watch must not create the feed directory"
        );
        assert_eq!(
            tree_snapshot(&repo.home),
            before_tree,
            "{case}: watch modified the fixture at startup"
        );

        if case == "first-writer" {
            // An unrelated creation in the watched parent must not emit a report.
            std::fs::write(parent.join("unrelated-note"), b"noop").unwrap();
            assert!(
                reader.next_line(Duration::from_millis(600)).is_none(),
                "unrelated parent file creation caused a spurious emission"
            );

            repo.arc(&target)
                .args(["fr", "first-writer", "--no-scaffold", "--body-file", "-"])
                .write_stdin("# first-writer\n\nSynthetic witness.\n")
                .assert()
                .success();
            assert!(
                feed_dir.join("events.jsonl").is_file(),
                "writer should initialize the workspace feed"
            );
            let after = fresh();
            let updated = reader
                .next_line(Duration::from_secs(10))
                .expect("watch did not wake after first writer initialized feed")
                .expect("unexpected EOF after first writer");
            assert_eq!(bare(updated), after, "first-writer report parity mismatch");
        }

        let (status, remaining, stderr) = reader.finish(watch);
        assert_eq!(status.code(), Some(0), "{case}: stderr={stderr}");
        assert_eq!(remaining, 0, "{case}: unexpected trailing stdout bytes");
        assert!(stderr.is_empty(), "{case}: unexpected stderr: {stderr}");
        if case != "first-writer" {
            assert_eq!(
                tree_snapshot(&repo.home),
                before_tree,
                "{case}: watch modified the fixture on shutdown"
            );
        }
    }
}

/// Claim: a stalled feed `rotate.lock` bounds best-effort notice publication so
/// an already-committed Arc command returns cleanly while the lock stays held,
/// whereas brief healthy lock contention still publishes its notice and wakes
/// a running `workspace watch`.
/// Rejects an unbounded blocking feed lock that stalls committed commands, and
/// rejects a lock change that drops routine notices under brief contention.
#[test]
fn stalled_feed_lock_bounds_writer_while_brief_contention_delivers() {
    use std::os::fd::AsRawFd;

    let repo = Repo::new();
    let projects = repo.home.join("projects");
    let target = projects.join("target");
    std::fs::create_dir_all(&target).unwrap();
    for args in [
        &["init", "-q", "-b", "master"][..],
        &["config", "user.name", "Tester"],
        &["config", "user.email", "tester@example.invalid"],
        &["config", "commit.gpgsign", "false"],
    ] {
        git(&target, args);
    }
    git(&target, &["commit", "-qm", "Seed fixture", "--allow-empty"]);
    repo.arc(&target)
        .args(["fr", "initial-target", "--no-scaffold", "--body-file", "-"])
        .write_stdin("# initial-target\n\nSynthetic witness.\n")
        .assert()
        .success();

    let feed_dir = repo.home.join(".local/ai/arc/feed");
    let lock_path = feed_dir.join("rotate.lock");
    assert!(feed_dir.is_dir(), "initial write should create feed dir");

    let fresh = || {
        bare(json_stdout_any_status(repo.arc(&projects).args([
            "workspace",
            "report",
            "--here",
            "--library",
            "--json",
        ])))
    };
    let acquire_lock = || {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .unwrap();
        // SAFETY: `file` owns the descriptor until dropped.
        assert_eq!(
            unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0,
            "failed to lock private rotate.lock"
        );
        file
    };

    // Stalled lock: hold rotate.lock past the writer bound and require a real
    // `arc fr` to finish cleanly while the lock remains held.
    let stalled_lock = acquire_lock();
    let mut stalled_child = RunningWatch(repo.spawn_arc_piped(
        &target,
        &["fr", "stalled-lock-fr", "--no-scaffold", "--body-file", "-"],
    ));
    {
        let mut child_stdin = stalled_child.0.stdin.take().unwrap();
        child_stdin
            .write_all(b"# stalled-lock-fr\n\nCommitted while feed lock is stalled.\n")
            .unwrap();
    }
    let started = std::time::Instant::now();
    let deadline = started + Duration::from_secs(3);
    let status = loop {
        if let Some(status) = stalled_child.0.try_wait().unwrap() {
            break status;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "committed `arc fr` stalled past 3s while rotate.lock remained held"
        );
        std::thread::sleep(Duration::from_millis(25));
    };
    let mut stderr = String::new();
    stalled_child
        .0
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(
        status.success(),
        "committed `arc fr` failed under stalled feed lock: {status}, stderr={stderr}"
    );
    // Lock must still be held when the command returned; verify by attempting a
    // second non-blocking flock on a separate open file description.
    let probe = std::fs::OpenOptions::new()
        .write(true)
        .open(&lock_path)
        .unwrap();
    // SAFETY: `probe` owns the descriptor.
    assert_ne!(
        unsafe { libc::flock(probe.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        0,
        "test expected rotate.lock to still be held"
    );
    drop(probe);
    drop(stalled_lock);

    let after_stalled = fresh();
    let library = after_stalled["projects"][0]["library"].as_array().unwrap();
    assert!(
        library.iter().any(|row| row["title"] == "stalled-lock-fr"),
        "fresh report missing committed FR written while feed lock was stalled: {library:?}"
    );

    // Healthy brief contention control: hold rotate.lock briefly (well within
    // the writer bound), launch a real `arc fr`, release the lock, and verify
    // the running watch delivers the update matching a fresh report.
    let mut watch = RunningWatch(
        repo.spawn_arc_piped(&projects, &["workspace", "watch", "--here", "--library"]),
    );
    let (mut reader, _) = PipeReader::new(watch.0.stdout.take().unwrap(), None);
    let initial = reader
        .next_line(OWED)
        .expect("initial report timed out")
        .expect("unexpected EOF on initial report");
    assert_eq!(bare(initial), after_stalled);

    let brief_lock = acquire_lock();
    let releaser = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(120));
        drop(brief_lock);
    });
    repo.arc(&target)
        .args([
            "fr",
            "healthy-contention-fr",
            "--no-scaffold",
            "--body-file",
            "-",
        ])
        .write_stdin("# healthy-contention-fr\n\nBrief healthy lock contention.\n")
        .assert()
        .success();
    releaser.join().unwrap();

    let after_brief = fresh();
    let updated = reader
        .next_line(Duration::from_secs(10))
        .expect("watch missed notice published after brief healthy lock contention")
        .expect("unexpected EOF waiting for brief-contention report");
    assert_eq!(
        bare(updated),
        after_brief,
        "brief-contention watch report differs from fresh report"
    );

    let (watch_status, remaining, watch_stderr) = reader.finish(watch);
    assert_eq!(watch_status.code(), Some(0), "stderr={watch_stderr}");
    assert_eq!(remaining, 0, "unexpected trailing stdout bytes");
    assert!(watch_stderr.is_empty(), "unexpected stderr: {watch_stderr}");
}

/// Claim: when the feed directory is initially absent and the watch observes an
/// ancestor while initial output is held under backpressure, moving and
/// recreating that ancestor after a target write reconciles to full
/// fresh-report parity without manual refresh, rather than treating a sibling
/// write in the recreated path as sufficient.
/// Rejects an invalidation handler that only marks loss when the watched path
/// is the feed directory itself.
#[test]
fn watch_reconciles_missing_feed_ancestor_move_without_refresh() {
    let repo = Repo::new();
    let projects = repo.home.join("projects");
    let target = projects.join("target");
    let sibling = projects.join("sibling");
    for dir in [&target, &sibling] {
        std::fs::create_dir_all(dir).unwrap();
        for args in [
            &["init", "-q", "-b", "master"][..],
            &["config", "user.name", "Tester"],
            &["config", "user.email", "tester@example.invalid"],
            &["config", "commit.gpgsign", "false"],
        ] {
            git(dir, args);
        }
        git(dir, &["commit", "-qm", "Seed fixture", "--allow-empty"]);
    }
    let file_fr = |project: &Path, topic: &str, title: &str| {
        repo.arc(project)
            .args(["fr", topic, "--no-scaffold", "--body-file", "-"])
            .write_stdin(format!("# {title}\n\nSynthetic witness.\n"))
            .assert()
            .success();
    };
    let fresh = || {
        bare(json_stdout_any_status(repo.arc(&projects).args([
            "workspace",
            "report",
            "--here",
            "--library",
            "--json",
        ])))
    };

    file_fr(&target, "initial-target", "initial-target");
    file_fr(&sibling, "initial-sibling", "initial-sibling");
    file_fr(&target, "large-initial-report", &"x".repeat(65536));
    let before = fresh();

    let arc_dir = repo.home.join(".local/ai/arc");
    let feed_dir = arc_dir.join("feed");
    std::fs::remove_dir_all(&feed_dir).unwrap();
    assert!(!feed_dir.exists());

    let mut watch = RunningWatch(
        repo.spawn_arc_piped(&projects, &["workspace", "watch", "--here", "--library"]),
    );
    let (mut reader, capacity) = PipeReader::new(watch.0.stdout.take().unwrap(), Some(4096));
    let min_bytes = serde_json::to_vec(&before).unwrap().len();
    assert!(
        min_bytes > capacity + 64,
        "initial report ({min_bytes} B) must exceed pipe ({capacity} B)"
    );
    reader.hold_initial(OWED);

    file_fr(&target, "before-ancestor-move", "before-ancestor-move");
    assert!(feed_dir.join("events.jsonl").is_file());

    let moved_arc = repo.home.join(".local/ai/arc.moved");
    std::fs::rename(&arc_dir, &moved_arc).unwrap();
    assert!(!arc_dir.exists());

    file_fr(&sibling, "after-ancestor-move", "after-ancestor-move");
    assert!(feed_dir.join("events.jsonl").is_file());
    let after = fresh();

    let initial = reader
        .next_line(OWED)
        .expect("initial report timed out")
        .expect("unexpected EOF before initial report");
    assert_eq!(bare(initial), before, "missing-feed move: initial mismatch");

    let updated = reader
        .next_line(Duration::from_secs(10))
        .expect("missing-feed move: watch missed update after observed ancestor moved")
        .expect("missing-feed move: unexpected EOF waiting for updated report");
    assert_eq!(
        bare(updated),
        after,
        "missing-feed move: updated report omitted target write before ancestor move"
    );

    let (status, remaining, stderr) = reader.finish(watch);
    assert_eq!(status.code(), Some(0), "stderr={stderr}");
    assert_eq!(remaining, 0);
    assert!(stderr.is_empty(), "stderr={stderr}");
}

/// Claim: when already attached to an existing feed, unrelated sibling files
/// and directories in observed ancestors keep the watch quiet, while moving and
/// recreating a containing ancestor wakes the watch, reattaches to the new
/// lineage, and delivers fresh-report parity without manual refresh.
/// Rejects a follower that watches only the feed directory inode and stays
/// asleep when an ancestor above it is moved and recreated.
#[test]
fn watch_reconciles_attached_feed_containing_ancestor_move_without_refresh() {
    let repo = Repo::new();
    let projects = repo.home.join("projects");
    let target = projects.join("target");
    let sibling = projects.join("sibling");
    for dir in [&target, &sibling] {
        std::fs::create_dir_all(dir).unwrap();
        for args in [
            &["init", "-q", "-b", "master"][..],
            &["config", "user.name", "Tester"],
            &["config", "user.email", "tester@example.invalid"],
            &["config", "commit.gpgsign", "false"],
        ] {
            git(dir, args);
        }
        git(dir, &["commit", "-qm", "Seed fixture", "--allow-empty"]);
    }
    let file_fr = |project: &Path, topic: &str, title: &str| {
        repo.arc(project)
            .args(["fr", topic, "--no-scaffold", "--body-file", "-"])
            .write_stdin(format!("# {title}\n\nSynthetic witness.\n"))
            .assert()
            .success();
    };
    let fresh = || {
        bare(json_stdout_any_status(repo.arc(&projects).args([
            "workspace",
            "report",
            "--here",
            "--library",
            "--json",
        ])))
    };

    file_fr(&target, "initial-target", "initial-target");
    let before = fresh();
    let ai_dir = repo.home.join(".local/ai");
    let arc_dir = ai_dir.join("arc");
    let feed_dir = arc_dir.join("feed");
    assert!(feed_dir.join("events.jsonl").is_file());

    let mut watch = RunningWatch(
        repo.spawn_arc_piped(&projects, &["workspace", "watch", "--here", "--library"]),
    );
    let (mut reader, _) = PipeReader::new(watch.0.stdout.take().unwrap(), None);
    let initial = reader
        .next_line(OWED)
        .expect("attached move: initial report timed out")
        .expect("attached move: unexpected EOF");
    assert_eq!(bare(initial), before);

    // Unrelated sibling control: creating files and directories in ancestors
    // above the attached feed must not trigger any spurious report.
    std::fs::write(arc_dir.join("unrelated-in-arc"), b"noop").unwrap();
    std::fs::create_dir(arc_dir.join("unrelated-dir")).unwrap();
    std::fs::write(ai_dir.join("unrelated-in-ai"), b"noop").unwrap();
    assert!(
        reader.next_line(Duration::from_millis(700)).is_none(),
        "unrelated ancestor files caused a spurious watch report"
    );

    let moved_arc = ai_dir.join("arc.moved");
    std::fs::rename(&arc_dir, &moved_arc).unwrap();
    file_fr(
        &target,
        "after-attached-ancestor-move",
        "after-attached-ancestor-move",
    );
    let after_move = fresh();

    let updated = reader
        .next_line(Duration::from_secs(4))
        .expect("attached move: watch stayed asleep after containing ancestor moved")
        .expect("attached move: unexpected EOF waiting for post-move report");
    assert_eq!(
        bare(updated),
        after_move,
        "attached move: post-move report differs from fresh report"
    );

    // Follow-up write confirms the watch cleanly reattached to the new feed.
    file_fr(
        &sibling,
        "follow-up-after-reattach",
        "follow-up-after-reattach",
    );
    let after_followup = fresh();
    let followup = reader
        .next_line(Duration::from_secs(10))
        .expect("attached move: watch missed follow-up write after reattaching")
        .expect("attached move: unexpected EOF on follow-up report");
    assert_eq!(bare(followup), after_followup);

    let (status, remaining, stderr) = reader.finish(watch);
    assert_eq!(status.code(), Some(0), "stderr={stderr}");
    assert_eq!(remaining, 0);
    assert!(stderr.is_empty(), "stderr={stderr}");
}

/// Claim: when the feed directory lies behind a directory symlink (including a
/// relative symlink), atomically retargeting the link delivers subsequent
/// genuine writes, and moving and recreating a physical containing directory of
/// the link target while leaving the symlink unchanged wakes the watch,
/// reconciles to full fresh-report parity without manual refresh, and delivers
/// subsequent genuine writes automatically.
/// Rejects a follower that watches only lexical ancestors of the symlink and
/// remains stuck on old physical inodes after a target ancestor moves.
#[test]
fn watch_reconciles_symlinked_feed_physical_parent_move_and_retarget() {
    let repo = Repo::new();
    let projects = repo.home.join("projects");
    let target = projects.join("target");
    let sibling = projects.join("sibling");
    for dir in [&target, &sibling] {
        std::fs::create_dir_all(dir).unwrap();
        for args in [
            &["init", "-q", "-b", "master"][..],
            &["config", "user.name", "Tester"],
            &["config", "user.email", "tester@example.invalid"],
            &["config", "commit.gpgsign", "false"],
        ] {
            git(dir, args);
        }
        git(dir, &["commit", "-qm", "Seed fixture", "--allow-empty"]);
    }
    let file_fr = |project: &Path, topic: &str, title: &str| {
        repo.arc(project)
            .args(["fr", topic, "--no-scaffold", "--body-file", "-"])
            .write_stdin(format!("# {title}\n\nSynthetic witness.\n"))
            .assert()
            .success();
    };
    let fresh = || {
        bare(json_stdout_any_status(repo.arc(&projects).args([
            "workspace",
            "report",
            "--here",
            "--library",
            "--json",
        ])))
    };

    file_fr(&target, "initial-target", "initial-target");
    file_fr(&sibling, "initial-sibling", "initial-sibling");

    // Place `.local/ai/arc` behind a relative symlink pointing to a physical
    // storage directory while keeping registered journals untouched.
    let ai_dir = repo.home.join(".local/ai");
    let arc_link = ai_dir.join("arc");
    let storage = ai_dir.join("storage");
    let v1_parent = storage.join("v1");
    let v1_arc = v1_parent.join("arc");
    std::fs::create_dir_all(&v1_parent).unwrap();
    std::fs::rename(&arc_link, &v1_arc).unwrap();
    std::os::unix::fs::symlink(Path::new("storage/v1/arc"), &arc_link).unwrap();
    assert!(arc_link.join("feed/events.jsonl").is_file());

    let before = fresh();
    let mut watch = RunningWatch(
        repo.spawn_arc_piped(&projects, &["workspace", "watch", "--here", "--library"]),
    );
    let (mut reader, _) = PipeReader::new(watch.0.stdout.take().unwrap(), None);
    let initial = reader
        .next_line(OWED)
        .expect("symlink physical move: initial report timed out")
        .expect("symlink physical move: unexpected EOF");
    assert_eq!(bare(initial), before);

    // Healthy control: atomically retargeting the symlink delivers the next two
    // genuine writes automatically.
    let v2_parent = storage.join("v2");
    let v2_arc = v2_parent.join("arc");
    std::fs::create_dir_all(&v2_arc).unwrap();
    let tmp_link = ai_dir.join("arc.next");
    std::os::unix::fs::symlink(Path::new("storage/v2/arc"), &tmp_link).unwrap();
    std::fs::rename(&tmp_link, &arc_link).unwrap();

    file_fr(&target, "after-retarget-one", "after-retarget-one");
    let after_retarget_one = fresh();
    let retarget_one = reader
        .next_line(Duration::from_secs(4))
        .expect("direct link retarget: watch missed first write after retarget")
        .expect("direct link retarget: unexpected EOF on first write");
    assert_eq!(bare(retarget_one), after_retarget_one);

    file_fr(&sibling, "after-retarget-two", "after-retarget-two");
    let after_retarget_two = fresh();
    let retarget_two = reader
        .next_line(Duration::from_secs(4))
        .expect("direct link retarget: watch missed second write after retarget")
        .expect("direct link retarget: unexpected EOF on second write");
    assert_eq!(bare(retarget_two), after_retarget_two);

    // Move and recreate the physical directory containing the symlink target
    // while leaving the symlink itself unchanged.
    let v2_moved = storage.join("v2.old");
    std::fs::rename(&v2_parent, &v2_moved).unwrap();
    std::fs::create_dir_all(&v2_arc).unwrap();
    file_fr(
        &target,
        "after-physical-parent-move",
        "after-physical-parent-move",
    );
    let after_physical_move = fresh();
    let physical_updated = reader
        .next_line(Duration::from_secs(4))
        .expect("physical parent move: watch stayed silent after target ancestor moved")
        .expect("physical parent move: unexpected EOF");
    assert_eq!(
        bare(physical_updated),
        after_physical_move,
        "physical parent move: watch report differs from fresh report"
    );

    // Subsequent genuine write without manual refresh proves clean reattachment
    // to the replacement physical feed directory.
    file_fr(
        &sibling,
        "followup-after-physical-move",
        "followup-after-physical-move",
    );
    let after_followup = fresh();
    let followup = reader
        .next_line(Duration::from_secs(4))
        .expect("physical parent move: watch missed subsequent write without manual refresh")
        .expect("physical parent move: unexpected EOF on follow-up");
    assert_eq!(bare(followup), after_followup);

    let (status, remaining, stderr) = reader.finish(watch);
    assert_eq!(status.code(), Some(0), "stderr={stderr}");
    assert_eq!(remaining, 0);
    assert!(stderr.is_empty(), "stderr={stderr}");
}

/// Claim: when the target directory behind an unchanged feed symlink is moved
/// away (leaving the link temporarily dangling), unrelated sibling creations in
/// either the symlink's parent or the missing target's parent stay quiet and do
/// not trigger repeated loss rereads; recreating the target behind the same
/// symlink reconciles to full fresh-report parity without manual refresh and
/// restores automatic delivery for subsequent genuine writes.
/// Rejects a follower that fails to watch the missing target's physical parent,
/// retries loss on unrelated siblings while dangling, or fails to reattach when
/// the target returns.
#[test]
fn watch_recovers_temporarily_dangling_feed_symlink_and_ignores_siblings() {
    let repo = Repo::new();
    let projects = repo.home.join("projects");
    let target = projects.join("target");
    let sibling = projects.join("sibling");
    for dir in [&target, &sibling] {
        std::fs::create_dir_all(dir).unwrap();
        for args in [
            &["init", "-q", "-b", "master"][..],
            &["config", "user.name", "Tester"],
            &["config", "user.email", "tester@example.invalid"],
            &["config", "commit.gpgsign", "false"],
        ] {
            git(dir, args);
        }
        git(dir, &["commit", "-qm", "Seed fixture", "--allow-empty"]);
    }
    let file_fr = |project: &Path, topic: &str, title: &str| {
        repo.arc(project)
            .args(["fr", topic, "--no-scaffold", "--body-file", "-"])
            .write_stdin(format!("# {title}\n\nSynthetic witness.\n"))
            .assert()
            .success();
    };
    let fresh = || {
        bare(json_stdout_any_status(repo.arc(&projects).args([
            "workspace",
            "report",
            "--here",
            "--library",
            "--json",
        ])))
    };

    file_fr(&target, "initial-target", "initial-target");
    file_fr(&sibling, "initial-sibling", "initial-sibling");

    let ai_dir = repo.home.join(".local/ai");
    let arc_link = ai_dir.join("arc");
    let target_parent = ai_dir.join("physical/real");
    let target_arc = target_parent.join("arc");
    std::fs::create_dir_all(&target_parent).unwrap();
    std::fs::rename(&arc_link, &target_arc).unwrap();
    std::os::unix::fs::symlink(&target_arc, &arc_link).unwrap();
    assert!(arc_link.join("feed/events.jsonl").is_file());

    let before = fresh();
    let mut watch = RunningWatch(
        repo.spawn_arc_piped(&projects, &["workspace", "watch", "--here", "--library"]),
    );
    let (mut reader, _) = PipeReader::new(watch.0.stdout.take().unwrap(), None);
    let initial = reader
        .next_line(OWED)
        .expect("dangling symlink: initial report timed out")
        .expect("dangling symlink: unexpected EOF");
    assert_eq!(bare(initial), before);

    // Move the symlink target away so the symlink becomes temporarily dangling,
    // and let the watch process the invalidation while reports are unchanged.
    let target_moved = target_parent.join("arc.moved");
    std::fs::rename(&target_arc, &target_moved).unwrap();
    assert!(
        reader.next_line(Duration::from_millis(500)).is_none(),
        "moving target away with unchanged projects emitted a spurious report"
    );

    // Commit a genuine write while the feed symlink is dangling (feed append
    // fails best-effort), then create unrelated sibling files and directories
    // in both the symlink's parent and the missing target's physical parent.
    // None of those unrelated siblings may trigger a reread or emission.
    file_fr(&target, "written-while-dangling", "written-while-dangling");
    std::fs::create_dir(ai_dir.join("unrelated-logical-dir-1")).unwrap();
    std::fs::write(ai_dir.join("unrelated-logical-file-1"), b"noop").unwrap();
    std::fs::create_dir(target_parent.join("unrelated-physical-dir-1")).unwrap();
    std::fs::write(target_parent.join("unrelated-physical-file-1"), b"noop").unwrap();
    assert!(
        reader.next_line(Duration::from_millis(800)).is_none(),
        "unrelated sibling creates while symlink was dangling triggered a spurious report"
    );
    std::fs::create_dir(ai_dir.join("unrelated-logical-dir-2")).unwrap();
    std::fs::create_dir(target_parent.join("unrelated-physical-dir-2")).unwrap();
    assert!(
        reader.next_line(Duration::from_millis(800)).is_none(),
        "repeated unrelated sibling creates while symlink was dangling triggered a spurious report"
    );

    // Recreate the target directory behind the unchanged symlink and write a
    // genuine FR; the watch must reattach and reconcile both writes without
    // manual refresh.
    std::fs::create_dir(&target_arc).unwrap();
    file_fr(
        &target,
        "after-dangling-recovery",
        "after-dangling-recovery",
    );
    let after_recovery = fresh();
    let recovered = reader
        .next_line(Duration::from_secs(4))
        .expect("dangling symlink: watch did not recover when target was recreated")
        .expect("dangling symlink: unexpected EOF after recovery");
    assert_eq!(
        bare(recovered),
        after_recovery,
        "dangling symlink: recovered report differs from fresh report"
    );

    // Subsequent genuine write without manual refresh proves clean reattachment
    // to the recreated feed behind the symlink.
    file_fr(
        &sibling,
        "followup-after-dangling-recovery",
        "followup-after-dangling-recovery",
    );
    let after_followup = fresh();
    let followup = reader
        .next_line(Duration::from_secs(4))
        .expect("dangling symlink: watch missed subsequent write without manual refresh")
        .expect("dangling symlink: unexpected EOF on follow-up");
    assert_eq!(bare(followup), after_followup);

    let (status, remaining, stderr) = reader.finish(watch);
    assert_eq!(status.code(), Some(0), "stderr={stderr}");
    assert_eq!(remaining, 0);
    assert!(stderr.is_empty(), "stderr={stderr}");
}

struct DirModeGuard {
    path: std::path::PathBuf,
}

impl Drop for DirModeGuard {
    fn drop(&mut self) {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(0o700));
    }
}

fn proc_inotify_watch_count(pid: u32) -> usize {
    let mut total = 0usize;
    for entry in std::fs::read_dir(format!("/proc/{pid}/fdinfo")).unwrap() {
        let entry = entry.unwrap();
        if let Ok(text) = std::fs::read_to_string(entry.path()) {
            total += text.matches("inotify wd:").count();
        }
    }
    total
}

/// Claim: when an inner symlink along the feed route lives in an
/// owner-searchable/writable, unreadable (`0300`) parent (and in the matching
/// readable control), unrelated siblings stay quiet, atomic inner retargets
/// leaving the old feed and directory intact deliver two genuine writes on the
/// new route at fresh-report parity without manual refresh, and repeated
/// retargets keep inotify watch descriptors bounded.
/// Rejects a follower that skips the parent watch on EACCES without watching
/// the symlink inode, silently detaches on retarget, or leaks descriptors.
#[test]
fn watch_reconciles_inner_symlink_retarget_in_search_only_parent() {
    use std::os::unix::fs::PermissionsExt;

    for search_only in [true, false] {
        let label = if search_only {
            "search-only-0300"
        } else {
            "readable-control"
        };
        let repo = Repo::new();
        let projects = repo.home.join("projects");
        let target = projects.join("target");
        let sibling = projects.join("sibling");
        for dir in [&target, &sibling] {
            std::fs::create_dir_all(dir).unwrap();
            for args in [
                &["init", "-q", "-b", "master"][..],
                &["config", "user.name", "Tester"],
                &["config", "user.email", "tester@example.invalid"],
                &["config", "commit.gpgsign", "false"],
            ] {
                git(dir, args);
            }
            git(dir, &["commit", "-qm", "Seed fixture", "--allow-empty"]);
        }
        let file_fr = |project: &Path, topic: &str, title: &str| {
            repo.arc(project)
                .args(["fr", topic, "--no-scaffold", "--body-file", "-"])
                .write_stdin(format!("# {title}\n\nSynthetic witness.\n"))
                .assert()
                .success();
        };
        let fresh = || {
            bare(json_stdout_any_status(repo.arc(&projects).args([
                "workspace",
                "report",
                "--here",
                "--library",
                "--json",
            ])))
        };
        let atomic_retarget = |link: &Path, dest: &Path| {
            let swap = link.with_file_name("hop.swap");
            let _ = std::fs::remove_file(&swap);
            std::os::unix::fs::symlink(dest, &swap).unwrap();
            std::fs::rename(&swap, link).unwrap();
        };

        file_fr(&target, "initial-target", "initial-target");
        file_fr(&sibling, "initial-sibling", "initial-sibling");

        let ai_dir = repo.home.join(".local/ai");
        let outer = ai_dir.join("arc");
        let logical = repo.home.join("logical");
        let store = repo.home.join("store");
        let arc_a = store.join("arc-a");
        std::fs::create_dir_all(&logical).unwrap();
        std::fs::create_dir_all(&store).unwrap();
        std::fs::rename(&outer, &arc_a).unwrap();

        let hop = logical.join("hop");
        std::os::unix::fs::symlink(&arc_a, &hop).unwrap();
        std::os::unix::fs::symlink(&hop, &outer).unwrap();
        assert!(arc_a.join("feed/events.jsonl").is_file());

        let _mode_guard = if search_only {
            std::fs::set_permissions(&logical, std::fs::Permissions::from_mode(0o300)).unwrap();
            Some(DirModeGuard {
                path: logical.clone(),
            })
        } else {
            None
        };

        let before = fresh();
        let mut watch = RunningWatch(
            repo.spawn_arc_piped(&projects, &["workspace", "watch", "--here", "--library"]),
        );
        let watch_pid = watch.0.id();
        let (mut reader, _) = PipeReader::new(watch.0.stdout.take().unwrap(), None);
        let initial = reader
            .next_line(OWED)
            .unwrap_or_else(|| panic!("{label}: initial report timed out"))
            .unwrap_or_else(|e| panic!("{label}: unexpected EOF: {e:?}"));
        assert_eq!(bare(initial), before, "{label}: initial parity mismatch");

        let baseline_watches = proc_inotify_watch_count(watch_pid);
        assert!(baseline_watches > 0, "{label}: expected active watches");

        // Unrelated siblings inside and next to `logical` must stay quiet.
        std::fs::write(logical.join("unrelated-inside"), b"noop").unwrap();
        std::fs::write(repo.home.join("unrelated-outside"), b"noop").unwrap();
        assert!(
            reader.next_line(Duration::from_millis(700)).is_none(),
            "{label}: unrelated siblings triggered a spurious report"
        );
        assert_eq!(
            proc_inotify_watch_count(watch_pid),
            baseline_watches,
            "{label}: sibling activity changed watch descriptor count"
        );

        // Atomic inner retarget leaving old feed and directory intact.
        let arc_b = store.join("arc-b");
        std::fs::create_dir_all(&arc_b).unwrap();
        atomic_retarget(&hop, &arc_b);
        assert!(arc_a.join("feed/events.jsonl").is_file());

        file_fr(&target, "after-retarget-1", "after-retarget-1");
        let expected_1 = fresh();
        let report_1 = reader
            .next_line(Duration::from_secs(4))
            .unwrap_or_else(|| panic!("{label}: missed first write after inner retarget"))
            .unwrap_or_else(|e| panic!("{label}: unexpected EOF on first write: {e:?}"));
        assert_eq!(
            bare(report_1),
            expected_1,
            "{label}: first write parity mismatch"
        );

        file_fr(&sibling, "after-retarget-2", "after-retarget-2");
        let expected_2 = fresh();
        let report_2 = reader
            .next_line(Duration::from_secs(4))
            .unwrap_or_else(|| panic!("{label}: missed second write after inner retarget"))
            .unwrap_or_else(|e| panic!("{label}: unexpected EOF on second write: {e:?}"));
        assert_eq!(
            bare(report_2),
            expected_2,
            "{label}: second write parity mismatch"
        );
        assert_eq!(
            proc_inotify_watch_count(watch_pid),
            baseline_watches,
            "{label}: watch descriptors grew after first retarget"
        );

        // Repeated inner retargets must keep watch count flat and deliver.
        for round in 2..=3 {
            let arc_next = store.join(format!("arc-repeat-{round}"));
            std::fs::create_dir_all(&arc_next).unwrap();
            atomic_retarget(&hop, &arc_next);
            let topic = format!("repeat-retarget-{round}");
            file_fr(&target, &topic, &topic);
            let expected = fresh();
            let report = reader
                .next_line(Duration::from_secs(4))
                .unwrap_or_else(|| panic!("{label}: missed write on repeat retarget {round}"))
                .unwrap_or_else(|e| {
                    panic!("{label}: unexpected EOF on repeat retarget {round}: {e:?}")
                });
            assert_eq!(bare(report), expected, "{label}: repeat {round} mismatch");
            assert_eq!(
                proc_inotify_watch_count(watch_pid),
                baseline_watches,
                "{label}: watch descriptors grew on repeat retarget {round}"
            );
        }

        let (status, remaining, stderr) = reader.finish(watch);
        assert_eq!(status.code(), Some(0), "{label}: stderr={stderr}");
        assert_eq!(remaining, 0, "{label}");
        assert!(stderr.is_empty(), "{label}: stderr={stderr}");
    }
}

/// Claim: when an inner symlink inside an unreadable (`0300`) parent is removed
/// without replacement, reattachment cannot observe creation in the unreadable
/// parent and `arc workspace watch` exits non-zero with an explicit watch error
/// instead of remaining silently detached.
#[test]
fn watch_fails_explicitly_when_reattachment_loses_coverage() {
    use std::os::unix::fs::PermissionsExt;

    let repo = Repo::new();
    let projects = repo.home.join("projects");
    let target = projects.join("target");
    std::fs::create_dir_all(&target).unwrap();
    for args in [
        &["init", "-q", "-b", "master"][..],
        &["config", "user.name", "Tester"],
        &["config", "user.email", "tester@example.invalid"],
        &["config", "commit.gpgsign", "false"],
    ] {
        git(&target, args);
    }
    git(&target, &["commit", "-qm", "Seed fixture", "--allow-empty"]);
    repo.arc(&target)
        .args(["fr", "seed", "--no-scaffold", "--body-file", "-"])
        .write_stdin("# seed\n\nSynthetic witness.\n")
        .assert()
        .success();

    let ai_dir = repo.home.join(".local/ai");
    let outer = ai_dir.join("arc");
    let logical = repo.home.join("logical");
    let arc_a = repo.home.join("store/arc-a");
    std::fs::create_dir_all(&logical).unwrap();
    std::fs::create_dir_all(arc_a.parent().unwrap()).unwrap();
    std::fs::rename(&outer, &arc_a).unwrap();

    let hop = logical.join("hop");
    std::os::unix::fs::symlink(&arc_a, &hop).unwrap();
    std::os::unix::fs::symlink(&hop, &outer).unwrap();

    std::fs::set_permissions(&logical, std::fs::Permissions::from_mode(0o300)).unwrap();
    let _mode_guard = DirModeGuard {
        path: logical.clone(),
    };

    let mut watch = RunningWatch(
        repo.spawn_arc_piped(&projects, &["workspace", "watch", "--here", "--library"]),
    );
    let (mut reader, _) = PipeReader::new(watch.0.stdout.take().unwrap(), None);
    let _initial = reader
        .next_line(OWED)
        .expect("initial report timed out")
        .expect("unexpected EOF before initial report");

    // Unlink `hop` inside unreadable `logical`: missing entry in a 0300 parent
    // cannot be watched, so the running watch must surface the error and exit.
    std::fs::remove_file(&hop).unwrap();

    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(status) = watch.0.try_wait().unwrap() {
            break status;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "watch stayed alive silently after losing watch coverage"
        );
        std::thread::sleep(Duration::from_millis(25));
    };
    let mut stderr = String::new();
    watch
        .0
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(
        !status.success(),
        "watch exited 0 after losing required coverage; stderr={stderr}"
    );
    assert!(
        stderr.contains("cannot watch"),
        "expected explicit watch error on stderr, got: {stderr}"
    );
}
