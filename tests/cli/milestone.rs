use super::common::*;
use super::{
    journal_exchange::pair,
    progress::{sibling_project, without_timestamps},
};
use serde_json::Value;

fn arc(repo: &Repo, args: &[&str]) -> String {
    stdout(repo.arc(&repo.root).args(args))
}

fn start_series(repo: &Repo, cwd: &Path, topic: &str) -> String {
    stdout(
        repo.arc(cwd)
            .args(["progress", "start", topic, "--title", topic]),
    )
    .lines()
    .next()
    .unwrap()
    .to_string()
}

fn report(repo: &Repo, file: &str) -> Value {
    json_stdout(repo.arc(&repo.root).args(["milestone", file, "--json"]))["milestones"][0].clone()
}

fn refuses(repo: &Repo, args: &[&str], why: &str) {
    repo.arc(&repo.root)
        .args(args)
        .assert()
        .failure()
        .stderr(predicates::str::contains(why.to_string()));
}

/// An open milestone replays ordered wave and track edits, binds the recorded
/// checkpoint identity, and survives exchange after closure. Rejects ignored
/// transitions, an unbound checkpoint, and writes to a closed milestone.
#[test]
fn milestone_lifecycle_replays_through_exchange() {
    let source = Repo::new();
    let recipient = Repo::new();
    pair(&source, &recipient, "author", "recipient");
    let other = sibling_project(&source, "other");
    let local = start_series(&source, &source.root, "local");
    let remote = start_series(&source, &other, "remote");
    let remote_ref = format!("other::{remote}");
    let (_, plan) = journal_artifact(&source, "roadmap", "plan", "# Roadmap\n");
    let (_, conclusion) = journal_artifact(&source, "complete", "conclusion", "# Complete\n");

    let file = arc(
        &source,
        &[
            "milestone",
            "start",
            "shipping",
            "--title",
            "Shipping milestone",
            "--follows",
            &plan,
            "--wave",
            "w0=Prepare",
            "--wave",
            "w1",
            "--advisory-waves",
        ],
    )
    .trim()
    .to_string();
    let initial = report(&source, &file);
    assert_eq!(initial["title"], "Shipping milestone");
    assert_eq!(initial["follows"], plan);
    assert_eq!(initial["advisory_waves"], true);
    assert_eq!(initial["waves"][0]["title"], "Prepare");

    arc(
        &source,
        &[
            "milestone",
            "wave",
            "add",
            "shipping",
            "phase-1",
            "--before",
            "w1",
            "--gated",
        ],
    );
    assert_eq!(report(&source, &file)["waves"][1]["id"], "phase-1");
    arc(
        &source,
        &["milestone", "wave", "rename", &file, "phase-1", "Release"],
    );
    arc(
        &source,
        &[
            "milestone",
            "wave",
            "move",
            &file,
            "phase-1",
            "--after",
            "w1",
        ],
    );
    arc(&source, &["milestone", "wave", "remove", &file, "w0"]);
    arc(
        &source,
        &["milestone", "wave", "add", &file, "follow_up", "--soft"],
    );
    refuses(
        &source,
        &["milestone", "wave", "move", &file, "w1", "--after", "w1"],
        "relative to itself",
    );

    arc(
        &source,
        &[
            "milestone",
            "track",
            "add",
            &file,
            "local",
            "--label",
            "Main",
        ],
    );
    arc(
        &source,
        &[
            "--role",
            "implementer",
            "milestone",
            "track",
            "add",
            &file,
            "other::remote",
            "--before",
            "local",
            "--role",
            "sideband",
        ],
    );
    let tracks = report(&source, &file)["tracks"].clone();
    assert_eq!(tracks[0]["file"], remote);
    assert_eq!(tracks[0]["role"], "sideband");
    let remote_dir = stdout(source.arc(&other).args(["journal", "dir"]));
    let remote_slug = Path::new(remote_dir.trim())
        .file_name()
        .unwrap()
        .to_str()
        .unwrap();
    assert_eq!(tracks[0]["project"], remote_slug);
    assert_eq!(tracks[1]["role"], "critical");
    refuses(
        &source,
        &["milestone", "track", "add", &file, &remote_ref],
        "already exists",
    );
    arc(
        &source,
        &["milestone", "track", "role", &file, &remote_ref, "critical"],
    );
    arc(
        &source,
        &["milestone", "track", "role", &file, "local", "sideband"],
    );
    arc(
        &source,
        &[
            "milestone",
            "track",
            "move",
            &file,
            &remote_ref,
            "--after",
            "local",
        ],
    );
    let tracks = report(&source, &file)["tracks"].clone();
    assert_eq!(tracks[0]["file"], local);
    assert_eq!(tracks[0]["label"], "Main");
    assert_eq!(tracks[1]["role"], "critical");
    arc(&source, &["milestone", "track", "remove", &file, "local"]);
    arc(
        &source,
        &["milestone", "track", "remove", &file, &remote_ref],
    );
    assert_eq!(report(&source, &file)["tracks"], serde_json::json!([]));
    arc(&source, &["milestone", "track", "add", &file, &remote_ref]);

    refuses(
        &source,
        &["milestone", "checkpoint", &file, "unrecorded"],
        "no checkpoint named",
    );
    arc(&source, &["checkpoint", "record", "preview"]);
    arc(&source, &["milestone", "checkpoint", &file, "preview"]);
    arc(&source, &["checkpoint", "record", "release"]);
    refuses(&source, &["milestone", "close", &file], "required");
    arc(
        &source,
        &[
            "milestone",
            "close",
            &file,
            "--checkpoint",
            "release",
            "--by",
            &conclusion,
            "--note",
            "Shipped",
        ],
    );

    let expected = report(&source, &file);
    let waves = expected["waves"].as_array().unwrap();
    assert_eq!(
        waves
            .iter()
            .map(|wave| wave["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["w1", "phase-1", "follow_up"]
    );
    assert_eq!(waves[1]["title"], "Release");
    assert_eq!(waves[1]["gated"], true);
    assert_eq!(waves[2]["gated"], false);
    assert_eq!(expected["tracks"][0]["file"], remote);
    assert_eq!(expected["closure"]["by"], conclusion);
    assert_eq!(expected["closure"]["outcome"], "superseded");
    assert_eq!(expected["closure"]["note"], "Shipped");
    assert_eq!(expected["checkpoints"].as_array().unwrap().len(), 2);
    assert_eq!(expected["checkpoints"][0]["name"], "preview");
    assert_eq!(expected["checkpoints"][1]["name"], "release");
    for checkpoint in expected["checkpoints"].as_array().unwrap() {
        assert_eq!(
            checkpoint["revision"],
            git_out(&source.root, &["rev-parse", "HEAD"])
        );
        assert!(!checkpoint["event_id"].as_str().unwrap().is_empty());
    }
    assert_eq!(
        expected["closure"]["checkpoint"],
        expected["checkpoints"][1]
    );
    let plain = arc(&source, &["milestone", "shipping", "--plain"]);
    assert!(plain.contains("Wave w1 [advisory]"), "{plain}");
    assert!(plain.contains("Wave phase-1 [gated] Release"), "{plain}");
    assert!(plain.contains("At checkpoint release"), "{plain}");
    assert_eq!(
        json_stdout(source.arc(&source.root).args(["milestone", "--json"]))["milestones"],
        serde_json::json!([])
    );

    for cmd in [
        vec!["wave", "add", &file, "w9"],
        vec!["wave", "rename", &file, "w1", "Closed"],
        vec!["wave", "move", &file, "w1", "--after", "phase-1"],
        vec!["wave", "remove", &file, "w1"],
        vec!["track", "add", &file, "local"],
        vec!["track", "role", &file, &remote_ref, "sideband"],
        vec!["track", "move", &file, &remote_ref, "--after", "local"],
        vec!["track", "remove", &file, &remote_ref],
        vec!["checkpoint", &file, "release"],
        vec!["close", &file, "--note", "Already closed"],
    ] {
        refuses(
            &source,
            &[&["milestone"], cmd.as_slice()].concat(),
            "closed and read-only",
        );
    }
    arc(&source, &["journal", "doctor"]);
    let bundle = source.home.join("milestone.json");
    let bundle = bundle.to_str().unwrap();
    arc(
        &source,
        &[
            "journal", "export", &file, &plan, &local, "--output", bundle,
        ],
    );
    arc(&recipient, &["journal", "import", bundle]);
    arc(&recipient, &["journal", "doctor"]);
    let imported = report(&recipient, &file);
    for field in [
        "file",
        "title",
        "follows",
        "advisory_waves",
        "checkpoints",
        "closure",
    ] {
        assert_eq!(imported[field], expected[field], "mismatch on {field}");
    }
    assert_eq!(
        imported["waves"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| (&w["id"], &w["title"], &w["gated"]))
            .collect::<Vec<_>>(),
        expected["waves"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| (&w["id"], &w["title"], &w["gated"]))
            .collect::<Vec<_>>(),
    );
    assert_eq!(imported["tracks"][0]["file"], expected["tracks"][0]["file"]);
    assert_eq!(
        imported["tracks"][0]["project"],
        expected["tracks"][0]["project"]
    );
    assert_eq!(imported["tracks"][0]["role"], expected["tracks"][0]["role"]);
    // Recipient does not have sibling repo `other` registered, so its track degrades cleanly.
    assert!(imported["tracks"][0]["unavailable"].is_string());
}

/// Milestones can be pulled by name without entering the actionable queues.
/// Rejects a report that pushes an open milestone or its waves into a queue.
#[test]
fn milestones_are_pull_only() {
    let repo = Repo::new();
    let change = begin_change(&repo, "quiet", None);
    let file = arc(
        &repo,
        &[
            "milestone",
            "start",
            "quiet-milestone",
            "--title",
            "Unique milestone title",
        ],
    );
    let read = |args: &[&str]| {
        let read = without_timestamps(&without_clock(&stdout_any_status(
            repo.arc(&repo.root).args(args),
        )));
        // Named only when the session's last journal write and last activity
        // fall in different seconds, which either write can change.
        read.replace(r#""last_session_activity":"<ts>","#, "")
            .lines()
            .filter(|line| !line.trim_start().starts_with("last journal write: "))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let reads = [
        &["status", &change][..],
        &["check", &change][..],
        &["catchup"][..],
        &["catchup", "--json"][..],
        &["journal", "open"][..],
    ];
    let before = reads.map(read);
    assert!(!before[4].contains(file.trim()), "{}", before[4]);
    arc(
        &repo,
        &[
            "milestone",
            "wave",
            "add",
            file.trim(),
            "w0",
            "--title",
            "Unique wave title",
        ],
    );
    assert_eq!(reads.map(read), before);
    assert!(arc(&repo, &["milestone"]).contains("Unique wave title"));
    arc(
        &repo,
        &["milestone", "close", "quiet-milestone", "--note", "Done"],
    );
    assert_eq!(report(&repo, file.trim())["closure"]["outcome"], "done");
}

/// Invalid starts and track references leave no milestone transition behind.
/// Rejects partial starts and a symlink accepted as a series artifact.
#[test]
fn invalid_start_and_track_references_do_not_append() {
    let repo = Repo::new();
    refuses(
        &repo,
        &[
            "milestone",
            "start",
            "invalid",
            "--title",
            "Invalid",
            "--wave",
            "w0",
            "--wave",
            "w0=Duplicate",
        ],
        "already exists",
    );
    refuses(
        &repo,
        &[
            "milestone",
            "start",
            "invalid",
            "--title",
            "Invalid",
            "--wave",
            "phase--1",
        ],
        "wave id",
    );
    assert_eq!(
        json_stdout(repo.arc(&repo.root).args(["milestone", "--json"]))["milestones"],
        serde_json::json!([])
    );
    let file = arc(&repo, &["milestone", "start", "valid", "--title", "Valid"]);
    let file = file.trim();
    let local = start_series(&repo, &repo.root, "local");
    repo.arc(&repo.root)
        .env("ARC_ROLE", "invalid")
        .args([
            "milestone",
            "track",
            "add",
            file,
            &local,
            "--role",
            "sideband",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("invalid execution role"));
    let project = repo.root.file_name().unwrap().to_str().unwrap();
    let self_ref = format!("{project}::{local}");
    refuses(
        &repo,
        &["milestone", "track", "add", file, &self_ref],
        "is this project",
    );
    let dir = arc(&repo, &["journal", "dir"]);
    let local_body = Path::new(dir.trim()).join(&local);
    let outside = repo.home.join("outside.md");
    fs::rename(&local_body, &outside).unwrap();
    std::os::unix::fs::symlink(outside, local_body).unwrap();
    refuses(
        &repo,
        &["milestone", "track", "add", file, &local],
        "no regular artifact",
    );
    assert_eq!(report(&repo, file)["tracks"], serde_json::json!([]));
}

#[test]
fn milestone_matrix_separates_critical_from_sideband_and_enforces_wave_barriers() {
    let repo = Repo::new();
    let other = sibling_project(&repo, "other");

    // Local critical track (`core`) with waves w0, w1, w2.
    let core = stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "core",
        "--title",
        "Core track",
        "--wave",
        "w0=Baseline",
        "--wave",
        "w1=Cut",
        "--wave",
        "w2=Polish",
        "--item",
        "Core baseline",
        "--item",
        "Core cut",
        "--item",
        "Core polish",
        "--item-wave",
        "i1=w0",
        "--item-wave",
        "i2=w1",
        "--item-wave",
        "i3=w2",
    ]))
    .lines()
    .next()
    .unwrap()
    .trim()
    .to_string();

    // Cross-project critical track (`other::ui`) with waves w0, w1.
    let ui = stdout(repo.arc(&other).args([
        "progress",
        "start",
        "ui",
        "--title",
        "UI track",
        "--wave",
        "w0=Baseline",
        "--wave",
        "w1=Cut",
        "--item",
        "UI baseline",
        "--item",
        "UI cut",
        "--item-wave",
        "i1=w0",
        "--item-wave",
        "i2=w1",
    ]))
    .lines()
    .next()
    .unwrap()
    .trim()
    .to_string();

    // Local sideband track (`cleanup`) with an incomplete w0 item — must NOT
    // count toward milestone critical % or block critical w1 items.
    let sideband = stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "cleanup",
        "--title",
        "Sideband cleanup",
        "--wave",
        "w0=Baseline",
        "--item",
        "Opportunistic refactor",
        "--item-wave",
        "i1=w0",
    ]))
    .lines()
    .next()
    .unwrap()
    .trim()
    .to_string();

    let ms = arc(
        &repo,
        &[
            "milestone",
            "start",
            "rc3",
            "--title",
            "Release Candidate 3",
            "--wave",
            "w0=Baseline",
            "--wave",
            "w1=Parallel Cuts",
        ],
    )
    .trim()
    .to_string();
    arc(
        &repo,
        &[
            "milestone",
            "wave",
            "add",
            &ms,
            "w2",
            "--title",
            "Polish",
            "--soft",
        ],
    );
    arc(
        &repo,
        &["milestone", "track", "add", &ms, &core, "--label", "core"],
    );
    arc(
        &repo,
        &[
            "milestone",
            "track",
            "add",
            &ms,
            &format!("other::{ui}"),
            "--label",
            "ui",
        ],
    );
    arc(
        &repo,
        &[
            "milestone",
            "track",
            "add",
            &ms,
            &sideband,
            "--role",
            "sideband",
            "--label",
            "cleanup",
        ],
    );

    let doc = json_stdout(repo.arc(&repo.root).args(["milestone", &ms, "--json"]));
    assert_eq!(doc["schema"], "arc-milestone/1");
    let m = &doc["milestones"][0];

    // Critical counts exclude sideband (3 core + 2 ui = 5 critical, 1 sideband).
    assert_eq!(m["counts"]["critical"]["items"], 5);
    assert_eq!(m["counts"]["critical"]["complete"], 0);
    assert_eq!(m["counts"]["critical"]["percent"], 0);
    assert_eq!(m["counts"]["sideband"]["items"], 1);
    assert_eq!(m["counts"]["sideband"]["complete"], 0);

    // w1 is gated: both core:i2 and ui:i2 are blocked on w0 critical items.
    // w2 is --soft: core:i3 is NOT blocked by milestone wave barriers!
    assert_eq!(m["tracks"][0]["items"][0]["readiness"], "ready"); // core:i1 (w0)
    assert_eq!(m["tracks"][0]["items"][1]["readiness"], "blocked"); // core:i2 (w1 gated)
    assert_eq!(m["tracks"][0]["items"][2]["readiness"], "ready"); // core:i3 (w2 soft)
    assert_eq!(m["tracks"][1]["items"][0]["readiness"], "ready"); // ui:i1 (w0)
    assert_eq!(m["tracks"][1]["items"][1]["readiness"], "blocked"); // ui:i2 (w1 gated)
    assert_eq!(m["tracks"][2]["items"][0]["readiness"], "ready"); // sideband:i1

    // Finish core:i1 — ui:i1 in w0 is still open, so cross-track barrier still holds core:i2!
    arc(&repo, &["progress", "done", &core, "i1"]);
    let mid = report(&repo, &ms);
    assert_eq!(mid["counts"]["critical"]["complete"], 1);
    assert_eq!(mid["counts"]["critical"]["percent"], 20);
    assert_eq!(mid["tracks"][0]["items"][1]["readiness"], "blocked");
    assert_eq!(mid["tracks"][0]["items"][1]["blocked_by"][0]["wave"], "w0");
    assert_eq!(mid["tracks"][0]["items"][1]["blocked_by"][0]["series"], ui);

    // `--ignore-waves` unblocks w1 items at read time.
    let ignored = json_stdout(repo.arc(&repo.root).args([
        "milestone",
        &ms,
        "--ready",
        "--ignore-waves",
        "--json",
    ]));
    let ready_ids: Vec<(&str, &str)> = ignored["milestones"][0]["ready"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["track_label"].as_str().unwrap(),
                r["item"].as_str().unwrap(),
            )
        })
        .collect();
    assert!(ready_ids.contains(&("core", "i2")));
    assert!(ready_ids.contains(&("ui", "i2")));

    // Finish ui:i1 in `other` — even though sideband w0 is STILL open, both critical w1 items unblock!
    stdout(repo.arc(&other).args(["progress", "done", &ui, "i1"]));
    let after = report(&repo, &ms);
    assert_eq!(after["counts"]["critical"]["complete"], 2);
    assert_eq!(after["counts"]["critical"]["percent"], 40);
    assert_eq!(after["tracks"][0]["items"][1]["readiness"], "ready");
    assert_eq!(after["tracks"][1]["items"][1]["readiness"], "ready");

    // Compact matrix output shows critical/sideband summary and wave columns.
    let compact = arc(&repo, &["milestone", &ms]);
    assert!(!compact.contains('\x1b'), "non-TTY output must not paint");
    assert!(
        compact.contains("Critical: 2 of 5 complete (40%)"),
        "{compact}"
    );
    assert!(
        compact.contains("Sideband: 0 of 1 complete (0%)"),
        "{compact}"
    );
    assert!(compact.contains("core [critical]"), "{compact}");
    assert!(compact.contains("cleanup [sideband]"), "{compact}");

    let plain = arc(&repo, &["milestone", &ms, "--plain"]);
    assert!(!plain.contains('\x1b'));
    assert!(plain.contains(&core), "{plain}");
    assert!(plain.contains("Core baseline"), "{plain}");
}

#[test]
fn milestone_degrades_gracefully_when_foreign_track_is_unreadable() {
    let repo = Repo::new();
    let other = sibling_project(&repo, "other");
    let local = stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "local",
        "--title",
        "Local",
        "--wave",
        "w0",
        "--wave",
        "w1",
        "--item",
        "Done w0",
        "--item",
        "Gated w1",
        "--item-wave",
        "i1=w0",
        "--item-wave",
        "i2=w1",
    ]))
    .lines()
    .next()
    .unwrap()
    .trim()
    .to_string();
    arc(&repo, &["progress", "done", &local, "i1"]);
    let remote = start_series(&repo, &other, "remote");

    let ms = arc(
        &repo,
        &[
            "milestone",
            "start",
            "degrade",
            "--title",
            "Graceful degradation",
            "--wave",
            "w0",
            "--wave",
            "w1",
        ],
    )
    .trim()
    .to_string();
    arc(&repo, &["milestone", "track", "add", &ms, &local]);
    arc(
        &repo,
        &[
            "milestone",
            "track",
            "add",
            &ms,
            &format!("other::{remote}"),
        ],
    );

    // Corrupt foreign journal events.jsonl so reading `other` fails.
    let other_dir = stdout(repo.arc(&other).args(["journal", "dir"]));
    fs::write(
        Path::new(other_dir.trim()).join("events.jsonl"),
        "not-json\n",
    )
    .unwrap();

    // Milestone read succeeds, marks foreign track unavailable, and holds gated w1 conservatively.
    let m = report(&repo, &ms);
    assert_eq!(m["counts"]["unavailable_tracks"], 1);
    assert!(m["tracks"][1]["unavailable"].is_string());
    assert_eq!(m["tracks"][0]["items"][1]["readiness"], "blocked");
    assert_eq!(
        m["tracks"][0]["items"][1]["blocked_by"][0]["stage"],
        "unknown"
    );
}

#[test]
fn milestone_defer_transfers_slice_across_milestones_and_preserves_provenance() {
    let repo = Repo::new();
    let rc2_core = stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "rc2-core",
        "--title",
        "RC2 Core",
        "--wave",
        "w0",
        "--wave",
        "w1",
        "--item",
        "Ship now",
        "--item",
        "Defer me",
        "--item-wave",
        "i1=w0",
        "--item-wave",
        "i2=w1",
    ]))
    .lines()
    .next()
    .unwrap()
    .trim()
    .to_string();
    let rc3_core = stdout(repo.arc(&repo.root).args([
        "progress", "start", "rc3-core", "--title", "RC3 Core", "--wave", "w0", "--wave", "w1",
    ]))
    .lines()
    .next()
    .unwrap()
    .trim()
    .to_string();

    let rc2 = arc(
        &repo,
        &[
            "milestone",
            "start",
            "rc2",
            "--title",
            "RC2",
            "--wave",
            "w0",
            "--wave",
            "w1",
        ],
    )
    .trim()
    .to_string();
    let rc3 = arc(
        &repo,
        &[
            "milestone",
            "start",
            "rc3",
            "--title",
            "RC3",
            "--wave",
            "w0",
            "--wave",
            "w1",
        ],
    )
    .trim()
    .to_string();
    arc(
        &repo,
        &[
            "milestone",
            "track",
            "add",
            &rc2,
            &rc2_core,
            "--label",
            "core",
        ],
    );
    arc(
        &repo,
        &[
            "milestone",
            "track",
            "add",
            &rc3,
            &rc3_core,
            "--label",
            "core",
        ],
    );

    let out = arc(
        &repo,
        &[
            "milestone",
            "defer",
            "rc2",
            "core:i2",
            "--to",
            "rc3",
            "--wave",
            "w0",
            "--reason",
            "moved to rc3 wave 0",
        ],
    );
    assert!(out.contains("core:i2 ->"), "{out}");
    assert!(out.contains("core:i1 (wave w0)"), "{out}");

    let r2 = report(&repo, &rc2);
    let r3 = report(&repo, &rc3);
    assert_eq!(r2["counts"]["critical"]["items"], 1);
    assert_eq!(r2["tracks"][0]["items"][1]["stage"], "transferred");
    assert_eq!(
        r2["tracks"][0]["items"][1]["transferred_to"]["series"],
        rc3_core
    );
    assert_eq!(r3["counts"]["critical"]["items"], 1);
    assert_eq!(r3["tracks"][0]["items"][0]["title"], "Defer me");
    assert_eq!(r3["tracks"][0]["items"][0]["wave"], "w0");
    assert_eq!(
        r3["tracks"][0]["items"][0]["transferred_from"]["series"],
        rc2_core
    );

    arc(&repo, &["journal", "doctor"]);
}

#[test]
fn unavailable_track_edits_unassigned_wave_collision_and_symlinked_archive_refusal() {
    let repo = Repo::new();
    let other = sibling_project(&repo, "vanishing");
    let start_s = |cwd: &Path, topic: &str, extra: &[&str]| -> String {
        let mut args = vec!["progress", "start", topic, "--title", topic];
        args.extend_from_slice(extra);
        stdout(repo.arc(cwd).args(&args))
            .lines()
            .next()
            .unwrap()
            .to_string()
    };
    let start_ms = |topic: &str, extra: &[&str]| -> String {
        let mut args = vec!["milestone", "start", topic];
        args.extend_from_slice(extra);
        arc(&repo, &args).lines().next().unwrap().to_string()
    };
    let jdir = |cwd: &Path| -> PathBuf {
        PathBuf::from(
            json_stdout(repo.arc(cwd).args(["progress", "--json"]))["journal_dir"]
                .as_str()
                .unwrap(),
        )
    };

    // 1. An unavailable foreign critical track can still be demoted and removed
    // by its recorded reference or label without opening the foreign journal.
    let local_s = start_s(
        &repo.root,
        "local-s",
        &[
            "--wave",
            "w0",
            "--wave",
            "w1",
            "--item",
            "Item 1",
            "--item-wave",
            "i1=w1",
        ],
    );
    let foreign_s = start_s(
        &other,
        "foreign-s",
        &[
            "--wave",
            "w0",
            "--item",
            "Foreign 1",
            "--item-wave",
            "i1=w0",
        ],
    );
    let ms = start_ms(
        "recover",
        &["--title", "Recover", "--wave", "w0", "--wave", "w1"],
    );
    arc(
        &repo,
        &[
            "milestone",
            "track",
            "add",
            &ms,
            &local_s,
            "--label",
            "local",
        ],
    );
    arc(
        &repo,
        &[
            "milestone",
            "track",
            "add",
            &ms,
            &format!("vanishing::{foreign_s}"),
            "--label",
            "ext",
        ],
    );

    // Delete the foreign journal so the track becomes unavailable.
    let other_journal = jdir(&other);
    fs::remove_dir_all(&other_journal).unwrap();

    // Unavailable critical track blocks w1.
    let blocked = report(&repo, &ms);
    assert_eq!(blocked["counts"]["unavailable_tracks"], 1);
    assert_eq!(blocked["tracks"][0]["items"][0]["readiness"], "blocked");

    // Demote unavailable track to sideband by label -> w1 unblocks!
    arc(
        &repo,
        &["milestone", "track", "role", &ms, "ext", "sideband"],
    );
    let demoted = report(&repo, &ms);
    assert_eq!(demoted["tracks"][0]["items"][0]["readiness"], "ready");

    // Remove unavailable track by exact stored reference -> succeeds!
    let other_slug = other_journal
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    arc(
        &repo,
        &[
            "milestone",
            "track",
            "remove",
            &ms,
            &format!("{other_slug}::{foreign_s}"),
        ],
    );
    let cleaned = report(&repo, &ms);
    assert_eq!(cleaned["tracks"].as_array().unwrap().len(), 1);

    // 2. A declared wave literally named `unassigned` stays distinct from items
    // with no wave assignment (`wave: null`).
    let un_s = start_s(
        &repo.root,
        "unassigned-collision",
        &["--item", "Truly unwaved"],
    );
    let un_ms = start_ms(
        "unassigned-ms",
        &["--title", "Unassigned wave test", "--wave", "unassigned"],
    );
    arc(&repo, &["milestone", "track", "add", &un_ms, &un_s]);
    let un_rep = report(&repo, &un_ms);
    // Declared wave `unassigned` must have 0 items, NOT count the unwaved item!
    assert_eq!(un_rep["waves"][0]["id"], "unassigned");
    assert_eq!(un_rep["waves"][0]["critical"]["items"], 0);
    // Track wave cells keep declared `"unassigned"` (0 items) separate from `null` (1 item).
    let cells = un_rep["tracks"][0]["waves"].as_array().unwrap();
    let declared_cell = cells
        .iter()
        .find(|c| c["wave"] == "unassigned")
        .expect("declared unassigned cell");
    assert_eq!(declared_cell["counts"]["items"], 0);
    assert_eq!(declared_cell["declared"], true);
    let unwaved_cell = cells
        .iter()
        .find(|c| c["wave"].is_null())
        .expect("unwaved null cell");
    assert_eq!(unwaved_cell["counts"]["items"], 1);
    assert_eq!(unwaved_cell["declared"], false);

    // 3. `milestone close --by <conclusion>` refuses to traverse a symlinked
    // `<journal>-archive` directory.
    #[cfg(unix)]
    {
        let dir = jdir(&repo.root);
        let outside = tempfile::tempdir().unwrap();
        let fake_conclusion = "20260101T000000Z-escaped-conclusion.md";
        fs::write(outside.path().join(fake_conclusion), "# Outside secret\n").unwrap();
        let mut cold = dir.as_os_str().to_os_string();
        cold.push("-archive");
        let cold_path = std::path::PathBuf::from(cold);
        let _ = fs::remove_dir_all(&cold_path);
        std::os::unix::fs::symlink(outside.path(), &cold_path).unwrap();

        repo.arc(&repo.root)
            .args(["milestone", "close", &un_ms, "--by", fake_conclusion])
            .assert()
            .failure()
            .stderr(predicates::str::contains("symlink"));
    }
}

#[test]
fn workspace_milestones_and_report_integration() {
    let repo = Repo::new();
    let other = sibling_project(&repo, "other");
    let local_series = stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "core",
        "--title",
        "Core",
        "--wave",
        "w0",
        "--item",
        "First cut",
        "--item-wave",
        "i1=w0",
    ]))
    .lines()
    .next()
    .unwrap()
    .trim()
    .to_string();
    let remote_series = start_series(&repo, &other, "remote");

    let ms_local = arc(
        &repo,
        &[
            "milestone",
            "start",
            "rc3",
            "--title",
            "RC3 Local",
            "--wave",
            "w0",
        ],
    )
    .trim()
    .to_string();
    arc(
        &repo,
        &["milestone", "track", "add", &ms_local, &local_series],
    );
    arc(
        &repo,
        &[
            "milestone",
            "track",
            "add",
            &ms_local,
            &format!("other::{remote_series}"),
        ],
    );
    let ms_other = stdout(repo.arc(&other).args([
        "milestone",
        "start",
        "other-ms",
        "--title",
        "Other Milestone",
    ]))
    .trim()
    .to_string();

    // `arc workspace milestones --json` emits `arc-workspace-milestones/1` for all projects.
    let ws = json_stdout(
        repo.arc(&repo.home)
            .args(["workspace", "milestones", "--json"]),
    );
    assert_eq!(ws["schema"], "arc-workspace-milestones/1");
    assert_eq!(ws["failures"], serde_json::json!([]));
    let projects = ws["projects"].as_array().unwrap();
    assert_eq!(projects.len(), 2, "{ws}");
    assert!(
        projects
            .iter()
            .any(|p| p["milestones"][0]["file"] == ms_local),
        "{ws}"
    );
    assert!(
        projects
            .iter()
            .any(|p| p["milestones"][0]["file"] == ms_other),
        "{ws}"
    );

    // `--here` scopes to the current checkout's project only.
    let scoped =
        json_stdout(
            repo.arc(&repo.root)
                .args(["workspace", "milestones", "--here", "--json"]),
        );
    assert_eq!(scoped["projects"].as_array().unwrap().len(), 1);
    assert_eq!(scoped["projects"][0]["milestones"][0]["file"], ms_local);

    // Text and --plain forms both work and never paint on a pipe.
    let text = stdout(repo.arc(&repo.home).args(["workspace", "milestones"]));
    assert!(!text.contains('\x1b'));
    assert!(text.contains("RC3 Local"), "{text}");
    assert!(text.contains("Other Milestone"), "{text}");
    let plain = stdout(
        repo.arc(&repo.home)
            .args(["workspace", "milestones", "--plain"]),
    );
    assert!(plain.contains(&ms_local), "{plain}");

    // `arc workspace report` omits milestones by default (pull-only), and carries them with `--milestones`.
    let report_default = json_stdout(repo.arc(&repo.home).args(["workspace", "report", "--json"]));
    for proj in report_default["projects"].as_array().unwrap() {
        assert!(proj.get("milestones").is_none(), "{proj}");
    }
    let report_with =
        json_stdout(
            repo.arc(&repo.home)
                .args(["workspace", "report", "--milestones", "--json"]),
        );
    assert_eq!(report_with["schema"], "arc-workspace-report/3");
    assert!(
        report_with["projects"].as_array().unwrap().iter().any(|p| p
            .get("milestones")
            .and_then(|m| m.as_array())
            .is_some_and(|arr| arr.iter().any(|m| m["file"] == ms_local))),
        "{report_with}"
    );
}

/// Claim: `arc milestone` counts multiple items linked to one change accurately
/// across waves/tracks and projects `proof_required`, `proved`, and `proved_by`
/// in `arc-milestone/1` and `--plain` after integration.
#[test]
fn milestone_counts_multiple_items_on_one_change_and_proved_items() {
    let repo = Repo::new();
    let s1 = arc(
        &repo,
        &[
            "progress",
            "start",
            "core",
            "--title",
            "Core",
            "--proof",
            "required",
            "--wave",
            "w0",
            "--item",
            "Core A",
            "--item",
            "Core B",
            "--item-wave",
            "i1=w0",
            "--item-wave",
            "i2=w0",
        ],
    )
    .lines()
    .next()
    .unwrap()
    .to_string();
    let s2 = arc(
        &repo,
        &[
            "progress",
            "start",
            "docs",
            "--title",
            "Docs",
            "--wave",
            "w0",
            "--item",
            "Doc note",
            "--item-wave",
            "i1=w0",
        ],
    )
    .lines()
    .next()
    .unwrap()
    .to_string();
    let ms = arc(
        &repo,
        &[
            "milestone",
            "start",
            "rc-proof",
            "--title",
            "RC Proof",
            "--wave",
            "w0=Delivery",
        ],
    )
    .trim()
    .to_string();
    arc(
        &repo,
        &["milestone", "track", "add", &ms, &s1, "--label", "core"],
    );
    arc(
        &repo,
        &["milestone", "track", "add", &ms, &s2, "--label", "docs"],
    );

    // Link all three items across both tracks to ONE change.
    let change_id = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "combined-delivery",
        "--no-worktree",
        "--item",
        "core:i1",
        "--item",
        "core:i2",
        "--item",
        "docs:i1",
    ])));
    let mid = report(&repo, &ms);
    assert_eq!(mid["counts"]["critical"]["items"], 3);
    assert_eq!(mid["counts"]["critical"]["in_flight"], 3);
    assert_eq!(mid["counts"]["critical"]["complete"], 0);

    // Bind probes covering core:i1 and core:i2 (docs:i1 has proof=none).
    stdout(
        repo.arc(&repo.root)
            .args([
                "brief",
                &change_id,
                "--body-file",
                "-",
                "--probe",
                "check-core=test -f core.txt",
                "--for",
                "core:i1",
                "--for",
                "core:i2",
            ])
            .write_stdin("Combined contract\n"),
    );
    repo.arc(&repo.root)
        .args([
            "verify",
            &change_id,
            "--probe",
            "check-core",
            "--probe-phase",
            "baseline",
        ])
        .assert()
        .success();
    repo.commit(&repo.root, "core.txt", "delivered\n", "feat: deliver core");
    stdout(repo.arc(&repo.root).args(["snapshot", &change_id]));
    repo.arc(&repo.root)
        .args(["verify", &change_id, "--probe", "check-core"])
        .assert()
        .success();
    stdout(
        repo.arc(&repo.root)
            .args(["review", &change_id, "--verdict", "approved"]),
    );
    stdout(repo.arc(&repo.root).args(["land", &change_id]));

    let done_doc = json_stdout(repo.arc(&repo.root).args(["milestone", &ms, "--json"]));
    assert_eq!(done_doc["schema"], "arc-milestone/1");
    let done = &done_doc["milestones"][0];
    let counts = &done["counts"]["critical"];
    assert_eq!(counts["items"], 3);
    assert_eq!(counts["complete"], 3);
    assert_eq!(counts["integrated"], 3);
    assert_eq!(counts["percent"], 100);

    let core_track = &done["tracks"][0];
    assert_eq!(core_track["proof"], "required");
    for idx in 0..2 {
        assert_eq!(core_track["items"][idx]["proof_required"], true);
        assert_eq!(core_track["items"][idx]["proved"], true);
        assert_eq!(
            core_track["items"][idx]["proved_by"],
            serde_json::json!(["check-core"])
        );
    }
    let docs_track = &done["tracks"][1];
    assert!(docs_track.get("proof").is_none());
    assert!(docs_track["items"][0].get("proof_required").is_none());
    assert!(docs_track["items"][0].get("proved").is_none());

    let plain = arc(&repo, &["milestone", &ms, "--plain"]);
    assert!(plain.contains("[proved by check-core]"), "{plain}");
}

fn ask_discussion_question(repo: &Repo, topic: &str) -> (String, String) {
    let (_, file) = journal_artifact(repo, topic, "discussion", &format!("# {topic}\n"));
    repo.arc(&repo.root)
        .args([
            "journal",
            "question",
            &file,
            "--placement",
            "opening",
            "--option",
            "proceed",
            "--option",
            "hold",
            "--body-file",
            "-",
        ])
        .write_stdin("Approve opening the next wave?\n")
        .assert()
        .success();
    let summary =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &file, "--json"]),
        );
    let qid = summary["questions"][0]["id"].as_str().unwrap().to_string();
    (file, qid)
}

fn answer_discussion_question(repo: &Repo, file: &str, qid: &str) {
    stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "answer",
                file,
                "--question",
                qid,
                "--option",
                "proceed",
                "--body-file",
                "-",
            ])
            .write_stdin("Approved.\n"),
    );
}

#[test]
fn milestone_start_contract_defaults_validate_render_and_pass_doctor() {
    let repo = Repo::new();
    let (_, plan) = journal_artifact(&repo, "bp-plan", "plan", "# Bounded plan\n");
    repo.commit(&repo.root, "AGENTS.md", "# Rules\n", "docs: add rules");

    // Invalid scaffold refuses without writing a milestone.
    refuses(
        &repo,
        &[
            "milestone",
            "start",
            "bad-scaffold",
            "--title",
            "Bad scaffold",
            "--brief-scaffold",
            "does-not-exist",
        ],
        "unknown scaffold",
    );

    // Malformed repo-local scaffold front-matter refuses without writing.
    fs::create_dir_all(repo.root.join(".arc/templates")).unwrap();
    fs::write(
        repo.root.join(".arc/templates/broken.md"),
        "+++\nunknown_key = true\n+++\n> Broken\n",
    )
    .unwrap();
    refuses(
        &repo,
        &[
            "milestone",
            "start",
            "broken-scaffold",
            "--title",
            "Broken scaffold",
            "--brief-scaffold",
            "broken",
        ],
        "invalid scaffold",
    );

    // Invalid --must-read locator refuses without writing.
    refuses(
        &repo,
        &[
            "milestone",
            "start",
            "bad-must-read",
            "--title",
            "Bad must-read",
            "--must-read",
            "20261202T000000Z-missing-plan.md",
        ],
        "unknown-locator",
    );
    assert!(
        json_stdout(repo.arc(&repo.root).args(["milestone", "--json"]))["milestones"]
            .as_array()
            .unwrap()
            .is_empty(),
        "refused starts must write no milestones"
    );

    // Valid start deduplicates equivalent --must-read locators and persists cleanly.
    let ms = arc(
        &repo,
        &[
            "milestone",
            "start",
            "playbook",
            "--title",
            "Playbook Milestone",
            "--follows",
            &plan,
            "--brief-scaffold",
            "bounded",
            "--must-read",
            &plan,
            "--must-read",
            &plan,
            "--must-read",
            "HEAD:AGENTS.md",
        ],
    )
    .trim()
    .to_string();

    let json = report(&repo, &ms);
    assert_eq!(json["brief_scaffold"], "bounded");
    assert_eq!(
        json["must_read"],
        serde_json::json!([plan, "HEAD:AGENTS.md"])
    );

    let plain = arc(&repo, &["milestone", &ms, "--plain"]);
    assert!(plain.contains("Brief scaffold: bounded"), "{plain}");
    assert!(plain.contains(&format!("Must read: {plan}")), "{plain}");
    assert!(plain.contains("Must read: HEAD:AGENTS.md"), "{plain}");

    let view = arc(&repo, &["milestone", &ms]);
    assert!(view.contains("brief-scaffold bounded"), "{view}");
    assert!(
        view.contains(&format!("must-read {plan}, HEAD:AGENTS.md")),
        "{view}"
    );

    // Milestones without contract defaults omit both JSON keys.
    let plain_ms = arc(
        &repo,
        &["milestone", "start", "plain-ms", "--title", "Plain"],
    )
    .trim()
    .to_string();
    let plain_json = report(&repo, &plain_ms);
    assert!(plain_json.get("brief_scaffold").is_none());
    assert!(plain_json.get("must_read").is_none());

    // Journal doctor reports clean state.
    repo.arc(&repo.root)
        .args(["journal", "doctor"])
        .assert()
        .success();
}

#[test]
fn milestone_wave_after_question_gates_wave_zero_and_later_waves_until_answered() {
    let repo = Repo::new();
    let (disc0, q0) = ask_discussion_question(&repo, "ca0-gate");
    let (disc1, q1) = ask_discussion_question(&repo, "ca1-gate");
    let (disc_done, q_done) = ask_discussion_question(&repo, "already-settled");
    answer_discussion_question(&repo, &disc_done, &q_done);
    let (_, plan) = journal_artifact(&repo, "not-a-disc", "plan", "# Plan\n");

    let crit = arc(
        &repo,
        &[
            "progress",
            "start",
            "core",
            "--title",
            "Core",
            "--wave",
            "w0",
            "--wave",
            "w1",
            "--wave",
            "w2",
            "--item",
            "Wave 0 task",
            "--item",
            "Wave 1 task",
            "--item",
            "Wave 2 task",
            "--item-wave",
            "i1=w0",
            "--item-wave",
            "i2=w1",
            "--item-wave",
            "i3=w2",
        ],
    )
    .lines()
    .next()
    .unwrap()
    .to_string();
    let side = arc(
        &repo,
        &[
            "progress",
            "start",
            "cleanup",
            "--title",
            "Cleanup",
            "--wave",
            "w0",
            "--item",
            "Sideband task",
            "--item-wave",
            "i1=w0",
        ],
    )
    .lines()
    .next()
    .unwrap()
    .to_string();

    let ms = arc(
        &repo,
        &["milestone", "start", "gated-run", "--title", "Gated Run"],
    )
    .trim()
    .to_string();

    // Refusals: --soft, missing/non-discussion/unknown question, malformed spec.
    refuses(
        &repo,
        &[
            "milestone",
            "wave",
            "add",
            &ms,
            "bad-soft",
            "--soft",
            "--after-question",
            &format!("{disc0}:{q0}"),
        ],
        "cannot be used with",
    );
    refuses(
        &repo,
        &[
            "milestone",
            "wave",
            "add",
            &ms,
            "bad-disc",
            "--after-question",
            &format!("no-such-disc:{q0}"),
        ],
        "no discussion named",
    );
    refuses(
        &repo,
        &[
            "milestone",
            "wave",
            "add",
            &ms,
            "bad-kind",
            "--after-question",
            &format!("{plan}:{q0}"),
        ],
        "discussion artifact",
    );
    refuses(
        &repo,
        &[
            "milestone",
            "wave",
            "add",
            &ms,
            "bad-qid",
            "--after-question",
            &format!("{disc0}:q-nonexistent"),
        ],
        "holds no question",
    );
    refuses(
        &repo,
        &[
            "milestone",
            "wave",
            "add",
            &ms,
            "bad-format",
            "--after-question",
            "missing-colon",
        ],
        "<discussion>:<question>",
    );

    // Advisory-waves milestone refuses --after-question without --gated, accepts with --gated.
    let adv_ms = arc(
        &repo,
        &[
            "milestone",
            "start",
            "adv-run",
            "--title",
            "Advisory Run",
            "--advisory-waves",
        ],
    )
    .trim()
    .to_string();
    refuses(
        &repo,
        &[
            "milestone",
            "wave",
            "add",
            &adv_ms,
            "w0",
            "--after-question",
            &format!("{disc0}:{q0}"),
        ],
        "pass --gated",
    );
    arc(
        &repo,
        &[
            "milestone",
            "wave",
            "add",
            &adv_ms,
            "w0",
            "--gated",
            "--after-question",
            &format!("ca0-gate:{q0}"),
        ],
    );
    assert_eq!(
        report(&repo, &adv_ms)["waves"][0]["after_question"],
        serde_json::json!({ "file": disc0, "question": q0 })
    );

    // Add wave 0 by topic (ca0-gate-discussion suffix form too!) and wave 1 by bare filename,
    // plus wave 2 with an already-answered question.
    arc(
        &repo,
        &[
            "milestone",
            "wave",
            "add",
            &ms,
            "w0",
            "--title",
            "Phase 0",
            "--after-question",
            &format!("ca0-gate-discussion:{q0}"),
        ],
    );
    arc(
        &repo,
        &[
            "milestone",
            "wave",
            "add",
            &ms,
            "w1",
            "--title",
            "Phase 1",
            "--after-question",
            &format!("{disc1}:{q1}"),
        ],
    );
    arc(
        &repo,
        &[
            "milestone",
            "wave",
            "add",
            &ms,
            "w2",
            "--title",
            "Phase 2",
            "--after-question",
            &format!("{disc_done}:{q_done}"),
        ],
    );
    arc(
        &repo,
        &["milestone", "track", "add", &ms, &crit, "--label", "core"],
    );
    arc(
        &repo,
        &[
            "milestone",
            "track",
            "add",
            &ms,
            &side,
            "--role",
            "sideband",
            "--label",
            "cleanup",
        ],
    );

    // Before q0 is answered: wave 0 critical item is blocked; sideband item is still ready.
    let before = report(&repo, &ms);
    assert_eq!(
        before["waves"][0]["after_question"],
        serde_json::json!({ "file": disc0, "question": q0 })
    );
    assert_eq!(before["waves"][0]["question_answered"], false);
    assert_eq!(before["waves"][1]["question_answered"], false);
    assert_eq!(before["waves"][2]["question_answered"], true);
    let crit_items = before["tracks"][0]["items"].as_array().unwrap();
    assert_eq!(crit_items[0]["readiness"], "blocked");
    assert!(
        crit_items[0]["blocked_by"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b["kind"] == "wave"
                && b["wave"] == "w0"
                && b["reason"]
                    .as_str()
                    .is_some_and(|r| r.contains(&format!("waiting on question {disc0}:{q0}")))),
        "expected wave 0 question blocker: {:?}",
        crit_items[0]["blocked_by"]
    );
    assert_eq!(crit_items[1]["readiness"], "blocked");
    assert_eq!(crit_items[2]["readiness"], "blocked");
    assert_eq!(
        before["counts"]["critical"]["ready"],
        serde_json::Value::Null
    );
    assert_eq!(before["counts"]["critical"]["blocked"], 3);
    // Only sideband is ready in --ready output.
    let ready_only = arc(&repo, &["milestone", &ms, "--ready"]);
    assert!(!ready_only.contains("Wave 0 task"), "{ready_only}");
    assert!(ready_only.contains("Sideband task"), "{ready_only}");

    let plain = arc(&repo, &["milestone", &ms, "--plain"]);
    assert!(
        plain.contains(&format!("(after {disc0}:{q0}, waiting)")),
        "{plain}"
    );
    let view = arc(&repo, &["milestone", &ms]);
    assert!(
        view.contains(&format!("after {disc0}:{q0} (waiting)")),
        "{view}"
    );

    // --ignore-waves bypasses question gates as well as wave ordering barriers.
    let ignored =
        json_stdout(
            repo.arc(&repo.root)
                .args(["milestone", &ms, "--ignore-waves", "--json"]),
        )["milestones"][0]
            .clone();
    assert_eq!(ignored["counts"]["critical"]["ready"], 3);
    assert_eq!(ignored["waves"][0]["effective_gated"], false);
    assert_eq!(ignored["waves"][0]["question_answered"], false);

    // Answering q0 opens wave 0 immediately; wave 1 remains blocked.
    answer_discussion_question(&repo, &disc0, &q0);
    let after_q0 = report(&repo, &ms);
    assert_eq!(after_q0["waves"][0]["question_answered"], true);
    assert_eq!(after_q0["tracks"][0]["items"][0]["readiness"], "ready");
    assert_eq!(after_q0["tracks"][0]["items"][1]["readiness"], "blocked");
    let ready_after_q0 = arc(&repo, &["milestone", &ms, "--ready"]);
    assert!(ready_after_q0.contains("Wave 0 task"), "{ready_after_q0}");
    assert!(!ready_after_q0.contains("Wave 1 task"), "{ready_after_q0}");

    // Completing wave 0 still leaves wave 1 blocked until q1 is answered.
    arc(
        &repo,
        &[
            "progress",
            "done",
            "core",
            "i1",
            "--note",
            "finished wave 0",
        ],
    );
    let after_w0_done = report(&repo, &ms);
    assert_eq!(
        after_w0_done["tracks"][0]["items"][1]["readiness"],
        "blocked"
    );
    assert_eq!(
        after_w0_done["tracks"][0]["items"][2]["readiness"],
        "blocked"
    );

    // Answering q1 opens wave 1; once wave 1 finishes, wave 2 (already-answered q_done) opens.
    answer_discussion_question(&repo, &disc1, &q1);
    let after_q1 = report(&repo, &ms);
    assert_eq!(after_q1["waves"][1]["question_answered"], true);
    assert_eq!(after_q1["tracks"][0]["items"][1]["readiness"], "ready");
    assert_eq!(after_q1["tracks"][0]["items"][2]["readiness"], "blocked");

    arc(
        &repo,
        &[
            "progress",
            "done",
            "core",
            "i2",
            "--note",
            "finished wave 1",
        ],
    );
    let after_w1_done = report(&repo, &ms);
    assert_eq!(after_w1_done["tracks"][0]["items"][2]["readiness"], "ready");

    // Journal doctor stays clean.
    repo.arc(&repo.root)
        .args(["journal", "doctor"])
        .assert()
        .success();
}

#[test]
fn milestone_final_round_max_lines_renders_inherits_and_refuses_conflicts() {
    let repo = Repo::new();
    let series = arc(
        &repo,
        &[
            "progress",
            "start",
            "core",
            "--title",
            "Core",
            "--item",
            "First slice",
        ],
    )
    .lines()
    .next()
    .unwrap()
    .trim()
    .to_string();
    let ms1 = arc(
        &repo,
        &[
            "milestone",
            "start",
            "m1",
            "--title",
            "Milestone One",
            "--review-rounds",
            "1",
            "--final-round-max-lines",
            "25",
        ],
    )
    .lines()
    .next()
    .unwrap()
    .trim()
    .to_string();
    arc(&repo, &["milestone", "track", "add", &ms1, &series]);

    let plain = arc(&repo, &["milestone", &ms1, "--plain"]);
    assert!(plain.contains("review rounds: 1"), "{plain}");
    assert!(plain.contains("final round max lines: 25"), "{plain}");

    let json = report(&repo, &ms1);
    assert_eq!(json["review_rounds"], 1, "{json}");
    assert_eq!(json["final_round_max_lines"], 25, "{json}");

    // Opening a change linked to the tracked series inherits milestone_final_round_max_lines.
    let change_id = opened_change_id(&arc(
        &repo,
        &[
            "begin",
            "ms-inherit",
            "--no-worktree",
            "--item",
            &format!("{series}:i1"),
        ],
    ));
    let shown = json_stdout(repo.arc(&repo.root).args(["show", &change_id, "--json"]));
    assert_eq!(shown["milestone_review_rounds"], 1, "{shown}");
    assert_eq!(shown["milestone_final_round_max_lines"], 25, "{shown}");
    let status = json_stdout(repo.arc(&repo.root).args(["status", &change_id, "--json"]));
    assert_eq!(status["review_rounds"], 1, "{status}");
    assert_eq!(status["final_round_max_lines"], 25, "{status}");

    // A second open milestone attaching the same series with a conflicting limit refuses `begin --item`.
    let ms2 = arc(
        &repo,
        &[
            "milestone",
            "start",
            "m2",
            "--title",
            "Milestone Two",
            "--final-round-max-lines",
            "40",
        ],
    )
    .lines()
    .next()
    .unwrap()
    .trim()
    .to_string();
    arc(&repo, &["milestone", "track", "add", &ms2, &series]);
    let series_i2 = arc(&repo, &["progress", "add", &series, "Second slice"]);
    let _ = series_i2;
    repo.arc(&repo.root)
        .args([
            "begin",
            "ms-conflict",
            "--no-worktree",
            "--item",
            &format!("{series}:i2"),
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "conflicting milestone final-round max lines",
        ));
}

/// A complete critical count can hide a transferred promise. Keep both links
/// to a shared change, and read only the transfer and explicit prerequisite.
#[test]
fn settlement_follows_required_items_beyond_the_critical_count() {
    let repo = Repo::new();
    let dest = sibling_project(&repo, "destination");
    let side = sibling_project(&repo, "optional");
    let core = start_series(&repo, &repo.root, "core");
    let remote = start_series(&repo, &dest, "next");
    let context = start_series(&repo, &side, "extras");
    for title in ["First", "Second", "Move"] {
        arc(&repo, &["progress", "add", &core, title]);
    }
    for title in ["Dependency", "Unrelated"] {
        stdout(repo.arc(&side).args(["progress", "add", &context, title]));
    }
    stdout(repo.arc(&dest).args(["progress", "add", &remote, "Decoy"]));
    let ms = arc(
        &repo,
        &["milestone", "start", "release", "--title", "Release"],
    );
    let ms = ms.trim();
    arc(&repo, &["milestone", "track", "add", ms, &core]);
    arc(
        &repo,
        &[
            "milestone",
            "track",
            "add",
            ms,
            &format!("optional::{context}"),
            "--role",
            "sideband",
        ],
    );
    arc(
        &repo,
        &[
            "progress",
            "transfer",
            &core,
            "i3",
            "--to",
            &format!("destination::{remote}"),
            "--reason",
            "Carry forward",
        ],
    );
    let change = opened_change_id(&arc(
        &repo,
        &[
            "begin",
            "shared",
            "--no-worktree",
            "--item",
            "core:i1",
            "--item",
            "core:i2",
        ],
    ));
    repo.commit(&repo.root, "both", "shared\n", "feat: shared");
    arc(&repo, &["snapshot", &change]);
    git(&repo.root, &["update-ref", "refs/heads/master", "HEAD"]);
    arc(&repo, &["close", &change, "--assert-integrated", "HEAD"]);

    let journal = |cwd: &Path| {
        Path::new(stdout(repo.arc(cwd).args(["journal", "dir"])).trim()).join("events.jsonl")
    };
    let dest_log = journal(&dest);
    let side_log = journal(&side);
    let dest_bytes = fs::read(&dest_log).unwrap();
    let side_bytes = fs::read(&side_log).unwrap();
    fs::write(&dest_log, "not-json\n").unwrap();
    fs::write(&side_log, "not-json\n").unwrap();
    let before = report(&repo, ms);
    assert_eq!(before["counts"]["critical"]["percent"], 100);
    let local = journal(&repo.root);
    let recorded = fs::read(&local).unwrap();
    let count = event_count(&repo, &change);
    let args = ["milestone", ms, "--settlement", "--json"];
    let read = || json_stdout(repo.arc(&repo.root).args(args));
    let partial = read();
    assert_eq!(partial["schema"], "arc-settlement/1");
    assert_eq!(partial["partial"], true);
    assert_eq!(partial["coverage_judgment"], "missing");
    assert_eq!(partial["items"].as_array().unwrap().len(), 3);
    assert_eq!(partial["changes"].as_array().unwrap().len(), 1);
    assert_eq!(partial["changes"][0]["stage"], "integrated");
    assert_eq!(partial["changes"][0]["integration"]["kind"], "asserted");
    assert_eq!(partial["changes"][0]["gate_basis"]["status"], "unrecorded");
    for i in 0..2 {
        assert_eq!(partial["items"][i]["link"]["change"], change);
    }
    assert_eq!(partial["items"][2]["transferred_to"]["series"], remote);
    assert_eq!(partial["unknowns"].as_array().unwrap().len(), 1);
    assert_eq!(partial["unknowns"][0]["subject"]["series"], remote);
    assert_eq!(partial["projects"].as_array().unwrap().len(), 2);
    let (trace, _, code) = super::landing_reads::traced(&repo, &repo.root, &args);
    assert_eq!(code, Some(0));
    assert_eq!(trace["counts"]["journal_projections"], 2, "{trace}");
    assert_eq!(trace["counts"]["changes_reduced"], 1, "{trace}");
    let plain = arc(&repo, &["milestone", ms, "--settlement", "--plain"]);
    assert!(plain.contains("coverage judgment missing") && plain.contains(&remote));
    assert_eq!(plain, arc(&repo, &["milestone", ms, "--settlement"]));
    assert_eq!(before, report(&repo, ms));
    assert_eq!(recorded, fs::read(&local).unwrap());
    assert_eq!(count, event_count(&repo, &change));
    let decoy = String::from_utf8(dest_bytes.clone())
        .unwrap()
        .replace(r#""item":"i3""#, r#""item":"i9""#);
    fs::write(&dest_log, decoy).unwrap();
    let mismatch = read();
    assert_eq!(mismatch["items"].as_array().unwrap().len(), 3);
    assert!(mismatch["unknowns"][0]["reason"]
        .as_str()
        .unwrap()
        .contains("origin mismatch"));
    fs::write(&dest_log, dest_bytes).unwrap();
    let restored = read();
    assert_eq!(restored["unknowns"], serde_json::json!([]));
    assert_eq!(restored["partial"], false);
    assert_eq!(restored["changes"], partial["changes"]);
    assert_eq!(restored["items"].as_array().unwrap().len(), 4);
    assert_eq!(restored["items"][3]["transferred_from"]["series"], core);
    assert_eq!(restored["items"][3]["state"], "open");
    assert_eq!(restored["items"][3]["unmapped"], true);
    assert!(!restored.to_string().contains("Decoy"));

    fs::write(&side_log, &side_bytes).unwrap();
    stdout(repo.arc(&dest).args([
        "progress",
        "depend",
        &remote,
        "i2",
        "--on",
        "optional::extras:i1",
    ]));
    let dependent = read();
    assert_eq!(dependent["items"].as_array().unwrap().len(), 5);
    assert_eq!(dependent["items"][4]["title"], "Dependency");
    assert_eq!(dependent["items"][4]["in_root"], false);
    assert!(!dependent.to_string().contains("Unrelated"));
    fs::write(&side_log, "not-json\n").unwrap();
    let missing = read();
    assert_eq!(missing["unknowns"][0]["subject"]["series"], context);
    assert_eq!(missing["unknowns"][0]["subject"]["item"], "i1");
    arc(
        &repo,
        &[
            "milestone",
            "track",
            "role",
            ms,
            &format!("optional::{context}"),
            "critical",
        ],
    );
    assert!(read()["unknowns"]
        .as_array()
        .unwrap()
        .iter()
        .any(|u| u["subject"]["role"] == "critical"));
    for filter in ["--ready", "--ignore-waves"] {
        refuses(&repo, &["milestone", ms, "--settlement", filter], filter);
    }
    refuses(&repo, &["milestone", "--settlement"], "<MILESTONE>");
}
