use super::common::*;
use serde_json::{json, Value};
use std::collections::BTreeMap;

fn bind(repo: &Repo, name: &str) -> (PathBuf, PathBuf) {
    let anchor = repo.home.join(name);
    fs::create_dir_all(&anchor).unwrap();
    let dir = stdout(repo.arc(&anchor).args(["journal", "bind"]));
    (anchor, PathBuf::from(dir.trim()))
}

fn feedback(repo: &Repo, name: &str, key: &str, route: &str, session: &str, item: &str) -> Value {
    json_stdout(
        repo.arc(&repo.home)
            .args([
                "feedback",
                name,
                "--json",
                "--key",
                key,
                "--route",
                route,
                "--source",
                &format!("harness=tool session={session} ts=2026-01-01T00:00:00Z"),
                "--item-key",
                item,
                "--body-file",
                "-",
            ])
            .write_stdin("private feedback body\n"),
    )
}

fn report(repo: &Repo, root: &Path, extra: &[&str], code: i32) -> Value {
    let result = repo
        .arc(root)
        .args(["workspace", "reconcile", "--json"])
        .args(extra)
        .assert()
        .code(code);
    serde_json::from_slice(&result.get_output().stdout).unwrap()
}

fn snapshot(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    for entry in fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(snapshot(&path));
        } else {
            files.insert(path.clone(), fs::read(&path).unwrap());
        }
    }
    files
}

#[test]
fn explicit_scope_alias_limits_and_read_only_identity() {
    let repo = Repo::new();
    let base = repo.home.join("selected");
    let (_, a) = bind(&repo, "selected/alpha");
    let (_, b) = bind(&repo, "selected/beta");
    let (_, outside) = bind(&repo, "other/outside");
    for args in [
        vec![],
        vec!["--here", "--global"],
        vec!["--under", ".", "--here"],
        vec!["--here", "--limit", "0"],
        vec!["--global", "--limit", "101"],
    ] {
        repo.arc(&base)
            .args(["workspace", "reconcile"])
            .args(args)
            .assert()
            .code(2);
    }
    repo.arc(&base)
        .args(["workspace", "recurrence"])
        .assert()
        .code(2);
    repo.arc(&base)
        .args(["workspace", "reconcile", "--under", "missing"])
        .assert()
        .failure();
    feedback(&repo, "alpha", "same", "local", "left", "item");
    feedback(&repo, "beta", "same", "local", "right", "item");
    feedback(&repo, "outside", "same", "local", "left", "item");
    let first = report(&repo, &base, &["--here"], 0);
    assert_eq!(first["schema"], "arc-workspace-reconcile/1");
    assert_eq!(first["collection"]["selected"], 2);
    assert_eq!(first["collection"]["skipped"], 1);
    assert_eq!(first["groups"], json!([]));
    assert_eq!(first["hints"].as_array().unwrap().len(), 2);
    assert_eq!(first["hints"][0]["basis"]["rule"], "feedback-key");
    assert_eq!(first["hints"][1]["basis"]["rule"], "item-key");
    assert!(!first.to_string().contains("outside"));
    let global = report(&repo, &base, &["--global"], 0);
    assert_eq!(global["groups"][0]["projects"], 2);
    assert_eq!(global["collection"]["selected"], 3);
    for name in ["alpha", "beta"] {
        feedback(&repo, name, "same", "local", "common", "another");
        feedback(&repo, name, "same", "local", "common", "another");
    }
    fs::write(outside.join("events.jsonl"), "unreadable outside\n").unwrap();
    stdout(
        repo.arc(&base)
            .args([
                "journal",
                "--global",
                "todo",
                "operator-only",
                "--body-file",
                "-",
            ])
            .write_stdin("private operator body"),
    );
    let ai = repo.home.join(".local/ai");
    let before = snapshot(&ai);
    let common = report(&repo, &base, &["--here"], 0);
    let alias = json_stdout(repo.arc(&repo.home).env("ARC_JOURNAL_DIR", &outside).args([
        "workspace",
        "recurrence",
        "--under",
        base.to_str().unwrap(),
        "--json",
    ]));
    assert_eq!(common, alias);
    assert!(!common.to_string().contains("private"));
    let group = &common["groups"][0];
    assert_eq!(group["basis"]["rule"], "keyed-source");
    assert_eq!(group["basis"]["id"], "common");
    assert_eq!(group["basis"]["item_key"], "another");
    assert_eq!(group["occurrences"], 2);
    assert_eq!(group["evidence_blocks"], 2);
    assert_eq!(group["observations"], 1);
    assert_eq!(group["rows"][0]["journal_dir"], a.to_str().unwrap());
    assert_eq!(group["rows"][1]["journal_dir"], b.to_str().unwrap());
    assert_eq!(common["groups"].as_array().unwrap().len(), 3);
    let drill = &group["rows"][0];
    let feedback = json_stdout(
        &mut repo.arc_shell(
            &base,
            &drill["feedback"]
                .as_str()
                .unwrap()
                .replace("--list --", "--list --json --"),
        ),
    );
    assert_eq!(feedback["journal_dir"], drill["journal_dir"]);
    let local = json_stdout(
        &mut repo.arc_shell(
            &base,
            &drill["inspect"]
                .as_str()
                .unwrap()
                .replace("--history --", "--history --json --"),
        ),
    );
    assert_eq!(local["items"][0]["file"], drill["file"]);
    let capped = report(&repo, &base, &["--here", "--limit", "1"], 0);
    assert_eq!(capped["truncated"], true);
    assert_eq!(capped["omitted"]["groups"], 2);
    assert_eq!(capped["groups"][0]["omitted"], 1);
    assert_eq!(capped["hints"][0]["omitted"], 3);
    assert_eq!(capped["hints"].as_array().unwrap().len(), 1);
    let text = stdout(repo.arc(&base).args(["workspace", "reconcile", "--here"]));
    assert!(text.contains("keyed-source") && text.contains("arc journal reconcile --history"));
    assert_eq!(snapshot(&ai), before);
    let feedback = group["rows"][0]["file"].as_str().unwrap();
    fs::write(a.join(feedback), "evidence detached\n").unwrap();
    let detached = report(&repo, &base, &["--here"], 16);
    assert_eq!(detached["collection"]["failed"], 1);
    assert!(detached["collection"]["failures"][0]["reason"]
        .as_str()
        .unwrap()
        .contains("detached evidence"));
    assert!(detached["groups"]
        .as_array()
        .unwrap()
        .iter()
        .all(|g| g["basis"]["rule"] != "keyed-source"));
}

#[test]
fn feedback_routes_and_prior_dispositions_are_owner_local() {
    let repo = Repo::new();
    let (a, dir) = bind(&repo, "area/one");
    bind(&repo, "area/two");
    let old = feedback(&repo, "one", "stuck", "delegate", "shared", "same");
    feedback(&repo, "two", "stuck", "upstream", "shared", "same");
    let file = old["file"].as_str().unwrap();
    stdout(
        repo.arc(&a)
            .args(["journal", "consume", file, "--outcome", "discarded"]),
    );
    stdout(repo.arc(&a).args(["journal", "archive", file]));
    age_journal_events(&dir, 3600);
    feedback(&repo, "one", "stuck", "delegate", "new", "different");
    let view = report(&repo, &repo.home, &["--global"], 0);
    assert_eq!(view["hints"], json!([]));
    assert_eq!(view["groups"].as_array().unwrap().len(), 1);
    let group = &view["groups"][0];
    assert_eq!(group["basis"]["rule"], "feedback");
    assert_eq!(group["basis"]["route"], "delegate");
    assert_eq!(group["projects"], 1);
    assert_eq!(group["rows"][0]["storage"], "archived");
    assert_eq!(group["rows"][0]["disposition"]["outcome"], "discarded");
    assert_eq!(group["after_disposition"], 1);
    assert_ne!(group["first_at"], group["last_at"]);
}

#[test]
fn partial_retired_and_unreachable_registrations_do_not_create_matches() {
    let repo = Repo::new();
    let (gone, _) = bind(&repo, "area/gone");
    let (retired, old) = bind(&repo, "area/retired");
    let (_, bad) = bind(&repo, "area/broken");
    bind(&repo, "area/healthy");
    feedback(&repo, "healthy", "slow", "local", "s", "seen");
    feedback(&repo, "gone", "slow", "local", "s", "seen");
    fs::remove_dir(retired).unwrap();
    stdout(repo.arc(&repo.home).args([
        "workspace",
        "retire",
        old.to_str().unwrap(),
        "--reason",
        "fixture",
    ]));
    fs::write(old.join("events.jsonl"), "unreadable retired\n").unwrap();
    fs::remove_dir(gone).unwrap();
    fs::write(bad.join("events.jsonl"), "{malformed}\n").unwrap();
    let before = snapshot(&repo.home.join(".local/ai"));
    let view = report(&repo, &repo.home, &["--here", "--retired"], 16);
    assert_eq!(view["coverage"], "partial");
    assert_eq!(view["collection"]["failed"], 2);
    assert_eq!(view["collection"]["non_empty"], 1);
    assert_eq!(view["collection"]["retired"], 1);
    assert_eq!(view["retired"][0]["journal_dir"], old.to_str().unwrap());
    assert_eq!(view["groups"], json!([]));
    assert_eq!(view["truncated"], false);
    assert_eq!(snapshot(&repo.home.join(".local/ai")), before);
}

#[test]
fn bounded_relative_discovery_is_partial_only_in_the_requested_scope() {
    let repo = Repo::new();
    let root = repo.home.join("broad");
    let narrow = root.join("narrow");
    fs::create_dir_all(&narrow).unwrap();
    for i in 0..4100 {
        fs::create_dir(root.join(i.to_string())).unwrap();
    }
    let config = repo.home.join(".local/ai/arc/config.toml");
    let mut text = fs::read_to_string(&config).unwrap();
    text.push_str(&format!(
        "\n[journals.dirs]\n{root:?} = \"relative-journal\"\n"
    ));
    fs::write(&config, text).unwrap();
    let view = report(&repo, &root, &["--here"], 16);
    assert_eq!(view["coverage"], "partial");
    assert!(view["discovery_gaps"][0]
        .as_str()
        .unwrap()
        .contains("truncated"));
    assert_eq!(view["truncated"], false);
    let narrow_view = report(&repo, &narrow, &["--here"], 0);
    assert_eq!(narrow_view["discovery_gaps"], json!([]));
}

fn note(repo: &Repo, anchor: &Path, topic: &str, kind: &str) -> String {
    let recorded = stdout(
        repo.arc(anchor)
            .args(["journal", "note", topic, "--kind", kind, "--body-file", "-"])
            .write_stdin("private note\n"),
    );
    Path::new(recorded.trim())
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .into()
}

#[test]
fn shared_decision_requires_selected_owner_and_recorded_digest_even_when_cold() {
    let repo = Repo::new();
    let (owner, dir) = bind(&repo, "scope/decisions");
    let (a, _) = bind(&repo, "scope/items/first");
    let (b, _) = bind(&repo, "scope/items/second");
    let decision = note(&repo, &owner, "choice", "decision");
    stdout(repo.arc(&owner).args(["journal", "archive", &decision]));
    for anchor in [&a, &b] {
        let file = note(&repo, anchor, "followup", "todo");
        stdout(repo.arc(anchor).args([
            "journal",
            "consume",
            &file,
            "--outcome",
            "done",
            "--decision",
            &format!("decisions::{decision}"),
        ]));
    }
    let local = note(&repo, &owner, "context", "incident");
    let lookup = json_stdout(
        repo.arc(&owner)
            .args(["journal", "reconcile", &decision, "--json"]),
    );
    let basis = lookup["items"][0]["body_digest"].as_str().unwrap();
    let evidence = stdout(
        repo.arc(&owner)
            .args([
                "journal",
                "evidence",
                &local,
                "--relation",
                "revisit",
                "--ref",
                &decision,
                "--basis",
                basis,
                "--reason",
                "private reason",
                "--body-file",
                "-",
            ])
            .write_stdin("private evidence"),
    );
    let all = report(&repo, &repo.home, &["--global"], 0);
    assert_eq!(all["groups"].as_array().unwrap().len(), 1, "{all}");
    let group = &all["groups"][0];
    assert_eq!(group["basis"]["rule"], "declared-target");
    assert_eq!(group["basis"]["journal_dir"], dir.to_str().unwrap());
    assert_eq!(group["basis"]["storage"], "archived");
    assert_eq!(group["basis"]["file"], decision);
    assert_eq!(group["projects"], 3);
    assert_eq!(group["evidence_blocks"], 1);
    assert!(!all.to_string().contains("private"));
    let id = evidence.split_whitespace().last().unwrap();
    stdout(
        repo.arc(&owner)
            .args([
                "journal",
                "retract",
                &local,
                "--target",
                id,
                "--body-file",
                "-",
            ])
            .write_stdin("withdrawn"),
    );
    let withdrawn = report(&repo, &repo.home, &["--global"], 0);
    assert_eq!(withdrawn["groups"][0]["projects"], 2);
    let narrow = report(&repo, &repo.home.join("scope/items"), &["--here"], 0);
    assert_eq!(narrow["groups"], json!([]));
    assert_eq!(narrow["unavailable"].as_array().unwrap().len(), 2);
    assert!(!narrow.to_string().contains("decisions"));
    let cold = PathBuf::from(format!("{}-archive", dir.display()));
    fs::write(cold.join(&decision), "amended\n").unwrap();
    let changed = report(&repo, &repo.home, &["--global"], 0);
    assert_eq!(changed["groups"], json!([]));
    assert_eq!(changed["unavailable"][0]["reason"], "target basis changed");
}

#[test]
fn typed_evidence_retry_and_withdrawal_preserve_only_standing_observations() {
    let repo = Repo::new();
    let (a, dir) = bind(&repo, "one/same");
    let (b, _) = bind(&repo, "two/same");
    let mut withdraw = None;
    for anchor in [&a, &b] {
        let file = note(&repo, anchor, "filed", "todo");
        let append = |cmd: &str| {
            stdout(
                repo.arc(anchor)
                    .args([
                        "journal",
                        cmd,
                        &file,
                        "--source",
                        "intake=queue item=report",
                        "--item-key",
                        "one",
                        "--body-file",
                        "-",
                    ])
                    .write_stdin("first observation\n"),
            )
        };
        let output = append("append");
        let id = output.split_whitespace().last().unwrap().to_owned();
        assert!(append("evidence").contains(&id));
        if anchor == &a {
            withdraw = Some((file, id));
        }
    }
    let before = report(&repo, &repo.home, &["--global"], 0);
    assert_eq!(before["groups"][0]["basis"]["origin"], "intake");
    assert_eq!(before["groups"][0]["occurrences"], 2);
    assert_eq!(before["groups"][0]["observations"], 1);
    assert_eq!(before["groups"][0]["projects"], 2);
    let (file, id) = withdraw.unwrap();
    stdout(
        repo.arc(&a)
            .args([
                "journal",
                "retract",
                &file,
                "--target",
                &id,
                "--body-file",
                "-",
            ])
            .write_stdin("withdrawn"),
    );
    let after = report(&repo, &repo.home, &["--global"], 0);
    assert_eq!(after["groups"], json!([]));
    assert_eq!(after["projects"][0]["coverage"]["withdrawn"], 1);
    fs::remove_file(dir.join(&file)).unwrap();
    std::os::unix::fs::symlink("/dev/null", dir.join(&file)).unwrap();
    let broken = report(&repo, &repo.home, &["--global"], 16);
    assert_eq!(broken["collection"]["failed"], 1);
    assert_eq!(broken["projects"][0]["coverage"]["bodies_read"], 0);
}

#[test]
fn missing_sources_and_legacy_topics_never_supply_a_common_origin() {
    let repo = Repo::new();
    let (a, dir) = bind(&repo, "old");
    bind(&repo, "current");
    note(&repo, &a, "legacy", "feedback");
    feedback(&repo, "current", "legacy", "local", "session", "same");
    let before = report(&repo, &repo.home, &["--here"], 0);
    assert_eq!(before["groups"], json!([]));
    assert_eq!(before["hints"], json!([]));
    let log = dir.join("events.jsonl");
    fs::OpenOptions::new()
        .write(true)
        .open(log)
        .unwrap()
        .set_len(8 * 1024 * 1024 + 1)
        .unwrap();
    let partial = report(&repo, &repo.home, &["--here"], 16);
    assert_eq!(partial["collection"]["failed"], 1);
    assert_eq!(partial["collection"]["non_empty"], 1);
    assert!(partial["collection"]["failures"][0]["reason"]
        .as_str()
        .unwrap()
        .contains("history exceeds"));
}

#[test]
fn promotion_receipts_do_not_extend_scope_or_repeat_the_filing() {
    let repo = Repo::new();
    let (target, _) = bind(&repo, "destination");
    for owner in ["reports/a", "reports/b"] {
        let (anchor, dir) = bind(&repo, owner);
        let file = note(&repo, &anchor, "plan", "plan");
        let mut promotion = journal_event_log(&dir).pop().unwrap();
        assert_eq!(promotion["file"], file);
        promotion["event"] = json!("promoted");
        promotion["promotion"] = json!({"repository_id":"example","change_id":"work","anchor":target,"basis":"brief.plan_ref","slice":"one"});
        let log = dir.join("events.jsonl");
        let original = fs::read_to_string(&log).unwrap();
        fs::write(log, format!("{original}{promotion}\n{promotion}\n")).unwrap();
    }
    let reports = repo.home.join("reports");
    let scoped = report(&repo, &reports, &["--here"], 0);
    assert_eq!(scoped["unavailable"].as_array().unwrap().len(), 2);
    assert_eq!(scoped["groups"], json!([]));
    assert!(!scoped.to_string().contains("destination"));
    let all = report(&repo, &reports, &["--global"], 0);
    assert_eq!(all["groups"][0]["basis"]["rule"], "promotion");
    assert_eq!(all["groups"][0]["basis"]["slice"], "one");
    assert_eq!(all["groups"][0]["occurrences"], 2);
    assert_eq!(all["groups"][0]["unkeyed"], 2);
}
