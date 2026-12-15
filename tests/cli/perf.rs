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

/// Strip live wall-clock age and disk-space fields before comparing JSON
/// across cold and warm runs.
fn strip_live_fields(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.remove("age_seconds");
            map.remove("untouched_seconds");
            map.remove("oldest_age_seconds");
            map.remove("free_bytes");
            map.remove("used_bytes");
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

/// Total Git subprocess launches recorded in an `arc-perf/1` trace.
fn git_runs(trace: &Value) -> u64 {
    trace["children"]["by_kind"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(k, _)| k.as_str() == "git" || k.starts_with("git "))
        .filter_map(|(_, v)| v["runs"].as_u64())
        .sum()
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

/// Claim: orientation summary and repo-inputs caches keep cold vs warm outputs
/// byte-identical (modulo live timestamps/disk space) across read commands,
/// invalidate immediately on post-integration mutations, reject symlinks,
/// degrade cleanly when corrupt or read-only, and hold the warm Git floor.
#[test]
fn orientation_caches_keep_read_outputs_identical_invalidate_and_bound_git_floor() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let repo = Repo::new();
    let mut closed_ids = Vec::new();
    for index in 0..5 {
        let slug = format!("orient-closed-{index}");
        let (id, _, _) = change_with_patchset(&repo, &slug);
        repo.arc(&repo.root)
            .args(["integrate", &id, "--debt", "defer audit"])
            .assert()
            .success();
        closed_ids.push(id);
    }
    // Keep the oldest debt well inside a day bucket. The two reads can
    // straddle a second boundary even when every cached field is identical.
    age_event(&repo, &closed_ids[0], "debt-declared", 36 * 3600);
    let (open_id, _, _) = change_with_patchset(&repo, "orient-open");
    repo.arc(&repo.root)
        .args(["journal", "todo", "orient-todo", "--title", "Orient Todo"])
        .assert()
        .success();

    let cache_dir = repo.root.join(".git/arc/cache");
    let closed_summary = cache_dir.join("closed-summary-v1.json");
    let repo_inputs = cache_dir.join("repo-inputs-v1.json");
    let proj_cache = cache_dir.join("journal-projection-v1.json");

    let remove_derived = || {
        let _ = fs::remove_file(&closed_summary);
        let _ = fs::remove_file(&repo_inputs);
        let _ = fs::remove_file(&proj_cache);
    };

    // Cold vs warm byte-identical / mod-live JSON check across all orientation commands.
    for args in [
        &["list", "--open", "--json"][..],
        &["list", "--open"][..],
        &["debt-list", "--json"][..],
        &["debt-list"][..],
        &["inbox", "--json"][..],
        &["inbox"][..],
        &["resume", "--startup", "--json"][..],
        &["resume", "--startup"][..],
        &["catchup", "--sessions", "0", "--json"][..],
        &["catchup", "--sessions", "0"][..],
    ] {
        remove_derived();
        let cold = repo.arc(&repo.root).args(args).output().unwrap();
        assert!(cold.status.success(), "{args:?}: {cold:?}");
        let warm = repo.arc(&repo.root).args(args).output().unwrap();
        assert!(warm.status.success(), "{args:?}: {warm:?}");
        if args.contains(&"--json") {
            let mut c: Value = serde_json::from_slice(&cold.stdout).unwrap();
            let mut w: Value = serde_json::from_slice(&warm.stdout).unwrap();
            strip_live_fields(&mut c);
            strip_live_fields(&mut w);
            assert_eq!(c, w, "cold vs warm JSON diverged for {args:?}");
        } else {
            assert_eq!(
                cold.stdout, warm.stdout,
                "cold vs warm text diverged for {args:?}"
            );
            if args[0] == "catchup" {
                assert!(String::from_utf8_lossy(&warm.stdout).contains("; oldest 1d;"));
            }
        }
    }

    assert!(closed_summary.is_file());
    assert!(repo_inputs.is_file());

    // Warm Git floor & cache hit checks.
    let (warm_list, warm_list_trace) = traced(&repo, &["list", "--open", "--json"]);
    assert!(warm_list.status.success());
    assert_eq!(
        warm_list_trace["cache"]["closed_summary_index"]["hits"], 5,
        "{warm_list_trace}"
    );
    assert_eq!(
        warm_list_trace["cache"]["repo_inputs_cache"]["hits"], 1,
        "{warm_list_trace}"
    );
    assert!(
        git_runs(&warm_list_trace) <= 2,
        "warm list --open exceeded 2 git spawns: {warm_list_trace}"
    );

    let (_, warm_debt_trace) = traced(&repo, &["debt-list", "--json"]);
    assert_eq!(
        warm_debt_trace["cache"]["closed_summary_index"]["hits"], 5,
        "{warm_debt_trace}"
    );
    assert!(
        git_runs(&warm_debt_trace) <= 2,
        "warm debt-list exceeded 2 git spawns: {warm_debt_trace}"
    );

    let (_, warm_inbox_trace) = traced(&repo, &["inbox", "--json"]);
    assert_eq!(
        warm_inbox_trace["children"]["by_kind"]["git for-each-ref"]["runs"], 1,
        "{warm_inbox_trace}"
    );

    // Post-integration debt importance and audit discharge invalidate immediately.
    let target = &closed_ids[0];
    repo.arc(&repo.root)
        .args(["debt", target, "--importance", "high", "--reason", "urgent"])
        .assert()
        .success();
    let after_imp = repo
        .arc(&repo.root)
        .args(["debt-list", "--json"])
        .output()
        .unwrap();
    assert!(after_imp.status.success());
    let imp_json: Value = serde_json::from_slice(&after_imp.stdout).unwrap();
    let target_row = imp_json["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["change_id"] == target.as_str())
        .expect("target still owed");
    assert_eq!(target_row["debt"]["importance"]["rank"], "high");

    repo.arc(&repo.root)
        .args([
            "audit",
            target,
            "--verdict",
            "approved",
            "--actor",
            "auditor",
        ])
        .assert()
        .success();
    let after_audit = repo
        .arc(&repo.root)
        .args(["debt-list", "--json"])
        .output()
        .unwrap();
    assert!(after_audit.status.success());
    let audit_json: Value = serde_json::from_slice(&after_audit.stdout).unwrap();
    assert!(
        !audit_json["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["change_id"] == target.as_str()),
        "discharged debt must disappear immediately from warm debt-list"
    );
    assert!(!open_id.is_empty());

    // Symlinked cache files are rejected without following or overwriting the target.
    let decoy_summary = repo.root.join("decoy-summary.json");
    let decoy_repo = repo.root.join("decoy-repo.json");
    fs::write(&decoy_summary, b"sentinel-summary").unwrap();
    fs::write(&decoy_repo, b"sentinel-repo").unwrap();
    let _ = fs::remove_file(&closed_summary);
    let _ = fs::remove_file(&repo_inputs);
    symlink(&decoy_summary, &closed_summary).unwrap();
    symlink(&decoy_repo, &repo_inputs).unwrap();

    let symlink_out = repo
        .arc(&repo.root)
        .args(["debt-list", "--json"])
        .output()
        .unwrap();
    assert!(symlink_out.status.success());
    assert!(
        symlink_out.stderr.is_empty(),
        "symlink fallback must not emit stderr: {}",
        String::from_utf8_lossy(&symlink_out.stderr)
    );
    assert_eq!(symlink_out.stdout, after_audit.stdout);
    assert_eq!(fs::read(&decoy_summary).unwrap(), b"sentinel-summary");
    assert_eq!(fs::read(&decoy_repo).unwrap(), b"sentinel-repo");

    // Corrupt cache files + read-only cache dir fall back cleanly with zero stderr.
    let _ = fs::remove_file(&closed_summary);
    let _ = fs::remove_file(&repo_inputs);
    fs::write(&closed_summary, b"{corrupt").unwrap();
    fs::write(&repo_inputs, b"{corrupt").unwrap();
    fs::set_permissions(&cache_dir, fs::Permissions::from_mode(0o500)).unwrap();
    let ro_out = repo
        .arc(&repo.root)
        .args(["debt-list", "--json"])
        .output()
        .unwrap();
    fs::set_permissions(&cache_dir, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(ro_out.status.success(), "{ro_out:?}");
    assert!(
        ro_out.stderr.is_empty(),
        "read-only fallback must not emit stderr: {}",
        String::from_utf8_lossy(&ro_out.stderr)
    );
    assert_eq!(ro_out.stdout, after_audit.stdout);
}

/// Claim: on a mature synthetic ledger (25 closed changes, 2 open changes, and
/// 30 journal artifacts), warm everyday orientation and journal reads hold
/// deterministic structural ceilings via `ARC_TRACE=1` (derived cache hits,
/// bounded `changes_reduced`, bounded ledger file opens, and bounded Git
/// subprocess counts), match cold JSON byte-for-byte modulo live ages/disk
/// space, and invalidate and re-stabilize immediately after ledger writes,
/// audit discharge, and journal edits.
#[test]
fn hot_path_regression_ceilings_hold_on_multi_change_multi_artifact_repo() {
    const CLOSED_COUNT: u64 = 25;
    const OPEN_COUNT: u64 = 2;

    let repo = Repo::new();
    let mut closed_ids = Vec::new();
    for index in 0..CLOSED_COUNT {
        let slug = format!("ceiling-closed-{index:02}");
        let (id, _, _) = change_with_patchset(&repo, &slug);
        repo.arc(&repo.root)
            .args(["integrate", &id, "--debt", "defer audit", "--cleanup"])
            .assert()
            .success();
        closed_ids.push(id);
    }
    let _open_a = change_with_patchset(&repo, "ceiling-open-a");
    let _open_b = change_with_patchset(&repo, "ceiling-open-b");

    for index in 0..10 {
        let slug = format!("ceiling-todo-{index:02}");
        let title = format!("Ceiling Todo {index:02}");
        repo.arc(&repo.root)
            .args([
                "journal",
                "todo",
                &slug,
                "--title",
                &title,
                "--body-file",
                "-",
            ])
            .write_stdin(format!("Queued item {index:02}.\n"))
            .assert()
            .success();
    }
    for index in 0..10 {
        let slug = format!("ceiling-memory-{index:02}");
        let title = format!("Ceiling Memory {index:02}");
        repo.arc(&repo.root)
            .args([
                "journal",
                "memory",
                &slug,
                "--title",
                &title,
                "--body-file",
                "-",
            ])
            .write_stdin(format!("Durable fact {index:02}.\n"))
            .assert()
            .success();
    }
    for index in 0..10 {
        let slug = format!("ceiling-note-{index:02}");
        let title = format!("Ceiling Note {index:02}");
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                &slug,
                "--title",
                &title,
                "--body-file",
                "-",
            ])
            .write_stdin(format!("Reference note {index:02}.\n"))
            .assert()
            .success();
    }

    let cache_dir = repo.root.join(".git/arc/cache");
    let commands: &[(&str, &[&str])] = &[
        ("list_open", &["list", "--open", "--json"]),
        ("debt_list", &["debt-list", "--json"]),
        ("inbox", &["inbox", "--json"]),
        ("resume_startup", &["resume", "--startup", "--json"]),
        ("journal_open", &["journal", "open", "--json"]),
        ("journal_catchup", &["journal", "catchup", "--json"]),
        ("catchup_0", &["catchup", "--sessions", "0", "--json"]),
    ];

    // Capture true cold outputs & traces with all derived caches absent.
    let mut cold_outputs: BTreeMap<&str, (Value, Value)> = BTreeMap::new();
    for &(label, args) in commands {
        let _ = fs::remove_dir_all(&cache_dir);
        let (out, trace) = traced(&repo, args);
        assert!(
            out.status.success(),
            "cold {label} ({args:?}) failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        if label == "resume_startup" {
            assert!(
                !cache_dir.exists(),
                "cold resume --startup must remain disk-read-only under .git/arc/cache"
            );
        }
        let mut parsed: Value = serde_json::from_slice(&out.stdout).unwrap();
        strip_live_fields(&mut parsed);
        cold_outputs.insert(label, (parsed, trace));
    }

    // Warm all derived caches cleanly before measuring warm steady-state ceilings.
    let _ = fs::remove_dir_all(&cache_dir);
    repo.arc(&repo.root)
        .args(["list", "--open", "--json"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["catchup", "--sessions", "0", "--json"])
        .assert()
        .success();

    let mut warm_traces: BTreeMap<&str, Value> = BTreeMap::new();
    for &(label, args) in commands {
        let (out, trace) = traced(&repo, args);
        assert!(
            out.status.success(),
            "warm {label} ({args:?}) failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let mut parsed: Value = serde_json::from_slice(&out.stdout).unwrap();
        strip_live_fields(&mut parsed);
        assert_eq!(
            parsed, cold_outputs[label].0,
            "cold vs warm JSON diverged for {label} ({args:?})"
        );
        warm_traces.insert(label, trace);
    }

    let reduced = |trace: &Value| trace["counts"]["changes_reduced"].as_u64().unwrap_or(0);
    let change_opened = |trace: &Value| trace["ledger"]["change"]["opened"].as_u64().unwrap_or(0);

    // 1. `list --open --json`
    let list_warm = &warm_traces["list_open"];
    assert!(reduced(list_warm) <= OPEN_COUNT, "{list_warm}");
    assert_eq!(
        list_warm["cache"]["closed_summary_index"]["hits"], CLOSED_COUNT,
        "{list_warm}"
    );
    assert_eq!(
        list_warm["cache"]["closed_change_states"]["hits"], CLOSED_COUNT,
        "{list_warm}"
    );
    assert_eq!(
        list_warm["cache"]["repo_inputs_cache"]["hits"], 1,
        "{list_warm}"
    );
    assert!(
        change_opened(list_warm) <= 8
            && change_opened(list_warm) < change_opened(&cold_outputs["list_open"].1),
        "warm list --open should open only open-change events: {list_warm}"
    );
    assert!(
        git_runs(list_warm) <= 2,
        "warm list --open exceeded 2 git spawns: {list_warm}"
    );

    // 2. `debt-list --json`
    let debt_warm = &warm_traces["debt_list"];
    assert!(reduced(debt_warm) <= OPEN_COUNT, "{debt_warm}");
    assert_eq!(
        debt_warm["cache"]["closed_summary_index"]["hits"], CLOSED_COUNT,
        "{debt_warm}"
    );
    assert_eq!(
        debt_warm["cache"]["closed_change_states"]["hits"], CLOSED_COUNT,
        "{debt_warm}"
    );
    assert_eq!(
        debt_warm["cache"]["repo_inputs_cache"]["hits"], 1,
        "{debt_warm}"
    );
    assert!(
        change_opened(debt_warm) <= 8
            && change_opened(debt_warm) < change_opened(&cold_outputs["debt_list"].1),
        "warm debt-list should open only open-change events: {debt_warm}"
    );
    assert!(
        git_runs(debt_warm) <= 2,
        "warm debt-list exceeded 2 git spawns: {debt_warm}"
    );

    // 3. `inbox --json`
    let inbox_warm = &warm_traces["inbox"];
    assert!(reduced(inbox_warm) <= OPEN_COUNT, "{inbox_warm}");
    assert_eq!(
        inbox_warm["cache"]["closed_summary_index"]["hits"], CLOSED_COUNT,
        "{inbox_warm}"
    );
    assert_eq!(
        inbox_warm["cache"]["closed_change_states"]["hits"], CLOSED_COUNT,
        "{inbox_warm}"
    );
    assert_eq!(
        inbox_warm["cache"]["repo_inputs_cache"]["hits"], 1,
        "{inbox_warm}"
    );
    assert_eq!(
        inbox_warm["cache"]["journal_projection"]["hits"], 1,
        "{inbox_warm}"
    );
    assert!(
        change_opened(inbox_warm) <= 8
            && change_opened(inbox_warm) < change_opened(&cold_outputs["inbox"].1),
        "warm inbox should open only open-change events: {inbox_warm}"
    );
    assert!(
        git_runs(inbox_warm) <= 13,
        "warm inbox exceeded git spawn ceiling (13): {inbox_warm}"
    );

    // 4. `resume --startup --json`
    let startup_warm = &warm_traces["resume_startup"];
    assert!(reduced(startup_warm) <= OPEN_COUNT, "{startup_warm}");
    assert_eq!(
        startup_warm["cache"]["closed_summary_index"]["hits"], CLOSED_COUNT,
        "{startup_warm}"
    );
    assert_eq!(
        startup_warm["cache"]["closed_change_states"]["hits"], CLOSED_COUNT,
        "{startup_warm}"
    );
    assert_eq!(
        startup_warm["cache"]["repo_inputs_cache"]["hits"], 1,
        "{startup_warm}"
    );
    assert!(
        change_opened(startup_warm) <= 8
            && change_opened(startup_warm) < change_opened(&cold_outputs["resume_startup"].1),
        "warm resume --startup should open only open-change events: {startup_warm}"
    );
    assert!(
        git_runs(startup_warm) <= 4,
        "warm resume --startup exceeded git spawn ceiling (4): {startup_warm}"
    );

    // 5. `journal open --json`
    let jopen_warm = &warm_traces["journal_open"];
    assert_eq!(reduced(jopen_warm), 0, "{jopen_warm}");
    assert_eq!(change_opened(jopen_warm), 0, "{jopen_warm}");
    assert_eq!(
        jopen_warm["cache"]["journal_projection"]["hits"], 1,
        "{jopen_warm}"
    );
    assert!(
        jopen_warm["cache"].get("closed_change_states").is_none(),
        "warm journal open must not touch closed change states: {jopen_warm}"
    );
    assert!(
        git_runs(jopen_warm) <= 2,
        "warm journal open exceeded git spawn ceiling (2): {jopen_warm}"
    );

    // 6. `journal catchup --json`
    let jcatchup_warm = &warm_traces["journal_catchup"];
    assert_eq!(reduced(jcatchup_warm), 0, "{jcatchup_warm}");
    assert_eq!(change_opened(jcatchup_warm), 0, "{jcatchup_warm}");
    assert_eq!(
        jcatchup_warm["cache"]["journal_projection"]["hits"], 1,
        "{jcatchup_warm}"
    );
    assert!(
        jcatchup_warm["cache"].get("closed_change_states").is_none(),
        "warm journal catchup must not touch closed change states: {jcatchup_warm}"
    );
    assert!(
        git_runs(jcatchup_warm) <= 2,
        "warm journal catchup exceeded git spawn ceiling (2): {jcatchup_warm}"
    );

    // 7. `catchup --sessions 0 --json`
    let catchup_warm = &warm_traces["catchup_0"];
    assert!(reduced(catchup_warm) <= OPEN_COUNT, "{catchup_warm}");
    assert_eq!(
        catchup_warm["cache"]["closed_summary_index"]["hits"], CLOSED_COUNT,
        "{catchup_warm}"
    );
    assert_eq!(
        catchup_warm["cache"]["closed_change_states"]["hits"], CLOSED_COUNT,
        "warm catchup must read closed change states once (not twice): {catchup_warm}"
    );
    assert_eq!(
        catchup_warm["cache"]["repo_inputs_cache"]["hits"], 1,
        "{catchup_warm}"
    );
    assert_eq!(
        catchup_warm["cache"]["journal_projection"]["hits"], 1,
        "{catchup_warm}"
    );
    assert!(
        change_opened(catchup_warm) <= 8
            && change_opened(catchup_warm) < change_opened(&cold_outputs["catchup_0"].1),
        "warm catchup should open only open-change events: {catchup_warm}"
    );
    assert!(
        git_runs(catchup_warm) <= 18,
        "warm catchup --sessions 0 exceeded git spawn ceiling (18): {catchup_warm}"
    );

    // Invalidation & re-stabilization: 1) ledger write (`debt --importance high`)
    let target = &closed_ids[0];
    repo.arc(&repo.root)
        .args([
            "debt",
            target,
            "--importance",
            "high",
            "--reason",
            "ceiling-invalidation",
        ])
        .assert()
        .success();
    let (after_debt, after_debt_trace) = traced(&repo, &["debt-list", "--json"]);
    assert!(after_debt.status.success());
    let after_debt_json: Value = serde_json::from_slice(&after_debt.stdout).unwrap();
    let target_row = after_debt_json["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["change_id"] == target.as_str())
        .expect("target still owed after importance update");
    assert_eq!(target_row["debt"]["importance"]["rank"], "high");
    assert!(
        reduced(&after_debt_trace) <= OPEN_COUNT + 1,
        "single ledger write should re-reduce only the touched closed change plus open changes: {after_debt_trace}"
    );
    assert_eq!(
        after_debt_trace["cache"]["closed_summary_index"]["hits"],
        CLOSED_COUNT - 1,
        "{after_debt_trace}"
    );
    // Next warm read re-stabilizes immediately.
    let (_, restab_debt_trace) = traced(&repo, &["debt-list", "--json"]);
    assert!(
        reduced(&restab_debt_trace) <= OPEN_COUNT,
        "{restab_debt_trace}"
    );
    assert_eq!(
        restab_debt_trace["cache"]["closed_summary_index"]["hits"], CLOSED_COUNT,
        "{restab_debt_trace}"
    );

    // Invalidation & re-stabilization: 2) audit discharge
    repo.arc(&repo.root)
        .args([
            "audit",
            target,
            "--verdict",
            "approved",
            "--actor",
            "auditor",
        ])
        .assert()
        .success();
    let (after_audit, after_audit_trace) = traced(&repo, &["debt-list", "--json"]);
    assert!(after_audit.status.success());
    let after_audit_json: Value = serde_json::from_slice(&after_audit.stdout).unwrap();
    assert!(
        !after_audit_json["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["change_id"] == target.as_str()),
        "discharged debt must disappear immediately"
    );
    assert!(
        reduced(&after_audit_trace) <= OPEN_COUNT + 1,
        "{after_audit_trace}"
    );
    let (_, restab_audit_trace) = traced(&repo, &["debt-list", "--json"]);
    assert!(
        reduced(&restab_audit_trace) <= OPEN_COUNT,
        "{restab_audit_trace}"
    );
    assert_eq!(
        restab_audit_trace["cache"]["closed_summary_index"]["hits"], CLOSED_COUNT,
        "{restab_audit_trace}"
    );

    // Invalidation & re-stabilization: 3) journal edit
    repo.arc(&repo.root)
        .args([
            "journal",
            "todo",
            "ceiling-fresh-invalidation",
            "--title",
            "Fresh Invalidation",
            "--body-file",
            "-",
        ])
        .write_stdin("Freshly added item.\n")
        .assert()
        .success();
    let (after_journal, after_journal_trace) = traced(&repo, &["journal", "open", "--json"]);
    assert!(after_journal.status.success());
    assert_eq!(
        after_journal_trace["cache"]["journal_projection"]["misses"], 1,
        "{after_journal_trace}"
    );
    let after_journal_text = String::from_utf8_lossy(&after_journal.stdout);
    assert!(
        after_journal_text.contains("Fresh Invalidation"),
        "{after_journal_text}"
    );
    // Subsequent warm journal reads re-stabilize immediately.
    let (_, restab_jopen) = traced(&repo, &["journal", "open", "--json"]);
    assert_eq!(
        restab_jopen["cache"]["journal_projection"]["hits"], 1,
        "{restab_jopen}"
    );
    assert_eq!(reduced(&restab_jopen), 0, "{restab_jopen}");
    assert!(restab_jopen["cache"].get("closed_change_states").is_none());
    let (_, restab_jcatchup) = traced(&repo, &["journal", "catchup", "--json"]);
    assert_eq!(
        restab_jcatchup["cache"]["journal_projection"]["hits"], 1,
        "{restab_jcatchup}"
    );
    assert_eq!(reduced(&restab_jcatchup), 0, "{restab_jcatchup}");
    assert!(restab_jcatchup["cache"]
        .get("closed_change_states")
        .is_none());
}
