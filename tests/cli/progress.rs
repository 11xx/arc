use super::common::*;

/// Start a series in `cwd` with `items`, returning its filename.
fn start(repo: &Repo, cwd: &Path, topic: &str, items: &[&str]) -> String {
    let mut command = repo.arc(cwd);
    command.args(["progress", "start", topic, "--title", topic]);
    for item in items {
        command.args(["--item", item]);
    }
    stdout(&mut command).lines().next().unwrap().to_string()
}

fn progress(repo: &Repo, cwd: &Path, args: &[&str]) -> String {
    stdout(repo.arc(cwd).arg("progress").args(args))
}

fn report(repo: &Repo, cwd: &Path, args: &[&str]) -> serde_json::Value {
    let value = json_stdout(repo.arc(cwd).arg("progress").args(args).arg("--json"));
    assert_eq!(value["schema"], "arc-progress/1");
    value
}

/// The one series a report holds under `file`.
fn series<'a>(report: &'a serde_json::Value, file: &str) -> &'a serde_json::Value {
    report["series"]
        .as_array()
        .unwrap()
        .iter()
        .find(|series| series["file"] == file)
        .unwrap_or_else(|| panic!("no series {file} in {report}"))
}

fn stage(repo: &Repo, file: &str, item: &str) -> serde_json::Value {
    let report = report(repo, &repo.root, &[file]);
    series(&report, file)["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == item)
        .unwrap()
        .clone()
}

fn journal_dir(repo: &Repo, cwd: &Path) -> PathBuf {
    PathBuf::from(stdout(repo.arc(cwd).args(["journal", "dir"])).trim())
}

fn item_events(dir: &Path) -> usize {
    journal_event_log(dir)
        .iter()
        .filter(|event| {
            event["event"]
                .as_str()
                .is_some_and(|kind| kind.starts_with("item-") || kind == "series-related")
        })
        .count()
}

pub(super) fn sibling_project(repo: &Repo, name: &str) -> PathBuf {
    let root = repo.root.parent().unwrap().join(name);
    fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-b", "master"]);
    git(&root, &["config", "user.name", "Tester"]);
    git(&root, &["config", "user.email", "tester@example.invalid"]);
    git(&root, &["config", "commit.gpgsign", "false"]);
    fs::write(root.join("README.md"), "other\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "init"]);
    fs::canonicalize(root).unwrap()
}

/// Claim: a linked item's stage is what its change's events record, read
/// afresh at every report with no progress write after the link: `opened`,
/// `snapshotted` once a patchset is recorded, `verified` once a pass is
/// recorded at it, `reviewed` with the verdict and the rounds that asked for
/// changes, back to `snapshotted` on a new patchset, and `integrated` with
/// its time and revision. A failure recorded after a pass at the same
/// patchset takes the stage back to `snapshotted`. Rejects a stage written
/// rather than recorded, one that stops following the change, and one that
/// keeps an earlier pass after a later recorded failure.
#[test]
fn a_linked_items_stage_follows_its_change_without_a_progress_write() {
    let repo = Repo::new();
    let flag = repo.home.join("gate-fails");
    repo.redeclare_gates(&format!(
        "[gates.unit]\ncommand = \"test ! -e {}\"\n",
        flag.display()
    ));
    let file = start(
        &repo,
        &repo.root,
        "ship",
        &["Wire the reader", "Fails after passing"],
    );
    let begun = stdout(
        repo.arc(&repo.root)
            .args(["begin", "reader", "--item", "ship:i1"]),
    );
    let change = opened_change_id(&begun);
    let dir = journal_dir(&repo, &repo.root);
    let writes = item_events(&dir);
    assert_eq!(stage(&repo, &file, "i1")["change"], change.as_str());
    assert_eq!(stage(&repo, &file, "i1")["stage"], "opened");

    let worktree = repo.home.join(".worktrees").join("repo-reader");
    repo.commit(&worktree, "reader.txt", "one\n", "feat: reader");
    assert_eq!(
        stage(&repo, &file, "i1")["stage"],
        "opened",
        "a commit is not a ledger record"
    );

    stdout(repo.arc(&worktree).args(["snapshot", "reader"]));
    assert_eq!(stage(&repo, &file, "i1")["stage"], "snapshotted");

    stdout(repo.arc(&worktree).args(["verify", "reader", "--all"]));
    assert_eq!(stage(&repo, &file, "i1")["stage"], "verified");

    stdout(repo.arc(&worktree).args([
        "review",
        "reader",
        "--verdict",
        "changes-requested",
        "--cause",
        "executor",
    ]));
    let row = stage(&repo, &file, "i1");
    assert_eq!(row["stage"], "reviewed");
    assert_eq!(row["verdict"], "changes-requested");
    assert_eq!(row["changes_requested_rounds"], 1);

    repo.commit(&worktree, "reader.txt", "two\n", "fix: reader");
    stdout(repo.arc(&worktree).args(["snapshot", "reader"]));
    let row = stage(&repo, &file, "i1");
    assert_eq!(row["stage"], "snapshotted");
    assert_eq!(row["changes_requested_rounds"], 1);

    stdout(repo.arc(&worktree).args(["verify", "reader", "--all"]));
    assert_eq!(stage(&repo, &file, "i1")["stage"], "verified");
    stdout(
        repo.arc(&worktree)
            .args(["review", "reader", "--verdict", "approved"]),
    );
    let row = stage(&repo, &file, "i1");
    assert_eq!(row["stage"], "reviewed");
    assert_eq!(row["verdict"], "approved");

    stdout(repo.arc(&repo.root).args(["integrate", "reader"]));
    let row = stage(&repo, &file, "i1");
    assert_eq!(row["stage"], "integrated");
    assert!(row["integrated_at"].is_string(), "{row}");
    assert_eq!(row["revision"], repo.head(&repo.root).as_str());
    let report = report(&repo, &repo.root, &[]);
    let counts = &series(&report, &file)["counts"];
    assert_eq!(counts["integrated"], 1);
    assert_eq!(counts["complete"], 1);
    assert_eq!(counts["percent"], 50);
    assert_eq!(series(&report, &file)["last_integration"]["item"], "i1");

    stdout(
        repo.arc(&repo.root)
            .args(["begin", "flaky", "--item", "ship:i2"]),
    );
    let worktree = repo.home.join(".worktrees").join("repo-flaky");
    repo.commit(&worktree, "flaky.txt", "one\n", "feat: flaky");
    stdout(repo.arc(&worktree).args(["snapshot", "flaky"]));
    stdout(repo.arc(&worktree).args(["verify", "flaky", "--all"]));
    assert_eq!(stage(&repo, &file, "i2")["stage"], "verified");
    fs::write(&flag, "").unwrap();
    stdout_any_status(
        repo.arc(&worktree)
            .args(["verify", "flaky", "--all", "--rerun"]),
    );
    assert_eq!(
        stage(&repo, &file, "i2")["stage"],
        "snapshotted",
        "a pass outlived the failure recorded after it"
    );

    assert_eq!(
        item_events(&dir),
        writes + 1,
        "the stage moved through a progress write rather than the ledger"
    );
}

/// Claim: add, rename, drop, split and move each append one event and leave
/// every earlier event intact, and the report shows the list as it stands,
/// in its order, counted from the items that stand and from what changed
/// since the start. Rejects an edit that rewrites earlier events or a count
/// taken from the list as first declared.
#[test]
fn list_edits_keep_earlier_events_and_the_report_counts_the_list_as_it_stands() {
    let repo = Repo::new();
    let file = start(&repo, &repo.root, "edits", &["One", "Two", "Three"]);
    let dir = journal_dir(&repo, &repo.root);
    let edits: [&[&str]; 6] = [
        &["add", "edits", "Zero", "--before", "i1"],
        &["rename", "edits", "i2", "Two, renamed"],
        &["drop", "edits", "i3", "--reason", "folded into i2"],
        &[
            "split",
            "edits",
            "i1",
            "--into",
            "One a",
            "--into",
            "One b",
            "--reason",
            "two parts",
        ],
        &["move", "edits", "i4", "--after", "i2"],
        &["done", "edits", "i5", "--note", "measured"],
    ];
    let mut log = journal_event_log(&dir);
    for edit in edits {
        progress(&repo, &repo.root, edit);
        let next = journal_event_log(&dir);
        assert_eq!(
            next.len(),
            log.len() + 1,
            "{edit:?} did not append one event"
        );
        assert_eq!(
            next[..log.len()],
            log[..],
            "{edit:?} rewrote an earlier event"
        );
        log = next;
    }

    let report = report(&repo, &repo.root, &[]);
    let series = series(&report, &file);
    let listed: Vec<(String, String, String)> = series["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            (
                row["id"].as_str().unwrap().to_string(),
                row["title"].as_str().unwrap().to_string(),
                row["stage"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    let expected = [
        ("i1", "One", "split"),
        ("i5", "One a", "done"),
        ("i6", "One b", "open"),
        ("i2", "Two, renamed", "open"),
        ("i4", "Zero", "open"),
        ("i3", "Three", "dropped"),
    ];
    assert_eq!(
        listed,
        expected
            .iter()
            .map(|(a, b, c)| (a.to_string(), b.to_string(), c.to_string()))
            .collect::<Vec<_>>()
    );
    let counts = &series["counts"];
    assert_eq!(counts["items"], 4, "{counts}");
    assert_eq!(counts["complete"], 1);
    assert_eq!(counts["open"], 3);
    assert_eq!(counts["percent"], 25);
    assert_eq!(counts["since_start"]["declared"], 3);
    assert_eq!(counts["since_start"]["added"], 1);
    assert_eq!(counts["since_start"]["dropped"], 1);
    assert_eq!(counts["since_start"]["split"], 1);

    let text = progress(&repo, &repo.root, &["--plain"]);
    assert!(
        text.contains("4 items; 3 declared at the start; since then 1 added, 1 dropped, 1 split"),
        "{text}"
    );
}

/// Claim: a dropped item leaves the share complete and stays visible with
/// its reason. Rejects a dropped item counted against the share, and one
/// that disappears from the list.
#[test]
fn a_dropped_item_leaves_the_share_and_stays_visible() {
    let repo = Repo::new();
    let file = start(&repo, &repo.root, "share", &["Keep", "Lose"]);
    progress(&repo, &repo.root, &["done", "share", "i1"]);
    progress(
        &repo,
        &repo.root,
        &["drop", "share", "i2", "--reason", "out of scope"],
    );
    let report = report(&repo, &repo.root, &[]);
    let series = series(&report, &file);
    assert_eq!(series["counts"]["items"], 1);
    assert_eq!(series["counts"]["complete"], 1);
    assert_eq!(series["counts"]["percent"], 100);
    assert_eq!(series["items"][1]["stage"], "dropped");
    assert_eq!(series["items"][1]["note"], "out of scope");
    let text = progress(&repo, &repo.root, &["--plain"]);
    assert!(text.contains("1 of 1 complete"), "{text}");
    assert!(text.contains("dropped  Lose  [out of scope]"), "{text}");
}

/// Every RFC 3339 timestamp in `text` replaced by `<ts>`: when the session
/// last wrote is a clock fact every journal write moves, not a line of
/// progress.
pub(super) fn without_timestamps(text: &str) -> String {
    let bytes = text.as_bytes();
    let stamp = |at: usize| {
        bytes.len() >= at + 19
            && bytes[at..at + 19]
                .iter()
                .enumerate()
                .all(|(index, byte)| match index {
                    4 | 7 => *byte == b'-',
                    10 => *byte == b'T',
                    13 | 16 => *byte == b':',
                    _ => byte.is_ascii_digit(),
                })
    };
    let mut out = String::new();
    let mut at = 0;
    while at < bytes.len() {
        if stamp(at) {
            out.push_str("<ts>");
            at += 19;
            while at < bytes.len() && !matches!(bytes[at], b' ' | b'"' | b',' | b'\n') {
                at += 1;
            }
        } else {
            let next = text[at..].chars().next().unwrap();
            out.push(next);
            at += next.len_utf8();
        }
    }
    out
}

/// Claim: progress items do not alter change readiness reads: `arc status`
/// and `arc check` print byte for byte the same, timestamps aside, before and
/// after a series' items are added, linked to the change those commands
/// read, marked done and dropped. Meanwhile `arc catchup` summarizes active
/// series counts accurately in text and JSON.
#[test]
fn progress_prints_nothing_into_status_check_or_catchup() {
    let repo = Repo::new();
    let change = begin_change(&repo, "quiet", None);
    start(&repo, &repo.root, "quiet-series", &[]);
    let reads = |repo: &Repo| -> Vec<String> {
        [
            vec!["status", change.as_str()],
            vec!["status", change.as_str(), "--json"],
            vec!["check", change.as_str()],
        ]
        .iter()
        .map(|args| {
            without_timestamps(&without_clock(&stdout_any_status(
                repo.arc(&repo.root).args(args),
            )))
        })
        .collect()
    };
    let before = reads(&repo);

    for title in ["Linked", "Free", "Gone"] {
        progress(&repo, &repo.root, &["add", "quiet-series", title]);
    }
    progress(&repo, &repo.root, &["link", "quiet-series", "i1", &change]);
    progress(&repo, &repo.root, &["done", "quiet-series", "i2"]);
    progress(
        &repo,
        &repo.root,
        &["drop", "quiet-series", "i3", "--reason", "not needed"],
    );
    let after = reads(&repo);
    for (before, after) in before.iter().zip(&after) {
        assert_eq!(
            before, after,
            "status or check carried progress it was not asked for"
        );
    }

    let catchup_text = stdout_any_status(repo.arc(&repo.root).args(["catchup"]));
    assert!(
        catchup_text.contains("active series (1):"),
        "expected active series block in catchup:\n{catchup_text}"
    );
    assert!(
        catchup_text.contains("quiet-series  1/2 complete (1 in flight)"),
        "expected updated series counts in catchup:\n{catchup_text}"
    );
    let catchup_json: serde_json::Value = serde_json::from_str(&stdout_any_status(
        repo.arc(&repo.root).args(["catchup", "--json"]),
    ))
    .unwrap();
    let active_series = catchup_json["active_series"].as_array().unwrap();
    assert_eq!(active_series.len(), 1);
    assert_eq!(active_series[0]["topic"], "quiet-series");
    assert_eq!(active_series[0]["complete"], 1);
    assert_eq!(active_series[0]["total"], 2);
    assert_eq!(active_series[0]["in_flight"], 1);
}

/// Claim: with several active series in one project, bare `arc progress`
/// prints every one in full under its own header line, and each series'
/// counts are its own. Rejects a summary line in place of a series, a
/// series left out, and counts that mix series.
#[test]
fn two_active_series_print_in_full_with_independent_counts() {
    let repo = Repo::new();
    let first = start(&repo, &repo.root, "first", &["A", "B"]);
    let second = start(&repo, &repo.root, "second", &["C", "D", "E"]);
    progress(&repo, &repo.root, &["done", "first", "i1"]);
    progress(&repo, &repo.root, &["done", "second", "i3"]);
    progress(&repo, &repo.root, &["done", "second", "i2"]);

    let report = report(&repo, &repo.root, &[]);
    assert_eq!(report["series"].as_array().unwrap().len(), 2);
    let one = series(&report, &first);
    let two = series(&report, &second);
    assert_eq!(
        (
            one["counts"]["complete"].clone(),
            one["counts"]["items"].clone()
        ),
        (1.into(), 2.into())
    );
    assert_eq!(
        (
            two["counts"]["complete"].clone(),
            two["counts"]["items"].clone()
        ),
        (2.into(), 3.into())
    );

    let text = progress(&repo, &repo.root, &["--plain"]);
    for header in [
        format!("== first ({first})"),
        format!("== second ({second})"),
    ] {
        assert!(text.contains(&header), "{text}");
    }
    for title in ["A", "B", "C", "D", "E"] {
        assert!(
            text.lines()
                .any(|line| line.trim_end().ends_with(&format!(" {title}"))),
            "item {title} missing:\n{text}"
        );
    }
    assert!(text.contains("1 of 2 complete"), "{text}");
    assert!(text.contains("2 of 3 complete"), "{text}");
}

/// Claim: a relation made in one project is recorded only there and shows
/// as one-sided, and becomes mutual once the same call is made in the other
/// project. Rejects a relation reported mutual on one call, or one-sided
/// after both.
#[test]
fn a_relation_is_one_sided_until_made_in_the_other_project() {
    let repo = Repo::new();
    let other = sibling_project(&repo, "other");
    let here = start(&repo, &repo.root, "here", &["Local"]);
    let there = start(&repo, &other, "there", &["Remote"]);
    let label = repo.root.file_name().unwrap().to_string_lossy().to_string();

    let related = progress(&repo, &repo.root, &["relate", "here", "other::there"]);
    assert!(related.contains("one-sided"), "{related}");
    let report_here = report(&repo, &repo.root, &[]);
    let relation = &series(&report_here, &here)["related"][0];
    assert_eq!(relation["file"], there.as_str());
    assert_eq!(relation["project"], "other");
    assert_eq!(relation["mutual"], false);
    assert!(progress(&repo, &repo.root, &["--plain"]).contains("(one-sided)"));
    assert_eq!(
        series(&report(&repo, &other, &[]), &there)["related"]
            .as_array()
            .unwrap()
            .len(),
        0,
        "the relation was written into the other project's journal"
    );

    let back = progress(
        &repo,
        &other,
        &["relate", "there", &format!("{label}::here")],
    );
    assert!(back.contains("(mutual)"), "{back}");
    let mutual = report(&repo, &repo.root, &[]);
    assert_eq!(series(&mutual, &here)["related"][0]["mutual"], true);
    let text = progress(&repo, &repo.root, &["--plain"]);
    let header = text
        .lines()
        .position(|line| line.starts_with("== here"))
        .unwrap();
    assert_eq!(
        text.lines().nth(header + 1).unwrap(),
        format!("related: other::{there} (mutual)")
    );
}

/// Claim: bare `arc progress` prints each related series of another project
/// after the local ones as a compact block marked with its project, read
/// from that project's journal and ledger; when that journal cannot be read
/// it prints one line and exits 0. Rejects a related series left out, one
/// printed without its project, and a failure that fails the report.
#[test]
fn a_related_series_prints_compact_and_an_unreadable_one_prints_one_line() {
    let repo = Repo::new();
    let other = sibling_project(&repo, "other");
    start(&repo, &repo.root, "here", &["Local"]);
    let there = start(
        &repo,
        &other,
        "there",
        &["Remote one", "Remote two", "Remote three"],
    );
    progress(&repo, &other, &["done", "there", "i1"]);
    let change = begin_change_in(&repo, &other, "remote-work");
    progress(&repo, &other, &["link", "there", "i2", &change]);
    progress(&repo, &repo.root, &["relate", "here", "other::there"]);

    let text = progress(&repo, &repo.root, &["--plain"]);
    let block = text
        .find(&format!("-- other: there ({there})"))
        .unwrap_or_else(|| panic!("{text}"));
    let local = text.find("== here").unwrap();
    assert!(local < block, "{text}");
    let compact = &text[block..];
    assert!(compact.contains("1 of 3 complete"), "{compact}");
    assert!(compact.contains("1 in flight"), "{compact}");
    assert!(compact.contains("i2   opened  Remote two"), "{compact}");
    assert!(!compact.contains("Remote three"), "{compact}");
    let json = report(&repo, &repo.root, &[]);
    assert_eq!(json["related"][0]["project"], "other");
    assert_eq!(json["related"][0]["in_flight"][0]["id"], "i2");

    let other_journal = journal_dir(&repo, &other);
    fs::remove_dir_all(&other_journal).unwrap();
    let output = repo
        .arc(&repo.root)
        .args(["progress", "--plain"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8_lossy(&output.stdout);
    let unavailable: Vec<&str> = text
        .lines()
        .filter(|line| line.contains("unavailable"))
        .collect();
    assert_eq!(unavailable.len(), 1, "{text}");
    assert!(
        unavailable[0].starts_with("related ") && unavailable[0].contains(&format!("::{there}")),
        "{text}"
    );
}

fn begin_change_in(repo: &Repo, cwd: &Path, slug: &str) -> String {
    let branch = format!("arc/{slug}");
    git(cwd, &["branch", &branch, "HEAD"]);
    opened_change_id(&stdout(
        repo.arc(cwd).args(["begin", slug, "--adopt", &branch]),
    ))
}

/// Claim: retiring a series by its conclusion records it consumed as
/// superseded with the conclusion named as what resolved it, which the
/// journal's library shows as its successor; removes it from the default
/// listing, keeps it readable by name, and refuses further edits. Rejects a
/// retired series still listed, one unreadable by name, and a retirement
/// whose successor the journal's own readers do not show.
#[test]
fn retiring_a_series_by_its_conclusion_leaves_the_listing_and_records_the_successor() {
    let repo = Repo::new();
    let file = start(&repo, &repo.root, "finish", &["Only"]);
    let kept = start(&repo, &repo.root, "ongoing", &["Still"]);
    let (_, conclusion) = journal_artifact(&repo, "finish", "conclusion", "# Finished\n");
    let retired = progress(
        &repo,
        &repo.root,
        &["retire", "finish", "--by", &conclusion],
    );
    assert!(retired.contains(&conclusion), "{retired}");

    let dir = journal_dir(&repo, &repo.root);
    let consumed = journal_event_log(&dir)
        .into_iter()
        .rev()
        .find(|event| event["event"] == "consumed")
        .unwrap();
    assert_eq!(consumed["file"], file.as_str());
    assert_eq!(consumed["outcome"], "superseded");
    assert_eq!(consumed["decision"], conclusion.as_str());
    assert_eq!(consumed["decision_kind"], "conclusion");

    let listing = report(&repo, &repo.root, &[]);
    let files: Vec<&str> = listing["series"]
        .as_array()
        .unwrap()
        .iter()
        .map(|series| series["file"].as_str().unwrap())
        .collect();
    assert_eq!(files, vec![kept.as_str()]);
    let named = report(&repo, &repo.root, &[&file]);
    assert_eq!(series(&named, &file)["retired"]["by"], conclusion.as_str());
    repo.arc(&repo.root)
        .args(["progress", "add", &file, "Late"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("retired"));

    let library =
        json_stdout(
            repo.arc(&repo.root)
                .args(["workspace", "report", "--library", "--json"]),
        );
    let row = library["projects"][0]["library"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["file"] == file)
        .unwrap()
        .clone();
    assert_eq!(row["status"], "superseded", "{row}");
    assert_eq!(row["superseded_by"], conclusion.as_str(), "{row}");
}

/// Claim: `arc progress --json` carries the `arc-progress/1` shape the guide
/// documents, for several series with relations and every item kind: each
/// field present with its type. Rejects a report missing a documented field
/// or carrying one of the wrong type.
#[test]
fn progress_json_has_the_arc_progress_1_shape() {
    let repo = Repo::new();
    let other = sibling_project(&repo, "other");
    start(&repo, &other, "there", &["Remote"]);
    start(
        &repo,
        &repo.root,
        "one",
        &["Open", "Done", "Dropped", "Split"],
    );
    start(&repo, &repo.root, "two", &[]);
    let change = begin_change(&repo, "shape", None);
    progress(&repo, &repo.root, &["link", "one", "i1", &change]);
    progress(&repo, &repo.root, &["done", "one", "i2"]);
    progress(&repo, &repo.root, &["drop", "one", "i3", "--reason", "r"]);
    progress(
        &repo,
        &repo.root,
        &[
            "split", "one", "i4", "--into", "a", "--into", "b", "--reason", "r",
        ],
    );
    progress(&repo, &repo.root, &["relate", "one", "other::there"]);

    let report = report(&repo, &repo.root, &[]);
    let is = |value: &serde_json::Value, what: &str| match what {
        "string" => value.is_string(),
        "number" => value.is_u64(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        "bool" => value.is_boolean(),
        _ => unreachable!(),
    };
    let fields = |value: &serde_json::Value, expected: &[(&str, &str)]| {
        for (name, kind) in expected {
            assert!(is(&value[name], kind), "{name} is not a {kind}: {value}");
        }
    };
    fields(
        &report,
        &[
            ("schema", "string"),
            ("journal_dir", "string"),
            ("series", "array"),
            ("related", "array"),
            ("waiting_on_person", "array"),
        ],
    );
    assert_eq!(report["series"].as_array().unwrap().len(), 2);
    for series in report["series"].as_array().unwrap() {
        fields(
            series,
            &[
                ("file", "string"),
                ("title", "string"),
                ("started_at", "string"),
                ("related", "array"),
                ("items", "array"),
                ("counts", "object"),
            ],
        );
        fields(
            &series["counts"],
            &[
                ("items", "number"),
                ("complete", "number"),
                ("integrated", "number"),
                ("done", "number"),
                ("in_flight", "number"),
                ("open", "number"),
                ("closed", "number"),
                ("since_start", "object"),
            ],
        );
        for row in series["items"].as_array().unwrap() {
            fields(
                row,
                &[("id", "string"), ("title", "string"), ("stage", "string")],
            );
        }
    }
    let one = &report["series"][0];
    fields(
        &one["related"][0],
        &[
            ("project", "string"),
            ("slug", "string"),
            ("file", "string"),
            ("mutual", "bool"),
        ],
    );
    fields(&one["items"][0], &[("change", "string")]);
    fields(&one["items"][2], &[("note", "string")]);
    fields(&one["items"][3], &[("split_into", "array")]);
    fields(&one["counts"], &[("percent", "number")]);
    fields(
        &report["related"][0],
        &[
            ("project", "string"),
            ("slug", "string"),
            ("file", "string"),
            ("related_from", "array"),
            ("title", "string"),
            ("counts", "object"),
            ("in_flight", "array"),
        ],
    );
}

/// The `arc-perf/1` record `ARC_TRACE` writes for one `arc progress`.
fn traced_progress(repo: &Repo) -> serde_json::Value {
    let output = repo
        .arc(&repo.root)
        .env("ARC_TRACE", "1")
        .arg("progress")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    stderr
        .lines()
        .find(|line| line.contains("\"arc-perf/1\""))
        .map(|line| serde_json::from_str(line).unwrap())
        .unwrap_or_else(|| panic!("no trace record: {stderr}"))
}

/// What one report read: change ledgers opened and decoded, changes
/// reduced, and Git processes started.
fn reads(record: &serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "change_files_opened": record["ledger"]["change"]["opened"],
        "change_events_decoded": record["ledger"]["change"]["decoded"],
        "changes_reduced": record["counts"]["changes_reduced"],
        "git": record["children"]["runs"],
    })
}

/// Claim: a report reads the ledger only for its linked items: a second
/// change that no item links, however many events it holds, changes neither
/// the ledger files the report opens and decodes, the changes it reduces,
/// nor the Git processes it starts. An item linked into another project
/// adds that change's reduction and at most the two Git processes that open
/// one more ledger; a second item linked into the same project adds its
/// change's reduction and no Git process, and that project's unlinked
/// changes are not read either. Rejects a report whose cost follows the size
/// of any ledger rather than its own items, and one whose Git processes
/// grow with the items linked into one project.
#[test]
fn a_report_reads_only_the_changes_its_items_link() {
    let repo = Repo::new();
    start(
        &repo,
        &repo.root,
        "bounded",
        &["Linked", "Free", "Remote", "Remote too"],
    );
    let linked = begin_change(&repo, "linked", None);
    progress(&repo, &repo.root, &["link", "bounded", "i1", &linked]);
    let before = reads(&traced_progress(&repo));

    let unrelated = begin_change(&repo, "unrelated", None);
    for index in 0..12 {
        stdout(repo.arc(&repo.root).args([
            "keep",
            &unrelated,
            "--kind",
            "constraint",
            "--body",
            &format!("fact {index}"),
        ]));
    }
    let after = reads(&traced_progress(&repo));
    assert_eq!(
        before, after,
        "an unlinked change changed what the report read"
    );

    let other = sibling_project(&repo, "other");
    let remote = begin_change_in(&repo, &other, "remote");
    progress(
        &repo,
        &repo.root,
        &["link", "bounded", "i3", &format!("other::{remote}")],
    );
    let foreign = reads(&traced_progress(&repo));
    let count = |reads: &serde_json::Value, key: &str| reads[key].as_u64().unwrap();
    assert_eq!(
        count(&foreign, "changes_reduced"),
        count(&after, "changes_reduced") + 1
    );
    assert!(
        count(&foreign, "git") <= count(&after, "git") + 2,
        "{after} then {foreign}"
    );
    let second = begin_change_in(&repo, &other, "remote-too");
    progress(
        &repo,
        &repo.root,
        &["link", "bounded", "i4", &format!("other::{second}")],
    );
    let both = reads(&traced_progress(&repo));
    assert_eq!(count(&both, "git"), count(&foreign, "git"), "{both}");
    assert_eq!(
        count(&both, "changes_reduced"),
        count(&foreign, "changes_reduced") + 1
    );
    let idle = begin_change_in(&repo, &other, "remote-idle");
    for index in 0..12 {
        stdout(repo.arc(&other).args([
            "keep",
            &idle,
            "--kind",
            "constraint",
            "--body",
            &format!("fact {index}"),
        ]));
    }
    assert_eq!(
        reads(&traced_progress(&repo)),
        both,
        "an unlinked change of the other project changed what the report read"
    );
}

/// Claim: `retire --by` and `start --follows` take only a bare artifact
/// filename of this journal that is a regular file: a relative path climbing
/// out, an absolute path, a filename-shaped symbolic link to a file outside
/// the journal, and a qualified `<directory>::<file>` reference through a
/// symbolically linked directory are each refused and record nothing; the
/// qualified one is refused by its spelling, before anything under the named
/// directory is read. Rejects a name that leads the journal to read a file
/// outside its directories, a decoy binding among them.
#[test]
fn artifact_names_on_the_command_line_never_leave_the_journal() {
    let repo = Repo::new();
    start(&repo, &repo.root, "contained", &["Only"]);
    let dir = journal_dir(&repo, &repo.root);
    let outside = repo.home.join("20261114T000000Z-outside-conclusion.md");
    fs::write(&outside, "# Outside\n").unwrap();
    let plan = repo.home.join("20261114T000000Z-outside-plan.md");
    fs::write(&plan, "# Outside plan\n").unwrap();
    let link = "20261114T000001Z-linked-conclusion.md";
    std::os::unix::fs::symlink(&outside, dir.join(link)).unwrap();
    let relative = pathdiff(&dir, &outside);
    let events = journal_event_log(&dir).len();
    for name in [relative.as_str(), outside.to_str().unwrap(), link] {
        repo.arc(&repo.root)
            .args(["progress", "retire", "contained", "--by", name])
            .assert()
            .failure();
    }
    let decoy = repo.home.join("decoy");
    fs::create_dir_all(&decoy).unwrap();
    fs::write(
        decoy.join("bindings.jsonl"),
        "{\"schema\":\"journal-binding/1\",\"ts\":\"2026-11-14T00:00:00Z\",\"event\":\"bound\",\"anchor\":\"DECOY-MARKER\"}\n",
    )
    .unwrap();
    fs::write(decoy.join("20261114T000000Z-x-conclusion.md"), "# X\n").unwrap();
    fs::write(decoy.join("20261114T000000Z-x-plan.md"), "# X\n").unwrap();
    let through = repo.home.join("through");
    std::os::unix::fs::symlink(&decoy, &through).unwrap();
    let qualified = |file: &str| format!("{}::{file}", through.display());
    for args in [
        vec![
            "retire".to_string(),
            "contained".to_string(),
            "--by".to_string(),
            qualified("20261114T000000Z-x-conclusion.md"),
        ],
        vec![
            "start".to_string(),
            "decoyed".to_string(),
            "--title".to_string(),
            "Decoyed".to_string(),
            "--follows".to_string(),
            qualified("20261114T000000Z-x-plan.md"),
        ],
    ] {
        let output = repo
            .arc(&repo.root)
            .arg("progress")
            .args(&args)
            .output()
            .unwrap();
        assert!(!output.status.success(), "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !stderr.contains("DECOY-MARKER"),
            "a qualified name was resolved outside the journal: {stderr}"
        );
        assert!(stderr.contains("bare"), "{stderr}");
    }
    let relative_plan = pathdiff(&dir, &plan);
    for name in [relative_plan.as_str(), plan.to_str().unwrap()] {
        repo.arc(&repo.root)
            .args([
                "progress",
                "start",
                "other",
                "--title",
                "Other",
                "--follows",
                name,
            ])
            .assert()
            .failure();
    }
    assert_eq!(
        journal_event_log(&dir).len(),
        events,
        "a refused name recorded something"
    );
    assert_eq!(
        report(&repo, &repo.root, &[])["series"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

/// `to` spelled relative to `from`, climbing with `..` to their common root.
fn pathdiff(from: &Path, to: &Path) -> String {
    let from: Vec<_> = from.components().collect();
    let to: Vec<_> = to.components().collect();
    let common = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    let mut parts: Vec<String> = vec!["..".to_string(); from.len() - common];
    parts.extend(
        to[common..]
            .iter()
            .map(|part| part.as_os_str().to_string_lossy().to_string()),
    );
    parts.join("/")
}

/// Claim: `begin --item` checks the item before anything is written: a
/// series or item that does not exist is refused in a repository with no
/// ledger, and leaves no ledger, branch or change behind. Rejects a preflight
/// that creates the ledger before refusing.
#[test]
fn begin_with_an_unknown_item_leaves_nothing_behind() {
    let repo = Repo::new();
    start(&repo, &repo.root, "fresh", &["Only"]);
    let ledger = repo.root.join(".git/arc");
    assert!(!ledger.exists(), "the fixture starts without a ledger");
    for spec in ["nosuch:i1", "fresh:i9"] {
        repo.arc(&repo.root)
            .args(["begin", "never", "--item", spec])
            .assert()
            .failure();
        assert!(!ledger.exists(), "{spec} left a ledger behind");
    }
    assert!(git_out(&repo.root, &["branch", "--list", "arc/never"])
        .trim()
        .is_empty());
}

/// Claim: `reopen` undoes `drop` for an item that keeps its link, and the
/// reopened item reads its stage from the change again and counts in flight.
/// Rejects a reopen limited to unlinked items, or one that leaves a linked
/// item reading as open.
#[test]
fn reopening_a_dropped_linked_item_returns_it_to_its_derived_stage() {
    let repo = Repo::new();
    let file = start(&repo, &repo.root, "back", &["Linked"]);
    let change = begin_change(&repo, "back-work", None);
    progress(&repo, &repo.root, &["link", "back", "i1", &change]);
    progress(
        &repo,
        &repo.root,
        &["drop", "back", "i1", "--reason", "parked"],
    );
    assert_eq!(stage(&repo, &file, "i1")["stage"], "dropped");
    progress(
        &repo,
        &repo.root,
        &["reopen", "back", "i1", "--note", "resumed"],
    );
    let row = stage(&repo, &file, "i1");
    assert_eq!(row["stage"], "opened");
    assert_eq!(row["change"], change.as_str());
    let report = report(&repo, &repo.root, &[]);
    assert_eq!(series(&report, &file)["counts"]["in_flight"], 1);
}

/// Claim: a link is written only while the item's link is still the one the
/// command read, so a link another writer made between that read and the
/// write is refused and kept, never silently replaced. Rejects a link decided
/// on a stale reading.
#[cfg(debug_assertions)]
#[test]
fn a_link_made_meanwhile_is_not_replaced() {
    let repo = Repo::new();
    let file = start(&repo, &repo.root, "race", &["Contested"]);
    let first = begin_change(&repo, "first", None);
    let second = begin_change(&repo, "second", None);
    let dir = journal_dir(&repo, &repo.root);
    let held = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(".locks/transition.lock"))
        .unwrap();
    held.lock().unwrap();
    let mut child = spawn_arc_paused_on_lock(
        &repo,
        &repo.root,
        &["progress", "link", "race", "i1", &second],
        "transition",
        &[],
    );
    let competing = serde_json::json!({
        "schema": "journal-events/2",
        "ts": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        "topic": "race",
        "event": "item-linked",
        "file": file,
        "item": "i1",
        "change": first,
    });
    let mut log = fs::OpenOptions::new()
        .append(true)
        .open(dir.join("events.jsonl"))
        .unwrap();
    use std::io::Write;
    writeln!(log, "{competing}").unwrap();
    drop(held);
    release_lock_wait(&mut child);
    let status = wait_for_exit(&mut child);
    let stderr = child_stderr(&mut child);
    assert!(
        !status.success(),
        "the stale link replaced the newer one: {stderr}"
    );
    assert!(stderr.contains("since this command read it"), "{stderr}");
    assert_eq!(stage(&repo, &file, "i1")["change"], first.as_str());
}

/// Claim: a series' title as corrected through the journal is the title the
/// report shows, retired or not, as the journal's other views show it.
/// Rejects a report that keeps the title as first written.
#[test]
fn a_corrected_series_title_is_the_one_reported() {
    let repo = Repo::new();
    let file = start(&repo, &repo.root, "titled", &["Only"]);
    let (_, conclusion) = journal_artifact(&repo, "titled", "conclusion", "# Done\n");
    progress(
        &repo,
        &repo.root,
        &["retire", "titled", "--by", &conclusion],
    );
    stdout(repo.arc(&repo.root).args([
        "journal",
        "correct",
        &file,
        "--target",
        "artifact",
        "--field",
        "title",
        "--value",
        "Titled, corrected",
    ]));
    let report = report(&repo, &repo.root, &[&file]);
    assert_eq!(series(&report, &file)["title"], "Titled, corrected");
    assert!(progress(&repo, &repo.root, &[&file, "--plain"])
        .starts_with(&format!("== Titled, corrected ({file})")));
}

/// Claim: `unrelate` removes a relation this journal records, appending one
/// event, so the series no longer names or prints the related series.
/// Rejects a relation that stays after it was removed.
#[test]
fn unrelate_removes_the_relation_here() {
    let repo = Repo::new();
    let other = sibling_project(&repo, "other");
    let here = start(&repo, &repo.root, "here", &["Local"]);
    let there = start(&repo, &other, "there", &["Remote"]);
    progress(&repo, &repo.root, &["relate", "here", "other::there"]);
    let dir = journal_dir(&repo, &repo.root);
    let events = journal_event_log(&dir).len();
    let removed = progress(&repo, &repo.root, &["unrelate", "here", "other::there"]);
    assert!(removed.contains(&there), "{removed}");
    assert_eq!(journal_event_log(&dir).len(), events + 1);
    let report = report(&repo, &repo.root, &[]);
    assert!(series(&report, &here)["related"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(report["related"].as_array().unwrap().is_empty());
    repo.arc(&repo.root)
        .args(["progress", "unrelate", "here", "other::there"])
        .assert()
        .failure();
}

/// Claim: `arc workspace progress` reports a project whose ledger cannot be
/// opened as a failure and exits 16, naming the project. Rejects a ledger
/// error read as an `unknown` stage, which would report a broken ledger as
/// a series in good order.
#[test]
fn workspace_progress_fails_on_a_ledger_it_cannot_open() {
    let repo = Repo::new();
    start(&repo, &repo.root, "broken", &["Linked"]);
    let change = begin_change(&repo, "broken-work", None);
    progress(&repo, &repo.root, &["link", "broken", "i1", &change]);
    let config = repo.root.join(".git/arc/config.json");
    assert!(config.is_file(), "{}", config.display());
    fs::write(&config, "{ not json").unwrap();

    let output = repo
        .arc(&repo.root)
        .args(["workspace", "progress", "--json"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(16), "{output:?}");
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let failures = value["failures"].as_array().unwrap();
    assert_eq!(failures.len(), 1, "{value}");
    assert!(
        failures[0]["reason"]
            .as_str()
            .unwrap()
            .contains("cannot read the ledger"),
        "{value}"
    );
    assert!(value["projects"].as_array().unwrap().is_empty(), "{value}");
}

/// Claim: a related series whose project's ledger cannot be opened prints
/// one `unavailable` line naming the ledger, and the report still exits 0
/// with the local series in full. Rejects a ledger error that fails the
/// local report, and one shown as a related block of `unknown` stages.
#[test]
fn a_related_series_with_an_unreadable_ledger_is_unavailable() {
    let repo = Repo::new();
    let other = sibling_project(&repo, "other");
    start(&repo, &repo.root, "here", &["Local"]);
    let there = start(&repo, &other, "there", &["Remote"]);
    let change = begin_change_in(&repo, &other, "remote-work");
    progress(&repo, &other, &["link", "there", "i1", &change]);
    progress(&repo, &repo.root, &["relate", "here", "other::there"]);
    let config = other.join(".git/arc/config.json");
    assert!(config.is_file(), "{}", config.display());
    fs::write(&config, "{ not json").unwrap();

    let output = repo
        .arc(&repo.root)
        .args(["progress", "--plain"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("== here"), "{text}");
    let unavailable: Vec<&str> = text
        .lines()
        .filter(|line| line.contains("unavailable"))
        .collect();
    assert_eq!(unavailable.len(), 1, "{text}");
    assert!(
        unavailable[0].contains(&format!("::{there}")) && unavailable[0].contains("ledger"),
        "{text}"
    );
    assert!(!text.contains("unknown"), "{text}");
}

/// Claim: a superseded consumption records a successor only when its
/// decision names an artifact this journal holds by a bare name: one naming
/// a missing file, or spelled as another directory's reference, records
/// none. Rejects a successor taken from whatever the event names.
#[test]
fn a_successor_is_only_an_artifact_the_journal_holds() {
    let repo = Repo::new();
    let held = start(&repo, &repo.root, "held", &["Only"]);
    let missing = start(&repo, &repo.root, "missing", &["Only"]);
    let qualified = start(&repo, &repo.root, "qualified", &["Only"]);
    let (_, conclusion) = journal_artifact(&repo, "held", "conclusion", "# Held\n");
    progress(&repo, &repo.root, &["retire", "held", "--by", &conclusion]);

    let dir = journal_dir(&repo, &repo.root);
    let retired = journal_event_log(&dir)
        .into_iter()
        .rev()
        .find(|event| event["event"] == "consumed")
        .unwrap();
    let mut lines = String::new();
    for (file, decision) in [
        (
            &missing,
            "20261114T000000Z-absent-conclusion.md".to_string(),
        ),
        (&qualified, format!("/x::{conclusion}")),
    ] {
        let mut event = retired.clone();
        event["file"] = serde_json::json!(file);
        event["decision"] = serde_json::json!(decision);
        lines.push_str(&format!("{event}\n"));
    }
    let mut log = fs::OpenOptions::new()
        .append(true)
        .open(dir.join("events.jsonl"))
        .unwrap();
    std::io::Write::write_all(&mut log, lines.as_bytes()).unwrap();

    let library =
        json_stdout(
            repo.arc(&repo.root)
                .args(["workspace", "report", "--library", "--json"]),
        );
    let row = |file: &str| {
        library["projects"][0]["library"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["file"] == file)
            .unwrap()
            .clone()
    };
    assert_eq!(row(&held)["superseded_by"], conclusion.as_str());
    for file in [&missing, &qualified] {
        let row = row(file);
        assert!(
            row["superseded_by"].is_null(),
            "a successor was taken from a name the journal does not hold: {row}"
        );
    }
}

/// Claim: `verified` needs a pass recorded at the newest patchset's own head.
/// Rejects a pass recorded before a rewrite reading as a run at the rewritten
/// head, which would show a patchset as verified that nothing was run at.
#[test]
fn a_pass_recorded_before_a_rewrite_does_not_verify_the_rewritten_head() {
    let repo = Repo::new();
    repo.declare_gates_locally("[gates.unit]\ncommand='true'\n");
    let file = start(&repo, &repo.root, "rewritten", &["one"]);
    let begun = stdout(
        repo.arc(&repo.root)
            .args(["begin", "carried", "--item", "rewritten:i1"]),
    );
    let change = opened_change_id(&begun);
    let worktree = repo.home.join(".worktrees").join("repo-carried");
    repo.commit(&worktree, "carried.txt", "one\n", "feat: carried");
    stdout(repo.arc(&worktree).args(["snapshot", &change]));
    stdout(repo.arc(&worktree).args(["verify", &change, "--all"]));
    assert_eq!(stage(&repo, &file, "i1")["stage"], "verified");

    stdout(repo.arc(&worktree).args([
        "history",
        "rewrite",
        "trailers",
        "--from",
        "HEAD",
        "--append",
        "Assisted-by: fixture:model",
        "--no-sign",
    ]));
    stdout(repo.arc(&worktree).args(["snapshot", &change]));
    assert_eq!(
        stage(&repo, &file, "i1")["stage"],
        "snapshotted",
        "no run is recorded at the rewritten head"
    );
}

/// Claim: an item linked to a change this ledger does not hold reads
/// `unknown` and the report still prints. Rejects failing the whole report
/// for one absent change, and reading a link in the change's place as either
/// an absent change or the history it points at.
#[test]
fn an_item_whose_change_the_ledger_does_not_hold_reads_unknown() {
    let repo = Repo::new();
    let file = start(&repo, &repo.root, "absent", &["one", "two"]);
    let begun = stdout(
        repo.arc(&repo.root)
            .args(["begin", "gone", "--item", "absent:i1"]),
    );
    let change = opened_change_id(&begun);
    assert_eq!(stage(&repo, &file, "i1")["stage"], "opened");
    let held = repo.root.join(".git/arc/changes").join(&change);
    let aside = repo.home.join("change-aside");
    fs::rename(&held, &aside).unwrap();
    assert_eq!(stage(&repo, &file, "i1")["stage"], "unknown");
    assert_eq!(stage(&repo, &file, "i2")["stage"], "open");

    // A link standing where the change's directory should be is a ledger
    // that cannot be read, not an absent change and not a way to another's
    // history.
    std::os::unix::fs::symlink(&aside, &held).unwrap();
    repo.arc(&repo.root)
        .args(["progress", &file, "--json"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("not a directory of this ledger"));
}

/// Claim: without a form flag `arc progress` prints the view for a person,
/// unpainted when standard output is not a terminal, and `--plain` prints
/// the complete text with the series' filename; `arc workspace progress`
/// takes the same forms. Rejects escape bytes reaching a pipe, a default
/// that is still the complete text, and a `--plain` that lost a filename
/// or a note.
#[test]
fn the_default_is_the_unpainted_view_and_plain_keeps_every_fact() {
    let repo = Repo::new();
    let file = start(&repo, &repo.root, "forms", &["Keep", "Wait"]);
    progress(
        &repo,
        &repo.root,
        &["done", "forms", "i1", "--note", "by hand"],
    );

    let view = progress(&repo, &repo.root, &[]);
    assert!(!view.contains('\u{1b}'), "{view:?}");
    let lines: Vec<&str> = view.lines().collect();
    assert_eq!(
        &lines[..7],
        [
            "forms",
            "██████████░░░░░░░░░░  1 of 2 · 50%   1 open",
            "forms",
            "",
            "  ✓ i1  Keep  done",
            "        by hand",
            "  ○ i2  Wait",
        ],
        "{view}"
    );
    assert!(!view.contains(&file), "{view}");

    let plain = progress(&repo, &repo.root, &["--plain"]);
    assert!(plain.contains(&format!("== forms ({file})")), "{plain}");
    assert!(plain.contains("done  Keep  [by hand]"), "{plain}");
    assert!(plain.is_ascii(), "{plain}");

    repo.arc(&repo.root)
        .args(["progress", "--plain", "--json"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("cannot be used with"));

    let workspace = |form: &[&str]| {
        stdout(
            repo.arc(&repo.root)
                .args(["workspace", "progress", "--here"])
                .args(form),
        )
    };
    let view = workspace(&[]);
    assert!(view.contains("  ✓ i1  Keep  done"), "{view}");
    assert!(view.contains("(1 series)"), "{view}");
    assert!(!view.contains('\u{1b}'), "{view:?}");
    assert!(
        workspace(&["--plain"]).contains(&format!("== forms ({file})")),
        "{view}"
    );
}

/// Claim: `arc workspace report --json` carries a project's active series
/// only when given `--progress`, and then exactly the series
/// `arc workspace progress --json` reports for that project. Rejects
/// progress printed into a report that did not ask for it, a second reading
/// of the series that differs from the first, and a key on a project that
/// has no series.
#[test]
fn the_workspace_report_carries_series_only_when_asked() {
    let repo = Repo::new();
    let report = |flags: &[&str]| {
        json_stdout(
            repo.arc(&repo.root)
                .args(["workspace", "report", "--here", "--json"])
                .args(flags),
        )
    };
    assert!(report(&["--progress"])["projects"][0]
        .get("progress")
        .is_none());

    start(&repo, &repo.root, "carried", &["Linked", "By hand"]);
    let change = begin_change(&repo, "carried-work", None);
    progress(&repo, &repo.root, &["link", "carried", "i1", &change]);
    progress(&repo, &repo.root, &["done", "carried", "i2"]);

    let plain = report(&[]);
    assert_eq!(plain["schema"], "arc-workspace-report/3");
    assert!(plain["projects"][0].get("progress").is_none(), "{plain}");

    let asked = report(&["--progress"]);
    let own = json_stdout(
        repo.arc(&repo.root)
            .args(["workspace", "progress", "--here", "--json"]),
    );
    assert_eq!(
        asked["projects"][0]["progress"],
        own["projects"][0]["series"]
    );
    assert_eq!(
        asked["projects"][0]["progress"][0]["items"][0]["stage"],
        "opened"
    );
    let (mut without, mut plain) = (asked.clone(), plain);
    without["projects"][0]
        .as_object_mut()
        .unwrap()
        .remove("progress");
    for report in [&mut without, &mut plain] {
        report["observation"] = serde_json::Value::Null;
    }
    assert_eq!(without, plain, "--progress changed the rest of the report");
}

/// Claim: with `--progress`, each project of the report carries its own
/// series even when two registered projects share a label. Rejects series
/// attached by label, which shows one project another's stages and leaves
/// the other without any.
#[test]
fn projects_sharing_a_label_each_carry_their_own_series() {
    let repo = Repo::new();
    let label = repo.root.file_name().unwrap().to_str().unwrap();
    let twin = sibling_project(&repo, &format!("nested/{label}"));
    start(&repo, &repo.root, "first-here", &["Here"]);
    start(&repo, &twin, "then-there", &["There"]);

    let report =
        json_stdout(
            repo.arc(&repo.root)
                .args(["workspace", "report", "--json", "--progress"]),
        );
    let carried: std::collections::BTreeMap<String, String> = report["projects"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|project| project["project"] == label)
        .map(|project| {
            let series = project["progress"].as_array().unwrap();
            assert_eq!(series.len(), 1, "{project}");
            (
                project["anchor"].as_str().unwrap().to_string(),
                series[0]["title"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(
        carried,
        std::collections::BTreeMap::from([
            (repo.root.display().to_string(), "first-here".to_string()),
            (twin.display().to_string(), "then-there".to_string()),
        ])
    );
}

/// Claim: `arc progress start` ends with one line naming how a change joins
/// the series as it opens, in the series' own topic, after the filename and
/// one line per item. Rejects a start that leaves the `begin --item` habit
/// unsaid, and one that names a series other than the one it started.
#[test]
fn start_ends_naming_how_a_change_joins_the_series() {
    let repo = Repo::new();
    let out = progress(
        &repo,
        &repo.root,
        &["start", "ship", "--title", "Ship", "--item", "One"],
    );
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 3, "{out}");
    assert_eq!(
        lines[2],
        "a change joins as it opens: arc begin <slug> --item ship:<item>"
    );
}

/// The last `item-linked` event the journal at `dir` holds.
fn last_link(dir: &Path) -> serde_json::Value {
    journal_event_log(dir)
        .into_iter()
        .rev()
        .find(|event| event["event"] == "item-linked")
        .unwrap()
}

/// Claim: `link <series> <item> <project>::<change>` records the other
/// project's registry slug on the link, and the item's stage then follows
/// that project's ledger exactly as a local link follows this one's,
/// through `opened`, `snapshotted` and `integrated` with that ledger's time
/// and revision, with no progress write after the link; the row names the
/// project beside the change in every form. A link is replaced only as the
/// other ledger allows. Once the project is no longer registered the item
/// reads `unknown` and the report still succeeds. Rejects a foreign link
/// read from this project's ledger (`unknown` from the start), a stage that
/// stops following the other ledger, a row that drops the project, and an
/// unregistered project failing the report.
#[test]
fn a_link_into_another_project_follows_that_ledger() {
    let repo = Repo::new();
    let other = sibling_project(&repo, "other");
    start(&repo, &other, "there", &["Remote"]);
    let file = start(&repo, &repo.root, "cross", &["Remote slice", "Local"]);
    let change = begin_change_in(&repo, &other, "remote-slice");
    let linked = progress(
        &repo,
        &repo.root,
        &["link", "cross", "i1", &format!("other::{change}")],
    );
    assert_eq!(linked.trim(), format!("linked i1 to other::{change}"));
    let settlement = || {
        json_stdout(
            repo.arc(&repo.root)
                .args(["progress", &file, "--settlement", "--json"]),
        )
    };
    assert_eq!(settlement()["items"][0]["proof"]["reason"], "foreign item");
    let dir = journal_dir(&repo, &repo.root);
    let writes = item_events(&dir);
    let row = stage(&repo, &file, "i1");
    assert_eq!(row["stage"], "opened", "{row}");
    assert_eq!(row["change"], change.as_str());
    assert_eq!(row["project"], "other");
    let slug = row["project_slug"].as_str().unwrap().to_string();
    assert_eq!(last_link(&dir)["change_project"], slug.as_str());
    assert_eq!(
        series(&report(&repo, &repo.root, &[]), &file)["counts"]["in_flight"],
        1
    );
    let view = progress(&repo, &repo.root, &[]);
    assert!(view.contains(&format!("opened  other::{change}")), "{view}");
    let plain = progress(&repo, &repo.root, &["--plain"]);
    assert!(
        plain.contains(&format!("change other::{change} (project {slug})")),
        "{plain}"
    );

    let local = begin_change(&repo, "local-work", None);
    repo.arc(&repo.root)
        .args(["progress", "link", "cross", "i1", &local])
        .assert()
        .failure()
        .stderr(predicates::str::contains("still open or integrated"));

    git(&other, &["checkout", "arc/remote-slice"]);
    repo.commit(&other, "slice.txt", "one\n", "feat: slice");
    stdout(repo.arc(&other).args(["snapshot", "remote-slice"]));
    assert_eq!(stage(&repo, &file, "i1")["stage"], "snapshotted");

    git(&other, &["checkout", "master"]);
    stdout(
        repo.arc(&other)
            .args(["review", "remote-slice", "--verdict", "approved"]),
    );
    stdout(repo.arc(&other).args(["integrate", "remote-slice"]));
    let row = stage(&repo, &file, "i1");
    assert_eq!(row["stage"], "integrated", "{row}");
    assert_eq!(row["revision"], repo.head(&other).as_str());
    assert!(row["integrated_at"].is_string(), "{row}");
    assert_eq!(
        item_events(&dir),
        writes,
        "a progress write moved the stage"
    );

    assert_eq!(settlement()["items"][0]["proof"]["status"], "indeterminate");
    fs::remove_dir_all(journal_dir(&repo, &other)).unwrap();
    assert_eq!(settlement()["partial"], true);
    let row = stage(&repo, &file, "i1");
    assert_eq!(row["stage"], "unknown", "{row}");
    assert_eq!(row["project_slug"], slug.as_str());
    assert_eq!(stage(&repo, &file, "i2")["stage"], "open");
}

/// A discussion in `repo`'s journal holding one open question that waits on
/// a person: its filename and the question's id.
fn open_question(repo: &Repo, topic: &str) -> (String, String) {
    let (_, file) = journal_artifact(repo, topic, "discussion", "# Pick a store\n");
    repo.arc(&repo.root)
        .args([
            "journal",
            "question",
            &file,
            "--placement",
            "opening",
            "--option",
            "files",
            "--option",
            "sqlite",
            "--body-file",
            "-",
        ])
        .write_stdin("Which store holds the cache?\n")
        .assert()
        .success();
    let summary =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &file, "--json"]),
        );
    let id = summary["questions"][0]["id"].as_str().unwrap().to_string();
    (file, id)
}

/// Claim: an item said to wait on a journal question carries the wait (file,
/// question id, heading) while the question is open and waits on a person,
/// whatever its stage, and the series counts it as waiting; an open item
/// reads `waiting` with the `?` mark and the question under its title, a
/// linked one keeps its stage and gains `waiting` beside it. Once the
/// question is answered the rows show nothing of it, with no progress event
/// written, and `unwait` removes a wait. Rejects a wait that changes a
/// stage, one that outlives its answer, one that takes a progress write to
/// clear, and a view that hides the wait.
#[test]
fn a_wait_shows_while_its_question_is_open() {
    let repo = Repo::new();
    let file = start(&repo, &repo.root, "held", &["Blocked", "Linked", "Free"]);
    let (discussion, question) = open_question(&repo, "pick-a-store");
    let waits = progress(
        &repo,
        &repo.root,
        &["wait", "held", "i1", &discussion, "--question", &question],
    );
    assert_eq!(
        waits.trim(),
        format!("i1 waits on {question} of {discussion}")
    );
    let change = begin_change(&repo, "linked-work", None);
    progress(&repo, &repo.root, &["link", "held", "i2", &change]);
    progress(
        &repo,
        &repo.root,
        &["wait", "held", "i2", &discussion, "--question", &question],
    );
    let dir = journal_dir(&repo, &repo.root);
    let writes = item_events(&dir);

    let row = stage(&repo, &file, "i1");
    assert_eq!(row["stage"], "open");
    assert_eq!(row["waiting"]["file"], discussion.as_str());
    assert_eq!(row["waiting"]["question"], question.as_str());
    let heading = row["waiting"]["heading"].as_str().unwrap().to_string();
    let linked = stage(&repo, &file, "i2");
    assert_eq!(linked["stage"], "opened");
    assert_eq!(linked["waiting"]["question"], question.as_str());
    assert!(stage(&repo, &file, "i3").get("waiting").is_none());
    let json = report(&repo, &repo.root, &[]);
    let counts = &series(&json, &file)["counts"];
    assert_eq!(counts["waiting"], 2);
    assert_eq!(counts["open"], 2);
    assert_eq!(counts["in_flight"], 1);

    let view = progress(&repo, &repo.root, &[]);
    let lines: Vec<&str> = view.lines().collect();
    let blocked = lines
        .iter()
        .position(|line| line.starts_with("  ? i1  Blocked"))
        .unwrap_or_else(|| panic!("{view}"));
    assert!(lines[blocked].contains("waiting"), "{view}");
    assert_eq!(lines[blocked + 1].trim(), heading, "{view}");
    assert!(
        lines.iter().any(|line| line.contains("i2  Linked")
            && line.contains("opened")
            && line.contains("waiting")),
        "{view}"
    );
    assert!(
        lines[1].contains("1 in flight · 2 waiting · 2 open"),
        "{view}"
    );
    let plain = progress(&repo, &repo.root, &["--plain"]);
    assert!(
        plain.contains(&format!("waiting on {discussion} {question}: {heading}")),
        "{plain}"
    );
    assert!(plain.contains("; 2 waiting; 2 open"), "{plain}");

    repo.arc(&repo.root)
        .args([
            "journal",
            "answer",
            &discussion,
            "--question",
            &question,
            "--option",
            "files",
            "--body-file",
            "-",
        ])
        .write_stdin("Files.\n")
        .assert()
        .success();
    let row = stage(&repo, &file, "i1");
    assert_eq!(row["stage"], "open");
    assert!(row.get("waiting").is_none(), "{row}");
    assert!(stage(&repo, &file, "i2").get("waiting").is_none());
    let json = report(&repo, &repo.root, &[]);
    assert!(series(&json, &file)["counts"].get("waiting").is_none());
    let view = progress(&repo, &repo.root, &[]);
    assert!(!view.contains("waiting"), "{view}");
    assert!(view.contains("  ○ i1  Blocked"), "{view}");
    assert_eq!(
        item_events(&dir),
        writes,
        "a progress write cleared the wait"
    );

    let unwaited = progress(&repo, &repo.root, &["unwait", "held", "i1"]);
    assert!(unwaited.contains("i1 waits no longer"), "{unwaited}");
    repo.arc(&repo.root)
        .args(["progress", "unwait", "held", "i1"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("waits on no question"));
}

/// Claim: `wait` takes only a discussion of this journal named by its bare
/// filename, and only a question that discussion holds and that is still
/// open for a person; a question id the file does not hold, a path out of
/// the journal, an absolute path, another kind of artifact and an answered
/// question are each refused and record nothing. Rejects a wait on a
/// question nobody asked, and a name that reaches outside the journal.
#[test]
fn a_wait_names_only_an_open_question_of_this_journal() {
    let repo = Repo::new();
    start(&repo, &repo.root, "held", &["Blocked"]);
    let (discussion, question) = open_question(&repo, "pick-a-store");
    let (_, note) = journal_artifact(&repo, "plain-note", "note", "# A note\n");
    let dir = journal_dir(&repo, &repo.root);
    let outside = repo.home.join("20261114T000000Z-outside-discussion.md");
    fs::write(&outside, "# Outside\n").unwrap();
    let climbing = format!("../{}", outside.file_name().unwrap().to_string_lossy());
    let before = item_events(&dir);
    let refused = |file: &str, id: &str, why: &str| {
        repo.arc(&repo.root)
            .args(["progress", "wait", "held", "i1", file, "--question", id])
            .assert()
            .failure()
            .stderr(predicates::str::contains(why.to_string()));
    };
    refused(&discussion, "q-none", "holds no question q-none");
    refused(&climbing, &question, "bare discussion artifact filename");
    refused(
        outside.to_str().unwrap(),
        &question,
        "bare discussion artifact filename",
    );
    refused(&note, &question, "is a note");
    assert_eq!(item_events(&dir), before);

    repo.arc(&repo.root)
        .args([
            "journal",
            "answer",
            &discussion,
            "--question",
            &question,
            "--option",
            "files",
            "--body-file",
            "-",
        ])
        .write_stdin("Files.\n")
        .assert()
        .success();
    refused(&discussion, &question, "is answered");
    assert_eq!(item_events(&dir), before);
}

/// The relation `series` in `project` of a workspace progress report
/// records to `file`.
fn workspace_relation<'a>(
    report: &'a serde_json::Value,
    project: &str,
    series: &str,
    file: &str,
) -> &'a serde_json::Value {
    report["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["project"] == project)
        .and_then(|row| {
            row["series"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["file"] == series)
        })
        .and_then(|row| {
            row["related"]
                .as_array()
                .unwrap()
                .iter()
                .find(|relation| relation["file"] == file)
        })
        .unwrap_or_else(|| panic!("no relation {project}::{series} -> {file} in {report}"))
}

/// Claim: `arc workspace progress` fills a relation's `mutual` from the
/// series it read itself: `true` when the related series relates back,
/// `false` when that series was read and does not, and absent when this
/// command did not read it (out of its scope); the plain form says the
/// same. Rejects every relation reported unread in a workspace view that
/// read both ends, and a guess about a series it did not read.
#[test]
fn workspace_progress_knows_whether_a_relation_is_mutual() {
    let repo = Repo::new();
    let label = repo.root.file_name().unwrap().to_string_lossy().to_string();
    let here = start(&repo, &repo.root, "here", &["Local"]);
    let other = sibling_project(&repo, "other");
    let there = start(&repo, &other, "there", &["Remote"]);
    let third = sibling_project(&repo, "third");
    let far = start(&repo, &third, "far", &["Far"]);
    progress(&repo, &repo.root, &["relate", "here", "other::there"]);
    progress(&repo, &repo.root, &["relate", "here", "third::far"]);
    progress(
        &repo,
        &other,
        &["relate", "there", &format!("{label}::here")],
    );

    let all = json_stdout(
        repo.arc(&repo.root)
            .args(["workspace", "progress", "--json"]),
    );
    assert_eq!(
        workspace_relation(&all, &label, &here, &there)["mutual"],
        true
    );
    assert_eq!(
        workspace_relation(&all, &label, &here, &far)["mutual"],
        false
    );
    assert_eq!(
        workspace_relation(&all, "other", &there, &here)["mutual"],
        true
    );
    let plain = stdout(
        repo.arc(&repo.root)
            .args(["workspace", "progress", "--plain"]),
    );
    assert!(
        plain.contains(&format!("other::{there} (mutual)")),
        "{plain}"
    );
    assert!(
        plain.contains(&format!("third::{far} (one-sided)")),
        "{plain}"
    );

    let scoped =
        json_stdout(
            repo.arc(&repo.root)
                .args(["workspace", "progress", "--here", "--json"]),
        );
    for file in [&there, &far] {
        let relation = workspace_relation(&scoped, &label, &here, file);
        assert!(relation.get("mutual").is_none(), "{relation}");
    }
}

/// Claim: a linked item in flight carries the newest run the ledger records
/// dispatched against its change until that run's end is recorded: whom it
/// was dispatched to (the represented subject, else the route), when, and
/// whether a backend session is bound, in every form. Rejects a dispatch
/// shown after its recorded end, a bound run shown unbound, and a dispatch
/// against another change shown on this item.
#[test]
fn a_dispatch_shows_on_its_item_until_its_end_is_recorded() {
    let repo = Repo::new();
    let file = start(&repo, &repo.root, "runs", &["Delegated", "Other"]);
    let change = begin_change(&repo, "delegated", None);
    let elsewhere = begin_change(&repo, "elsewhere", None);
    progress(&repo, &repo.root, &["link", "runs", "i1", &change]);
    progress(&repo, &repo.root, &["link", "runs", "i2", &elsewhere]);
    assert!(stage(&repo, &file, "i1").get("dispatch").is_none());
    let dispatch = |route: &str| {
        let printed = stdout(repo.arc(&repo.root).args([
            "run",
            "dispatch",
            "--route",
            route,
            "--worktree",
            "/work/run",
            "--change",
            &change,
        ]));
        printed
            .lines()
            .find_map(|line| line.strip_prefix("event: "))
            .unwrap()
            .to_string()
    };
    let first = dispatch("first-route");
    let run = dispatch("second-route");
    let row = stage(&repo, &file, "i1");
    assert_eq!(row["dispatch"]["to"], "second-route", "{row}");
    assert_eq!(row["dispatch"]["bound"], false);
    assert!(row["dispatch"]["at"].is_string(), "{row}");
    assert!(stage(&repo, &file, "i2").get("dispatch").is_none());
    let view = progress(&repo, &repo.root, &[]);
    assert!(
        view.contains("dispatched to second-route just now, unbound"),
        "{view}"
    );
    assert!(
        progress(&repo, &repo.root, &["--plain"]).contains("dispatched to second-route at "),
        "plain lost the dispatch"
    );

    stdout(repo.arc(&repo.root).args([
        "run",
        "bind",
        &run,
        "--executor-harness",
        "pi",
        "--executor-session",
        "session-one",
    ]));
    assert_eq!(stage(&repo, &file, "i1")["dispatch"]["bound"], true);
    let view = progress(&repo, &repo.root, &[]);
    assert!(
        view.contains("dispatched to second-route just now"),
        "{view}"
    );
    assert!(!view.contains("unbound"), "{view}");

    stdout(
        repo.arc(&repo.root)
            .args(["run", "end", &run, "--outcome", "completed"]),
    );
    let row = stage(&repo, &file, "i1");
    assert_eq!(row["dispatch"]["to"], "first-route", "{row}");
    stdout(
        repo.arc(&repo.root)
            .args(["run", "end", &first, "--outcome", "completed"]),
    );
    assert!(stage(&repo, &file, "i1").get("dispatch").is_none());
}

/// What a question body read outside a journal would print.
const OUTSIDE_MARKER: &str = "OUTSIDE-THE-JOURNAL-MARKER";

/// Append to the journal at `dir` one copy of its first `question` event per
/// name in `files`, each naming that file and a question id of its own, and
/// return the ids in order.
fn forge_questions(dir: &Path, files: &[String]) -> Vec<String> {
    let template = journal_event_log(dir)
        .into_iter()
        .find(|event| event["event"] == "question")
        .unwrap();
    let mut log = fs::OpenOptions::new()
        .append(true)
        .open(dir.join("events.jsonl"))
        .unwrap();
    files
        .iter()
        .enumerate()
        .map(|(index, file)| {
            let id = format!("q-forged{index}");
            let mut event = template.clone();
            event["file"] = file.as_str().into();
            event["question_id"] = id.as_str().into();
            use std::io::Write;
            writeln!(log, "{event}").unwrap();
            id
        })
        .collect()
}

/// A discussion-shaped file outside every journal whose questions all read
/// as the marker, and the names a recorded question can reach it by from
/// the journal at `dir`: its absolute path, a path climbing out of the
/// journal, and a discussion-named symbolic link inside the journal.
fn outside_discussions(repo: &Repo, dir: &Path, ids: &[&str]) -> Vec<String> {
    let name = "20261114T000000Z-outside-discussion.md";
    let mut body = String::from("# Outside\n");
    for id in ids {
        body.push_str(&format!("\n### Question {id}\n\n{OUTSIDE_MARKER}\n"));
    }
    let outside = repo.home.join(name);
    fs::write(&outside, &body).unwrap();
    fs::write(dir.parent().unwrap().join(name), &body).unwrap();
    let linked = "20261114T000001Z-linked-discussion.md";
    std::os::unix::fs::symlink(&outside, dir.join(linked)).unwrap();
    vec![
        outside.display().to_string(),
        format!("../{name}"),
        linked.to_string(),
    ]
}

/// Claim: a question's body is read only from a bare artifact filename that
/// is a regular file in its journal or that journal's cold archive. A
/// recorded question naming an absolute path, a path climbing out of the
/// journal or a symbolic link inside it is shown without a heading and
/// fails nothing: `arc progress` in every form, `arc progress wait`, and the
/// related-series projection of another project's waiting item print none
/// of what such a file holds. Rejects a question body read through a name
/// that leads out of the journal's directories.
#[test]
fn a_question_body_is_never_read_from_outside_its_journal() {
    let repo = Repo::new();
    start(&repo, &repo.root, "held", &["Blocked"]);
    let (discussion, question) = open_question(&repo, "pick-a-store");
    let dir = journal_dir(&repo, &repo.root);
    let ids = ["q-forged0", "q-forged1", "q-forged2"];
    let names = outside_discussions(&repo, &dir, &ids);
    assert_eq!(forge_questions(&dir, &names), ids);

    for form in [&[][..], &["--plain"], &["--json"]] {
        let printed = progress(&repo, &repo.root, form);
        assert!(!printed.contains(OUTSIDE_MARKER), "{printed}");
        assert!(printed.contains("q-forged2"), "{printed}");
    }
    let waited = progress(
        &repo,
        &repo.root,
        &["wait", "held", "i1", &discussion, "--question", &question],
    );
    assert!(!waited.contains(OUTSIDE_MARKER), "{waited}");

    // Another project's item in flight that a forged event says waits on
    // the question behind its symbolic link.
    let other = sibling_project(&repo, "other");
    let there = start(&repo, &other, "there", &["Remote"]);
    let change = begin_change_in(&repo, &other, "remote-work");
    progress(&repo, &other, &["link", "there", "i1", &change]);
    let other_dir = journal_dir(&repo, &other);
    fs::write(
        other_dir.join("20261114T000002Z-real-discussion.md"),
        "# Real\n",
    )
    .unwrap();
    let mut seed = journal_event_log(&dir)
        .into_iter()
        .find(|event| event["event"] == "question")
        .unwrap();
    seed["file"] = "20261114T000002Z-real-discussion.md".into();
    let mut log = fs::OpenOptions::new()
        .append(true)
        .open(other_dir.join("events.jsonl"))
        .unwrap();
    use std::io::Write;
    writeln!(log, "{seed}").unwrap();
    drop(log);
    let names = outside_discussions(&repo, &other_dir, &ids);
    forge_questions(&other_dir, &names);
    let mut wait = journal_event_log(&other_dir)
        .into_iter()
        .find(|event| event["event"] == "item-linked")
        .unwrap();
    wait["event"] = "item-waiting".into();
    wait.as_object_mut().unwrap().remove("change");
    wait["waits_on"] = serde_json::json!({ "file": names[2], "question": "q-forged2" });
    let mut log = fs::OpenOptions::new()
        .append(true)
        .open(other_dir.join("events.jsonl"))
        .unwrap();
    writeln!(log, "{wait}").unwrap();
    drop(log);
    progress(&repo, &repo.root, &["relate", "held", "other::there"]);
    for form in [&[][..], &["--plain"], &["--json"]] {
        let printed = progress(&repo, &repo.root, form);
        assert!(!printed.contains(OUTSIDE_MARKER), "{printed}");
        assert!(printed.contains("Remote"), "{printed}");
    }
    let json = report(&repo, &repo.root, &[]);
    let related = json["related"]
        .as_array()
        .unwrap()
        .iter()
        .find(|related| related["file"] == there.as_str())
        .unwrap();
    assert_eq!(related["in_flight"][0]["waiting"]["question"], "q-forged2");
    assert!(related["in_flight"][0]["waiting"]["heading"].is_null());
}

fn write_journal_artifact(repo: &Repo, cwd: &Path, kind: &str, topic: &str, body: &str) -> String {
    let body_path = repo
        .root
        .parent()
        .unwrap()
        .join(format!("body-{kind}-{topic}.md"));
    fs::write(&body_path, body).unwrap();
    let out = stdout(
        repo.arc(cwd)
            .args(["journal", kind, topic, "--body-file"])
            .arg(&body_path),
    );
    Path::new(out.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

/// An item's `--from` / `source` link validates allowed artifact kinds (local
/// or cross-project), derives open/consumed status, flags drift when a done or
/// integrated item's non-plan source remains open, and clears drift once the
/// source is consumed. Rejects unvalidated kinds/paths, missing drift signals,
/// or false drift on plan sources.
#[test]
fn source_link_tracks_open_consumed_and_drift() {
    let repo = Repo::new();
    let todo = write_journal_artifact(&repo, &repo.root, "todo", "fix-cache", "# Fix cache\n");
    let plan = write_journal_artifact(&repo, &repo.root, "plan", "cache-plan", "# Cache plan\n");
    let note = write_journal_artifact(&repo, &repo.root, "note", "scratch", "# Scratch\n");

    let file = stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "cache-work",
        "--title",
        "Cache work",
        "--item",
        "Fix cache",
        "--from",
        &todo,
    ]))
    .lines()
    .next()
    .unwrap()
    .to_string();

    let added = progress(
        &repo,
        &repo.root,
        &["add", &file, "Plan slice", "--from", &plan],
    );
    assert!(added.contains("i2"), "{added}");

    // Disallowed kind and path traversal are refused before writing.
    let bad_kind = repo
        .arc(&repo.root)
        .args(["progress", "source", &file, "i1", &note])
        .output()
        .unwrap();
    assert!(!bad_kind.status.success());
    let bad_path = repo
        .arc(&repo.root)
        .args(["progress", "source", &file, "i1", "../outside-todo.md"])
        .output()
        .unwrap();
    assert!(!bad_path.status.success());

    // Open item shows source open, no drift.
    let i1 = stage(&repo, &file, "i1");
    assert_eq!(i1["source"]["file"], todo);
    assert_eq!(i1["source"]["status"], "open");
    assert!(i1["source"]["drift"].is_null());

    // Marking i1 done while todo is open flags drift; marking i2 (plan) done does not.
    progress(&repo, &repo.root, &["done", &file, "i1"]);
    progress(&repo, &repo.root, &["done", &file, "i2"]);
    let i1 = stage(&repo, &file, "i1");
    assert_eq!(i1["source"]["status"], "open");
    assert_eq!(i1["source"]["drift"], true);
    let plain = progress(&repo, &repo.root, &[&file, "--plain"]);
    assert!(plain.contains("drift: source still open"), "{plain}");
    let view = progress(&repo, &repo.root, &[&file]);
    assert!(
        view.contains(&format!("source still open: {todo}")),
        "{view}"
    );
    let i2 = stage(&repo, &file, "i2");
    assert_eq!(i2["source"]["status"], "open");
    assert!(i2["source"]["drift"].is_null());

    // Consuming the todo clears drift.
    stdout(
        repo.arc(&repo.root)
            .args(["journal", "consume", &todo, "--outcome", "done"]),
    );
    let i1 = stage(&repo, &file, "i1");
    assert_eq!(i1["source"]["status"], "consumed");
    assert!(i1["source"]["drift"].is_null());

    // Cross-project source artifact resolves through the registry, and unsource clears it.
    let other = sibling_project(&repo, "other");
    let remote_todo = write_journal_artifact(&repo, &other, "todo", "remote-fix", "# Remote\n");
    progress(&repo, &repo.root, &["add", &file, "Remote slice"]);
    progress(
        &repo,
        &repo.root,
        &["source", &file, "i3", &format!("other::{remote_todo}")],
    );
    let i3 = stage(&repo, &file, "i3");
    assert_eq!(i3["source"]["project"], "other");
    assert_eq!(i3["source"]["file"], remote_todo);
    assert_eq!(i3["source"]["status"], "open");

    progress(&repo, &repo.root, &["unsource", &file, "i3"]);
    let i3 = stage(&repo, &file, "i3");
    assert!(i3["source"].is_null());

    // Journal doctor accepts all new events cleanly.
    let doctor = repo
        .arc(&repo.root)
        .args(["journal", "doctor"])
        .output()
        .unwrap();
    assert!(
        doctor.status.success(),
        "{}",
        String::from_utf8_lossy(&doctor.stderr)
    );
}

/// `arc progress done --by` validates bare conclusion/decision filenames and
/// recorded checkpoint names, surfaces `resolved_by` in all views, refuses
/// invalid targets, and clears `resolved_by` when reopened.
#[test]
fn done_by_validates_conclusion_decision_and_checkpoint() {
    let repo = Repo::new();
    let conclusion = write_journal_artifact(
        &repo,
        &repo.root,
        "conclusion",
        "bench-done",
        "# Benchmark conclusion\n",
    );
    let decision = write_journal_artifact(
        &repo,
        &repo.root,
        "decision",
        "use-cache",
        "# Cache decision\n",
    );
    let todo = write_journal_artifact(&repo, &repo.root, "todo", "not-a-resolution", "# Todo\n");
    stdout(
        repo.arc(&repo.root)
            .args(["checkpoint", "record", "rc1-test"]),
    );

    let file = start(
        &repo,
        &repo.root,
        "non-change",
        &["Bench", "Decide", "Ship"],
    );

    // Rejects wrong journal kind, missing checkpoint, and path traversal.
    for bad in [
        todo.as_str(),
        "no-such-checkpoint",
        "../escape-conclusion.md",
    ] {
        let out = repo
            .arc(&repo.root)
            .args(["progress", "done", &file, "i1", "--by", bad])
            .output()
            .unwrap();
        assert!(!out.status.success(), "expected refusal for {bad}");
    }

    progress(
        &repo,
        &repo.root,
        &["done", &file, "i1", "--by", &conclusion],
    );
    progress(&repo, &repo.root, &["done", &file, "i2", "--by", &decision]);
    progress(
        &repo,
        &repo.root,
        &["done", &file, "i3", "--by", "rc1-test"],
    );

    let i1 = stage(&repo, &file, "i1");
    assert_eq!(i1["resolved_by"]["kind"], "conclusion");
    assert_eq!(i1["resolved_by"]["target"], conclusion);
    let i2 = stage(&repo, &file, "i2");
    assert_eq!(i2["resolved_by"]["kind"], "decision");
    assert_eq!(i2["resolved_by"]["target"], decision);
    let i3 = stage(&repo, &file, "i3");
    assert_eq!(i3["resolved_by"]["kind"], "checkpoint");
    assert_eq!(i3["resolved_by"]["target"], "rc1-test");

    let plain = progress(&repo, &repo.root, &[&file, "--plain"]);
    assert!(
        plain.contains(&format!("by conclusion {conclusion}")),
        "{plain}"
    );
    assert!(plain.contains("by checkpoint rc1-test"), "{plain}");
    let view = progress(&repo, &repo.root, &[&file]);
    assert!(view.contains(&format!("by {conclusion}")), "{view}");
    assert!(view.contains("by rc1-test"), "{view}");

    // Reopening clears resolved_by.
    progress(&repo, &repo.root, &["reopen", &file, "i1"]);
    let reopened = stage(&repo, &file, "i1");
    assert_eq!(reopened["stage"], "open");
    assert!(reopened["resolved_by"].is_null());
}

/// `arc begin --item` propagates an item's open `--from` source into
/// `--from-journal` (consuming it and seeding the brief), refuses an explicit
/// `--from-journal` naming a different artifact, and succeeds without error
/// when the item's source was already consumed.
#[test]
fn begin_item_propagates_and_crosschecks_item_source() {
    let repo = Repo::new();
    let todo_a = write_journal_artifact(&repo, &repo.root, "todo", "slice-a", "# Slice A\n");
    let todo_b = write_journal_artifact(&repo, &repo.root, "todo", "slice-b", "# Slice B\n");
    let file = start(&repo, &repo.root, "propagate", &["A", "B"]);
    progress(&repo, &repo.root, &["source", &file, "i1", &todo_a]);
    progress(&repo, &repo.root, &["source", &file, "i2", &todo_b]);

    // Conflicting explicit --from-journal refuses before opening anything.
    let conflict = repo
        .arc(&repo.root)
        .args([
            "begin",
            "conflict-slice",
            "--no-worktree",
            "--item",
            "propagate:i1",
            "--from-journal",
            &todo_b,
        ])
        .output()
        .unwrap();
    assert!(!conflict.status.success());
    let stderr = String::from_utf8_lossy(&conflict.stderr);
    assert!(
        stderr.contains("differs from progress item source"),
        "{stderr}"
    );

    // Omitting --from-journal propagates todo_a automatically and consumes it.
    let out = stdout(
        repo.arc(&repo.root)
            .args(["begin", "slice-a", "--item", "propagate:i1"]),
    );
    assert!(out.contains(&todo_a), "{out}");
    let i1 = stage(&repo, &file, "i1");
    assert_eq!(i1["stage"], "opened");
    assert_eq!(i1["source"]["status"], "consumed");

    // Pre-consuming todo_b does not block begin --item; it simply skips auto-promotion.
    stdout(
        repo.arc(&repo.root)
            .args(["journal", "consume", &todo_b, "--outcome", "done"]),
    );
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "slice-b", "--item", "propagate:i2"]),
    );
    let i2 = stage(&repo, &file, "i2");
    assert_eq!(i2["stage"], "opened");
    assert_eq!(i2["source"]["status"], "consumed");
}

/// Pre-change advisory ownership surfaces on unlinked open items from either
/// an active `arc claim` on the item's `--from` source or a live `arc journal
/// lane open --item <series>:<item>` (with live lane taking precedence), counts
/// in `claimed`, and clears once released/closed or once `arc begin` links a
/// change.
#[test]
fn pre_change_claims_surface_from_source_claim_and_live_lane() {
    let repo = Repo::new();
    let todo = write_journal_artifact(&repo, &repo.root, "todo", "probe-work", "# Probe work\n");
    let file = start(&repo, &repo.root, "prechange", &["Probe work", "Other"]);
    progress(&repo, &repo.root, &["source", &file, "i1", &todo]);

    // 1. Active `arc claim` on the source todo surfaces as artifact-claim.
    stdout(repo.arc(&repo.root).args([
        "claim",
        &todo,
        "--session",
        "sess-claim",
        "--harness",
        "codex",
    ]));
    let i1 = stage(&repo, &file, "i1");
    assert_eq!(i1["stage"], "open");
    assert_eq!(i1["claimed"]["via"], "artifact-claim");
    let full = report(&repo, &repo.root, &[&file]);
    assert_eq!(series(&full, &file)["counts"]["claimed"], 1);
    let view = progress(&repo, &repo.root, &[&file]);
    assert!(view.contains("◈"), "{view}");
    assert!(view.contains("claimed by"), "{view}");

    // 2. Live lane targeting `prechange:i1` takes precedence over source claim.
    stdout(repo.arc(&repo.root).args([
        "journal",
        "lane",
        "open",
        "probe-lane",
        "--item",
        "prechange:i1",
        "--session",
        "sess-lane",
        "--harness",
        "claude",
        "--status",
        "profiling",
    ]));
    let i1 = stage(&repo, &file, "i1");
    assert_eq!(i1["claimed"]["via"], "lane");
    assert_eq!(i1["claimed"]["lane"], "probe-lane");
    assert_eq!(i1["claimed"]["owner"], "claude sess-lane");

    // `journal lane list --json` carries the canonical item target.
    let lanes = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "lane", "list", "--json"]),
    );
    assert_eq!(lanes["lanes"][0]["item"]["file"], file);
    assert_eq!(lanes["lanes"][0]["item"]["item"], "i1");

    // 3. Closing the lane falls back to the active source claim.
    stdout(repo.arc(&repo.root).args([
        "journal",
        "lane",
        "close",
        "probe-lane",
        "--session",
        "sess-lane",
        "--harness",
        "claude",
    ]));
    let i1 = stage(&repo, &file, "i1");
    assert_eq!(i1["claimed"]["via"], "artifact-claim");

    // 4. Releasing the claim clears pre-change ownership.
    stdout(repo.arc(&repo.root).args([
        "claim",
        &todo,
        "--release",
        "--session",
        "sess-claim",
        "--harness",
        "codex",
    ]));
    let i1 = stage(&repo, &file, "i1");
    assert!(i1["claimed"].is_null());

    // 5. Once linked to a change, a live lane targeting the item no longer
    // renders a pre-change claim on top of the ledger-backed stage.
    stdout(repo.arc(&repo.root).args([
        "journal",
        "lane",
        "open",
        "probe-lane-2",
        "--item",
        "prechange:i1",
        "--session",
        "sess-lane-2",
        "--harness",
        "claude",
    ]));
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "probe-change", "--item", "prechange:i1"]),
    );
    let i1 = stage(&repo, &file, "i1");
    assert_eq!(i1["stage"], "opened");
    assert!(i1["claimed"].is_null());
}

#[test]
fn archived_source_has_no_drift_and_unregistered_foreign_source_refuses_explicit_from_journal() {
    let repo = Repo::new();

    // 1. A shelved (cold-archived, unconsumed) todo reports status=archived and drift=false when done.
    let (_, todo) = journal_artifact(&repo, "shelved-work", "todo", "# Shelved work\n");
    let file = start(&repo, &repo.root, "archive-drift", &["Shelved item"]);
    progress(&repo, &repo.root, &["source", &file, "i1", &todo]);
    let dir = journal_dir(&repo, &repo.root);
    let mut cold = dir.as_os_str().to_os_string();
    cold.push("-archive");
    let archive_dir = std::path::PathBuf::from(cold);
    fs::create_dir_all(&archive_dir).unwrap();
    fs::rename(dir.join(&todo), archive_dir.join(&todo)).unwrap();
    progress(&repo, &repo.root, &["done", &file, "i1"]);
    let row = stage(&repo, &file, "i1");
    assert_eq!(row["source"]["status"], "archived");
    assert_ne!(row["source"]["drift"], true);

    // 2. When an item records a foreign source whose project is no longer
    // registered, `begin --item ... --from-journal <unrelated>` refuses rather
    // than consuming the unrelated artifact.
    let (_, local_todo) = journal_artifact(&repo, "unrelated", "todo", "# Unrelated\n");
    let series2 = start(&repo, &repo.root, "foreign-src", &["Foreign item"]);
    let fake_sourced = serde_json::json!({
        "schema": "journal-events/2",
        "ts": "2026-01-02T00:00:00Z",
        "topic": "foreign-src",
        "event": "item-sourced",
        "file": series2,
        "item": "i1",
        "item_source": {
            "project": "vanished-project",
            "file": "20260101T000000Z-ghost-todo.md"
        }
    });
    let mut events_text = fs::read_to_string(dir.join("events.jsonl")).unwrap();
    events_text.push_str(&format!("{fake_sourced}\n"));
    fs::write(dir.join("events.jsonl"), events_text).unwrap();

    repo.arc(&repo.root)
        .args([
            "begin",
            "mismatch",
            "--item",
            &format!("{series2}:i1"),
            "--from-journal",
            &local_todo,
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("not registered"));
    // Unrelated local todo remains live and unconsumed.
    assert!(dir.join(&local_todo).is_file());
}

/// Waves declared on a series order items across phases, inherit across splits,
/// refuse removal while populated, and when gated block later-wave open items
/// until every standing item in earlier waves completes. `--ready` returns
/// only unblocked, unclaimed, non-waiting open items.
#[test]
fn waves_and_gated_wave_barriers_derive_readiness() {
    let repo = Repo::new();
    let file = stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "wave-work",
        "--title",
        "Wave work",
        "--gated-waves",
        "--wave",
        "w0=Baseline",
        "--wave",
        "w1=Parallel cuts",
        "--item",
        "Capture baseline",
        "--item",
        "Cut A",
        "--item-wave",
        "i1=w0",
        "--item-wave",
        "i2=w1",
    ]))
    .lines()
    .next()
    .unwrap()
    .to_string();

    progress(
        &repo,
        &repo.root,
        &[
            "waves",
            "add",
            &file,
            "w2",
            "--title",
            "Polish",
            "--after",
            "w1",
            "--advisory",
        ],
    );
    progress(
        &repo,
        &repo.root,
        &["add", &file, "Polish notes", "--wave", "w2"],
    );

    let bad_remove = repo
        .arc(&repo.root)
        .args(["progress", "waves", "remove", &file, "w0"])
        .output()
        .unwrap();
    assert!(!bad_remove.status.success());

    let i1 = stage(&repo, &file, "i1");
    assert_eq!(i1["wave"], "w0");
    assert_eq!(i1["readiness"], "ready");
    let i2 = stage(&repo, &file, "i2");
    assert_eq!(i2["wave"], "w1");
    assert_eq!(i2["readiness"], "blocked");
    assert_eq!(i2["blocked_by"][0]["kind"], "wave");
    assert_eq!(i2["blocked_by"][0]["wave"], "w0");
    assert_eq!(i2["blocked_by"][0]["item"], "i1");
    let i3 = stage(&repo, &file, "i3");
    assert_eq!(i3["readiness"], "ready");

    let ready_json = report(&repo, &repo.root, &[&file, "--ready"]);
    let ready_ids: Vec<&str> = series(&ready_json, &file)["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_str().unwrap())
        .collect();
    assert_eq!(ready_ids, vec!["i1", "i3"]);

    progress(
        &repo,
        &repo.root,
        &[
            "split",
            &file,
            "i2",
            "--into",
            "Cut A1",
            "--into",
            "Cut A2",
            "--reason",
            "two parts",
        ],
    );
    assert_eq!(stage(&repo, &file, "i4")["wave"], "w1");
    assert_eq!(stage(&repo, &file, "i4")["readiness"], "blocked");

    progress(&repo, &repo.root, &["done", &file, "i1"]);
    assert_eq!(stage(&repo, &file, "i4")["readiness"], "ready");
    assert_eq!(stage(&repo, &file, "i5")["readiness"], "ready");

    progress(
        &repo,
        &repo.root,
        &["waves", "rename", &file, "w2", "Final polish"],
    );
    progress(&repo, &repo.root, &["unwave", &file, "i3"]);
    progress(&repo, &repo.root, &["waves", "remove", &file, "w2"]);
    let rep = report(&repo, &repo.root, &[&file]);
    let waves: Vec<&str> = series(&rep, &file)["waves"]
        .as_array()
        .unwrap()
        .iter()
        .map(|w| w["id"].as_str().unwrap())
        .collect();
    assert_eq!(waves, vec!["w0", "w1"]);

    let doctor = repo
        .arc(&repo.root)
        .args(["journal", "doctor"])
        .output()
        .unwrap();
    assert!(
        doctor.status.success(),
        "{}",
        String::from_utf8_lossy(&doctor.stderr)
    );
}

/// Prerequisites work within a series, across local series, and across
/// registered projects; cycles are refused at write time; split prerequisites
/// expand to their standing parts; dropped prerequisites stay unsatisfied
/// until removed.
#[test]
fn prerequisites_cross_series_cross_project_cycles_and_split_drop() {
    let repo = Repo::new();
    let other = sibling_project(&repo, "other");
    let remote = start(&repo, &other, "remote", &["Remote prereq"]);
    let alpha = start(&repo, &repo.root, "alpha", &["First", "Second", "Third"]);
    let beta = start(&repo, &repo.root, "beta", &["Local dep"]);

    progress(&repo, &repo.root, &["depend", &alpha, "i2", "--on", "i1"]);
    progress(
        &repo,
        &repo.root,
        &["depend", &alpha, "i2", "--on", "beta:i1"],
    );
    progress(
        &repo,
        &repo.root,
        &["depend", &alpha, "i3", "--on", "other::remote:i1"],
    );

    for (item, target) in [("i1", "i1"), ("i1", "i2")] {
        let out = repo
            .arc(&repo.root)
            .args(["progress", "depend", &alpha, item, "--on", target])
            .output()
            .unwrap();
        assert!(
            !out.status.success(),
            "expected cycle refusal for {item} -> {target}"
        );
    }
    let cross_cycle = repo
        .arc(&repo.root)
        .args(["progress", "depend", &beta, "i1", "--on", "alpha:i2"])
        .output()
        .unwrap();
    assert!(!cross_cycle.status.success());

    let i2 = stage(&repo, &alpha, "i2");
    assert_eq!(i2["readiness"], "blocked");
    assert_eq!(i2["blocked_by"].as_array().unwrap().len(), 2);
    let i3 = stage(&repo, &alpha, "i3");
    assert_eq!(i3["readiness"], "blocked");
    assert_eq!(i3["blocked_by"][0]["project"], "other");
    assert_eq!(i3["blocked_by"][0]["item"], "i1");

    progress(
        &repo,
        &repo.root,
        &[
            "split", &alpha, "i1", "--into", "Part 1", "--into", "Part 2", "--reason", "split",
        ],
    );
    progress(&repo, &repo.root, &["done", &beta, "i1"]);
    let i2 = stage(&repo, &alpha, "i2");
    let blocker_items: Vec<&str> = i2["blocked_by"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["item"].as_str().unwrap())
        .collect();
    assert_eq!(blocker_items, vec!["i4", "i5"]);

    progress(&repo, &repo.root, &["done", &alpha, "i5"]);
    progress(
        &repo,
        &repo.root,
        &["drop", &alpha, "i4", "--reason", "not needed"],
    );
    let i2 = stage(&repo, &alpha, "i2");
    assert_eq!(i2["readiness"], "blocked");
    assert_eq!(i2["blocked_by"][0]["stage"], "dropped");
    assert_eq!(i2["blocked_by"][0]["reason"], "prerequisite dropped");

    progress(&repo, &repo.root, &["undepend", &alpha, "i2", "--on", "i1"]);
    assert_eq!(stage(&repo, &alpha, "i2")["readiness"], "ready");

    progress(&repo, &other, &["done", &remote, "i1"]);
    assert_eq!(stage(&repo, &alpha, "i3")["readiness"], "ready");
}

/// `arc watch <series> --until item-ready` and `--until wave-done` fire
/// deterministically when already reached and reactively via the workspace
/// feed when a blocking item completes.
#[test]
fn watch_series_item_ready_and_wave_done() {
    let repo = Repo::new();
    let file = stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "watch-waves",
        "--title",
        "Watch waves",
        "--gated-waves",
        "--wave",
        "w0",
        "--wave",
        "w1",
        "--item",
        "First",
        "--item",
        "Second",
        "--item-wave",
        "i1=w0",
        "--item-wave",
        "i2=w1",
    ]))
    .lines()
    .next()
    .unwrap()
    .to_string();

    let immediate = json_stdout(repo.arc(&repo.root).args([
        "watch",
        "watch-waves",
        "--until",
        "item-ready",
        "--wave",
        "w0",
        "--timeout",
        "5",
        "--json",
    ]));
    assert_eq!(immediate["schema"], "arc-watch/1");
    assert_eq!(immediate["event_type"], "watch-reached");
    assert_eq!(immediate["condition"], "item-ready");
    assert_eq!(immediate["items"], serde_json::json!(["i1"]));

    let (mut child, evaluated) = spawn_watch(
        &repo,
        &repo.root,
        &[
            "watch",
            "watch-waves",
            "--until",
            "wave-done",
            "--wave",
            "w0",
            "--timeout",
            "10",
            "--json",
        ],
    );
    await_watch_evaluation(&mut child, &evaluated);

    progress(&repo, &repo.root, &["done", &file, "i1"]);
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let reached: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(reached["condition"], "wave-done");
    assert_eq!(reached["wave"], "w0");
    assert_eq!(reached["file"], file);
}

#[test]
fn ready_excludes_unknown_links_split_cycles_refused_and_watch_wakes_on_claim_expiry() {
    let repo = Repo::new();

    // 1. A linked item whose change is missing/unknown is blocked, never ready.
    let file = start(&repo, &repo.root, "ready-guard", &["Linked ghost", "Free"]);
    let dir = journal_dir(&repo, &repo.root);
    let ghost_link = serde_json::json!({
        "schema": "journal-events/2",
        "ts": "2026-01-02T00:00:00Z",
        "topic": "ready-guard",
        "event": "item-linked",
        "file": file,
        "item": "i1",
        "change": "ghost-change-abcdef",
        "change_project": "vanished-ledger"
    });
    let mut events_text = fs::read_to_string(dir.join("events.jsonl")).unwrap();
    events_text.push_str(&format!("{ghost_link}\n"));
    fs::write(dir.join("events.jsonl"), events_text).unwrap();

    let ready_json: serde_json::Value = serde_json::from_str(&stdout(
        repo.arc(&repo.root)
            .args(["progress", &file, "--ready", "--json"]),
    ))
    .unwrap();
    let ready_ids: Vec<&str> = ready_json["series"][0]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_str().unwrap())
        .collect();
    assert_eq!(ready_ids, vec!["i2"]);
    let i1 = stage(&repo, &file, "i1");
    assert_eq!(i1["stage"], "unknown");
    assert_eq!(i1["readiness"], "blocked");
    assert_eq!(i1["blocked_by"][0]["kind"], "link");

    // 2. Splitting i2 into i3/i4 and adding i3 --on i2 is refused as a cycle.
    progress(
        &repo,
        &repo.root,
        &[
            "split",
            &file,
            "i2",
            "--into",
            "Part A",
            "--into",
            "Part B",
            "--reason",
            "two pieces",
        ],
    );
    repo.arc(&repo.root)
        .args(["progress", "depend", &file, "i3", "--on", "i2"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("cycle"));

    // 3. `watch --until item-ready` wakes when a live lane claim expires
    // without any feed traffic.
    let exp_file = start(&repo, &repo.root, "claim-expiry", &["Short lane"]);
    stdout(repo.arc(&repo.root).args([
        "journal",
        "lane",
        "open",
        "short-lane",
        "--item",
        &format!("{exp_file}:i1"),
        "--ttl",
        "2s",
        "--actor",
        "worker-a",
        "--harness",
        "claude",
    ]));
    assert_eq!(stage(&repo, &exp_file, "i1")["readiness"], "claimed");

    let (mut child, evaluated) = spawn_watch(
        &repo,
        &repo.root,
        &[
            "watch",
            "claim-expiry",
            "--until",
            "item-ready",
            "--timeout",
            "8",
            "--json",
        ],
    );
    await_watch_evaluation(&mut child, &evaluated);

    // Zero writes while waiting: expiry alone wakes the watch.
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let reached: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(reached["condition"], "item-ready");
    assert_eq!(reached["items"], serde_json::json!(["i1"]));
}

#[test]
fn transfer_and_defer_preserve_provenance_active_change_and_follow_prereqs() {
    let repo = Repo::new();

    // File a source todo so we verify `--from` preservation across transfer.
    let todo_body = repo.root.join("todo.md");
    std::fs::write(&todo_body, "Carry me over\n").unwrap();
    let todo = repo
        .arc(&repo.root)
        .args([
            "journal",
            "todo",
            "carry-me",
            "--title",
            "Carry me",
            "--body-file",
            todo_body.to_str().unwrap(),
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let todo = String::from_utf8(todo).unwrap();
    let todo = Path::new(
        todo.lines()
            .find_map(|line| line.strip_prefix("wrote: "))
            .unwrap_or_else(|| todo.lines().next().unwrap())
            .trim(),
    )
    .file_name()
    .unwrap()
    .to_str()
    .unwrap()
    .to_string();

    // Start two local series with shared waves `w0` and `w1`.
    let rc2 = progress(
        &repo,
        &repo.root,
        &[
            "start",
            "rc2",
            "--title",
            "RC2",
            "--wave",
            "w0=Baseline",
            "--wave",
            "w1=Cut",
            "--item",
            "Carry over",
            "--item",
            "Depends on carry",
            "--item",
            "Already done",
            "--from",
            &format!("i1={todo}"),
            "--item-wave",
            "i1=w0",
            "--item-wave",
            "i2=w1",
        ],
    );
    let rc2 = rc2.lines().next().unwrap().trim().to_string();
    let rc3 = progress(
        &repo,
        &repo.root,
        &[
            "start",
            "rc3",
            "--title",
            "RC3",
            "--wave",
            "w0=Baseline",
            "--wave",
            "w1=Cut",
        ],
    );
    let rc3 = rc3.lines().next().unwrap().trim().to_string();

    // Link an open change to rc2:i1, make rc2:i2 depend on rc2:i1, and finish rc2:i3.
    let change = begin_change_in(&repo, &repo.root, "carry-change");
    progress(&repo, &repo.root, &["link", &rc2, "i1", &change]);
    progress(&repo, &repo.root, &["depend", &rc2, "i2", "--on", "i1"]);
    progress(&repo, &repo.root, &["done", &rc2, "i3"]);

    // Completed items refuse transfer.
    repo.arc(&repo.root)
        .args([
            "progress",
            "transfer",
            &rc2,
            "i3",
            "--to",
            &rc3,
            "--reason",
            "cannot move done work",
        ])
        .assert()
        .failure();

    // Defer (alias for transfer) rc2:i1 -> rc3; preserves title, wave, source, and open change link.
    let out = progress(
        &repo,
        &repo.root,
        &[
            "defer",
            &rc2,
            "i1",
            "--to",
            &rc3,
            "--reason",
            "pushed to rc3 train",
        ],
    );
    assert!(out.contains(&format!("transferred i1 -> {rc3}:i1 (wave w0)")));

    let json = report(&repo, &repo.root, &[]);
    let src = series(&json, &rc2);
    let dst = series(&json, &rc3);

    // Source item is transferred, leaves active count, records since_start.transferred != dropped.
    let src_i1 = &src["items"][0];
    assert_eq!(src_i1["stage"], "transferred");
    assert_eq!(src_i1["readiness"], "inactive");
    assert_eq!(src_i1["transferred_to"]["series"], rc3);
    assert_eq!(src_i1["transferred_to"]["item"], "i1");
    assert_eq!(src["counts"]["items"], 2);
    assert_eq!(src["counts"]["since_start"]["transferred"], 1);
    assert_eq!(src["counts"]["since_start"]["dropped"], 0);

    // Destination item inherited title, wave, source, change link, and transferred_from.
    let dst_i1 = &dst["items"][0];
    assert_eq!(dst_i1["title"], "Carry over");
    assert_eq!(dst_i1["wave"], "w0");
    assert_eq!(dst_i1["change"], change);
    assert_eq!(dst_i1["stage"], "opened");
    assert_eq!(dst_i1["source"]["file"], todo);
    assert_eq!(dst_i1["transferred_from"]["series"], rc2);
    assert_eq!(dst_i1["transferred_from"]["item"], "i1");

    // Reopening a transferred item is refused.
    repo.arc(&repo.root)
        .args(["progress", "reopen", &rc2, "i1"])
        .assert()
        .failure();

    // rc2:i2 depended on rc2:i1; prerequisite resolution follows transferred_to -> rc3:i1!
    let src_i2 = &src["items"][1];
    assert_eq!(src_i2["readiness"], "blocked");
    assert_eq!(src_i2["blocked_by"][0]["series"], rc3);
    assert_eq!(src_i2["blocked_by"][0]["item"], "i1");
    assert_eq!(src_i2["blocked_by"][0]["stage"], "opened");

    // Once rc3:i1 completes, rc2:i2 becomes ready.
    progress(&repo, &repo.root, &["unlink", &rc3, "i1"]);
    progress(&repo, &repo.root, &["done", &rc3, "i1"]);
    let after = report(&repo, &repo.root, &[&rc2]);
    let after_src = series(&after, &rc2);
    assert_eq!(after_src["items"][1]["readiness"], "ready");

    // Plain output shows transferred provenance and transferred count.
    let plain = progress(&repo, &repo.root, &[&rc2, "--plain"]);
    assert!(plain.contains(&format!("-> {rc3}:i1")));
    assert!(plain.contains("1 transferred"));

    // Journal doctor accepts all emitted events cleanly.
    repo.arc(&repo.root)
        .args(["journal", "doctor"])
        .assert()
        .success();
}

#[test]
fn cross_project_transfer_preserves_provenance_and_follows_prereqs() {
    let repo = Repo::new();
    let other = sibling_project(&repo, "other");
    let local = start(&repo, &repo.root, "local-train", &["Move across", "Waiter"]);
    let remote = start(&repo, &other, "remote-train", &["Existing remote"]);

    let local_change = begin_change_in(&repo, &repo.root, "local-in-flight");
    progress(&repo, &repo.root, &["link", &local, "i1", &local_change]);
    progress(&repo, &repo.root, &["depend", &local, "i2", "--on", "i1"]);

    // Transfer local:i1 -> other::remote-train.
    let out = progress(
        &repo,
        &repo.root,
        &[
            "transfer",
            &local,
            "i1",
            "--to",
            &format!("other::{remote}"),
            "--reason",
            "owned by sibling repo",
        ],
    );
    assert!(out.contains(&format!("other::{remote}:i2")));

    // Source series tracks transferred_to with foreign slug and follows prereq across projects.
    let local_json = report(&repo, &repo.root, &[&local]);
    let local_s = series(&local_json, &local);
    assert_eq!(local_s["items"][0]["stage"], "transferred");
    assert!(local_s["items"][0]["transferred_to"]["project"].is_string());
    assert_eq!(local_s["items"][0]["transferred_to"]["series"], remote);
    assert_eq!(local_s["items"][0]["transferred_to"]["item"], "i2");
    assert_eq!(local_s["items"][1]["readiness"], "blocked");
    assert_eq!(local_s["items"][1]["blocked_by"][0]["series"], remote);
    assert_eq!(local_s["items"][1]["blocked_by"][0]["item"], "i2");

    // Destination series in `other` carries transferred_from and re-scoped change link.
    let remote_json = report(&repo, &other, &[&remote]);
    let remote_s = series(&remote_json, &remote);
    let moved = &remote_s["items"][1];
    assert_eq!(moved["id"], "i2");
    assert_eq!(moved["title"], "Move across");
    assert_eq!(moved["change"], local_change);
    assert!(moved["project_slug"].is_string());
    assert_eq!(moved["stage"], "opened");
    assert_eq!(moved["transferred_from"]["series"], local);
    assert_eq!(moved["transferred_from"]["item"], "i1");

    // Completing the moved item in `other` unblocks local:i2.
    progress(&repo, &other, &["unlink", &remote, "i2"]);
    progress(&repo, &other, &["done", &remote, "i2"]);
    let unblocked = report(&repo, &repo.root, &[&local]);
    assert_eq!(series(&unblocked, &local)["items"][1]["readiness"], "ready");
}

#[test]
fn transitive_foreign_transfer_reads_identically_single_or_all_and_retry_is_idempotent() {
    let repo = Repo::new();
    let other = sibling_project(&repo, "other-xfer");

    // Register both repos by starting series in each.
    let series_a = start(&repo, &repo.root, "series-a", &["Depends on B"]);
    let series_b = start(&repo, &repo.root, "series-b", &["Will move to C"]);
    let series_c = start(&repo, &other, "series-c", &["Existing C"]);

    // A:i1 depends on local B:i1 (no direct foreign references on A!).
    progress(
        &repo,
        &repo.root,
        &["depend", &series_a, "i1", "--on", &format!("{series_b}:i1")],
    );

    // Transfer B:i1 to foreign C and mark C:i2 done.
    progress(
        &repo,
        &repo.root,
        &[
            "transfer",
            &series_b,
            "i1",
            "--to",
            &format!("other-xfer::{series_c}"),
            "--reason",
            "owned by other-xfer",
        ],
    );
    progress(&repo, &other, &["done", &series_c, "i2"]);

    // Exact-head check: `progress series-a --json` and `progress --json` must
    // both resolve A -> local B -> foreign C and report A:i1 as ready!
    let single = report(&repo, &repo.root, &[&series_a]);
    let all = report(&repo, &repo.root, &[]);
    assert_eq!(series(&single, &series_a)["items"][0]["readiness"], "ready");
    assert_eq!(series(&all, &series_a)["items"][0]["readiness"], "ready");
    assert_eq!(
        series(&single, &series_a)["items"][0],
        series(&all, &series_a)["items"][0]
    );

    // 1. A legacy destination item carrying matching `transferred_from` without
    // a durable `transfer_key` is refused before retiring the source.
    let legacy_src = start(&repo, &repo.root, "legacy-retry", &["Legacy item"]);
    let here_slug = journal_dir(&repo, &repo.root)
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let other_dir = journal_dir(&repo, &other);
    let legacy_add = serde_json::json!({
        "schema": "journal-events/2",
        "ts": "2026-01-03T00:00:00Z",
        "topic": "series-c",
        "event": "item-added",
        "file": series_c,
        "item": "i3",
        "title": "Unverified legacy",
        "transferred_from": {
            "project": here_slug,
            "series": legacy_src,
            "item": "i1"
        }
    });
    let mut other_events = fs::read_to_string(other_dir.join("events.jsonl")).unwrap();
    other_events.push_str(&format!("{legacy_add}\n"));
    fs::write(other_dir.join("events.jsonl"), other_events).unwrap();

    repo.arc(&repo.root)
        .args([
            "progress",
            "transfer",
            &legacy_src,
            "i1",
            "--to",
            &format!("other-xfer::{series_c}"),
            "--reason",
            "should refuse unverified legacy match",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("transfer_key"));
    assert_eq!(
        series(&report(&repo, &repo.root, &[&legacy_src]), &legacy_src)["items"][0]["stage"],
        "open"
    );

    // 2. Real interrupted cross-project transfer (destination carries matching
    // durable `transfer_key`, source missed its trailing `item-transferred`)
    // recovers idempotently reusing the exact destination item ID.
    let src_s = start(&repo, &repo.root, "src-retry", &["Retry me"]);
    let first_out = progress(
        &repo,
        &repo.root,
        &[
            "transfer",
            &src_s,
            "i1",
            "--to",
            &format!("other-xfer::{series_c}"),
            "--reason",
            "initial transfer",
        ],
    );
    assert!(first_out.contains("i4"), "got: {first_out}");

    // Strip the final `item-transferred` line from the source journal to
    // simulate an interruption between destination commit and source commit.
    let here_dir = journal_dir(&repo, &repo.root);
    let src_events_path = here_dir.join("events.jsonl");
    let mut src_lines: Vec<String> = fs::read_to_string(&src_events_path)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    let dropped = src_lines.pop().unwrap();
    assert!(dropped.contains("item-transferred"), "{dropped}");
    fs::write(&src_events_path, format!("{}\n", src_lines.join("\n"))).unwrap();

    let retry_out = progress(
        &repo,
        &repo.root,
        &[
            "transfer",
            &src_s,
            "i1",
            "--to",
            &format!("other-xfer::{series_c}"),
            "--reason",
            "complete interrupted transfer",
        ],
    );
    assert!(retry_out.contains("i4"), "got: {retry_out}");
    let after_c = report(&repo, &other, &[&series_c]);
    assert_eq!(
        series(&after_c, &series_c)["items"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    let after_src = report(&repo, &repo.root, &[&src_s]);
    assert_eq!(
        series(&after_src, &src_s)["items"][0]["stage"],
        "transferred"
    );
    assert_eq!(
        series(&after_src, &src_s)["items"][0]["transferred_to"]["item"],
        "i4"
    );

    // 3. Relocating the source journal directory between half-transfer and
    // retry preserves the persisted `item-transfer-pending` key so the retry
    // reuses the committed destination item instead of duplicating it, while
    // retargeting to a second series is refused.
    let relocated_src = start(&repo, &repo.root, "relocated-retry", &["Move me"]);
    let alt_dest = start(&repo, &other, "alt-dest", &["Alt"]);
    let reloc_first = progress(
        &repo,
        &repo.root,
        &[
            "transfer",
            &relocated_src,
            "i1",
            "--to",
            &format!("other-xfer::{series_c}"),
            "--reason",
            "initial before move",
        ],
    );
    assert!(reloc_first.contains("i5"), "got: {reloc_first}");

    // Simulate interruption before the trailing `item-transferred` record.
    let mut lines: Vec<String> = fs::read_to_string(&src_events_path)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    let dropped_reloc = lines.pop().unwrap();
    assert!(
        dropped_reloc.contains("item-transferred"),
        "{dropped_reloc}"
    );
    fs::write(&src_events_path, format!("{}\n", lines.join("\n"))).unwrap();

    // Relocate the source journal to a new parent directory keeping the same slug.
    let new_parent = repo.home.join("relocated-journals");
    fs::create_dir_all(&new_parent).unwrap();
    let moved_dir = new_parent.join(&here_slug);
    fs::rename(&here_dir, &moved_dir).unwrap();
    let cfg_dir = repo.home.join(".local/ai/arc");
    fs::create_dir_all(&cfg_dir).unwrap();
    fs::write(
        cfg_dir.join("config.toml"),
        format!(
            "[journals.dirs]\n\"{}\" = \"{}\"\n",
            repo.root.display(),
            moved_dir.display()
        ),
    )
    .unwrap();

    // Retargeting to a different destination series while i5 is already committed
    // under the pending transfer key must refuse rather than duplicate.
    repo.arc(&repo.root)
        .args([
            "progress",
            "transfer",
            &relocated_src,
            "i1",
            "--to",
            &format!("other-xfer::{alt_dest}"),
            "--reason",
            "try switching target mid-transfer",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("pending cross-project transfer"));

    // Retargeting to a local same-journal series must also refuse rather than
    // duplicating i5 locally.
    let local_retarget = start(&repo, &repo.root, "local-retarget", &["Local"]);
    repo.arc(&repo.root)
        .args([
            "progress",
            "transfer",
            &relocated_src,
            "i1",
            "--to",
            &local_retarget,
            "--reason",
            "try switching to local mid-transfer",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("pending cross-project transfer"));
    assert_eq!(
        series(
            &report(&repo, &repo.root, &[&local_retarget]),
            &local_retarget
        )["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // Retargeting to a third project must stay refused even when the original
    // destination journal's events.jsonl is moved aside, made unreadable, or
    // its slug is rebound to an unrelated journal directory.
    let third = sibling_project(&repo, "third-xfer");
    let third_dest = start(&repo, &third, "third-dest", &["Third"]);
    let other_events_path = other_dir.join("events.jsonl");
    let moved_aside_events = other_dir.join("events.jsonl.aside");
    fs::rename(&other_events_path, &moved_aside_events).unwrap();
    let retarget_aside = repo
        .arc(&repo.root)
        .args([
            "progress",
            "transfer",
            &relocated_src,
            "i1",
            "--to",
            &format!("third-xfer::{third_dest}"),
            "--reason",
            "retarget while dest events moved aside",
        ])
        .output()
        .unwrap();
    fs::rename(&moved_aside_events, &other_events_path).unwrap();
    assert!(
        !retarget_aside.status.success(),
        "retarget succeeded when original dest events.jsonl was moved aside"
    );
    assert!(
        String::from_utf8_lossy(&retarget_aside.stderr).contains("pending cross-project transfer"),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&retarget_aside.stderr)
    );

    // Rebind `other-xfer`'s exact slug to an unrelated journal carrying an
    // independent series with the exact same filename as `series_c` (moving the
    // original journal directory out of `journals/` so the slug resolves
    // unambiguously to the decoy). Retrying `--to other-xfer::<series_c>` must
    // refuse rather than duplicating the pending transfer key into the decoy.
    let other_slug = other_dir.file_name().unwrap().to_str().unwrap().to_string();
    let decoy_dir = repo.home.join("decoy-journals").join(&other_slug);
    fs::create_dir_all(&decoy_dir).unwrap();
    fs::write(decoy_dir.join(&series_c), "# Decoy series\n").unwrap();
    let decoy_note = serde_json::json!({
        "schema": "journal-events/2",
        "ts": "2026-01-03T00:00:00.999999999Z",
        "topic": "series-c",
        "event": "note",
        "file": series_c,
        "title": "Decoy series"
    });
    let decoy_item = serde_json::json!({
        "schema": "journal-events/2",
        "ts": "2026-01-03T00:00:00.999999999Z",
        "topic": "series-c",
        "event": "item-added",
        "file": series_c,
        "item": "i1",
        "title": "Decoy item"
    });
    fs::write(
        decoy_dir.join("events.jsonl"),
        format!("{decoy_note}\n{decoy_item}\n"),
    )
    .unwrap();
    let other_dir_aside = repo.home.join("other-journal-aside");
    fs::rename(&other_dir, &other_dir_aside).unwrap();
    let config_path = cfg_dir.join("config.toml");
    let saved_config = fs::read_to_string(&config_path).unwrap();
    fs::write(
        &config_path,
        format!(
            "[journals.dirs]\n\"{}\" = \"{}\"\n\"{}\" = \"{}\"\n",
            repo.root.display(),
            moved_dir.display(),
            other.display(),
            decoy_dir.display(),
        ),
    )
    .unwrap();
    let retarget_rebound = repo
        .arc(&repo.root)
        .args([
            "progress",
            "transfer",
            &relocated_src,
            "i1",
            "--to",
            &format!("third-xfer::{third_dest}"),
            "--reason",
            "retarget while dest slug rebound",
        ])
        .output()
        .unwrap();
    let retry_rebound_same_name = repo
        .arc(&repo.root)
        .args([
            "progress",
            "transfer",
            &relocated_src,
            "i1",
            "--to",
            &format!("other-xfer::{series_c}"),
            "--reason",
            "retry same slug+file after slug rebinding",
        ])
        .output()
        .unwrap();
    fs::write(&config_path, &saved_config).unwrap();
    fs::rename(&other_dir_aside, &other_dir).unwrap();
    assert!(
        !retarget_rebound.status.success(),
        "retarget succeeded when original dest slug was rebound to an unrelated journal"
    );
    assert!(
        String::from_utf8_lossy(&retarget_rebound.stderr)
            .contains("pending cross-project transfer"),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&retarget_rebound.stderr)
    );
    assert!(
        !retry_rebound_same_name.status.success(),
        "retry succeeded against rebound journal with identical series filename"
    );
    assert!(
        String::from_utf8_lossy(&retry_rebound_same_name.stderr)
            .contains("does not match the resolved destination journal/series"),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&retry_rebound_same_name.stderr)
    );
    assert_eq!(
        fs::read_to_string(decoy_dir.join("events.jsonl"))
            .unwrap()
            .lines()
            .count(),
        2,
        "decoy journal must remain untouched"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let saved_mode = fs::metadata(&other_events_path)
            .unwrap()
            .permissions()
            .mode();
        fs::set_permissions(&other_events_path, fs::Permissions::from_mode(0o000)).unwrap();
        let retarget_third = repo
            .arc(&repo.root)
            .args([
                "progress",
                "transfer",
                &relocated_src,
                "i1",
                "--to",
                &format!("third-xfer::{third_dest}"),
                "--reason",
                "retarget while dest unreadable",
            ])
            .output()
            .unwrap();
        let retarget_local = repo
            .arc(&repo.root)
            .args([
                "progress",
                "transfer",
                &relocated_src,
                "i1",
                "--to",
                &local_retarget,
                "--reason",
                "local retarget while dest unreadable",
            ])
            .output()
            .unwrap();
        fs::set_permissions(&other_events_path, fs::Permissions::from_mode(saved_mode)).unwrap();
        assert!(
            !retarget_third.status.success(),
            "retarget to third project succeeded while dest journal was unreadable"
        );
        assert!(
            !retarget_local.status.success(),
            "local retarget succeeded while dest journal was unreadable"
        );
        assert_eq!(
            series(&report(&repo, &third, &[&third_dest]), &third_dest)["items"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }

    // Retrying the original destination after relocating the source journal
    // reuses i5 without creating i6 and retires the source against i5.
    let reloc_retry = progress(
        &repo,
        &repo.root,
        &[
            "transfer",
            &relocated_src,
            "i1",
            "--to",
            &format!("other-xfer::{series_c}"),
            "--reason",
            "complete after relocation",
        ],
    );
    assert!(reloc_retry.contains("i5"), "got: {reloc_retry}");
    let after_reloc_dest = report(&repo, &other, &[&series_c]);
    assert_eq!(
        series(&after_reloc_dest, &series_c)["items"]
            .as_array()
            .unwrap()
            .len(),
        5
    );
    let after_reloc_src = report(&repo, &repo.root, &[&relocated_src]);
    assert_eq!(
        series(&after_reloc_src, &relocated_src)["items"][0]["stage"],
        "transferred"
    );
    assert_eq!(
        series(&after_reloc_src, &relocated_src)["items"][0]["transferred_to"]["item"],
        "i5"
    );

    // Journal doctor accepts `item-transfer-pending` + `item-transferred` cleanly.
    repo.arc(&repo.root)
        .args(["journal", "doctor"])
        .assert()
        .success();
}

/// Claim: `arc begin` accepts repeatable `--item` across one or more series,
/// refuses duplicate targets before writing anything, auto-promotes when all
/// items share one open actionable `--from` source, refuses ambiguous distinct
/// open actionable sources naming them until `--from-journal` is explicit, and
/// refuses an explicit `--from-journal` disagreeing with every item's source.
#[test]
fn begin_repeatable_item_and_from_journal_disambiguation() {
    let repo = Repo::new();
    let (_, todo_a) = journal_artifact(&repo, "todo-a", "todo", "# Todo A\n\nFirst task.\n");
    let (_, todo_b) = journal_artifact(&repo, "todo-b", "todo", "# Todo B\n\nSecond task.\n");
    let (_, todo_c) = journal_artifact(&repo, "todo-c", "todo", "# Todo C\n\nUnrelated.\n");

    let s1 = progress(
        &repo,
        &repo.root,
        &[
            "start",
            "alpha",
            "--title",
            "Alpha",
            "--item",
            "First slice",
            "--item",
            "Second slice",
            "--from",
            &format!("i1={todo_a}"),
            "--from",
            &format!("i2={todo_b}"),
        ],
    )
    .lines()
    .next()
    .unwrap()
    .to_string();
    let s2 = progress(
        &repo,
        &repo.root,
        &[
            "start",
            "beta",
            "--title",
            "Beta",
            "--item",
            "Shared slice",
            "--from",
            &format!("i1={todo_a}"),
        ],
    )
    .lines()
    .next()
    .unwrap()
    .to_string();

    // Duplicate --item targets (literal or alias by topic + filename) refuse with no change opened.
    for dup in [
        vec!["--item", "alpha:i1", "--item", "alpha:i1"],
        vec!["--item", "alpha:i1", "--item", &format!("{s1}:i1")],
    ] {
        repo.arc(&repo.root)
            .args(["begin", "dup-attempt", "--no-worktree"])
            .args(&dup)
            .assert()
            .failure()
            .stderr(predicates::str::contains("duplicate --item"));
    }

    // Distinct open actionable --from sources without --from-journal refuse naming both.
    repo.arc(&repo.root)
        .args([
            "begin",
            "ambiguous",
            "--no-worktree",
            "--item",
            "alpha:i1",
            "--item",
            "alpha:i2",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains(&todo_a))
        .stderr(predicates::str::contains(&todo_b))
        .stderr(predicates::str::contains("--from-journal"));

    // Explicit --from-journal disagreeing with all items' sources refuses.
    repo.arc(&repo.root)
        .args([
            "begin",
            "wrong-source",
            "--no-worktree",
            "--item",
            "alpha:i1",
            "--item",
            "alpha:i2",
            "--from-journal",
            &todo_c,
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("--from-journal"));

    // Matching open actionable --from sources across two series auto-promote seamlessly.
    let auto_out = stdout(repo.arc(&repo.root).args([
        "begin",
        "shared-work",
        "--item",
        "alpha:i1",
        "--item",
        "beta:i1",
    ]));
    assert!(auto_out.contains(&todo_a), "{auto_out}");
    let shared_id = opened_change_id(&auto_out);

    let rep = report(&repo, &repo.root, &[]);
    assert_eq!(series(&rep, &s1)["items"][0]["change"], shared_id);
    assert_eq!(series(&rep, &s1)["items"][0]["stage"], "opened");
    assert_eq!(series(&rep, &s2)["items"][0]["change"], shared_id);
    assert_eq!(series(&rep, &s2)["items"][0]["stage"], "opened");

    // Passing explicit --from-journal resolves two distinct sources cleanly.
    let s3 = progress(
        &repo,
        &repo.root,
        &[
            "start",
            "gamma",
            "--title",
            "Gamma",
            "--item",
            "Item from B",
            "--item",
            "Item from C",
            "--from",
            &format!("i1={todo_b}"),
            "--from",
            &format!("i2={todo_c}"),
        ],
    )
    .lines()
    .next()
    .unwrap()
    .to_string();
    let chosen_out = stdout(repo.arc(&repo.root).args([
        "begin",
        "chosen-source",
        "--item",
        "gamma:i1",
        "--item",
        "gamma:i2",
        "--from-journal",
        &todo_b,
    ]));
    let chosen_id = opened_change_id(&chosen_out);
    let rep_gamma = report(&repo, &repo.root, &[&s3]);
    assert_eq!(series(&rep_gamma, &s3)["items"][0]["change"], chosen_id);
    assert_eq!(series(&rep_gamma, &s3)["items"][1]["change"], chosen_id);
}

/// Claim: `arc progress link` supports repeatable `--item` flags atomically,
/// refuses comma-separated item lists and invalid items without writing any
/// `item-linked` event, and derives stages cleanly across multiple series
/// linked to one change.
#[test]
fn progress_link_repeatable_item_is_atomic_and_rejects_commas() {
    let repo = Repo::new();
    let s1 = start(&repo, &repo.root, "first", &["One", "Two", "Three"]);
    let s2 = start(&repo, &repo.root, "second", &["Cross-series"]);
    let change_id = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "multi-link",
        "--no-worktree",
    ])));

    // Comma-separated lists refuse without writing.
    repo.arc(&repo.root)
        .args(["progress", "link", &s1, "i1", "--item", "i2,i3", &change_id])
        .assert()
        .failure()
        .stderr(predicates::str::contains("comma-separated"));
    repo.arc(&repo.root)
        .args(["progress", "link", &s1, "i1,i2", &change_id])
        .assert()
        .failure()
        .stderr(predicates::str::contains("comma-separated"));

    // Invalid second item refuses atomically: i1 stays unlinked.
    repo.arc(&repo.root)
        .args(["progress", "link", &s1, "i1", "--item", "i99", &change_id])
        .assert()
        .failure();
    let before = report(&repo, &repo.root, &[&s1]);
    assert!(series(&before, &s1)["items"][0].get("change").is_none());

    // Repeatable --item links all three items in s1, plus s2:i1 to the same change.
    let out = progress(
        &repo,
        &repo.root,
        &[
            "link", &s1, "i1", "--item", "i2", "--item", "i3", &change_id,
        ],
    );
    assert!(out.contains("linked i1"), "{out}");
    assert!(out.contains("linked i2"), "{out}");
    assert!(out.contains("linked i3"), "{out}");
    progress(&repo, &repo.root, &["link", &s2, "i1", &change_id]);

    // Advancing the change updates every linked item across both series.
    repo.commit(&repo.root, "work.txt", "done\n", "feat: shared change");
    stdout(repo.arc(&repo.root).args(["snapshot", &change_id]));
    stdout(
        repo.arc(&repo.root)
            .args(["review", &change_id, "--verdict", "approved"]),
    );
    let mid = report(&repo, &repo.root, &[]);
    for idx in 0..3 {
        assert_eq!(series(&mid, &s1)["items"][idx]["stage"], "reviewed");
        assert_eq!(series(&mid, &s1)["items"][idx]["verdict"], "approved");
    }
    assert_eq!(series(&mid, &s2)["items"][0]["stage"], "reviewed");

    stdout(repo.arc(&repo.root).args(["integrate", &change_id]));
    let landed = report(&repo, &repo.root, &[]);
    for idx in 0..3 {
        assert_eq!(series(&landed, &s1)["items"][idx]["stage"], "integrated");
    }
    assert_eq!(series(&landed, &s2)["items"][0]["stage"], "integrated");
}

/// Claim: series and per-item proof modes (`start --proof`, `add --proof`,
/// `progress proof`) replay cleanly, pass `journal doctor`, and project
/// `proof`, `proof_required`, `proved`, and `proved_by` across JSON, `--plain`,
/// and terminal views after integration.
#[test]
fn progress_proof_mode_and_proved_projection() {
    let repo = Repo::new();
    let req = progress(
        &repo,
        &repo.root,
        &[
            "start",
            "proofs",
            "--title",
            "Proof Series",
            "--proof",
            "required",
            "--item",
            "Proved item",
        ],
    )
    .lines()
    .next()
    .unwrap()
    .to_string();
    // Per-item opt-out override on a proof-required series.
    progress(
        &repo,
        &repo.root,
        &["add", &req, "Exempt item", "--proof", "none"],
    );
    // Plain series with one item opted in via `progress proof`.
    let plain_series = start(&repo, &repo.root, "plain-work", &["Opted in"]);
    progress(
        &repo,
        &repo.root,
        &["proof", &plain_series, "required", "--item", "i1"],
    );
    progress(&repo, &repo.root, &["proof", &plain_series, "required"]);
    progress(&repo, &repo.root, &["proof", &plain_series, "none"]);

    let events = stdout(repo.arc(&repo.root).args(["journal", "events"]));
    assert!(events.contains("\"event\":\"item-proof\""), "{events}");
    assert!(events.contains("\"event\":\"series-proof\""), "{events}");
    let catchup = stdout(repo.arc(&repo.root).args(["catchup", "--journal"]));
    assert!(catchup.contains("set proof mode of item i1"), "{catchup}");
    assert!(catchup.contains("set series proof mode"), "{catchup}");
    repo.arc(&repo.root)
        .args(["journal", "doctor"])
        .assert()
        .success();

    let before_json = report(&repo, &repo.root, &[]);
    let req_s = series(&before_json, &req);
    assert_eq!(req_s["proof"], "required");
    assert_eq!(req_s["items"][0]["proof_required"], true);
    assert!(req_s["items"][1].get("proof_required").is_none());
    let plain_s = series(&before_json, &plain_series);
    assert!(plain_s.get("proof").is_none());
    assert_eq!(plain_s["items"][0]["proof_required"], true);

    // Open change linked to proofs:i1, bind two probes, discharge both, integrate.
    let change_id = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "prove-it",
        "--no-worktree",
        "--item",
        "proofs:i1",
    ])));
    stdout(
        repo.arc(&repo.root)
            .args([
                "brief",
                &change_id,
                "--body-file",
                "-",
                "--probe",
                "p1=test -f a.txt",
                "--probe",
                "p2=test -f b.txt",
                "--for",
                "p1=proofs:i1",
                "--for",
                "p2=proofs:i1",
            ])
            .write_stdin("Proof brief\n"),
    );
    for probe in ["p1", "p2"] {
        repo.arc(&repo.root)
            .args([
                "verify",
                &change_id,
                "--probe",
                probe,
                "--probe-phase",
                "baseline",
            ])
            .assert()
            .success();
    }
    repo.commit(&repo.root, "a.txt", "a\n", "feat: add a");
    repo.commit(&repo.root, "b.txt", "b\n", "feat: add b");
    stdout(repo.arc(&repo.root).args(["snapshot", &change_id]));
    for probe in ["p1", "p2"] {
        repo.arc(&repo.root)
            .args(["verify", &change_id, "--probe", probe])
            .assert()
            .success();
    }
    stdout(
        repo.arc(&repo.root)
            .args(["review", &change_id, "--verdict", "approved"]),
    );
    stdout(repo.arc(&repo.root).args(["integrate", &change_id]));

    let after_json = report(&repo, &repo.root, &[&req]);
    let item = &series(&after_json, &req)["items"][0];
    assert_eq!(item["stage"], "integrated");
    assert_eq!(item["proof_required"], true);
    assert_eq!(item["proved"], true);
    assert_eq!(item["proved_by"], serde_json::json!(["p1", "p2"]));

    let term = progress(&repo, &repo.root, &[&req]);
    assert!(term.contains("Proof Series [proof: required]"), "{term}");
    assert!(term.contains("proved by p1, p2"), "{term}");
    assert!(term.contains("[proof: none]"), "{term}");

    let plain_out = progress(&repo, &repo.root, &[&req, "--plain"]);
    assert!(plain_out.contains("[proof: required]"), "{plain_out}");
    assert!(plain_out.contains("proved by p1, p2"), "{plain_out}");
    assert!(plain_out.contains("[proof: none]"), "{plain_out}");
}

#[test]
fn progress_link_supports_cross_series_items_and_positional_proof_override() {
    let repo = Repo::new();
    let first = start(&repo, &repo.root, "first", &["Alpha", "Beta"]);
    let second = start(&repo, &repo.root, "second", &["Gamma"]);

    // Positional item override on `progress proof` works alongside `--item`, and combining both fails.
    let out = progress(&repo, &repo.root, &["proof", "first", "i1", "required"]);
    assert!(out.contains("proof i1: required"), "{out}");
    let after_on = report(&repo, &repo.root, &[&first]);
    assert_eq!(
        series(&after_on, &first)["items"][0]["proof_required"],
        true
    );
    assert!(series(&after_on, &first)["items"][1]
        .get("proof_required")
        .is_none());

    repo.arc(&repo.root)
        .args([
            "progress", "proof", "first", "i1", "required", "--item", "i2",
        ])
        .assert()
        .failure();

    let out_off = progress(&repo, &repo.root, &["proof", "first", "i1", "none"]);
    assert!(out_off.contains("proof i1: none"), "{out_off}");

    // Cross-series `progress link` atomically links items across multiple series and refuses canonical duplicates.
    let change_id = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "multi-link",
        "--no-worktree",
    ])));
    repo.arc(&repo.root)
        .args([
            "progress",
            "link",
            "first",
            "i1",
            &change_id,
            "--item",
            &format!("{first}:i1"),
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("duplicate item"));

    let linked = progress(
        &repo,
        &repo.root,
        &[
            "link",
            "first",
            "i1",
            &change_id,
            "--item",
            "i2",
            "--item",
            "second:i1",
        ],
    );
    assert!(linked.contains("linked i1 to"), "{linked}");
    assert!(linked.contains("linked i2 to"), "{linked}");
    assert!(linked.contains("linked second:i1 to"), "{linked}");

    let after_link = report(&repo, &repo.root, &[]);
    assert_eq!(series(&after_link, &first)["items"][0]["change"], change_id);
    assert_eq!(series(&after_link, &first)["items"][1]["change"], change_id);
    assert_eq!(
        series(&after_link, &second)["items"][0]["change"],
        change_id
    );
}

#[test]
fn begin_item_fails_non_zero_with_recovery_guidance_when_link_batch_cannot_write() {
    let repo = Repo::new();
    let first = stdout(repo.arc(&repo.root).args([
        "progress", "start", "first", "--title", "First", "--proof", "required", "--item", "One",
    ]))
    .lines()
    .next()
    .unwrap()
    .to_string();
    let second = stdout(repo.arc(&repo.root).args([
        "progress", "start", "second", "--title", "Second", "--proof", "required", "--item", "Two",
    ]))
    .lines()
    .next()
    .unwrap()
    .to_string();

    // Control: normal cross-series batch succeeds.
    let ok_id = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "batch-ok",
        "--no-worktree",
        "--item",
        "first:i1",
        "--item",
        "second:i1",
    ])));
    let ok_report = report(&repo, &repo.root, &[]);
    assert_eq!(series(&ok_report, &first)["items"][0]["change"], ok_id);
    assert_eq!(series(&ok_report, &second)["items"][0]["change"], ok_id);
    git(&repo.root, &["checkout", "master"]);

    // Prepare two fresh unlinked items and fault-inject `<jdir>/exchange` as read-only
    // (0555) so preflight recovery sees no pending file, the change opens, and `write_events`
    // fails when staging the atomic `item-linked` batch.
    use std::os::unix::fs::PermissionsExt;
    progress(&repo, &repo.root, &["add", "first", "Three"]);
    progress(&repo, &repo.root, &["add", "second", "Four"]);
    let jdir = journal_dir(&repo, &repo.root);
    let events_before = fs::read(jdir.join("events.jsonl")).unwrap();
    let exchange = jdir.join("exchange");
    fs::create_dir_all(&exchange).unwrap();
    fs::set_permissions(&exchange, fs::Permissions::from_mode(0o555)).unwrap();

    let output = repo
        .arc(&repo.root)
        .args([
            "begin",
            "batch-fail",
            "--no-worktree",
            "--item",
            "first:i2",
            "--item",
            "second:i2",
        ])
        .output()
        .unwrap();
    // Restore permissions immediately so tempdir cleanup succeeds.
    fs::set_permissions(&exchange, fs::Permissions::from_mode(0o755)).unwrap();

    assert!(
        !output.status.success(),
        "expected `begin --item` to fail when linking fails; stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("opened change"), "{stderr}");
    assert!(stderr.contains("arc progress link"), "{stderr}");
    assert!(stderr.contains("--abandoned"), "{stderr}");
    // Journal event log remained byte-identical (neither item attached).
    assert_eq!(fs::read(jdir.join("events.jsonl")).unwrap(), events_before);

    // Execute BOTH printed recovery commands verbatim to prove each works as printed.
    let backtick_cmds: Vec<&str> = stderr.split('`').skip(1).step_by(2).collect();
    assert_eq!(
        backtick_cmds.len(),
        2,
        "expected two recovery commands in stderr:\n{stderr}"
    );
    let link_args: Vec<&str> = backtick_cmds[0]
        .strip_prefix("arc ")
        .expect("link recovery starts with `arc `")
        .split_whitespace()
        .collect();
    repo.arc(&repo.root).args(&link_args).assert().success();
    let after_link = report(&repo, &repo.root, &[]);
    let failed_change_id = backtick_cmds[1]
        .strip_prefix("arc close ")
        .and_then(|rest| rest.strip_suffix(" --abandoned"))
        .expect("close recovery has `arc close <id> --abandoned`");
    assert_eq!(
        series(&after_link, &first)["items"][1]["change"],
        failed_change_id
    );
    assert_eq!(
        series(&after_link, &second)["items"][1]["change"],
        failed_change_id
    );

    let close_args: Vec<&str> = backtick_cmds[1]
        .strip_prefix("arc ")
        .expect("close recovery starts with `arc `")
        .split_whitespace()
        .collect();
    repo.arc(&repo.root).args(&close_args).assert().success();
    let st_closed = json_stdout(repo.arc(&repo.root).args(["status", failed_change_id]));
    assert_eq!(st_closed["state"], "closed");
}

#[test]
fn progress_invalidates_integrated_probe_proof_when_live_policy_tightens_timeout_or_budget() {
    let repo = Repo::new();
    let req = stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "live-bounds",
        "--title",
        "Live Bounds",
        "--proof",
        "required",
        "--item",
        "Deliver marker",
    ]))
    .lines()
    .next()
    .unwrap()
    .to_string();

    let change_id = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "marker-fix",
        "--no-worktree",
        "--item",
        "live-bounds:i1",
    ])));
    // Baseline fails after >1s (~1.15s); final passes quickly once `marker.txt` exists.
    stdout(
        repo.arc(&repo.root)
            .args([
                "brief",
                &change_id,
                "--body-file",
                "-",
                "--probe",
                "marker=sh -c 'test -f marker.txt || { sleep 1.15; exit 1; }'",
                "--for",
                "marker=live-bounds:i1",
            ])
            .write_stdin("Add marker file\n"),
    );
    repo.arc(&repo.root)
        .args([
            "verify",
            &change_id,
            "--probe",
            "marker",
            "--probe-phase",
            "baseline",
        ])
        .assert()
        .success();
    repo.commit(&repo.root, "marker.txt", "ok\n", "feat: add marker");
    stdout(repo.arc(&repo.root).args(["snapshot", &change_id]));
    repo.arc(&repo.root)
        .args(["verify", &change_id, "--probe", "marker"])
        .assert()
        .success();
    stdout(
        repo.arc(&repo.root)
            .args(["review", &change_id, "--verdict", "approved"]),
    );
    stdout(repo.arc(&repo.root).args(["integrate", &change_id]));

    let before_policy = report(&repo, &repo.root, &[&req]);
    let before_item = &series(&before_policy, &req)["items"][0];
    assert_eq!(before_item["stage"], "integrated");
    assert_eq!(before_item["proved"], true);
    assert_eq!(before_item["proved_by"], serde_json::json!(["marker"]));
    let settlement = || {
        json_stdout(
            repo.arc(&repo.root)
                .args(["progress", &req, "--settlement", "--json"]),
        )
    };
    let initial = settlement();
    assert_eq!(initial["items"][0]["proof"]["status"], "proved");
    assert_eq!(initial["changes"][0]["gate_basis"]["status"], "empty");

    // Tighten live operator probe timeout below the recorded baseline duration.
    let operator_policy = repo.root.join(".git/arc/operator-policy.toml");
    fs::create_dir_all(operator_policy.parent().unwrap()).unwrap();
    fs::write(&operator_policy, "[probes]\ntimeout = \"1s\"\n").unwrap();

    let st_timeout = json_stdout(repo.arc(&repo.root).args(["status", &change_id]));
    assert_eq!(st_timeout["probes"][0]["timeout_seconds"], 1);
    assert_eq!(st_timeout["probes"][0]["discriminating_at_head"], false);

    let after_timeout = report(&repo, &repo.root, &[&req]);
    let timeout_item = &series(&after_timeout, &req)["items"][0];
    assert_eq!(timeout_item["stage"], "integrated");
    assert!(timeout_item.get("proved").is_none(), "{timeout_item}");
    assert!(timeout_item.get("proved_by").is_none(), "{timeout_item}");
    let tightened = settlement();
    let probe = &tightened["changes"][0]["probes"][0];
    assert_eq!(probe["recorded_pair"], true);
    assert_eq!(probe["live_bounds_satisfied"], false);
    assert_eq!(tightened["items"][0]["proof"]["status"], "missing");
    assert_eq!(
        tightened["changes"][0]["gate_basis"],
        initial["changes"][0]["gate_basis"]
    );
    let timeout_text = progress(&repo, &repo.root, &[&req]);
    assert!(!timeout_text.contains("proved by marker"), "{timeout_text}");

    // Tightening live operator probe budget below the recorded baseline duration
    // likewise invalidates `proved` in lockstep with `arc status`.
    fs::write(&operator_policy, "[probes]\nbudget = \"1s\"\n").unwrap();
    let st_budget = json_stdout(repo.arc(&repo.root).args(["status", &change_id]));
    assert_eq!(st_budget["probes"][0]["discriminating_at_head"], false);
    let after_budget = report(&repo, &repo.root, &[&req]);
    let budget_item = &series(&after_budget, &req)["items"][0];
    assert_eq!(budget_item["stage"], "integrated");
    assert!(budget_item.get("proved").is_none(), "{budget_item}");
    assert!(budget_item.get("proved_by").is_none(), "{budget_item}");

    // Loosening policy above the recorded baseline duration restores proof.
    fs::write(&operator_policy, "[probes]\ntimeout = \"5s\"\n").unwrap();
    let restored = report(&repo, &repo.root, &[&req]);
    let restored_item = &series(&restored, &req)["items"][0];
    assert_eq!(restored_item["proved"], true);
    assert_eq!(restored_item["proved_by"], serde_json::json!(["marker"]));
}

#[test]
fn progress_add_from_tsv_imports_atomically_with_dry_run_metadata_deps_and_claims() {
    let repo = Repo::new();
    let todo = write_journal_artifact(&repo, &repo.root, "todo", "bp5-source", "# BP5 source\n");
    let plan = write_journal_artifact(&repo, &repo.root, "plan", "bp5-plan", "# BP5 plan\n");

    let other = sibling_project(&repo, "other");
    let remote_todo =
        write_journal_artifact(&repo, &other, "todo", "remote-ledger", "# Remote ledger\n");
    let remote_series = start(&repo, &other, "remote", &["Remote gate"]);
    let other_slug = journal_dir(&repo, &other)
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();

    let other_local = start(&repo, &repo.root, "aux", &["Aux prerequisite"]);
    let file = stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "ledger",
        "--title",
        "Ledger",
        "--gated-waves",
        "--wave",
        "w0=Foundation",
        "--wave",
        "w1=Followup",
        "--item",
        "Seed item",
        "--item-wave",
        "i1=w0",
    ]))
    .lines()
    .next()
    .unwrap()
    .to_string();

    let tsv_path = repo.home.join("ledger.tsv");
    let tsv_body = format!(
        "# Bulk ledger import\r\n\
         \r\n\
         title\tsource\twave\tdepends\tproof\r\n\
         First imported\t{todo}\tw0\ti1\trequired\r\n\
         \r\n\
         # Intra-file and local cross-series deps\r\n\
         Second imported\t\tw0\ti2, aux:i1\tnone\r\n\
         Third imported\tother::{remote_todo}\tw1\ti5, other::remote:i1\t\r\n\
         Fourth imported\t{plan}\tw1\t\t\r\n"
    );
    fs::write(&tsv_path, &tsv_body).unwrap();

    let jdir = journal_dir(&repo, &repo.root);
    let events_before = fs::read(jdir.join("events.jsonl")).unwrap();

    // 1. `--dry-run` validates and prints prospective items while leaving events.jsonl untouched.
    let dry = progress(
        &repo,
        &repo.root,
        &[
            "add",
            "ledger",
            "--from-tsv",
            tsv_path.to_str().unwrap(),
            "--dry-run",
        ],
    );
    assert!(
        dry.contains(&format!(
            "dry-run: would add 4 items to {file} (no events written):"
        )),
        "{dry}"
    );
    assert!(
        dry.contains(&format!(
            "  i2: First imported  [wave w0; from {todo}; depends on i1; proof required]"
        )),
        "{dry}"
    );
    assert!(
        dry.contains(&format!(
            "  i3: Second imported  [wave w0; depends on i2, {other_local}:i1; proof none]"
        )),
        "{dry}"
    );
    assert!(
        dry.contains(&format!(
            "  i4: Third imported  [wave w1; from {other_slug}::{remote_todo}; depends on i5, {other_slug}::{remote_series}:i1]"
        )),
        "{dry}"
    );
    assert!(
        dry.contains(&format!("  i5: Fourth imported  [wave w1; from {plan}]")),
        "{dry}"
    );
    assert_eq!(fs::read(jdir.join("events.jsonl")).unwrap(), events_before);

    // 2. Real import appends standard `item-added` + `item-depended` events atomically.
    let log_before = journal_event_log(&jdir);
    let added = progress(
        &repo,
        &repo.root,
        &["add", "ledger", "--from-tsv", tsv_path.to_str().unwrap()],
    );
    assert!(added.contains("added i2: First imported"), "{added}");
    assert!(added.contains("added i3: Second imported"), "{added}");
    assert!(added.contains("added i4: Third imported"), "{added}");
    assert!(added.contains("added i5: Fourth imported"), "{added}");

    let log_after = journal_event_log(&jdir);
    let new_events = &log_after[log_before.len()..];
    let added_events = new_events
        .iter()
        .filter(|e| e["event"] == "item-added")
        .count();
    let depended_events = new_events
        .iter()
        .filter(|e| e["event"] == "item-depended")
        .count();
    assert_eq!(added_events, 4, "{new_events:?}");
    assert_eq!(depended_events, 5, "{new_events:?}");
    assert_eq!(
        new_events.len(),
        9,
        "only standard item-added/item-depended events"
    );

    // 3. `arc journal doctor` accepts all emitted events cleanly.
    let doctor = repo
        .arc(&repo.root)
        .args(["journal", "doctor"])
        .output()
        .unwrap();
    assert!(
        doctor.status.success(),
        "{}",
        String::from_utf8_lossy(&doctor.stderr)
    );

    // 4. `arc progress --json` and `--ready` derive full state accurately.
    let full = report(&repo, &repo.root, &[&file]);
    let s = series(&full, &file);
    assert_eq!(s["counts"]["items"], 5);
    assert_eq!(s["counts"]["since_start"]["added"], 4);
    let i2 = stage(&repo, &file, "i2");
    assert_eq!(i2["title"], "First imported");
    assert_eq!(i2["wave"], "w0");
    assert_eq!(i2["source"]["file"], todo);
    assert_eq!(i2["depends_on"], serde_json::json!(["i1"]));
    assert_eq!(i2["proof_required"], true);
    assert_eq!(i2["readiness"], "blocked");

    let i3 = stage(&repo, &file, "i3");
    assert!(i3.get("proof_required").is_none());
    assert_eq!(
        i3["depends_on"],
        serde_json::json!(["i2", format!("{other_local}:i1")])
    );

    let i4 = stage(&repo, &file, "i4");
    assert_eq!(i4["source"]["project"], "other");
    assert_eq!(i4["source"]["file"], remote_todo);
    assert_eq!(
        i4["depends_on"],
        serde_json::json!(["i5", format!("{other_slug}::{remote_series}:i1")])
    );

    let ready = report(&repo, &repo.root, &[&file, "--ready"]);
    let ready_ids: Vec<&str> = series(&ready, &file)["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_str().unwrap())
        .collect();
    assert_eq!(ready_ids, vec!["i1"]);

    // Completing i1 unblocks i2 while i3..i5 stay blocked.
    progress(&repo, &repo.root, &["done", "ledger", "i1"]);
    let ready_after = report(&repo, &repo.root, &[&file, "--ready"]);
    let ready_ids_after: Vec<&str> = series(&ready_after, &file)["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["id"].as_str().unwrap())
        .collect();
    assert_eq!(ready_ids_after, vec!["i2"]);

    // 5. Claims and live lanes work seamlessly on imported items.
    stdout(repo.arc(&repo.root).args([
        "claim",
        &todo,
        "--session",
        "sess-tsv-claim",
        "--harness",
        "codex",
    ]));
    assert_eq!(
        stage(&repo, &file, "i2")["claimed"]["via"],
        "artifact-claim"
    );
    stdout(repo.arc(&repo.root).args([
        "journal",
        "lane",
        "open",
        "tsv-lane",
        "--item",
        "ledger:i2",
        "--session",
        "sess-tsv-lane",
        "--harness",
        "claude",
        "--status",
        "working",
    ]));
    assert_eq!(stage(&repo, &file, "i2")["claimed"]["via"], "lane");

    // 6. Headerless TSV with omitted trailing columns and reordered header subset both work.
    let headerless = repo.home.join("headerless.tsv");
    fs::write(
        &headerless,
        "Headerless row\t\tw1\ti5\trequired\nMinimal row\n",
    )
    .unwrap();
    let out_hl = progress(
        &repo,
        &repo.root,
        &["add", "ledger", "--from-tsv", headerless.to_str().unwrap()],
    );
    assert!(out_hl.contains("added i6: Headerless row"), "{out_hl}");
    assert!(out_hl.contains("added i7: Minimal row"), "{out_hl}");
    assert_eq!(stage(&repo, &file, "i6")["proof_required"], true);
    assert_eq!(stage(&repo, &file, "i6")["wave"], "w1");
    assert_eq!(stage(&repo, &file, "i7")["title"], "Minimal row");

    let reordered = repo.home.join("reordered.tsv");
    fs::write(
        &reordered,
        "wave\ttitle\tproof\nw0\tReordered row\trequired\n",
    )
    .unwrap();
    let out_ro = progress(
        &repo,
        &repo.root,
        &["add", "ledger", "--from-tsv", reordered.to_str().unwrap()],
    );
    assert!(out_ro.contains("added i8: Reordered row"), "{out_ro}");
    assert_eq!(stage(&repo, &file, "i8")["wave"], "w0");
    assert_eq!(stage(&repo, &file, "i8")["proof_required"], true);
}

#[test]
fn progress_add_from_tsv_reads_stdin_and_dry_run_is_read_only() {
    let repo = Repo::new();
    let file = stdout(repo.arc(&repo.root).args([
        "progress", "start", "pipe", "--title", "Pipe", "--wave", "w0",
    ]))
    .lines()
    .next()
    .unwrap()
    .to_string();

    let jdir = journal_dir(&repo, &repo.root);
    let events_before = fs::read(jdir.join("events.jsonl")).unwrap();
    let stdin_tsv = "title\twave\tdepends\nFirst from stdin\tw0\t\nSecond from stdin\tw0\ti1\n";

    // Dry run via stdin works even without write identity and leaves events.jsonl untouched.
    git(&repo.root, &["config", "--unset", "user.name"]);
    let mut dry_cmd = super::absent_actor::without_actor(&repo, &repo.root);
    dry_cmd
        .args(["progress", "add", "pipe", "--from-tsv", "-", "--dry-run"])
        .write_stdin(stdin_tsv);
    let dry_out = stdout(&mut dry_cmd);
    git(&repo.root, &["config", "user.name", "Tester"]);
    assert!(dry_out.contains("dry-run: would add 2 items"), "{dry_out}");
    assert!(
        dry_out.contains("i1: First from stdin  [wave w0]"),
        "{dry_out}"
    );
    assert!(
        dry_out.contains("i2: Second from stdin  [wave w0; depends on i1]"),
        "{dry_out}"
    );
    assert_eq!(fs::read(jdir.join("events.jsonl")).unwrap(), events_before);

    // Live import from stdin succeeds and passes journal doctor.
    let mut import_cmd = repo.arc(&repo.root);
    import_cmd
        .args(["progress", "add", "pipe", "--from-tsv", "-"])
        .write_stdin(stdin_tsv);
    let added = stdout(&mut import_cmd);
    assert!(added.contains("added i1: First from stdin"), "{added}");
    assert!(added.contains("added i2: Second from stdin"), "{added}");
    assert_eq!(
        stage(&repo, &file, "i2")["depends_on"],
        serde_json::json!(["i1"])
    );
    repo.arc(&repo.root)
        .args(["journal", "doctor"])
        .assert()
        .success();

    // Nonexistent series with `--from-tsv -` fails immediately.
    repo.arc(&repo.root)
        .args(["progress", "add", "no-such-series", "--from-tsv", "-"])
        .write_stdin("")
        .assert()
        .failure()
        .stderr(predicates::str::contains("no series named"));
}

#[test]
fn progress_add_from_tsv_refuses_invalid_rows_atomically_naming_all_errors() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args([
        "progress", "start", "strict", "--title", "Strict", "--wave", "w0", "--item", "Existing",
    ]));

    let jdir = journal_dir(&repo, &repo.root);
    let events_before = fs::read(jdir.join("events.jsonl")).unwrap();

    let bad_path = repo.home.join("bad.tsv");
    let bad_tsv = "\
title\tsource\twave\tdepends\tproof\n\
Extra col\t\tw0\t\t\ttoo-many\n\
\t\tw0\t\t\n\
Bad source\tnot-a-journal-file.txt\tw0\t\t\n\
Bad wave\t\tunknown-wave\t\t\n\
Bad dep\t\tw0\ti99\t\n\
Bad proof\t\tw0\t\tmaybe\n\
Self dep\t\tw0\ti8\t\n\
Cycle A\t\tw0\ti10\t\n\
Cycle B\t\tw0\ti9\t\n";
    fs::write(&bad_path, bad_tsv).unwrap();

    for extra_args in [&[][..], &["--dry-run"][..]] {
        let mut cmd = repo.arc(&repo.root);
        cmd.args([
            "progress",
            "add",
            "strict",
            "--from-tsv",
            bad_path.to_str().unwrap(),
        ])
        .args(extra_args);
        let output = cmd.output().unwrap();
        assert!(
            !output.status.success(),
            "expected refusal for {extra_args:?}"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        for needle in [
            "refusing TSV import",
            "line 2: expected at most 5 columns, got 6",
            "line 3: title must be one non-empty line",
            "line 4:",
            "line 5:",
            "unknown-wave",
            "line 6:",
            "has no item i99",
            "line 7: invalid proof \"maybe\"",
            "line 8: item i8 cannot depend on itself",
            "line 9: adding prerequisite i10 on i9 would introduce a dependency cycle",
            "line 10: adding prerequisite i9 on i10 would introduce a dependency cycle",
        ] {
            assert!(stderr.contains(needle), "missing {needle:?} in:\n{stderr}");
        }
        assert_eq!(fs::read(jdir.join("events.jsonl")).unwrap(), events_before);
    }
}

#[test]
fn progress_add_from_tsv_refuses_empty_bad_headers_retired_series_and_flag_conflicts() {
    let repo = Repo::new();
    let todo = write_journal_artifact(&repo, &repo.root, "todo", "conflict-src", "# Conflict\n");
    let file = stdout(repo.arc(&repo.root).args([
        "progress", "start", "guard", "--title", "Guard", "--wave", "w0", "--item", "Initial",
    ]))
    .lines()
    .next()
    .unwrap()
    .to_string();

    let jdir = journal_dir(&repo, &repo.root);
    let events_before = fs::read(jdir.join("events.jsonl")).unwrap();

    // Empty, comments-only, and header-only TSVs are refused.
    for (name, content) in [
        ("empty.tsv", ""),
        ("comments.tsv", "# only comments\n\n   \n"),
        ("header-only.tsv", "title\tsource\twave\tdepends\tproof\n"),
    ] {
        let p = repo.home.join(name);
        fs::write(&p, content).unwrap();
        repo.arc(&repo.root)
            .args([
                "progress",
                "add",
                "guard",
                "--from-tsv",
                p.to_str().unwrap(),
            ])
            .assert()
            .failure()
            .stderr(predicates::str::contains("TSV contains no item rows"));
    }

    // Malformed headers are refused, and unambiguous row errors on later lines
    // are reported alongside the header diagnostics in the same pass.
    for (name, content, expected) in [
        (
            "no-title.tsv",
            "wave\tproof\nw0\trequired\n",
            vec!["missing required column \"title\""],
        ),
        (
            "dup-col.tsv",
            "title\twave\twave\nA\tw0\tw0\n",
            vec!["duplicate header column \"wave\""],
        ),
        (
            "bad-col.tsv",
            "title\tsource\twave\tdeps\tproof\nA\t\tw0\t\t\n",
            vec!["unknown header column \"deps\""],
        ),
        (
            "bad-header-and-row.tsv",
            "title\twave\tproof\tunknown\nSecond\tundeclared\tbad\tx\n",
            vec![
                "line 1: unknown header column \"unknown\"",
                "line 2:",
                "has no declared wave \"undeclared\"",
                "line 2: invalid proof \"bad\"",
            ],
        ),
    ] {
        let p = repo.home.join(name);
        fs::write(&p, content).unwrap();
        let output = repo
            .arc(&repo.root)
            .args([
                "progress",
                "add",
                "guard",
                "--from-tsv",
                p.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert!(!output.status.success(), "expected refusal for {name}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        for needle in expected {
            assert!(
                stderr.contains(needle),
                "missing {needle:?} in stderr for {name}:\n{stderr}"
            );
        }
    }
    assert_eq!(fs::read(jdir.join("events.jsonl")).unwrap(), events_before);

    // Flag conflicts and missing required inputs are refused cleanly by clap.
    let valid_tsv = repo.home.join("valid.tsv");
    fs::write(&valid_tsv, "Valid row\n").unwrap();
    let v = valid_tsv.to_str().unwrap();

    for bad_args in [
        vec!["progress", "add", "guard"],
        vec!["progress", "add", "guard", "Inline title", "--from-tsv", v],
        vec!["progress", "add", "guard", "--from-tsv", v, "--wave", "w0"],
        vec![
            "progress",
            "add",
            "guard",
            "--from-tsv",
            v,
            "--proof",
            "required",
        ],
        vec!["progress", "add", "guard", "--from-tsv", v, "--from", &todo],
        vec![
            "progress",
            "add",
            "guard",
            "--from-tsv",
            v,
            "--before",
            "i1",
        ],
        vec!["progress", "add", "guard", "--from-tsv", v, "--after", "i1"],
        vec!["progress", "add", "guard", "--from-tsv", v, "--on", "i1"],
        vec!["progress", "add", "guard", "Inline title", "--dry-run"],
        vec!["progress", "add", "guard", "--dry-run"],
    ] {
        repo.arc(&repo.root).args(&bad_args).assert().failure();
    }
    assert_eq!(fs::read(jdir.join("events.jsonl")).unwrap(), events_before);

    // Existing single-item `add` remains unchanged.
    let single = progress(
        &repo,
        &repo.root,
        &["add", "guard", "Single item", "--wave", "w0"],
    );
    assert_eq!(single.trim(), "added i2: Single item");
    assert_eq!(stage(&repo, &file, "i2")["wave"], "w0");

    // Retired series refuses both live import and `--dry-run`.
    let conclusion =
        write_journal_artifact(&repo, &repo.root, "conclusion", "guard-done", "# Done\n");
    progress(&repo, &repo.root, &["retire", "guard", "--by", &conclusion]);
    for extra in [&[][..], &["--dry-run"][..]] {
        repo.arc(&repo.root)
            .args(["progress", "add", "guard", "--from-tsv", v])
            .args(extra)
            .assert()
            .failure()
            .stderr(predicates::str::contains("retired"));
    }

    // Valid positional rows whose title and wave happen to match column names
    // (with empty source in column 1) are imported as data, never mistaken for a header.
    let named = stdout(repo.arc(&repo.root).args([
        "progress", "start", "ledger", "--title", "Ledger", "--wave", "proof",
    ]))
    .lines()
    .next()
    .unwrap()
    .to_string();
    let imported = stdout(
        repo.arc(&repo.root)
            .args(["progress", "add", "ledger", "--from-tsv", "-"])
            .write_stdin("wave\t\tproof\n"),
    );
    assert!(imported.contains("added i1: wave"), "{imported}");
    assert!(imported.contains("[wave proof]"), "{imported}");
    let after_named = report(&repo, &repo.root, &[&named]);
    let items = series(&after_named, &named)["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["title"], "wave");
    assert_eq!(items[0]["wave"], "proof");
}

/// Claim: `arc progress list` lists active non-retired series with the same
/// `--plain`, `--json`, and `--ready` flags as bare `arc progress`, preserving
/// bare `arc progress` and `arc progress <SERIES>` reads, while `arc series`
/// aliases `arc progress` (bare, `list`, `<SERIES>`, and subcommands) without
/// enlarging root `--help`.
#[test]
fn progress_list_subcommand_and_hidden_series_alias() {
    let repo = Repo::new();
    let alpha = start(&repo, &repo.root, "alpha", &["Ready item", "Blocked item"]);
    progress(&repo, &repo.root, &["depend", "alpha", "i2", "--on", "i1"]);
    let beta = start(&repo, &repo.root, "beta", &["Retired item"]);
    let conclusion =
        write_journal_artifact(&repo, &repo.root, "conclusion", "beta-done", "# Done\n");
    progress(&repo, &repo.root, &["retire", "beta", "--by", &conclusion]);

    // `arc progress list` matches bare `arc progress` across terminal, plain, json, and ready views.
    let bare = progress(&repo, &repo.root, &[]);
    let listed = progress(&repo, &repo.root, &["list"]);
    assert_eq!(listed, bare);
    assert!(listed.contains("Ready item"), "{listed}");
    assert!(!listed.contains("Retired item"), "{listed}");

    let bare_plain = progress(&repo, &repo.root, &["--plain"]);
    let listed_plain = progress(&repo, &repo.root, &["list", "--plain"]);
    assert_eq!(listed_plain, bare_plain);
    assert!(listed_plain.contains(&alpha), "{listed_plain}");
    assert!(!listed_plain.contains(&beta), "{listed_plain}");

    let bare_json = report(&repo, &repo.root, &[]);
    let listed_json = report(&repo, &repo.root, &["list"]);
    assert_eq!(listed_json, bare_json);
    let active_files: Vec<&str> = listed_json["series"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["file"].as_str().unwrap())
        .collect();
    assert_eq!(active_files, vec![alpha.as_str()]);

    let bare_ready = progress(&repo, &repo.root, &["--ready"]);
    let listed_ready = progress(&repo, &repo.root, &["list", "--ready"]);
    assert_eq!(listed_ready, bare_ready);
    assert!(listed_ready.contains("Ready item"), "{listed_ready}");
    assert!(!listed_ready.contains("Blocked item"), "{listed_ready}");

    let bare_ready_json = report(&repo, &repo.root, &["--ready"]);
    let listed_ready_json = report(&repo, &repo.root, &["list", "--ready"]);
    assert_eq!(listed_ready_json, bare_ready_json);

    // Conflicting `--plain` and `--json` are refused on `list` as on bare `progress`.
    repo.arc(&repo.root)
        .args(["progress", "list", "--plain", "--json"])
        .assert()
        .failure();

    // `arc progress <SERIES>` still reads a named series, including retired ones.
    let retired_json = report(&repo, &repo.root, &[&beta]);
    assert_eq!(series(&retired_json, &beta)["retired"]["by"], conclusion);

    // `arc series` aliases `arc progress` for bare, `list`, `<SERIES>`, and write subcommands.
    assert_eq!(stdout(repo.arc(&repo.root).arg("series")), bare);
    assert_eq!(
        stdout(repo.arc(&repo.root).args(["series", "list"])),
        listed
    );
    assert_eq!(
        stdout(repo.arc(&repo.root).args(["series", "list", "--plain"])),
        listed_plain
    );
    assert_eq!(
        json_stdout(repo.arc(&repo.root).args(["series", "list", "--json"])),
        listed_json
    );
    assert_eq!(
        stdout(repo.arc(&repo.root).args(["series", "list", "--ready"])),
        listed_ready
    );
    assert_eq!(
        json_stdout(repo.arc(&repo.root).args(["series", &beta, "--json"])),
        retired_json
    );

    let added = stdout(
        repo.arc(&repo.root)
            .args(["series", "add", "alpha", "Added via alias"]),
    );
    assert_eq!(added.trim(), "added i3: Added via alias");
    assert_eq!(stage(&repo, &alpha, "i3")["title"], "Added via alias");

    // `series` stays hidden from root `--help` while `progress --help` and `guide progress` name both.
    let root_help = stdout(repo.arc(&repo.root).arg("--help"));
    assert!(
        !root_help.contains("[alias: series]") && !root_help.contains("[aliases: series]"),
        "{root_help}"
    );
    let progress_help = stdout(repo.arc(&repo.root).args(["progress", "--help"]));
    assert!(
        progress_help.contains("arc progress list"),
        "{progress_help}"
    );
    assert!(progress_help.contains("arc series"), "{progress_help}");
    let progress_guide = stdout(repo.arc(&repo.root).args(["guide", "progress"]));
    assert!(
        progress_guide.contains("arc progress list"),
        "{progress_guide}"
    );
    assert!(progress_guide.contains("arc series"), "{progress_guide}");
}

/// A series keeps its original scope even when its items change state.
/// Selecting a dependency does not select its siblings or a same-topic filing.
#[test]
fn settlement_keeps_intent_separate_from_disposition() {
    let repo = Repo::new();
    let write =
        |kind, topic| write_journal_artifact(&repo, &repo.root, kind, topic, "# Private body\n");
    let plan = write("plan", "scope");
    let todo = write("todo", "source");
    let by = write("conclusion", "finish");
    let (discussion, question) = open_question(&repo, "decision");
    let file = progress(
        &repo,
        &repo.root,
        &[
            "start",
            "scope",
            "--title",
            "Intent",
            "--follows",
            &plan,
            "--item",
            "Resolved",
            "--from",
            &format!("i1={todo}"),
            "--item",
            "Parent",
            "--item",
            "Abandoned",
        ],
    );
    let file = file.lines().next().unwrap();
    let change = begin_change(&repo, "abandon", None);
    let edit = |args: &[&str]| progress(&repo, &repo.root, args);
    edit(&["done", file, "i1", "--by", &by]);
    edit(&[
        "split",
        file,
        "i2",
        "--into",
        "First",
        "--into",
        "Second",
        "--reason",
        "two parts",
    ]);
    edit(&["drop", file, "i4", "--reason", "excluded"]);
    edit(&["wait", file, "i5", &discussion, "--question", &question]);
    edit(&["link", file, "i3", &change]);
    stdout(repo.arc(&repo.root).args(["close", &change, "--abandoned"]));
    edit(&["retire", file, "--by", &by]);
    let read = || {
        json_stdout(
            repo.arc(&repo.root)
                .args(["progress", file, "--settlement", "--json"]),
        )
    };
    let doc = read();
    assert_eq!(
        doc,
        json_stdout(
            repo.arc(&repo.root)
                .args(["series", "scope", "--settlement", "--json"])
        )
    );
    assert_eq!(doc["coverage_judgment"], "missing");
    assert_eq!(doc["series"][0]["follows"]["file"], plan);
    assert_eq!(doc["series"][0]["retired"]["by"], by);
    assert_eq!(doc["items"][0]["source"]["file"], todo);
    assert_eq!(doc["items"][0]["source"]["consumed"], false);
    assert_eq!(doc["items"][0]["resolved_by"]["target"], by);
    assert_eq!(
        doc["items"][0]["proof"]["reason"],
        "resolution citation only"
    );
    assert!(doc["changes"][0].get("integration").is_none());
    assert_eq!(
        doc["items"][1]["split_into"],
        serde_json::json!(["i4", "i5"])
    );
    assert_eq!(doc["items"][2]["state"], "dropped");
    assert_eq!(doc["items"][2]["note"], "excluded");
    assert_eq!(doc["items"][3]["waits_on"]["facts"]["state"], "open");
    assert_eq!(doc["items"][3]["unmapped"], true);
    assert_eq!(doc["changes"][0]["stage"], "closed");
    assert_eq!(doc["changes"][0]["closure"], "abandoned");
    assert_eq!(doc["unknowns"], serde_json::json!([]));
    let plain = edit(&[file, "--plain", "--settlement"]);
    for fact in [&plan, &todo, &by, &change, &question] {
        assert!(plain.contains(fact), "{plain}");
    }
    assert!(!plain.contains("Private body"));
    let dir = journal_dir(&repo, &repo.root);
    fs::remove_file(dir.join(&todo)).unwrap();
    let partial = read();
    assert_eq!(partial["unknowns"][0]["subject"]["file"], todo);
    assert_eq!(partial["items"][0]["state"], "done");
    fs::remove_file(dir.join(file)).unwrap();
    repo.arc(&repo.root)
        .args(["progress", file, "--settlement"])
        .assert()
        .failure();
}

/// Unknown coverage persists with zero items. Cycles and ambiguous roots
/// must neither silently choose an item nor expand into the whole journal.
#[test]
fn settlement_requires_one_root_and_bounds_cycles() {
    use std::io::Write;
    let repo = Repo::new();
    let empty = start(&repo, &repo.root, "empty", &[]);
    let root = start(&repo, &repo.root, "cycle", &["One", "Two"]);
    let read = |file: &str| {
        json_stdout(
            repo.arc(&repo.root)
                .args(["series", file, "--settlement", "--json"]),
        )
    };
    let zero = read(&empty);
    assert_eq!(zero["items"], serde_json::json!([]));
    assert_eq!(zero["coverage_judgment"], "missing");
    for args in [
        vec!["progress", "--settlement"],
        vec!["series", "--settlement", "--json"],
        vec!["progress", "list", "--settlement"],
        vec!["progress", &root, "--settlement", "--ready"],
        vec!["series", "absent", "--settlement"],
    ] {
        repo.arc(&repo.root).args(args).assert().failure();
    }
    progress(&repo, &repo.root, &["depend", &root, "i1", "--on", "i2"]);
    let dir = journal_dir(&repo, &repo.root);
    let events = journal_event_log(&dir);
    let mut log = fs::OpenOptions::new()
        .append(true)
        .open(dir.join("events.jsonl"))
        .unwrap();
    let mut reverse = events
        .iter()
        .find(|e| e["event"] == "item-depended")
        .unwrap()
        .clone();
    reverse["item"] = "i2".into();
    reverse["depends_on"]["item"] = "i1".into();
    writeln!(log, "{reverse}").unwrap();
    let mut duplicate = events
        .iter()
        .find(|e| e["event"] == "note" && e["file"] == root)
        .unwrap()
        .clone();
    let other = "20260201T111111Z-cycle-progress.md";
    duplicate["file"] = other.into();
    fs::copy(dir.join(&root), dir.join(other)).unwrap();
    writeln!(log, "{duplicate}").unwrap();
    repo.arc(&repo.root)
        .args(["progress", "cycle", "--settlement"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("several series"));
    let doc = read(&root);
    assert_eq!(doc["items"].as_array().unwrap().len(), 2);
    assert_eq!(doc["series"].as_array().unwrap().len(), 1);
    assert_eq!(doc["unknowns"][0]["reason"], "dependency cycle");
}

/// A replay can change a member's parent and tree. The source probe belongs
/// to one item, the composed gate to the landing and a later failure to neither.
#[test]
fn settlement_separates_shipped_source_from_landing_and_later_receipts() {
    let repo = Repo::new();
    let root = &repo.root;
    repo.redeclare_gates("[gates.unit]\ncommand='test -f marker || test -f first'\n");
    let file = start(
        &repo,
        root,
        "ship",
        &["Covered", "Uncovered", "Earlier member"],
    );
    let arc = |args: &[&str]| stdout(repo.arc(root).args(args));
    let ms = arc(&["milestone", "start", "release", "--title", "Release"]);
    arc(&["milestone", "track", "add", ms.trim(), &file]);
    let first = opened_change_id(&arc(&[
        "begin",
        "earlier",
        "--item",
        "ship:i3",
        "--no-worktree",
    ]));
    repo.commit(root, "first", "1", "feat: earlier");
    arc(&["snapshot", &first]);
    git(root, &["switch", "master"]);
    let id = opened_change_id(&arc(&[
        "begin",
        "shared",
        "--item",
        "ship:i1",
        "--item",
        "ship:i2",
        "--no-worktree",
    ]));
    arc(&[
        "brief",
        &id,
        "--body",
        "Exercise marker",
        "--probe",
        "marker=test -f marker",
        "--for",
        "marker=ship:i1",
    ]);
    arc(&[
        "verify",
        &id,
        "--probe",
        "marker",
        "--probe-phase",
        "baseline",
    ]);
    repo.commit(root, "marker", "2", "feat: shared");
    arc(&["snapshot", &id]);
    arc(&["verify", &id, "--probe", "marker"]);
    for _ in 0..2 {
        arc(&["verify", &id, "--all"]);
    }
    arc(&[
        "integrate",
        "--together",
        &first,
        &id,
        "--debt",
        "unreviewed members",
    ]);
    let tip = git_out(root, &["rev-parse", "master"]);
    repo.arc(root)
        .args([
            "verify",
            &id,
            "--gate",
            "unit",
            "--attest",
            "--after-integration",
            "--result",
            "fail",
            "--tested-revision",
            &tip,
            "--execution-host",
            "ci",
            "--runner",
            "late",
        ])
        .assert()
        .code(1);
    arc(&["progress", "proof", &file, "required"]);
    let history = json_stdout(repo.arc(root).args(["show", &id, "--json"]));
    let before = report(&repo, root, &[&file]);
    let count = event_count(&repo, &id);
    let args = ["progress", &file, "--settlement", "--json"];
    let read = || json_stdout(repo.arc(root).args(args));
    let doc = read();
    let other =
        json_stdout(
            repo.arc(root)
                .args(["milestone", ms.trim(), "--settlement", "--json"]),
        );
    for field in ["changes", "items", "unknowns"] {
        assert_eq!(doc[field], other[field]);
    }
    assert_eq!(doc["partial"], false, "{doc}");
    assert_eq!(doc["changes"].as_array().unwrap().len(), 2);
    assert_eq!(doc["items"][0]["proof"]["status"], "proved");
    assert_eq!(doc["items"][0]["proof_required"], true);
    assert_eq!(doc["items"][1]["proof"]["status"], "missing");
    let shared = &doc["changes"][0];
    let closure = &history["closure"];
    let integration = &shared["integration"];
    for key in [
        "range_base",
        "target_before",
        "integrated_commit",
        "source_head",
    ] {
        assert_eq!(integration[key], closure[key]);
    }
    assert_eq!(integration["kind"], "guarded");
    assert_ne!(integration["source_head"], integration["integrated_commit"]);
    assert_ne!(integration["range_base"], integration["target_before"]);
    assert_ne!(shared["patchset"]["tree"], integration["member_tree"]);
    assert_eq!(
        shared["probes"][0]["final"],
        history["verifications"][1]["event_id"]
    );
    assert_eq!(integration["reachable"], true);
    assert_eq!(integration["target_after"], tip);
    let earlier = &doc["changes"][1];
    assert_eq!(
        earlier["integration"]["integrated_commit"],
        integration["range_base"]
    );
    assert_eq!(earlier["integration"]["target_after"], tip);
    let counted = &closure["authorization"]["gate_evidence"];
    assert_eq!(shared["gate_basis"]["evidence"], *counted);
    assert_eq!(earlier["observations"].as_array().unwrap().len(), 1);
    assert_eq!(earlier["observations"][0]["event_id"], counted["unit"]);
    assert_eq!(earlier["observations"][0]["change"], id);
    let obs = shared["observations"].as_array().unwrap();
    assert_eq!(obs[3]["kind"], "reused");
    assert_eq!(obs[3]["source_event"], obs[2]["event_id"]);
    assert_eq!(obs[3]["command_started"], false);
    assert_eq!(obs[4]["kind"], "direct");
    assert_eq!(obs[4]["event_id"], counted["unit"]);
    assert_eq!(obs[4]["tested_tree"], integration["landing"]["tree"]);
    assert_eq!(shared["after_integration"][0]["result"], "fail");
    assert_eq!(
        shared["after_integration"][0]["event_id"],
        history["post_integration_verifications"][0]["event_id"]
    );
    let plain = arc(&["series", &file, "--settlement", "--plain"]);
    assert!(
        plain.contains(&tip) && plain.contains("after_integration") && plain.contains("reused")
    );
    let (trace, _, code) = super::landing_reads::traced(&repo, root, &args);
    assert_eq!(code, Some(0));
    assert_eq!(trace["counts"]["changes_reduced"], 2);
    assert_eq!(trace["counts"]["journal_projections"], 1);
    assert_eq!(before, report(&repo, root, &[&file]));
    assert_eq!(count, event_count(&repo, &id));
    git(
        root,
        &[
            "update-ref",
            "refs/heads/master",
            integration["target_before"].as_str().unwrap(),
        ],
    );
    let moved = read();
    assert_eq!(moved["changes"][0]["integration"]["reachable"], false);
    git(root, &["update-ref", "-d", "refs/heads/master"]);
    let gone = read();
    assert_eq!(gone["partial"], true);
    assert!(gone["changes"][0]["integration"]["reachable"].is_null());
    assert_eq!(gone["changes"][0]["gate_basis"], shared["gate_basis"]);
}

fn deployment(repo: &Repo, root: &Path, file: &str, data: serde_json::Value) -> String {
    stdout(
        repo.arc(root)
            .args([
                "journal",
                "evidence",
                file,
                "--deployment",
                &data.to_string(),
                "--body-file",
                "-",
            ])
            .write_stdin("private installation notes"),
    )
    .split_whitespace()
    .last()
    .unwrap()
    .to_owned()
}

/// A clean executable and a running instance identify separate builds.
/// The observer's time orders evidence even when publication order differs.
#[test]
fn deployment_distinguishes_installed_running_and_withdrawn_builds() {
    use serde_json::json;
    let repo = Repo::new();
    let root = &repo.root;
    let file = start(&repo, root, "runtime", &["Release", "Another"]);
    let read = || {
        json_stdout(
            repo.arc(root)
                .args(["progress", &file, "--settlement", "--json"]),
        )
    };
    let target = || read()["deployments"][0].clone();
    assert_eq!(read()["items"][0]["deployment_applicability"], "unknown");
    let build = |revision: &str| json!({"git":{"repository":"app","revision":revision.repeat(40),"tree":"b".repeat(40),"clean":true}});
    let a = build("a");
    let b = build("b");
    let record = |second: u8, fact| {
        deployment(
            &repo,
            root,
            &file,
            json!({
                "series":file,"item":"i1","deliverable":"app","destination":"worker","observer":"tester","basis":"v1",
                "at":format!("2026-01-01T00:00:{second:02}Z"),"fact":fact
            }),
        )
    };
    let require = |second, expected, restart| {
        record(
            second,
            json!({"required":{"expected":expected,"restart":restart}}),
        )
    };
    let first = require(1, &a, true);
    assert_eq!(target()["status"], "missing");
    let measured = |id: &str, installed: &serde_json::Value| json!({"file":file,"requirement":id,"outcome":"measured","resolved":"worker","installed":installed});
    let mut evidence = measured(&first, &a);
    record(2, json!({"observed":evidence}));
    assert_eq!(target()["status"], "missing-instance");
    evidence["running"] = json!({"instance":"old","build":b});
    record(3, json!({"observed":evidence}));
    assert_eq!(target()["status"], "stale-instance");
    evidence["running"] = json!({"instance":"new","build":a});
    let restarted = record(5, json!({"observed":evidence}));
    record(4, json!({"observed":measured(&first,&a)}));
    let good = target();
    assert_eq!(good["status"], "observed");
    assert_eq!(good["observation"], restarted);
    assert_eq!(good["history"][3]["superseded"], true);
    assert_eq!(good["history"][4]["superseded"], false);
    assert_eq!(
        good["history"][4]["deployment"]["at"],
        "2026-01-01T00:00:05Z"
    );
    assert_eq!(target(), good);
    assert_eq!(read()["items"][1]["deployment_applicability"], "unknown");
    assert!(!read().to_string().contains("private installation notes"));
    let withdraw = |id: &str| {
        stdout(
            repo.arc(root)
                .args([
                    "journal",
                    "retract",
                    &file,
                    "--target",
                    id,
                    "--body-file",
                    "-",
                ])
                .write_stdin("private reason"),
        )
    };
    withdraw(&restarted);
    assert_eq!(target()["status"], "observation-withdrawn");
    record(6, json!({"observed":evidence}));
    let next = require(7, &b, false);
    assert_eq!(target()["status"], "outdated");
    record(8, json!({"observed":measured(&next,&a)}));
    assert_eq!(target()["status"], "different-installation");
    let mut measurement = measured(&next, &b);
    measurement["installed"]["git"]["clean"] = false.into();
    record(9, json!({"observed":measurement}));
    assert_eq!(target()["status"], "dirty-installation");
    record(10, json!({"observed":measured(&next,&b)}));
    assert_eq!(target()["status"], "observed");
    let rollback = record(
        11,
        json!({"observed":{"file":file,"requirement":next,"outcome":"rolled-back"}}),
    );
    assert_eq!(target()["status"], "rolled-back");
    withdraw(&rollback);
    assert_eq!(target()["status"], "observation-withdrawn");
    for (second, outcome, expected) in [
        (12, "reported", "self-reported"),
        (13, "unavailable", "unavailable"),
        (14, "unverifiable", "unverifiable"),
    ] {
        record(
            second,
            json!({"observed":{"file":file,"requirement":next,"outcome":outcome}}),
        );
        assert_eq!(target()["status"], expected);
    }
    record(14, json!({"observed":measured(&next,&b)}));
    assert_eq!(target()["status"], "ambiguous-observation-order");
    assert!(target()["observation"].is_null());
    let exemption = record(15, json!("not-applicable"));
    assert_eq!(target()["status"], "not-applicable");
    withdraw(&exemption);
    assert_eq!(target()["status"], "declaration-withdrawn");
    require(15, &a, true);
    assert!(target()["declaration"].is_null());
    assert_eq!(target()["status"], "conflicting-declarations");
    let plain = progress(&repo, root, &[&file, "--settlement", "--plain"]);
    assert!(plain.contains("conflicting-declarations") && plain.contains(&restarted));
    assert!(!plain.contains("private"));
}

/// Only the selected partner's current measured observation can underpin a
/// compatibility witness. A single-series read cannot follow an implicit peer.
#[test]
fn deployment_couples_exact_observations_across_selected_projects() {
    use serde_json::json;
    let repo = Repo::new();
    let other = sibling_project(&repo, "peer");
    let local = start(&repo, &repo.root, "core", &["Host"]);
    let remote = start(&repo, &other, "extra", &["Extension"]);
    let arc = |args: &[&str]| stdout(repo.arc(&repo.root).args(args));
    let ms = arc(&["milestone", "start", "release", "--title", "Release"]);
    for track in [&local, &format!("peer::{remote}")] {
        arc(&["milestone", "track", "add", ms.trim(), track]);
    }
    let digest = json!({"digest":format!("sha256:{}","a".repeat(64))});
    let record = |root: &Path, series: &str, second, fact| {
        deployment(
            &repo,
            root,
            series,
            json!({
                "series":series,"item":"i1","deliverable":"pair","destination":"test","observer":"observer","basis":"log",
                "at":format!("2026-01-01T00:00:{second:02}Z"),"fact":fact
            }),
        )
    };
    let partner = record(
        &other,
        &remote,
        1,
        json!({"required":{"expected":digest,"restart":false}}),
    );
    let intent = record(
        &repo.root,
        &local,
        1,
        json!({"required":{"expected":digest,"restart":false,"partner":partner}}),
    );
    let measure = |file: &str, id: &str| json!({"file":file,"requirement":id,"outcome":"measured","resolved":"test","installed":digest});
    let remote_fact = json!({"observed":measure(&remote,&partner)});
    let peer = record(&other, &remote, 2, remote_fact.clone());
    let mut host = measure(&local, &intent);
    record(&repo.root, &local, 3, json!({"observed":host}));
    let read = || {
        json_stdout(
            repo.arc(&repo.root)
                .args(["milestone", ms.trim(), "--settlement", "--json"]),
        )
    };
    assert_eq!(
        read()["deployments"][0]["compatibility"],
        "missing-compatibility"
    );
    host["compatibility"] = json!({"observation":peer,"witness":"transition-1"});
    record(&repo.root, &local, 4, json!({"observed":host}));
    let doc = read();
    assert_eq!(doc["deployments"][0]["compatibility"], "witnessed");
    assert_eq!(doc["deployments"][1]["status"], "observed");
    assert_eq!(doc["partial"], false);
    let single =
        json_stdout(
            repo.arc(&repo.root)
                .args(["series", &local, "--settlement", "--json"]),
        );
    assert_eq!(
        single["deployments"][0]["compatibility"],
        "partner-unavailable"
    );
    record(&other, &remote, 5, remote_fact);
    assert_eq!(
        read()["deployments"][0]["compatibility"],
        "outdated-compatibility"
    );
    let path = journal_dir(&repo, &other).join(&remote);
    let body = fs::read_to_string(&path).unwrap();
    fs::write(
        path,
        body.replace("private installation notes", "other text"),
    )
    .unwrap();
    assert_eq!(read()["deployments"][1]["status"], "unverifiable");
    assert_eq!(
        read()["deployments"][0]["compatibility"],
        "unconfirmed-pair"
    );
}

/// A cited after-integration result is supporting evidence only for the exact
/// linked revision and tree. It cannot replace the runtime observation.
#[test]
fn deployment_checks_the_cited_after_integration_receipt() {
    use serde_json::json;
    let repo = Repo::new();
    let root = &repo.root;
    let series = start(&repo, root, "shipped", &["CLI"]);
    let arc = |args: &[&str]| stdout(repo.arc(root).args(args));
    let id = opened_change_id(&arc(&[
        "begin",
        "command",
        "--no-worktree",
        "--item",
        "shipped:i1",
    ]));
    repo.commit(root, "marker", "ok", "feat: command");
    arc(&["snapshot", &id]);
    git(root, &["update-ref", "refs/heads/master", "HEAD"]);
    arc(&["close", &id, "--assert-integrated", "HEAD"]);
    let tip = repo.head(root);
    for (result, code) in [("pass", 0), ("fail", 1)] {
        repo.arc(root)
            .args([
                "verify",
                &id,
                "--attest",
                "--after-integration",
                "--command",
                "test -f marker",
                "--result",
                result,
                "--tested-revision",
                &tip,
                "--execution-host",
                "ci",
                "--runner",
                "fixture",
            ])
            .assert()
            .code(code);
    }
    let read = || {
        json_stdout(
            repo.arc(root)
                .args(["progress", &series, "--settlement", "--json"]),
        )
    };
    let before = read();
    let change = &before["changes"][0];
    let receipts = &change["after_integration"];
    let build = json!({"git":{"repository":change["repository"],"revision":tip,"tree":receipts[0]["tree"],"clean":true}});
    let record = |second, fact| {
        deployment(
            &repo,
            root,
            &series,
            json!({
                "series":series,"item":"i1","deliverable":"cli","destination":"tool","at":format!("2026-01-01T00:00:{second:02}Z"),"observer":"tester","basis":"log","fact":fact
            }),
        )
    };
    let requirement = record(1, json!({"required":{"expected":build,"restart":false}}));
    assert_eq!(read()["deployments"][0]["status"], "missing");
    for (second, receipt, expected) in [
        (2, &receipts[1], "unverifiable-receipt"),
        (3, &receipts[0], "observed"),
    ] {
        record(
            second,
            json!({"observed":{"file":series,"requirement":requirement,"outcome":"measured","resolved":"tool","installed":build,"after_integration":receipt["event_id"]}}),
        );
        assert_eq!(read()["deployments"][0]["status"], expected);
    }
    assert_eq!(read()["changes"], before["changes"]);
}

fn settlement(repo: &Repo, root: &str) -> serde_json::Value {
    let route = if root.ends_with("-milestone.md") {
        "milestone"
    } else {
        "progress"
    };
    json_stdout(
        repo.arc(&repo.root)
            .args([route, root, "--settlement", "--json"]),
    )
}

fn declaration(repo: &Repo, cwd: &Path, file: &str, item: &str, fact: serde_json::Value) -> String {
    deployment(
        repo,
        cwd,
        file,
        serde_json::json!({
            "series":file,"item":item,"deliverable":"thing","destination":"local","observer":"tester",
            "basis":"report","at":"2026-01-01T00:00:01Z","fact":fact
        }),
    )
}

fn scope_reference(
    repo: &Repo,
    cwd: &Path,
    file: &str,
    root: &str,
    target: &str,
    suffix: &str,
) -> String {
    let view = json_stdout(repo.arc(cwd).args([
        "journal",
        "reconcile",
        target.split('#').next().unwrap(),
        "--json",
    ]));
    stdout(
        repo.arc(cwd)
            .args([
                "journal",
                "evidence",
                file,
                "--relation",
                "supports",
                "--ref",
                target,
                "--basis",
                view["items"][0]["body_digest"].as_str().unwrap(),
                "--portion",
                &format!("arc-settlement/1 {root}{suffix}"),
                "--reason",
                "private rationale",
                "--actor",
                "operator",
                "--body-file",
                "-",
            ])
            .write_stdin("private citation"),
    )
    .split_whitespace()
    .last()
    .unwrap()
    .into()
}

fn judgment(doc: &serde_json::Value, project: usize, verdict: &str, exceptions: &[&str]) -> String {
    let carry: Vec<_> = doc["obligations"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|o| o["project"] == project && exceptions.iter().any(|kind| o["kind"] == *kind))
        .map(|o| &o["exception"])
        .collect();
    serde_json::json!({"settlement":{"project":project,"basis":doc["conclusion"]["basis"],"verdict":verdict,"carry":carry}}).to_string()
}

fn decide(repo: &Repo, cwd: &Path, source: &str, root: &str, topic: &str, content: &str) -> String {
    let decision = stdout(
        repo.arc(cwd)
            .args([
                "journal",
                "decision",
                topic,
                "--no-scaffold",
                "--actor",
                "operator",
                "--body-file",
                "-",
            ])
            .write_stdin(content.to_owned()),
    );
    let file = Path::new(decision.trim())
        .file_name()
        .unwrap()
        .to_str()
        .unwrap();
    scope_reference(repo, cwd, source, root, file, "")
}

fn withdraw(repo: &Repo, cwd: &Path, file: &str, id: &str) {
    stdout(
        repo.arc(cwd)
            .args([
                "journal",
                "retract",
                file,
                "--target",
                id,
                "--body-file",
                "-",
            ])
            .write_stdin("private withdrawal"),
    );
}

#[test]
fn settlement_requires_exact_exclusions_and_invalidates_changed_intent() {
    let repo = Repo::new();
    let cwd = &repo.root;
    let plan = write_journal_artifact(&repo, cwd, "plan", "promise", "# Original\n");
    let file = progress(
        &repo,
        cwd,
        &[
            "start",
            "deliver",
            "--title",
            "Deliver",
            "--follows",
            &plan,
            "--item",
            "A",
            "--item",
            "B",
        ],
    );
    let file = file.lines().next().unwrap();
    let read = || settlement(&repo, file);
    let by = write_journal_artifact(
        &repo,
        cwd,
        "conclusion",
        "claim",
        "# Everything is complete\n",
    );
    progress(&repo, cwd, &["done", file, "i1", "--by", &by]);
    progress(&repo, cwd, &["drop", file, "i2", "--reason", "removed"]);
    declaration(&repo, cwd, file, "i1", "not-applicable".into());
    let doc = read();
    assert_eq!(doc["conclusion"]["whole"], "open");
    let first = decide(
        &repo,
        cwd,
        file,
        file,
        "partial",
        &judgment(&doc, 0, "accept", &[]),
    );
    assert_eq!(read()["coverage_judgment"], "accepted");
    assert_eq!(read()["conclusion"]["local"], "open");
    let second = decide(
        &repo,
        cwd,
        file,
        file,
        "scoped",
        &judgment(&doc, 0, "accept", &["exclusion"]),
    );
    assert_eq!(read()["coverage_judgment"], "conflicting");
    withdraw(&repo, cwd, file, &first);
    assert_eq!(read()["conclusion"]["complete"], true);
    let before = report(&repo, cwd, &[file]);
    start(&repo, cwd, "unrelated", &["Unlinked"]);
    assert_eq!(read()["conclusion"]["complete"], true);
    fs::write(journal_dir(&repo, cwd).join(&plan), "# Amended\n").unwrap();
    let stale = read();
    assert_eq!(stale["coverage_judgment"], "stale");
    assert_eq!(stale["conclusion"]["whole"], "open");
    assert_ne!(doc["conclusion"]["basis"], stale["conclusion"]["basis"]);
    withdraw(&repo, cwd, file, &second);
    assert_eq!(read()["coverage_judgment"], "missing");
    assert_eq!(before, report(&repo, cwd, &[file]));
    let plain = progress(&repo, cwd, &[file, "--settlement", "--plain"]);
    assert!(plain.contains("withdrawn") && !plain.contains("private"));
}

#[test]
fn settlement_binds_delegation_to_the_exact_standing_answer() {
    let repo = Repo::new();
    let cwd = &repo.root;
    let file = start(&repo, cwd, "delivery", &["A"]);
    let by = write_journal_artifact(&repo, cwd, "conclusion", "claim", "# Result\n");
    progress(&repo, cwd, &["done", &file, "i1", "--by", &by]);
    declaration(&repo, cwd, &file, "i1", "not-applicable".into());
    let read = || settlement(&repo, &file);
    let choice = judgment(&read(), 0, "accept", &[]);
    let no_authority = write_journal_artifact(&repo, cwd, "decision", "stranger", &choice);
    let unsupported = scope_reference(&repo, cwd, &file, &file, &no_authority, "");
    assert_eq!(read()["coverage_judgment"], "unconfirmed");
    withdraw(&repo, cwd, &file, &unsupported);
    let (_, discussion) = journal_artifact(&repo, "review-scope", "discussion", "# Scope\n");
    stdout(
        repo.arc(cwd)
            .args([
                "journal",
                "question",
                &discussion,
                "--actor",
                "operator",
                "--placement",
                "opening",
                "--settle-by",
                "delegate",
                "--delegate",
                "Lead",
                "--option",
                &choice,
                "--option",
                "decline",
                "--body-file",
                "-",
            ])
            .write_stdin("Settle the named scope?"),
    );
    let view = json_stdout(
        repo.arc(cwd)
            .args(["journal", "discussion", &discussion, "--json"]),
    );
    let q = view["questions"][0]["id"].as_str().unwrap();
    let answer = |actor| {
        stdout(
            repo.arc(cwd)
                .args([
                    "journal",
                    "answer",
                    &discussion,
                    "--question",
                    q,
                    "--option",
                    &choice,
                    "--actor",
                    actor,
                    "--body-file",
                    "-",
                ])
                .write_stdin("private answer"),
        );
        let events = journal_event_log(&journal_dir(&repo, cwd));
        let digest = events
            .iter()
            .rev()
            .find(|e| e["event"] == "answer")
            .unwrap()["digest"]
            .as_str()
            .unwrap();
        scope_reference(
            &repo,
            cwd,
            &file,
            &file,
            &format!("{discussion}#{q}"),
            &format!(" {digest}"),
        )
    };
    let wrong = answer("Other");
    assert_eq!(read()["conclusion"]["local"], "open");
    withdraw(&repo, cwd, &file, &wrong);
    withdraw(&repo, cwd, &discussion, &format!("answer:{q}"));
    let right = answer("Lead");
    let accepted = read();
    assert_eq!(accepted["conclusion"]["whole"], "ready", "{accepted}");
    assert!(accepted["judgments"]
        .as_array()
        .unwrap()
        .iter()
        .any(|j| j["authority"] == "delegate" && j["author"]["actor"] == "Lead"));
    withdraw(&repo, cwd, &discussion, &format!("answer:{q}"));
    let withdrawn = read();
    assert_eq!(withdrawn["conclusion"]["whole"], "open");
    assert!(withdrawn.to_string().contains("answer withdrawn"));
    assert!(!withdrawn.to_string().contains("private answer"));
    withdraw(&repo, cwd, &file, &right);
    let fresh = answer("Lead");
    assert_eq!(read()["conclusion"]["complete"], true);
    withdraw(&repo, cwd, &file, &fresh);
    assert_eq!(read()["conclusion"]["local"], "open");
}

#[test]
fn settlement_separates_acknowledged_transfer_from_partner_completion() {
    use serde_json::json;
    let repo = Repo::new();
    let cwd = &repo.root;
    let remote = sibling_project(&repo, "peer");
    let local = start(&repo, cwd, "local", &["Transfer", "Host"]);
    let peer = start(&repo, &remote, "other", &["Outside scope"]);
    progress(
        &repo,
        cwd,
        &[
            "transfer",
            &local,
            "i1",
            "--to",
            &format!("peer::{peer}"),
            "--reason",
            "other owner",
        ],
    );
    let ms = stdout(
        repo.arc(cwd)
            .args(["milestone", "start", "release", "--title", "Release"]),
    );
    let ms = ms.trim();
    stdout(
        repo.arc(cwd)
            .args(["milestone", "track", "add", ms, &local]),
    );
    let by = write_journal_artifact(&repo, &remote, "conclusion", "claim", "# Delivered\n");
    progress(&repo, &remote, &["done", &peer, "i2", "--by", &by]);
    let build = json!({"digest":format!("sha256:{}","a".repeat(64))});
    let target = declaration(
        &repo,
        &remote,
        &peer,
        "i2",
        json!({"required":{"expected":build,"restart":false}}),
    );
    let host_by = write_journal_artifact(&repo, cwd, "conclusion", "host-done", "# Delivered\n");
    progress(&repo, cwd, &["done", &local, "i2", "--by", &host_by]);
    let requirement = declaration(
        &repo,
        cwd,
        &local,
        "i2",
        json!({"required":{"expected":build,"restart":false,"partner":target}}),
    );
    let measure = |at: &str, compatibility: Option<serde_json::Value>| {
        deployment(
            &repo,
            cwd,
            &local,
            json!({
                "series":local,"item":"i2","deliverable":"thing","destination":"local",
                "observer":"tester","basis":"report","at":at,
                "fact":{"observed":{"file":local,"requirement":requirement,"outcome":"measured",
                    "resolved":"local","installed":build,"compatibility":compatibility}}
            }),
        )
    };
    measure("2026-01-01T00:00:02Z", None);
    stdout(
        repo.arc(cwd)
            .args(["milestone", "close", ms, "--note", "Claimed finished"]),
    );
    let read = || settlement(&repo, ms);
    let initial = read();
    assert_eq!(initial["items"].as_array().unwrap().len(), 3);
    let local_judgment = judgment(&initial, 0, "accept", &["handoff", "compatibility"]);
    decide(&repo, cwd, &local, ms, "host", &local_judgment);
    assert_eq!(read()["conclusion"]["local"], "open");
    let ack = decide(
        &repo,
        &remote,
        &peer,
        ms,
        "take",
        &judgment(&initial, 1, "acknowledge", &[]),
    );
    let acknowledged = read();
    assert_eq!(
        acknowledged["conclusion"]["local"], "ready-with-carry",
        "{acknowledged}"
    );
    assert_eq!(acknowledged["conclusion"]["whole"], "open");
    withdraw(&repo, &remote, &peer, &ack);
    let reject = decide(
        &repo,
        &remote,
        &peer,
        ms,
        "refuse",
        &judgment(&initial, 1, "reject", &[]),
    );
    assert_eq!(read()["conclusion"]["local"], "open");
    assert_eq!(read()["projects"][1]["judgment"], "rejected");
    withdraw(&repo, &remote, &peer, &reject);
    decide(
        &repo,
        &remote,
        &peer,
        ms,
        "accept",
        &judgment(&initial, 1, "accept", &[]),
    );
    assert_eq!(read()["conclusion"]["whole"], "open");
    assert_eq!(read()["conclusion"]["local"], "ready-with-carry");
    let observed = deployment(
        &repo,
        &remote,
        &peer,
        json!({"series":peer,"item":"i2","deliverable":"thing",
        "destination":"local","observer":"tester","basis":"report","at":"2026-01-01T00:00:02Z",
        "fact":{"observed":{"file":peer,"requirement":target,"outcome":"measured","installed":build,"resolved":"local"}}}),
    );
    assert_eq!(
        read()["deployments"][0]["compatibility"],
        "missing-compatibility"
    );
    assert_eq!(read()["conclusion"]["whole"], "open");
    measure(
        "2026-01-01T00:00:03Z",
        Some(json!({"observation":observed,"witness":"paired"})),
    );
    let complete = read();
    assert_eq!(complete["conclusion"]["complete"], true, "{complete}");
    assert_eq!(complete["conclusion"]["whole"], "ready");
    withdraw(&repo, &remote, &peer, &observed);
    assert_eq!(read()["conclusion"]["whole"], "open");
    withdraw(&repo, &remote, &peer, &target);
    assert_eq!(read()["coverage_judgment"], "stale");
}

#[test]
fn settlement_discharge_keeps_the_independent_deferred_finding() {
    let repo = Repo::new();
    let cwd = &repo.root;
    fs::create_dir_all(cwd.join(".arc")).unwrap();
    repo.commit(
        cwd,
        ".arc/policy.toml",
        "[policy]\nforbid_self_approval=true\n",
        "policy: separate reviewers",
    );
    let file = start(&repo, cwd, "joint", &["One", "Two"]);
    start(&repo, cwd, "backlog", &["Follow up"]);
    let (change, wt, _) = change_with_patchset(&repo, "shared");
    for item in ["i1", "i2"] {
        progress(&repo, cwd, &["link", &file, item, &change]);
        declaration(&repo, cwd, &file, item, "not-applicable".into());
    }
    stdout(repo.arc(&wt).args([
        "rounds",
        "finding",
        &change,
        "--summary",
        "Future investigation",
    ]));
    let findings = json_stdout(
        repo.arc(&wt)
            .args(["findings", &change, "--format", "json"]),
    );
    let id = findings["findings"][0]["id"].as_str().unwrap();
    stdout(repo.arc(&wt).args([
        "resolve",
        &change,
        id,
        "--status",
        "deferred",
        "--to",
        "backlog:i1",
    ]));
    stdout(repo.arc(&wt).args([
        "integrate",
        &change,
        "--debt",
        "fixture",
        "--importance",
        "low",
    ]));
    let dispatch = |subject: &str| {
        stdout(repo.arc(cwd).args([
            "run",
            "dispatch",
            "--route",
            "r",
            "--worktree",
            "w",
            "--change",
            subject,
        ]))
        .lines()
        .find_map(|line| line.strip_prefix("event: "))
        .unwrap()
        .to_owned()
    };
    let deferred = repo.home.join("deferred.json");
    fs::write(
        &deferred,
        r#"[{"id":"def-open","summary":"private issue","why":"future scope"}]"#,
    )
    .unwrap();
    for subject in [change.as_str(), "unrelated"] {
        stdout(
            repo.arc(cwd)
                .args([
                    "run",
                    "end",
                    &dispatch(subject),
                    "--outcome",
                    "completed",
                    "--deferred-json",
                ])
                .arg(&deferred),
        );
    }
    let read = || settlement(&repo, &file);
    let before = read();
    let rows = |doc: &serde_json::Value, kind: &str| {
        doc["obligations"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|o| o["kind"] == kind)
            .cloned()
            .collect::<Vec<_>>()
    };
    let debts = rows(&before, "review-debt");
    assert_eq!(debts.len(), 1, "{before}");
    assert_eq!(debts[0]["items"].as_array().unwrap().len(), 2);
    assert_eq!(debts[0]["standing"], "owed");
    assert_eq!(
        before["changes"][0]["review_waiver"],
        debts[0]["subject"]["event"]
    );
    assert_eq!(debts[0]["subject"]["importance"]["rank"], "low");
    assert_eq!(rows(&before, "review-finding")[0]["standing"], "deferred");
    decide(
        &repo,
        cwd,
        &file,
        &file,
        "carry",
        &judgment(
            &before,
            0,
            "accept",
            &["proof", "review-debt", "review-finding", "worker-finding"],
        ),
    );
    let approved = read();
    assert_eq!(
        approved["conclusion"]["local"], "ready-with-carry",
        "{approved}"
    );
    assert_eq!(approved["conclusion"]["complete"], false);
    assert_eq!(
        json_stdout(repo.arc(cwd).args(["status", &change, "--json"]))["debt_outstanding"],
        true
    );
    stdout(repo.arc(cwd).env("ARC_ACTOR", "Auditor").args([
        "audit",
        &change,
        "--verdict",
        "approved",
    ]));
    let after = read();
    let debts = rows(&after, "review-debt");
    assert_eq!(debts[0]["standing"], "discharged");
    assert!(debts[0]["subject"]["discharge"].is_string());
    assert_eq!(debts[0]["carried"], false);
    let findings = rows(&after, "review-finding");
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0]["carried"], true);
    assert!(findings[0]["subject"]["home"].to_string().contains(":i1"));
    assert_eq!(after["conclusion"]["local"], "ready-with-carry");
    let workers = rows(&after, "worker-finding");
    assert_eq!(workers.len(), 1);
    assert_eq!(workers[0]["carried"], true);
    assert_eq!(workers[0]["items"].as_array().unwrap().len(), 2);
    assert!(!after.to_string().contains("private issue"));
    stdout(repo.arc(cwd).args([
        "run",
        "end",
        &dispatch(&change),
        "--outcome",
        "completed",
        "--collects",
        "def-open",
    ]));
    let collected = read();
    assert!(rows(&collected, "worker-finding").is_empty());
    assert_eq!(
        rows(&collected, "review-finding")[0]["standing"],
        "deferred"
    );
}

/// Claim: default `arc progress list` (and bare `arc progress`) shows active
/// incomplete series in full and collapses each 100%-complete unretired series
/// to one compact line with an `arc progress retire <series>` hint, while
/// `--all`, `--plain`, named `arc progress <series>`, and `arc-progress/1` JSON
/// preserve every item in full.
#[test]
fn progress_list_collapses_complete_unretired_series_by_default_and_keeps_json_full() {
    let repo = Repo::new();
    let complete = start(
        &repo,
        &repo.root,
        "finished",
        &["First done", "Second done"],
    );
    progress(&repo, &repo.root, &["done", "finished", "i1"]);
    progress(&repo, &repo.root, &["done", "finished", "i2"]);
    let active = start(&repo, &repo.root, "ongoing", &["Still open", "Done step"]);
    progress(&repo, &repo.root, &["done", "ongoing", "i2"]);

    // Default `arc progress list` and bare `arc progress` agree, collapse the
    // 100%-complete unretired series with a retire hint, and keep the active
    // incomplete series in full.
    let listed = progress(&repo, &repo.root, &["list"]);
    let bare = progress(&repo, &repo.root, &[]);
    assert_eq!(listed, bare);
    assert!(
        listed.contains(
            "✓ finished  2 of 2 · 100%  complete — arc progress retire finished (or pass --all)"
        ),
        "{listed}"
    );
    assert!(
        !listed.contains("First done") && !listed.contains("Second done"),
        "collapsed 100%-complete series should omit item lines:\n{listed}"
    );
    assert!(
        listed.contains("Still open") && listed.contains("Done step"),
        "incomplete active series should stay expanded:\n{listed}"
    );

    // `--all` expands the 100%-complete series on both `list` and bare `progress`.
    let listed_all = progress(&repo, &repo.root, &["list", "--all"]);
    let bare_all = progress(&repo, &repo.root, &["--all"]);
    assert_eq!(listed_all, bare_all);
    assert!(
        listed_all.contains("First done") && listed_all.contains("Second done"),
        "`--all` should expand complete series:\n{listed_all}"
    );
    assert!(
        !listed_all.contains("arc progress retire finished"),
        "`--all` should not show collapsed retire hint:\n{listed_all}"
    );

    // Named `arc progress <series>` and `--plain` still expand every item.
    let named = progress(&repo, &repo.root, &["finished"]);
    assert!(
        named.contains("First done") && named.contains("Second done"),
        "named series read should stay expanded:\n{named}"
    );
    let plain = progress(&repo, &repo.root, &["list", "--plain"]);
    assert!(
        plain.contains("First done") && plain.contains("Second done"),
        "`--plain` should preserve every recorded fact:\n{plain}"
    );

    // `arc-progress/1` JSON remains full and unchanged.
    let json = report(&repo, &repo.root, &["list"]);
    assert_eq!(json["schema"], "arc-progress/1", "{json}");
    let complete_json = series(&json, &complete);
    assert_eq!(complete_json["counts"]["percent"], 100, "{complete_json}");
    assert_eq!(
        complete_json["items"].as_array().unwrap().len(),
        2,
        "{complete_json}"
    );
    let active_json = series(&json, &active);
    assert_eq!(
        active_json["items"].as_array().unwrap().len(),
        2,
        "{active_json}"
    );
}

/// Claim: bare `arc progress` (and `arc progress list`) orders active series
/// newest-activity-first (across journal events and linked changes), separates
/// and collapses all `0 open` && `0 in_flight` unretired series (including
/// 100%-complete, `closed > 0`, and `items == 0`) into a `ready to retire`
/// section after active work, and folds settled rows in multi-series default
/// output while `--all`, named `<series>`, `--plain`, and `arc-progress/1`
/// JSON preserve every series and item in full.
#[test]
fn progress_orders_newest_activity_first_separates_retire_candidates_and_folds_settled_rows() {
    let repo = Repo::new();
    let dir = journal_dir(&repo, &repo.root);

    // 1. `older-active`: started first, has 1 settled (`done`), 1 open, and 1 linked change.
    let older_active = start(
        &repo,
        &repo.root,
        "older-active",
        &["Older settled step", "Older open step", "Older linked step"],
    );
    progress(&repo, &repo.root, &["done", "older-active", "i1"]);

    // 2. `empty-series`: 0 items (`items == 0`, `0 open`, `0 in_flight`).
    let empty_series = start(&repo, &repo.root, "empty-series", &[]);

    // 3. `closed-only`: 1 done + 1 linked to an abandoned change (`closed == 1`, `0 open`, `0 in_flight`).
    let closed_only = start(
        &repo,
        &repo.root,
        "closed-only",
        &["Closed series done", "Closed series abandoned"],
    );
    progress(&repo, &repo.root, &["done", "closed-only", "i1"]);
    let abandoned = begin_change(&repo, "drop-work", None);
    progress(
        &repo,
        &repo.root,
        &["link", "closed-only", "i2", &abandoned],
    );
    stdout(
        repo.arc(&repo.root)
            .args(["close", &abandoned, "--abandoned"]),
    );

    // 4. `complete-only`: 100% complete unretired series.
    let complete_only = start(&repo, &repo.root, "complete-only", &["Finished item"]);
    progress(&repo, &repo.root, &["done", "complete-only", "i1"]);

    // 5. `newer-active`: started after `older-active`, has 2 settled (`done` + `dropped`) + 1 open.
    let newer_active = start(
        &repo,
        &repo.root,
        "newer-active",
        &["Newer done step", "Newer dropped step", "Newer open step"],
    );
    progress(&repo, &repo.root, &["done", "newer-active", "i1"]);
    progress(
        &repo,
        &repo.root,
        &["drop", "newer-active", "i2", "--reason", "out of scope"],
    );

    // Rewrite journal event timestamps so `newer-active` has newer journal events
    // than `older-active` (e.g. 2026-01-01..2026-01-05), while every series is
    // deterministically separated in time.
    let events_path = dir.join("events.jsonl");
    let raw = fs::read_to_string(&events_path).unwrap();
    let mut rewritten = String::new();
    for line in raw.lines() {
        let mut ev: serde_json::Value = serde_json::from_str(line).unwrap();
        let ts = match ev["file"].as_str() {
            Some(f) if f == older_active => "2026-01-01T00:00:00Z",
            Some(f) if f == empty_series => "2026-01-02T00:00:00Z",
            Some(f) if f == closed_only => "2026-01-03T00:00:00Z",
            Some(f) if f == complete_only => "2026-01-04T00:00:00Z",
            Some(f) if f == newer_active => "2026-01-05T00:00:00Z",
            _ => "2026-01-01T00:00:00Z",
        };
        ev["ts"] = serde_json::json!(ts);
        rewritten.push_str(&serde_json::to_string(&ev).unwrap());
        rewritten.push('\n');
    }
    fs::write(&events_path, rewritten).unwrap();

    // Now link a fresh open change to `older-active:i3` (its ledger event timestamp
    // is `now` > 2026-01-05), making `older-active` the newest-activity series
    // even though it was started first!
    let linked = begin_change(&repo, "fresh-touch", None);
    progress(&repo, &repo.root, &["link", "older-active", "i3", &linked]);
    // Keep the `item-linked` journal event backdated too so this proves linked-change
    // activity alone drives newest-activity-first ordering.
    let raw = fs::read_to_string(&events_path).unwrap();
    let mut backdated = String::new();
    for line in raw.lines() {
        let mut ev: serde_json::Value = serde_json::from_str(line).unwrap();
        if ev["file"].as_str() == Some(older_active.as_str()) {
            ev["ts"] = serde_json::json!("2026-01-01T00:00:00Z");
        }
        backdated.push_str(&serde_json::to_string(&ev).unwrap());
        backdated.push('\n');
    }
    fs::write(&events_path, backdated).unwrap();

    let bare = progress(&repo, &repo.root, &[]);
    let listed = progress(&repo, &repo.root, &["list"]);
    assert_eq!(bare, listed);

    // 1. Active series come first in newest-activity-first order:
    //    `older-active` (fresh linked change) precedes `newer-active` (2026-01-05),
    //    and both precede the separated `ready to retire` section.
    let pos_older = bare.find("older-active").expect(&bare);
    let pos_newer = bare.find("newer-active").expect(&bare);
    let pos_retire = bare.find("── ready to retire (3)").expect(&bare);
    let pos_complete = bare.find("complete-only").expect(&bare);
    let pos_closed = bare.find("closed-only").expect(&bare);
    let pos_empty = bare.find("empty-series").expect(&bare);
    assert!(
        pos_older < pos_newer && pos_newer < pos_retire,
        "expected newest-activity active series before retire candidates:\n{bare}"
    );
    assert!(
        pos_retire < pos_complete && pos_retire < pos_closed && pos_retire < pos_empty,
        "expected all 0-open/0-in-flight series inside ready-to-retire section:\n{bare}"
    );

    // 2. All three retire candidates collapse with retire hints and hide their items.
    assert!(
        bare.contains("arc progress retire complete-only (or pass --all)"),
        "{bare}"
    );
    assert!(
        bare.contains("arc progress retire closed-only (or pass --all)"),
        "{bare}"
    );
    assert!(
        bare.contains("arc progress retire empty-series (or pass --all)"),
        "{bare}"
    );
    assert!(
        !bare.contains("Finished item")
            && !bare.contains("Closed series done")
            && !bare.contains("Closed series abandoned"),
        "collapsed retire candidates should omit item rows:\n{bare}"
    );

    // 3. Active series keep open/in-flight rows visible and fold settled rows.
    assert!(
        bare.contains("Older open step")
            && bare.contains("Older linked step")
            && bare.contains("Newer open step"),
        "open and in-flight items must remain visible:\n{bare}"
    );
    assert!(
        !bare.contains("Older settled step")
            && !bare.contains("Newer done step")
            && !bare.contains("Newer dropped step"),
        "settled items should fold in multi-series bare listing:\n{bare}"
    );
    assert!(
        bare.contains("... 1 settled item hidden (1 done) — pass older-active or --all to show"),
        "{bare}"
    );
    assert!(
        bare.contains(
            "... 2 settled items hidden (1 done, 1 dropped) — pass newer-active or --all to show"
        ),
        "{bare}"
    );

    // 4. `--all`, named `<series>`, `--plain`, and `--json` preserve every detail.
    let all = progress(&repo, &repo.root, &["--all"]);
    assert!(
        all.contains("Older settled step")
            && all.contains("Newer done step")
            && all.contains("Newer dropped step")
            && all.contains("Finished item")
            && all.contains("Closed series abandoned"),
        "`--all` must expand all series and settled items:\n{all}"
    );
    assert!(
        !all.contains("ready to retire") && !all.contains("settled item"),
        "`--all` must not collapse or fold:\n{all}"
    );

    let named = progress(&repo, &repo.root, &["newer-active"]);
    assert!(
        named.contains("Newer done step")
            && named.contains("Newer dropped step")
            && named.contains("Newer open step"),
        "named series read must show all items:\n{named}"
    );

    let plain = progress(&repo, &repo.root, &["--plain"]);
    assert!(
        plain.contains("Older settled step")
            && plain.contains("Newer dropped step")
            && plain.contains("Closed series abandoned"),
        "`--plain` must show all items:\n{plain}"
    );

    let json = report(&repo, &repo.root, &[]);
    assert_eq!(json["schema"], "arc-progress/1", "{json}");
    let files: Vec<&str> = json["series"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["file"].as_str().unwrap())
        .collect();
    // `older-active` (linked change opened last, at `now`) ->
    // `closed-only` (linked change abandoned at `now`, just before `fresh-touch`) ->
    // `newer-active` (2026-01-05) -> `complete-only` (2026-01-04) -> `empty-series` (2026-01-02).
    assert_eq!(
        files,
        vec![
            older_active.as_str(),
            closed_only.as_str(),
            newer_active.as_str(),
            complete_only.as_str(),
            empty_series.as_str(),
        ],
        "JSON series order should be newest-activity-first: {json}"
    );
    assert_eq!(
        series(&json, &newer_active)["items"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
}

#[test]
fn t3_advisory_delegates_surface_for_in_flight_items_and_stay_silent_outside_t3() {
    let repo = Repo::new();
    let t3_home = repo.home.join("t3-store");
    let env_id = "33333333-4444-4555-8666-777777777777";
    let file = start(&repo, &repo.root, "t3-prog", &["Ship T3 bridge"]);

    write_t3_delegate_fixture(
        &t3_home,
        Some(env_id),
        &[
            ("lead-prog", "Lead progress", "codex", "lead-prog-sess"),
            ("child-prog", "Child progress", "codex", "child-prog-sess"),
        ],
        &[T3FixtureDelegate {
            subagent_id: "sub-prog-1",
            thread_id: "lead-prog",
            child_thread_id: Some("child-prog"),
            origin: "app_owned",
            status: "running",
            driver: "codex",
        }],
    );

    let begin_out = stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "codex")
            .env("ARC_SESSION", "lead-prog-sess")
            .args(["begin", "prog-t3-change"]),
    );
    let change = begin_out
        .lines()
        .find_map(|line| line.strip_prefix("change: "))
        .unwrap()
        .to_string();
    let wt = repo.home.join(".worktrees").join("repo-prog-t3-change");
    repo.commit(&wt, "prog-t3.txt", "prog\n", "test: seed prog-t3");
    let _ = stdout(
        repo.arc(&wt)
            .env("ARC_HARNESS", "codex")
            .env("ARC_SESSION", "lead-prog-sess")
            .args(["snapshot", &change]),
    );
    progress(&repo, &repo.root, &["link", &file, "i1", &change]);

    let dispatched = stdout(repo.arc(&repo.root).args([
        "run",
        "dispatch",
        "--route",
        "codex:gpt-5.6-luna#high",
        "--worktree",
        wt.to_str().unwrap(),
        "--change",
        &change,
    ]));
    let dispatch_id = dispatched
        .lines()
        .find_map(|line| line.strip_prefix("event: "))
        .unwrap()
        .to_string();

    // Outside T3, arc progress stays silent with no t3_delegates field.
    let no_t3_json = report(&repo, &repo.root, &[&file]);
    let no_t3_item = &series(&no_t3_json, &file)["items"][0];
    assert!(no_t3_item.get("t3_delegates").is_none(), "{no_t3_item}");
    let no_t3_text = progress(&repo, &repo.root, &[&file]);
    assert!(!no_t3_text.contains("t3 delegate"), "{no_t3_text}");

    // With T3 store present, in-flight item surfaces non-authoritative count and bind hint.
    let child_link = format!("t3-thread://v2/{env_id}/child-prog");
    let expected_hint = format!("arc run bind {dispatch_id} --t3 {child_link}");
    let with_t3_json = json_stdout(
        repo.arc(&repo.root)
            .env("T3CODE_HOME", &t3_home)
            .args(["progress", &file, "--json"]),
    );
    assert_eq!(with_t3_json["schema"], "arc-progress/1");
    let with_t3_item = &series(&with_t3_json, &file)["items"][0];
    let adv = &with_t3_item["t3_delegates"];
    assert_eq!(adv["authoritative"], false, "{with_t3_item}");
    assert_eq!(adv["basis"], "t3-projection", "{with_t3_item}");
    assert_eq!(adv["unbound_count"], 1, "{with_t3_item}");
    assert_eq!(adv["active_count"], 1, "{with_t3_item}");
    assert_eq!(adv["bind_hint"], expected_hint, "{with_t3_item}");

    let with_t3_text = stdout(
        repo.arc(&repo.root)
            .env("T3CODE_HOME", &t3_home)
            .args(["progress", &file]),
    );
    assert!(
        with_t3_text.contains("1 t3 delegate unbound (1 active)"),
        "{with_t3_text}"
    );
    assert!(with_t3_text.contains(&expected_hint), "{with_t3_text}");

    // Once bound via --t3, t3_delegates disappears.
    repo.arc(&repo.root)
        .env("T3CODE_HOME", &t3_home)
        .args(["run", "bind", &dispatch_id, "--t3", &child_link])
        .assert()
        .success();
    let after_json = json_stdout(
        repo.arc(&repo.root)
            .env("T3CODE_HOME", &t3_home)
            .args(["progress", &file, "--json"]),
    );
    let after_item = &series(&after_json, &file)["items"][0];
    assert!(after_item.get("t3_delegates").is_none(), "{after_item}");
}
