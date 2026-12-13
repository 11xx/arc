//! `ARC_TRACE=1` adds one `arc-perf/1` record to stderr at every exit and
//! changes nothing else a command does: its stdout, its exit status and every
//! file it could write stay what they are without the trace.

use super::common::*;
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// Every `arc-perf` record on a run's stderr.
fn records(stderr: &[u8]) -> Vec<Value> {
    String::from_utf8_lossy(stderr)
        .lines()
        .filter(|line| line.contains("\"arc-perf/"))
        .map(|line| serde_json::from_str(line).expect("a trace line is JSON"))
        .collect()
}

/// Run `arc` in `cwd` with `ARC_TRACE` set to `trace` when one is given.
fn run(repo: &Repo, cwd: &Path, args: &[&str], trace: Option<&str>) -> std::process::Output {
    let mut command = repo.arc(cwd);
    command.env_remove("ARC_TRACE").args(args);
    if let Some(trace) = trace {
        command.env("ARC_TRACE", trace);
    }
    command.output().unwrap()
}

/// The one record a traced run wrote, beside the run's output.
fn traced(repo: &Repo, args: &[&str]) -> (std::process::Output, Value) {
    let output = run(repo, &repo.root, args, Some("1"));
    let mut found = records(&output.stderr);
    assert_eq!(
        found.len(),
        1,
        "arc {args:?} writes one trace record: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    (output, found.remove(0))
}

/// Every file under `dir`, with its bytes.
fn files(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut held = BTreeMap::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(at) = pending.pop() {
        for entry in fs::read_dir(&at).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                held.insert(path.clone(), fs::read(&path).unwrap());
            }
        }
    }
    held
}

/// What a run could have written: the fixture's home, which holds the
/// journal and configuration, and its ledger.
fn written(repo: &Repo) -> (BTreeMap<PathBuf, Vec<u8>>, BTreeMap<PathBuf, Vec<u8>>) {
    (files(&repo.home), files(&repo.root.join(".git/arc")))
}

/// Claim: a traced command prints the same stdout and exits with the same
/// status as an untraced one, writes no file, and adds exactly one
/// `arc-perf/1` line to stderr; `ARC_TRACE` set to anything but `1` traces
/// nothing. Rejects a record on stdout or in a file, a trace that alters
/// the exit status, and a trace on by any non-empty value.
#[test]
fn a_trace_changes_nothing_but_stderr() {
    let repo = Repo::new();
    let (change, _, _) = change_with_patchset(&repo, "traced");
    for args in [
        vec!["list"],
        vec!["show", change.as_str(), "--json"],
        vec!["check", change.as_str()],
    ] {
        let plain = run(&repo, &repo.root, &args, None);
        let before = written(&repo);
        let (traced_run, record) = traced(&repo, &args);
        assert_eq!(record["schema"], "arc-perf/1", "{record}");
        assert!(written(&repo) == before, "arc {args:?} wrote a file");
        assert_eq!(traced_run.stdout, plain.stdout, "arc {args:?} stdout");
        assert_eq!(traced_run.status.code(), plain.status.code(), "{args:?}");
        assert!(records(&plain.stderr).is_empty(), "{args:?} untraced");
        let off = run(&repo, &repo.root, &args, Some("0"));
        assert!(records(&off.stderr).is_empty(), "{args:?} ARC_TRACE=0");
    }
}

/// Claim: the record is written whichever way arc exits, naming the outcome
/// and the status: success, a status the command chose, an error, refused
/// arguments and printed help. Rejects an exit path that leaves without the
/// record or names the wrong outcome.
#[test]
fn a_trace_is_written_on_every_exit_path() {
    let repo = Repo::new();
    let (change, _, _) = change_with_patchset(&repo, "exits");
    let blocked = run(&repo, &repo.root, &["check", &change], None)
        .status
        .code()
        .unwrap();
    assert_ne!(blocked, 0, "an unreviewed change's check is blocked");
    for (args, command, outcome, code) in [
        (vec!["list"], json!("list"), "exited", 0),
        (
            vec!["check", change.as_str()],
            json!("check"),
            "exited",
            blocked,
        ),
        (vec!["show", "no-such-change"], json!("show"), "error", 1),
        (vec!["list", "--no-such-flag"], Value::Null, "usage", 2),
        (vec!["--help"], Value::Null, "exited", 0),
    ] {
        let (output, record) = traced(&repo, &args);
        assert_eq!(output.status.code(), Some(code), "{args:?}");
        assert_eq!(record["outcome"], outcome, "{args:?}: {record}");
        assert_eq!(record["exit_code"], code, "{args:?}: {record}");
        assert_eq!(record["command"], command, "{args:?}: {record}");
    }
}

/// Claim: an aggregate read's record counts its ledger work, each event file
/// and the import batch opened and decoded once, the repository events
/// materialized once and every change reduced, and names no path or argument
/// value. Rejects counters that double count, miss a namespace, or leak the
/// fixture's paths or the selected change, and a privilege scope that decodes
/// the import batches the store already holds.
#[test]
fn a_trace_counts_ledger_work_and_names_no_path_or_argument() {
    let source = Repo::new();
    let (imported, _, _) = change_with_patchset(&source, "received");
    let bundle = source.home.join("received.json");
    source
        .arc(&source.root)
        .args(["export", &imported, "--output", bundle.to_str().unwrap()])
        .assert()
        .success();
    let repo = Repo::new();
    deliver_git_objects(&source, &repo);
    repo.arc(&repo.root)
        .args(["import", bundle.to_str().unwrap()])
        .assert()
        .success();
    let (local, _, _) = change_with_patchset(&repo, "local");
    stdout(repo.arc(&repo.root).args([
        "run",
        "dispatch",
        "--route",
        "fixture-route",
        "--worktree",
        "/work/run",
        "--change",
        &local,
    ]));
    let ledger = repo.root.join(".git/arc");
    let count = |dir: PathBuf| fs::read_dir(dir).map_or(0, |entries| entries.count());
    let change_files = count(ledger.join("changes").join(&local).join("events"))
        + count(ledger.join("changes").join(&imported).join("events"));
    let repository_files = count(ledger.join("repository/events"));
    assert!(repository_files > 0, "the dispatch is a repository event");
    let imports = count(ledger.join("imports"));
    assert_eq!(imports, 1, "the import publishes one batch");

    let (_, record) = traced(&repo, &["list"]);
    assert_eq!(record["command"], "list", "{record}");
    assert_eq!(record["counts"]["changes_reduced"], 2, "{record}");
    assert_eq!(
        record["counts"]["repository_materializations"], 1,
        "{record}"
    );
    let ledger_counts = &record["ledger"];
    assert_eq!(ledger_counts["change"]["opened"], change_files, "{record}");
    assert_eq!(
        ledger_counts["repository"]["opened"], repository_files,
        "{record}"
    );
    assert_eq!(ledger_counts["import"]["opened"], imports, "{record}");
    for namespace in ["change", "repository", "import"] {
        let opened = &ledger_counts[namespace]["opened"];
        assert_eq!(&ledger_counts[namespace]["opens"], opened, "{record}");
        assert!(ledger_counts[namespace]["bytes"].as_u64().unwrap() > 0);
    }
    for namespace in ["change", "repository", "import"] {
        let opened = &ledger_counts[namespace]["opened"];
        assert_eq!(&ledger_counts[namespace]["decoded"], opened, "{record}");
    }
    assert!(record["phases"]["read"]["calls"].as_u64().unwrap() > 0);

    let (_, record) = traced(&repo, &["check", &local]);
    let text = record.to_string();
    for leak in [
        repo.root.to_str().unwrap(),
        repo.home.to_str().unwrap(),
        local.as_str(),
    ] {
        assert!(!text.contains(leak), "the record names {leak}: {text}");
    }
    let children = record["children"]["by_kind"].as_object().unwrap();
    assert!(
        children.keys().any(|kind| kind.starts_with("git ")),
        "{record}"
    );
    let runs: u64 = children
        .values()
        .map(|kind| kind["runs"].as_u64().unwrap())
        .sum();
    assert_eq!(record["children"]["runs"], runs, "{record}");
}

/// Claim: tracing attributes every Git launch to a source coordinate without
/// runtime paths or argument values. Rejects unattributed or duplicated launches
/// and disclosure of a fixture directory in a call-site label.
#[test]
fn git_launches_have_source_attribution() {
    let repo = Repo::new();
    let (_, record) = traced(&repo, &["catchup", "--json"]);
    let sites = record["children"]["git_by_site"].as_object().unwrap();
    let launches: u64 = record["children"]["by_kind"]
        .as_object()
        .unwrap()
        .iter()
        .filter(|(kind, _)| kind.as_str() == "git" || kind.starts_with("git "))
        .map(|(_, value)| value["runs"].as_u64().unwrap())
        .sum();
    assert!(launches > 0);
    assert_eq!(
        sites.values().map(|v| v.as_u64().unwrap()).sum::<u64>(),
        launches
    );
    for site in sites.keys() {
        let (file, line) = site.rsplit_once(':').unwrap();
        assert!(
            file.starts_with("src/") && line.parse::<u32>().is_ok(),
            "{site}"
        );
        assert!(!site.contains(repo.root.to_str().unwrap()), "{site}");
    }
}

/// Claim: closed changes populate a validated derived read cache under
/// `.git/arc/cache/closed-states/` so warm aggregate reads reduce only open
/// changes, produce identical output, invalidate immediately on
/// post-integration writes, and fall back silently when the cache is corrupt
/// or read-only.
#[test]
fn closed_change_cache_accelerates_warm_reads_invalidates_and_falls_back_cleanly() {
    use std::os::unix::fs::PermissionsExt;

    let repo = Repo::new();
    let mut closed_ids = Vec::new();
    for index in 0..8 {
        let slug = format!("closed-{index}");
        let (id, _, _) = change_with_patchset(&repo, &slug);
        repo.arc(&repo.root)
            .args(["integrate", &id, "--debt", "defer audit"])
            .assert()
            .success();
        closed_ids.push(id);
    }
    let (open_id, _, _) = change_with_patchset(&repo, "still-open");
    let cache_dir = repo.root.join(".git/arc/cache/closed-states");
    let _ = fs::remove_dir_all(&cache_dir);

    // Cold read: reduces every change and populates closed-change cache files.
    let (cold_list, cold_trace) = traced(&repo, &["list", "--open", "--json"]);
    assert_eq!(cold_trace["counts"]["changes_reduced"], 9, "{cold_trace}");
    assert_eq!(
        cold_trace["cache"]["closed_change_states"]["misses"], 8,
        "{cold_trace}"
    );
    for id in &closed_ids {
        assert!(
            cache_dir.join(format!("{id}.json")).is_file(),
            "missing cache for {id}"
        );
    }
    assert!(
        !cache_dir.join(format!("{open_id}.json")).exists(),
        "open change must not be cached"
    );

    // Warm read: reduces only the 1 open change and serves all 8 closed changes from cache.
    let (warm_list, warm_trace) = traced(&repo, &["list", "--open", "--json"]);
    assert_eq!(warm_list.stdout, cold_list.stdout);
    assert_eq!(warm_trace["counts"]["changes_reduced"], 1, "{warm_trace}");
    assert_eq!(
        warm_trace["cache"]["closed_change_states"]["hits"], 8,
        "{warm_trace}"
    );
    assert!(
        warm_trace["ledger"]["change"]["opened"].as_u64().unwrap()
            < cold_trace["ledger"]["change"]["opened"].as_u64().unwrap(),
        "warm read should open fewer change event files: cold={cold_trace} warm={warm_trace}"
    );

    // `debt-list` also hits cache for every closed change and matches uncached output.
    let (warm_debt, debt_trace) = traced(&repo, &["debt-list", "--json"]);
    assert_eq!(debt_trace["counts"]["changes_reduced"], 1, "{debt_trace}");
    assert_eq!(
        debt_trace["cache"]["closed_change_states"]["hits"], 8,
        "{debt_trace}"
    );

    // Post-integration debt importance declaration invalidates that change immediately
    // even if a stale pre-write cache entry remains on disk.
    let target = &closed_ids[0];
    let target_cache = cache_dir.join(format!("{target}.json"));
    let pre_imp_cache = fs::read(&target_cache).unwrap();
    repo.arc(&repo.root)
        .args([
            "debt",
            target,
            "--importance",
            "high",
            "--note",
            "escalated",
        ])
        .assert()
        .success();
    fs::write(&target_cache, &pre_imp_cache).unwrap();
    let (after_imp, after_imp_trace) = traced(&repo, &["debt-list", "--json"]);
    assert_ne!(after_imp.stdout, warm_debt.stdout);
    let after_imp_stdout = String::from_utf8_lossy(&after_imp.stdout);
    assert!(after_imp_stdout.contains("\"high\""), "{after_imp_stdout}");
    assert_eq!(
        after_imp_trace["counts"]["changes_reduced"], 2,
        "{after_imp_trace}"
    );
    assert_eq!(
        after_imp_trace["cache"]["closed_change_states"]["hits"], 7,
        "{after_imp_trace}"
    );

    // Post-integration changelog invalidates that change immediately.
    let pre_cl_cache = fs::read(&target_cache).unwrap();
    repo.arc(&repo.root)
        .args([
            "changelog",
            target,
            "--category",
            "Fixed",
            "--body-file",
            "-",
        ])
        .write_stdin("cache check\n")
        .assert()
        .success();
    fs::write(&target_cache, &pre_cl_cache).unwrap();
    let (_, after_cl_trace) = traced(&repo, &["list", "--open", "--json"]);
    assert_eq!(
        after_cl_trace["counts"]["changes_reduced"], 2,
        "{after_cl_trace}"
    );
    assert_eq!(
        after_cl_trace["cache"]["closed_change_states"]["hits"], 7,
        "{after_cl_trace}"
    );

    // Corrupt + read-only cache falls back cleanly with zero stderr noise and identical stdout.
    fs::write(cache_dir.join(format!("{target}.json")), b"not-json").unwrap();
    fs::set_permissions(&cache_dir, fs::Permissions::from_mode(0o500)).unwrap();
    let ro_out = repo
        .arc(&repo.root)
        .args(["list", "--open", "--json"])
        .output()
        .unwrap();
    fs::set_permissions(&cache_dir, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(ro_out.status.success(), "{ro_out:?}");
    assert!(
        ro_out.stderr.is_empty(),
        "fallback must not emit noisy warnings: {}",
        String::from_utf8_lossy(&ro_out.stderr)
    );
    assert_eq!(ro_out.stdout, cold_list.stdout);
}

/// Claim: warm `journal open --json` and `journal catchup --json` serve from
/// the validated `journal_projection` cache without re-reading closed change
/// states, and `arc catchup --sessions 0 --json` reads closed change states
/// once (never twice) with byte-identical output between cold and warm runs.
#[test]
fn journal_projection_cache_and_catchup_avoid_duplicate_closed_change_reads() {
    fn strip_live_fields(value: &mut Value) {
        match value {
            Value::Object(map) => {
                map.remove("age_seconds");
                map.remove("untouched_seconds");
                map.remove("oldest_age_seconds");
                map.remove("free_bytes");
                for child in map.values_mut() {
                    strip_live_fields(child);
                }
            }
            Value::Array(items) => {
                for item in items {
                    strip_live_fields(item);
                }
            }
            _ => {}
        }
    }

    let repo = Repo::new();
    for index in 0..4 {
        let slug = format!("closed-j-{index}");
        let (id, _, _) = change_with_patchset(&repo, &slug);
        repo.arc(&repo.root)
            .args(["integrate", &id, "--debt", "defer audit"])
            .assert()
            .success();
    }
    repo.arc(&repo.root)
        .args(["journal", "todo", "queued", "--title", "Queued Work"])
        .assert()
        .success();

    // Warm the P1 closed-change cache first.
    repo.arc(&repo.root)
        .args(["list", "--open", "--json"])
        .assert()
        .success();

    let proj_cache = repo.root.join(".git/arc/cache/journal-projection-v1.json");
    let _ = fs::remove_file(&proj_cache);

    // Cold `journal open --json`: misses projection cache, populates it.
    let (cold_open, cold_open_trace) = traced(&repo, &["journal", "open", "--json"]);
    assert_eq!(
        cold_open_trace["cache"]["journal_projection"]["misses"], 1,
        "{cold_open_trace}"
    );
    assert!(proj_cache.is_file());

    // Warm `journal open --json`: hits projection cache with zero closed-change reads.
    let (warm_open, warm_open_trace) = traced(&repo, &["journal", "open", "--json"]);
    assert_eq!(
        warm_open_trace["cache"]["journal_projection"]["hits"], 1,
        "{warm_open_trace}"
    );
    assert!(
        warm_open_trace["cache"]
            .get("closed_change_states")
            .is_none(),
        "warm journal open must not touch closed change states: {warm_open_trace}"
    );
    let mut o1: Value = serde_json::from_slice(&cold_open.stdout).unwrap();
    let mut o2: Value = serde_json::from_slice(&warm_open.stdout).unwrap();
    strip_live_fields(&mut o1);
    strip_live_fields(&mut o2);
    assert_eq!(o1, o2);

    // Warm `journal catchup --json`: hits projection cache with zero closed-change reads.
    let (warm_jc, warm_jc_trace) = traced(&repo, &["journal", "catchup", "--json"]);
    assert!(warm_jc.status.success());
    assert_eq!(
        warm_jc_trace["cache"]["journal_projection"]["hits"], 1,
        "{warm_jc_trace}"
    );
    assert!(
        warm_jc_trace["cache"].get("closed_change_states").is_none(),
        "warm journal catchup must not touch closed change states: {warm_jc_trace}"
    );

    // `arc catchup --sessions 0 --json` reads closed_change_states ONCE on cold AND warm runs,
    // and produces byte-identical JSON (modulo live ages/free_bytes).
    let _ = fs::remove_file(&proj_cache);
    let (cold_catchup, cold_catchup_trace) =
        traced(&repo, &["catchup", "--sessions", "0", "--json"]);
    assert!(cold_catchup.status.success());
    assert_eq!(
        cold_catchup_trace["cache"]["closed_change_states"]["hits"], 4,
        "cold catchup must read closed change states once (not twice): {cold_catchup_trace}"
    );

    let (warm_catchup, warm_catchup_trace) =
        traced(&repo, &["catchup", "--sessions", "0", "--json"]);
    assert!(warm_catchup.status.success());
    assert_eq!(
        warm_catchup_trace["cache"]["closed_change_states"]["hits"], 4,
        "warm catchup must read closed change states once (not twice): {warm_catchup_trace}"
    );
    assert_eq!(
        warm_catchup_trace["cache"]["journal_projection"]["hits"], 1,
        "{warm_catchup_trace}"
    );
    let mut c1: Value = serde_json::from_slice(&cold_catchup.stdout).unwrap();
    let mut c2: Value = serde_json::from_slice(&warm_catchup.stdout).unwrap();
    strip_live_fields(&mut c1);
    strip_live_fields(&mut c2);
    assert_eq!(c1, c2);
}
