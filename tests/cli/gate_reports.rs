use crate::common::*;
use serde_json::{json, Value};
use std::collections::BTreeMap;

fn declared(command: &str) -> Repo {
    let repo = Repo::new();
    repo.redeclare_gates(&format!("[gates.unit]\ncommand = {command:?}\nprofiles = ['local']\ntimeout = '2s'\n[gates.release]\ncommand = 'true'\nevents = ['publication']\n"));
    repo
}

fn row(report: &Value) -> &Value {
    report["gates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "unit")
        .unwrap()
}

fn copy_event(repo: &Repo, id: &str, source: &str, mut edit: impl FnMut(&mut Value)) {
    let directory = event_dir(repo, id);
    let mut events: Vec<_> = fs::read_dir(&directory)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    events.sort();
    let mut value: Value = events
        .iter()
        .rev()
        .map(|p| serde_json::from_slice::<Value>(&fs::read(p).unwrap()).unwrap())
        .find(|v| v["event_type"] == source)
        .unwrap();
    let last: Value = serde_json::from_slice(&fs::read(events.last().unwrap()).unwrap()).unwrap();
    let next = last["event_id"]
        .as_str()
        .unwrap()
        .parse::<ulid::Ulid>()
        .unwrap();
    let next = ulid::Ulid::from(u128::from(next) + 1).to_string();
    value["event_id"] = json!(next);
    edit(&mut value);
    fs::write(
        directory.join(format!("{next}.json")),
        serde_json::to_vec(&value).unwrap(),
    )
    .unwrap();
}

/// Claim: declarations without budgets expose command costs across changes and separate
/// reuse and selector skips. Rejects either skip counted as a run, legacy total time
/// preferred over command time, or a later failure mistaken for the first failure.
#[test]
fn declarations_and_costs_exclude_reuse_and_selection() {
    let repo = declared("true");
    let (id, wt, _) = change_with_patchset(&repo, "costs");
    repo.arc(&wt).args(["verify", "--all"]).assert().success();
    // A separate change contributes another observed run.
    let (other_id, other, _) = change_with_patchset(&repo, "other-costs");
    repo.arc(&other)
        .args(["verify", "--all"])
        .assert()
        .success();
    rewrite_event(&repo, &other_id, "verification-recorded", |v| {
        v["run_ms"] = json!(40);
    });
    rewrite_event(&repo, &id, "verification-recorded", |v| {
        v["run_ms"] = json!(20);
        v["duration_ms"] = json!(9000);
    });
    repo.arc(&wt)
        .args(["verify", "--all", "--skip-green"])
        .assert()
        .success();
    copy_event(&repo, &id, "verification-reused", |v| {
        v["delta"] = json!({"source_tree":"a", "target_tree":"b", "declaration":"d", "selector":"s", "changed_paths":[], "selected_gates":[], "output_sha256":"d", "output":"{}"});
    });
    copy_event(&repo, &id, "verification-recorded", |v| {
        v.as_object_mut().unwrap().remove("run_ms");
        v["duration_ms"] = json!(100);
        v["result"] = json!("fail");
    });
    copy_event(&repo, &id, "verification-recorded", |v| {
        v["gate"] = json!("release");
        v["duration_ms"] = json!(1000);
    });
    copy_event(&repo, &id, "verification-recorded", |v| {
        v["gate"] = json!("unit");
        v["result"] = json!("not-admitted");
        v["run_ms"] = json!(50000);
    });
    copy_event(&repo, &id, "verification-recorded", |v| {
        v["attested"] = json!(true);
        v["result"] = json!("pass");
    });
    let before = tree_bytes(&repo.root.join(".git/arc"));
    let report = json_stdout(repo.arc(&wt).args(["gates", "--json"]));
    assert_eq!(report["schema"], "arc-gates/1");
    assert_eq!(report["budget_declared"], false);
    let unit = row(&report);
    assert!(unit["budget_ms"].is_null());
    assert_eq!(unit["declaration"]["command"], "true");
    assert_eq!(unit["declaration"]["profiles"], json!(["local"]));
    assert_eq!(unit["declaration"]["timeout_seconds"], 2);
    assert_eq!(
        unit["declaration"]["events"],
        json!(["integration", "publication"])
    );
    let h = &unit["history"];
    assert_eq!(h["runs"], 3);
    assert_eq!(h["reused"], 1);
    assert_eq!(h["selected_out"], 1);
    assert_eq!(h["attested"], 1);
    assert_eq!(h["not_admitted"], 1);
    assert_eq!(h["timing"]["samples"], 3);
    assert_eq!(h["timing"]["median_ms"], 40);
    assert_eq!(h["timing"]["p90_ms"], 100);
    assert_eq!(h["timing"]["worst_ms"], 100);
    assert_eq!(h["timing"]["legacy_duration_samples"], 1);
    assert_eq!(h["ever_failed"], true);
    assert_eq!(h["last_failed_first"]["change_id"], id);
    let release = &report["gates"][0];
    assert_eq!(release["name"], "release");
    assert_eq!(release["history"]["ever_failed"], true);
    assert!(release["history"]["last_failed_first"].is_null());
    let text = stdout(repo.arc(&wt).arg("gates"));
    assert!(text.contains("budget: none declared"));
    assert!(text.contains("1 legacy duration_ms samples"));
    assert_eq!(before, tree_bytes(&repo.root.join(".git/arc")));
}

pub(super) fn tree_bytes(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    if !root.exists() {
        return files;
    }
    for entry in fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(tree_bytes(&path));
        } else {
            files.insert(path.clone(), fs::read(&path).unwrap());
        }
    }
    files
}

/// Claim: measurement executes exactly the requested rounds on the current tree,
/// prints wall, CPU, physical/logical cores and spread, and leaves ledger and output artifacts untouched.
/// Rejects recording verification evidence, measuring a different gate or tree,
/// or treating concurrent measurement as an unrecognized switch.
#[test]
fn measurement_is_transient_and_honors_selection_and_failures() {
    let repo = declared("test -f marker && printf x >> measured");
    let (_, wt, _) = change_with_patchset(&repo, "measure");
    fs::write(wt.join("marker"), "present").unwrap();
    let before = tree_bytes(&repo.root.join(".git/arc"));
    let text = stdout(
        repo.arc(&wt)
            .args(["gates", "measure", "--runs", "3", "--gate", "unit"]),
    );
    assert_eq!(fs::read(wt.join("measured")).unwrap(), b"xxx");
    assert!(text.contains("unit 3/3: wall"), "{text}");
    assert!(text.contains("CPU") && text.contains("spread"), "{text}");
    assert!(
        text.contains("host cores: physical ") && text.contains("; logical "),
        "{text}"
    );
    let topology = fs::read_to_string("/proc/cpuinfo").unwrap();
    let physical = topology
        .split("\n\n")
        .filter_map(|block| {
            let field = |name: &str| {
                block.lines().find_map(|line| {
                    line.split_once(':')
                        .filter(|(k, _)| k.trim() == name)
                        .map(|(_, v)| v.trim())
                })
            };
            Some((field("physical id")?, field("core id")?))
        })
        .collect::<std::collections::BTreeSet<_>>();
    if !physical.is_empty() {
        assert!(
            text.contains(&format!("physical {};", physical.len())),
            "{text}"
        );
    }
    assert!(!text.contains("CPU -"), "{text}");
    assert!(!text.contains("release 1/"));
    assert_eq!(before, tree_bytes(&repo.root.join(".git/arc")));
    fs::remove_file(wt.join("marker")).unwrap();
    repo.arc(&wt)
        .args(["gates", "measure", "--runs", "1", "--gate", "unit"])
        .assert()
        .code(1);
    repo.arc(&wt)
        .args(["gates", "measure", "--runs", "0"])
        .assert()
        .code(2);
    repo.arc(&wt)
        .args(["gates", "measure", "--gate", "missing"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("undeclared gate"));
    repo.arc(&wt)
        .args(["gates", "measure", "--concurrent"])
        .assert()
        .code(1)
        .stderr(predicates::str::contains("at least two concurrent gates"));
}

/// Claim: declarations can be reported before a ledger exists and unreadable changes
/// produce an explicit partial report. Rejects creating a ledger or hiding read errors.
#[test]
fn reports_without_a_ledger_and_preserves_partial_history() {
    let repo = declared("true");
    let report = json_stdout(repo.arc(&repo.root).args(["gates", "--json"]));
    assert_eq!(row(&report)["history"]["runs"], 0);
    assert!(row(&report)["history"]["timing"]["median_ms"].is_null());
    assert!(!repo.root.join(".git/arc/config.json").exists());
    let (id, wt, _) = change_with_patchset(&repo, "damaged");
    fs::write(event_dir(&repo, &id).join("broken.json"), "{").unwrap();
    let out = repo
        .arc(&wt)
        .args(["gates", "--json"])
        .assert()
        .code(16)
        .get_output()
        .clone();
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["failures"][0]["change_id"], id);
}

/// Claim: workspace gate reports use each project's ledger and the registry's scope,
/// retirement and unreachable accounting. Rejects substituting the caller's ledger,
/// dropping projects without gates, observing retirees, or hiding orphaned anchors.
#[test]
fn workspace_uses_own_ledgers_scope_and_registration_accounting() {
    let repo = declared("true");
    let (_, wt, _) = change_with_patchset(&repo, "workspace-costs");
    repo.arc(&wt).args(["verify", "--all"]).assert().success();
    let second = repo.home.join("second");
    git(
        &repo.home,
        &[
            "clone",
            "-q",
            repo.root.to_str().unwrap(),
            second.to_str().unwrap(),
        ],
    );
    repo.arc(&second)
        .args(["begin", "second-costs", "--no-worktree"])
        .assert()
        .success();
    for _ in 0..2 {
        repo.arc(&second)
            .args(["verify", "--all", "--rerun"])
            .assert()
            .success();
    }
    let empty = repo.home.join("empty");
    let gone = repo.home.join("gone");
    let retired = repo.home.join("retired");
    let mut retired_journal = PathBuf::new();
    for anchor in [&empty, &gone, &retired] {
        fs::create_dir_all(anchor).unwrap();
        git(anchor, &["init", "-q", "-b", "master"]);
        repo.arc(anchor)
            .args(["journal", "note", "registration", "--body-file", "-"])
            .write_stdin("registered\n")
            .assert()
            .success();
        if anchor == &retired {
            retired_journal =
                PathBuf::from(stdout(repo.arc(anchor).args(["journal", "dir"])).trim());
        }
    }
    fs::remove_dir_all(empty.join(".git")).unwrap();
    fs::remove_dir_all(&gone).unwrap();
    fs::remove_dir_all(&retired).unwrap();
    repo.arc(&repo.root)
        .args(["workspace", "retire"])
        .arg(&retired_journal)
        .args(["--reason", "fixture removed"])
        .assert()
        .success();
    let before = tree_bytes(&repo.home.join(".local/ai"));
    let out = repo
        .arc(&repo.root)
        .args(["workspace", "gates", "--global", "--retired", "--json"])
        .assert()
        .code(16)
        .get_output()
        .clone();
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["schema"], "arc-workspace-gates/1");
    let c = &report["collection"];
    assert_eq!(c["discovered"], 4);
    assert_eq!(c["selected"], 4);
    assert_eq!(c["non_empty"], 2);
    assert_eq!(c["empty"], 1);
    assert_eq!(c["failed"], 1);
    assert_eq!(c["retired"], 1);
    assert_eq!(report["unreachable"].as_array().unwrap().len(), 1);
    assert_eq!(report["retired"].as_array().unwrap().len(), 1);
    let projects = report["projects"].as_array().unwrap();
    let first = projects
        .iter()
        .find(|p| p["anchor"] == repo.root.to_str().unwrap())
        .unwrap();
    let second = projects
        .iter()
        .find(|p| p["anchor"] == second.to_str().unwrap())
        .unwrap();
    assert_eq!(row(&first["report"])["history"]["runs"], 1);
    assert_eq!(row(&second["report"])["history"]["runs"], 2);
    assert!(projects.iter().any(|p| p["declares_gates"] == false));
    assert_eq!(before, tree_bytes(&repo.home.join(".local/ai")));
    let scoped = json_stdout(
        repo.arc(&repo.root)
            .args(["workspace", "gates", "--here", "--json"]),
    );
    assert_eq!(scoped["collection"]["selected"], 1);
    assert_eq!(scoped["collection"]["skipped"], 3);
    assert_eq!(scoped["collection"]["retired"], 0);
    let under = json_stdout(
        repo.arc(&repo.root)
            .args(["workspace", "gates", "--under"])
            .arg(&repo.root)
            .arg("--json"),
    );
    assert_eq!(scoped, under);
}

/// Claim: gate cost reports read imported and local verification history with one
/// ledger observation, one repository read for completed landings, and no state
/// reduction. Rejects ignoring landing outcomes, fetching import batches per
/// change, or reducing states to read gate events.
#[test]
fn reports_hold_one_typed_ledger_read_without_reducing_states() {
    let source = declared("true");
    let (imported, _, _) = change_with_patchset(&source, "imported-costs");
    let bundle = source.home.join("gate-costs.json");
    source
        .arc(&source.root)
        .args(["replica", "bundle", "export", &imported, "--output"])
        .arg(&bundle)
        .assert()
        .success();
    let repo = declared("true");
    deliver_git_objects(&source, &repo);
    repo.arc(&repo.root)
        .args(["replica", "bundle", "import"])
        .arg(&bundle)
        .assert()
        .success();
    change_with_patchset(&repo, "local-costs");
    for args in [
        vec!["gates", "--json"],
        vec!["workspace", "gates", "--global", "--json"],
    ] {
        let (trace, reads, code) = crate::landing_reads::traced(&repo, &repo.root, &args);
        assert_eq!(code, Some(0), "{args:?}: {trace}");
        assert_eq!(trace["ledger"]["import"]["decoded"], 1, "{args:?}: {trace}");
        assert_eq!(
            trace["cache"]["import_batches"]["hits"]
                .as_u64()
                .unwrap_or(0),
            0,
            "{args:?} fetched held import batches per change: {trace}"
        );
        assert_eq!(
            trace["counts"]["repository_materializations"], 1,
            "{args:?}: {trace}"
        );
        for key in ["changes_reduced", "scope_derivations"] {
            assert_eq!(
                trace["counts"][key].as_u64().unwrap_or(0),
                0,
                "{args:?}: {key}: {trace}"
            );
        }
        assert_eq!(
            trace["ledger"]["change"]["opened"], trace["ledger"]["change"]["decoded"],
            "{args:?}: {trace}"
        );
        for kind in ["change", "import"] {
            assert_eq!(reads["most_reads_per_file"][kind], 1, "{args:?}: {reads}");
        }
    }
}

/// A completed worker, a timed out command, a queue refusal and an
/// incomplete selection are four different facts. No outcome fills a gap.
#[test]
fn settlement_keeps_worker_outcomes_apart_from_admission_and_cases() {
    let repo = declared("true");
    let (id, wt, _) = change_with_patchset(&repo, "worker");
    let arc = |args: &[&str]| stdout(repo.arc(&repo.root).args(args));
    arc(&[
        "progress", "start", "scope", "--title", "Scope", "--item", "Gate",
    ]);
    arc(&["progress", "link", "scope", "i1", &id]);
    let dispatch = arc(&[
        "run",
        "dispatch",
        "--route",
        "worker",
        "--worktree",
        wt.to_str().unwrap(),
        "--change",
        &id,
    ]);
    let handle = dispatch
        .lines()
        .find_map(|s| s.strip_prefix("event: "))
        .unwrap();
    arc(&["run", "end", handle, "--outcome", "completed"]);
    stdout(repo.arc(&wt).args(["verify", "--all"]));
    rewrite_event(&repo, &id, "verification-recorded", |v| {
        v["check_timings"] =
            json!({"checks":[{"name":"one","ms":1,"failed":false}],"dropped":205,"error":null});
        v["admission_ms"] = json!(3060000);
        v["wait_ms"] = json!(3000000);
    });
    copy_event(&repo, &id, "verification-recorded", |v| {
        v["run_id"] = Value::Null;
        v["result"] = json!("fail");
        v["timed_out"] = json!(true);
        v["exit_code"] = Value::Null;
    });
    copy_event(&repo, &id, "verification-recorded", |v| {
        v["result"] = json!("not-admitted");
        v["timed_out"] = json!(false);
        v["run_ms"] = Value::Null;
        v["check_timings"] = Value::Null;
    });
    copy_event(&repo, &id, "verification-run-started", |_| {});
    let before = tree_bytes(&repo.root.join(".git"));
    let doc =
        json_stdout(
            repo.arc(&repo.root)
                .args(["progress", "scope", "--settlement", "--json"]),
        );
    let change = &doc["changes"][0];
    assert_eq!(
        change["worker_reports"][0]["ending"]["outcome"], "completed",
        "{doc}"
    );
    let obs = &change["observations"];
    assert_eq!(obs[0]["timing"]["admission_ms"], 3060000);
    assert_eq!(obs[0]["timing"]["wait_ms"], 3000000);
    assert_eq!(obs[0]["cases"]["timings"]["dropped"], 205);
    assert!(obs[0]["cases"]["required"].is_null());
    assert_eq!(obs[1]["timed_out"], true);
    assert_eq!(obs[1]["command_started"], true);
    assert_eq!(obs[2]["admitted"], false);
    assert_eq!(obs[2]["command_started"], false);
    assert!(obs[2]["timing"]["run_ms"].is_null());
    assert_eq!(change["runs"][1]["missing_gates"], json!(["unit"]));
    assert_eq!(change["runs"][1]["selection_complete"], false);
    assert_eq!(change["gate_basis"]["status"], "not-integrated");
    assert_eq!(doc["items"][0]["proof"]["status"], "missing");
    assert_eq!(before, tree_bytes(&repo.root.join(".git")));
}

/// Claim: local and workspace reports expose the lock name and effective admission
/// limit, including the lock's default, in text and JSON. Rejects omitted admission
/// fields, an invented lock on an unrestricted gate, or dropping nested declarations.
#[test]
fn reports_include_exclusive_and_effective_admission() {
    let repo = Repo::new();
    let name = format!("report-{}", ulid::Ulid::new());
    repo.redeclare_gates(&format!("[gates.default]\ncommand='true'\nexclusive={name:?}\n[gates.limited]\ncommand='true'\nexclusive={name:?}\nadmission='150ms'\n[gates.plain]\ncommand='true'\n"));
    let report = json_stdout(repo.arc(&repo.root).args(["gates", "--json"]));
    assert_eq!(report["schema"], "arc-gates/1");
    let declared = |name: &str| {
        &report["gates"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == name)
            .unwrap()["declaration"]
    };
    assert_eq!(
        declared("default")["exclusive"],
        name,
        "gate report omitted lock"
    );
    assert_eq!(
        declared("default")["admission_ms"],
        60_000,
        "gate report omitted effective admission"
    );
    assert_eq!(declared("limited")["exclusive"], name);
    assert_eq!(declared("limited")["admission_ms"], 150);
    for field in ["exclusive", "admission_ms"] {
        assert!(
            declared("plain").get(field).is_some_and(Value::is_null),
            "missing declaration field {field}: {report}"
        );
    }
    let text = stdout(repo.arc(&repo.root).arg("gates"));
    assert!(
        text.contains(&format!("exclusive: {name}; admission: 60.000s")),
        "{text}"
    );
    assert!(
        text.contains(&format!("exclusive: {name}; admission: 0.150s")),
        "{text}"
    );
    assert!(text.contains("exclusive: none; admission: none"), "{text}");
    assert!(!repo.root.join(".git/arc/config.json").exists());
    repo.arc(&repo.root)
        .args(["begin", "declarations", "--no-worktree"])
        .assert()
        .success();
    let workspace =
        json_stdout(
            repo.arc(&repo.root)
                .args(["workspace", "gates", "--here", "--json"]),
        );
    assert_eq!(workspace["schema"], "arc-workspace-gates/1");
    assert_eq!(workspace["projects"][0]["report"]["gates"], report["gates"]);
    let workspace_text = stdout(repo.arc(&repo.root).args(["workspace", "gates", "--here"]));
    assert!(
        workspace_text.contains(&format!("exclusive: {name}; admission: 0.150s")),
        "{workspace_text}"
    );
}

/// Claim: init uses every requested serial round, defaults to six, and writes
/// headroom above the worst run without evidence. Rejects exact-worst,
/// last-round or cheapest-round budgets and partial writes after a failure.
#[test]
fn initialization_uses_complete_rounds_and_is_atomic() {
    let repo = Repo::new();
    repo.redeclare_gates("[gates.unit]\ncommand='printf x >> rounds; case $(wc -c < rounds) in 1) sleep 0.01;; 2) sleep 0.08;; *) sleep 0.02;; esac'\n");
    let text = stdout(repo.arc(&repo.root).args(["gates", "init", "--runs", "3"]));
    assert_eq!(fs::read(repo.root.join("rounds")).unwrap(), b"xxx");
    let measured: Vec<u64> = text
        .lines()
        .filter_map(|line| line.split_once("run_ms=").map(|(_, n)| n.parse().unwrap()))
        .collect();
    assert_eq!(measured.len(), 3, "{text}");
    let report = json_stdout(repo.arc(&repo.root).args(["gates", "--json"]));
    let budget = report["gates"][0]["budget_ms"].as_u64().unwrap();
    let worst = *measured.iter().max().unwrap();
    let spread = worst - measured.iter().min().unwrap();
    assert!(
        budget >= worst + spread,
        "budget {budget} lacks spread {spread} above worst {worst}"
    );
    assert!(
        budget * 100 >= worst * 105,
        "budget {budget} lacks 5% headroom above worst {worst}"
    );
    assert!(
        text.contains("from 3 rounds") && text.contains("spread"),
        "{text}"
    );
    assert!(!repo.root.join(".git/arc/config.json").exists());

    let default = Repo::new();
    default.redeclare_gates("[gates.unit]\ncommand='printf x >> rounds'\n");
    let text = stdout(default.arc(&default.root).args(["gates", "init"]));
    assert_eq!(fs::read(default.root.join("rounds")).unwrap(), b"xxxxxx");
    assert!(text.contains("from 6 rounds"), "{text}");
    let failed = Repo::new();
    failed.redeclare_gates(
        "[gates.unit]\ncommand='printf x >> rounds; test $(wc -c < rounds) -ne 2'\n",
    );
    let before = fs::read(failed.root.join(".arc/gates.toml")).unwrap();
    failed
        .arc(&failed.root)
        .args(["gates", "init", "--runs", "3"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("round 2/3"));
    assert_eq!(
        fs::read(failed.root.join(".arc/gates.toml")).unwrap(),
        before
    );
    assert_eq!(fs::read(failed.root.join("rounds")).unwrap(), b"xx");
    failed
        .arc(&failed.root)
        .args(["gates", "init", "--runs", "0"])
        .assert()
        .code(2);
}

/// Claim: a single round receives the five-percent floor and upward rounding,
/// including a sub-millisecond run. Rejects an exact-worst or rounded-down budget.
#[test]
fn initialization_single_round_has_rounded_headroom() {
    for (measured, budget) in [(9522, 10000), (1000, 1100), (95, 100), (1, 2), (0, 1)] {
        let repo = Repo::new();
        repo.redeclare_gates("[gates.unit]\ncommand='true'\n");
        let text = stdout(
            repo.arc(&repo.root)
                .env("ARC_TEST_COMMAND_RUN_MS", measured.to_string())
                .args(["gates", "init", "--runs", "1"]),
        );
        let report = json_stdout(repo.arc(&repo.root).args(["gates", "--json"]));
        assert_eq!(report["gates"][0]["budget_ms"], budget);
        assert_eq!(report["budget_rules"]["total"], budget);
        assert!(
            text.contains(&format!("worst {measured}ms, spread 0ms")),
            "{text}"
        );
    }
}

/// Claim: init inserts budgets while preserving every existing byte, including
/// comments, ordering, spacing and line endings, and a publication-only gate it
/// was asked to budget stays out of the total. Rejects reserialization of the
/// author's declaration or mistaking table-like text in a command for a header.
#[test]
fn initialization_preserves_the_authored_declaration() {
    for newline in ["\n", "\r\n"] {
        let repo = Repo::new();
        let original = "# project checks\n[gates.zeta] # first on purpose\npaths  = [ 'src/',\n  'tests/', ] # coverage\ncommand = '''true\n# [budget] is command text\n''' # shell\n\n# keep this with alpha\n[gates.'alpha.dot']\nevents = ['publication'] # release\ncommand='true' # fast\n\n[selection] # keep last\ninert = [ '**/*.md' ]\n# end\n".replace('\n', newline);
        repo.redeclare_gates(&original);
        let text = stdout(
            repo.arc(&repo.root)
                .env("ARC_TEST_COMMAND_RUN_MS", "1000")
                .args(["gates", "init", "--runs", "1", "--publication"]),
        );
        let written = fs::read_to_string(repo.root.join(".arc/gates.toml")).unwrap();
        let expected = original
            .replace(
                &format!("''' # shell{newline}"),
                &format!("''' # shell{newline}budget = \"1100ms\"{newline}"),
            )
            .replace(
                &format!("command='true' # fast{newline}"),
                &format!("command='true' # fast{newline}budget = \"1100ms\"{newline}"),
            )
            + &format!("[budget]{newline}mode = \"advisory\"{newline}total = \"1100ms\"{newline}");
        assert_eq!(written, expected, "init rewrote authored bytes");
        assert!(text.contains("budget total: 1.1s"), "{text}");
        assert!(!repo.root.join(".git/arc/config.json").exists());
    }
}

/// Claim: init measures and budgets the integration gates of every profile,
/// sets the total from those budgets, and skips and names each
/// publication-only gate unless `--publication` asks for it, which budgets it
/// outside the total. Rejects running or budgeting a publication-only gate
/// unasked, counting one in the total, or skipping one silently.
#[test]
fn initialization_budgets_integration_gates_and_names_skipped_publication_gates() {
    let declaration = "[gates.unit]\ncommand='true'\nprofiles=['local']\n\
                       [gates.lint]\ncommand='true'\nprofiles=['ci']\n\
                       [gates.release]\ncommand='printf x >> released'\nevents=['publication']\n";
    let repo = Repo::new();
    repo.redeclare_gates(declaration);
    let text = stdout(
        repo.arc(&repo.root)
            .env("ARC_TEST_COMMAND_RUN_MS", "1000")
            .args(["gates", "init", "--runs", "1"]),
    );
    assert!(
        text.contains("gate release: skipped, publication only; --publication budgets it"),
        "{text}"
    );
    assert!(!repo.root.join("released").exists(), "{text}");
    let report = json_stdout(repo.arc(&repo.root).args(["gates", "--json"]));
    let budget = |report: &Value, name: &str| {
        report["gates"]
            .as_array()
            .unwrap()
            .iter()
            .find(|g| g["name"] == name)
            .unwrap()["budget_ms"]
            .clone()
    };
    assert_eq!(budget(&report, "unit"), 1100);
    assert_eq!(budget(&report, "lint"), 1100);
    assert!(budget(&report, "release").is_null(), "{report}");
    assert_eq!(report["budget_rules"]["total"], 2200);
    assert_eq!(report["budget_errors"], json!([]));

    let asked = Repo::new();
    asked.redeclare_gates(declaration);
    let text = stdout(
        asked
            .arc(&asked.root)
            .env("ARC_TEST_COMMAND_RUN_MS", "1000")
            .args(["gates", "init", "--runs", "1", "--publication"]),
    );
    assert!(!text.contains("skipped"), "{text}");
    assert!(
        text.contains("gate release: budget 1.1s from 1 rounds; min 1000ms, worst 1000ms, spread 0ms; publication only, outside the total"),
        "{text}"
    );
    let report = json_stdout(asked.arc(&asked.root).args(["gates", "--json"]));
    assert_eq!(budget(&report, "release"), 1100);
    assert_eq!(report["budget_rules"]["total"], 2200);
}

/// Claim: inline and dotted gate declarations receive budgets without changing
/// their existing text, even at EOF. Rejects rewriting valid TOML layouts or
/// inserting a budget into the wrong table.
#[test]
fn initialization_preserves_inline_and_dotted_layouts() {
    for (original, insertion, expected) in [
        (
            "gates = { unit = {command='true'} } # inline",
            ", budget = \"1100ms\"",
            "gates = { unit = {command='true', budget = \"1100ms\"} } # inline",
        ),
        (
            "gates.'unit.dot'.command = 'true' # dotted\n",
            "gates.\"unit.dot\".budget = \"1100ms\"\n",
            "gates.'unit.dot'.command = 'true' # dotted\ngates.\"unit.dot\".budget = \"1100ms\"\n",
        ),
        (
            "[gates]\nunit.command='true' # dotted\n",
            "unit.budget = \"1100ms\"\n",
            "[gates]\nunit.command='true' # dotted\nunit.budget = \"1100ms\"\n",
        ),
        (
            "[gates.unit]\ncommand='true' # EOF",
            "\nbudget = \"1100ms\"\n",
            "[gates.unit]\ncommand='true' # EOF\nbudget = \"1100ms\"\n",
        ),
    ] {
        let repo = Repo::new();
        repo.redeclare_gates(original);
        repo.arc(&repo.root)
            .env("ARC_TEST_COMMAND_RUN_MS", "1000")
            .args(["gates", "init", "--runs", "1"])
            .assert()
            .success();
        let written = fs::read_to_string(repo.root.join(".arc/gates.toml")).unwrap();
        let end = if expected.ends_with('\n') { "" } else { "\n" };
        assert_eq!(
            written,
            format!("{expected}{end}[budget]\nmode = \"advisory\"\ntotal = \"1100ms\"\n"),
            "insertion {insertion:?}"
        );
    }
}

/// Claim: receipt diagnosis separates waiting, queueing, preparation and duplicate
/// executions with numbers, and leaves absent fields unmeasured. Rejects treating
/// reused evidence or legacy duration as observed command/CPU time, or excluding
/// integrated changes that needed no execution from the duplication denominator.
#[test]
fn receipt_cost_kinds_and_missing_fields_are_explicit() {
    let repo = declared("true");
    let (id, wt, _) = change_with_patchset(&repo, "diagnose");
    repo.arc(&wt).args(["verify", "--all"]).assert().success();
    rewrite_event(&repo, &id, "verification-recorded", |v| {
        v["run_ms"] = json!(1000);
        v["cpu_user_ms"] = json!(80);
        v["cpu_system_ms"] = json!(20);
        v["wait_ms"] = json!(200);
        v["prepare_ms"] = json!(150);
    });
    copy_event(&repo, &id, "verification-recorded", |v| {
        v.as_object_mut().unwrap().remove("run_id");
    });
    copy_event(&repo, &id, "verification-recorded", |v| {
        v["event_type"] = json!("change-closed");
        v["outcome"] = json!("integrated");
    });
    let report = json_stdout(repo.arc(&wt).args(["gates", "--json"]));
    let diagnosis = &row(&report)["diagnosis"];
    assert_eq!(
        diagnosis["kinds"],
        json!(["waiting", "queueing", "preparation", "duplication"])
    );
    assert_eq!(diagnosis["wall"]["median_ms"], 1000);
    assert_eq!(diagnosis["cpu"]["median_ms"], 100);
    assert_eq!(diagnosis["wait"]["median_ms"], 200);
    assert_eq!(diagnosis["preparation"]["median_ms"], 150);
    assert_eq!(diagnosis["runs_per_integrated_change"], 2.0);
    let text = stdout(repo.arc(&wt).args(["gates", "over", &id, "--gate", "unit"]));
    assert!(
        text.contains("waiting, queueing, preparation, duplication") && text.contains("1000ms"),
        "{text}"
    );
    assert!(text.contains("get the number first; measure serially; remove waste; rank checks by what they guard and cut from the bottom, never by cost alone; make what matters fit; lower concurrency until nothing fails; stop at a named floor; raise the budget last"), "{text}");
    let (other_id, _, _) = change_with_patchset(&repo, "no-executions");
    copy_event(&repo, &other_id, "patchset-added", |v| {
        v["event_type"] = json!("change-closed");
        v["outcome"] = json!("integrated");
    });
    let report = json_stdout(repo.arc(&wt).args(["gates", "--json"]));
    assert_eq!(row(&report)["diagnosis"]["integrated_changes"], 2);
    assert_eq!(row(&report)["diagnosis"]["runs_per_integrated_change"], 1.0);
    for event in fs::read_dir(event_dir(&repo, &id)).unwrap() {
        let path = event.unwrap().path();
        let mut v: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        if v["event_type"] != "verification-recorded" {
            continue;
        }
        v["cpu_user_ms"] = json!(700);
        v["cpu_system_ms"] = json!(300);
        v["wait_ms"] = json!(99);
        v["prepare_ms"] = json!(99);
        fs::write(&path, serde_json::to_vec(&v).unwrap()).unwrap();
    }
    let report = json_stdout(repo.arc(&wt).args(["gates", "--json"]));
    assert_eq!(row(&report)["diagnosis"]["kinds"], json!(["real-work"]));
    for event in fs::read_dir(event_dir(&repo, &id)).unwrap() {
        let path = event.unwrap().path();
        let mut v: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        if v["event_type"] != "verification-recorded" {
            continue;
        }
        for key in [
            "run_ms",
            "cpu_user_ms",
            "cpu_system_ms",
            "wait_ms",
            "prepare_ms",
        ] {
            v.as_object_mut().unwrap().remove(key);
        }
        v["duration_ms"] = json!(99999);
        fs::write(&path, serde_json::to_vec(&v).unwrap()).unwrap();
    }
    let report = json_stdout(repo.arc(&wt).args(["gates", "--json"]));
    let diagnosis = &row(&report)["diagnosis"];
    assert!(diagnosis["wall"]["median_ms"].is_null(), "{diagnosis}");
    assert_eq!(
        diagnosis["unmeasured"],
        json!(["waiting/real-work", "queueing", "preparation"])
    );
}

/// Claim: timings receipts preserve bounded per-check cost and failed-change history,
/// and reuse contributes no extra observations. Rejects losing failures, counting
/// reuses as check executions, or making an advisory timings path change identity.
#[test]
fn check_costs_and_catches_are_retained_without_changing_identity() {
    let repo = Repo::new();
    let command =
        "printf 'arc-check-timings/1\\nfast\\t5\\tpass\\nslow\\t1200\\tfail\\n' > checks.tsv";
    repo.redeclare_gates(&format!(
        "[gates.unit]\ncommand={command:?}\ntimings='checks.tsv'\npaths=['src/']\n"
    ));
    repo.commit(
        &repo.root,
        ".gitignore",
        "checks.tsv\n",
        "test: ignore telemetry",
    );
    let (id, wt, _) = change_with_patchset(&repo, "checks");
    repo.arc(&wt).args(["verify", "--all"]).assert().success();
    let shown = json_stdout(repo.arc(&wt).args(["show", &id, "--json"]));
    let checks = &shown["verifications"][0]["check_timings"];
    assert_eq!(checks["checks"].as_array().unwrap().len(), 2, "{shown}");
    assert_eq!(checks["checks"][0]["name"], "slow");
    repo.declare_gates_locally(&format!(
        "[gates.unit]\ncommand={command:?}\npaths=['src/']\ntimings='other.tsv'\n"
    ));
    repo.arc(&wt)
        .args(["verify", "--all", "--skip-green"])
        .assert()
        .success()
        .stdout(predicates::str::contains("skipped"));
    repo.declare_gates_locally(&format!(
        "[gates.unit]\ncommand={command:?}\npaths=['src/']\ntimings='checks.tsv'\n"
    ));
    let (other_id, other_wt, _) = change_with_patchset(&repo, "other-checks");
    repo.arc(&other_wt)
        .args(["verify", "--all"])
        .assert()
        .success();
    rewrite_event(&repo, &other_id, "verification-recorded", |v| {
        v["check_timings"]["checks"][0]["ms"] = json!(1400);
        v["check_timings"]["checks"][0]["failed"] = json!(false);
    });
    let report = json_stdout(repo.arc(&wt).args(["gates", "--json"]));
    let costs = &report["gates"][0]["checks"];
    assert_eq!(costs["measured_runs"], 2, "{report}");
    assert_eq!(costs["slowest"][0]["median_ms"], 1200);
    assert_eq!(costs["slowest"][0]["runs"], 2);
    assert_eq!(costs["slowest"][0]["failed_on"], json!([id]));
    let over = stdout(repo.arc(&wt).args(["gates", "over"]));
    assert!(
        over.contains("never failed in 2 runs, costs 0.005 seconds"),
        "{over}"
    );
    assert!(
        over.contains("failed on") && over.contains("1.200 seconds"),
        "{over}"
    );
}

/// Claim: malformed, missing, stale, nonregular, oversized and over-entry-limit
/// files remain advisory, while compact receipts retain at most 32 checks and name
/// drops. Rejects failing a passing gate, stale reuse or unbounded receipt storage.
#[test]
fn check_timings_are_bounded_fresh_and_advisory() {
    let repo = Repo::new();
    let command = "case $(cat mode) in missing) :;; malformed) printf 'arc-check-timings/1\\nbad' > checks.tsv;; oversized) head -c 65537 /dev/zero > checks.tsv;; entries) { printf 'arc-check-timings/1\\n'; seq 1 513 | while read n; do printf 'c%s\\t1\\tpass\\n' \"$n\"; done; } > checks.tsv;; capped) { printf 'arc-check-timings/1\\n'; seq 1 40 | while read n; do printf 'c%s\\t%s\\tpass\\n' \"$n\" \"$n\"; done; printf 'caught\\t1\\tfail\\n'; } > checks.tsv;; stale) :;; fifo) rm -f checks.tsv; mkfifo checks.tsv;; esac";
    repo.redeclare_gates(&format!(
        "[gates.unit]\ncommand={command:?}\ntimings='checks.tsv'\n"
    ));
    let (id, wt, _) = change_with_patchset(&repo, "bounded");
    for mode in [
        "missing",
        "malformed",
        "oversized",
        "entries",
        "capped",
        "stale",
        "fifo",
    ] {
        fs::write(wt.join("mode"), mode).unwrap();
        repo.arc(&wt)
            .args(["verify", "--all", "--rerun"])
            .assert()
            .success();
        let shown = json_stdout(repo.arc(&wt).args(["show", &id, "--json"]));
        let checks = &shown["verifications"].as_array().unwrap().last().unwrap()["check_timings"];
        if mode == "capped" {
            assert_eq!(checks["checks"].as_array().unwrap().len(), 32, "{checks}");
            assert_eq!(checks["dropped"], 9);
            assert_eq!(checks["checks"][0]["name"], "caught");
        } else {
            assert!(checks["error"].is_string(), "{mode}: {checks}");
            assert!(
                checks["checks"].as_array().unwrap().is_empty(),
                "{mode}: {checks}"
            );
        }
    }
}

/// Claim: gates over CHANGE diagnoses the selected overrun's declarations from
/// any checkout, including an explicitly named gate present only on the change.
/// Rejects omitting named-gate observations or using the invoking checkout's
/// older declaration set for its check timings.
#[test]
fn over_from_another_checkout_includes_change_only_checks() {
    let repo = Repo::new();
    repo.redeclare_gates("[gates.base]\ncommand='true'\n");
    repo.commit(
        &repo.root,
        ".gitignore",
        "checks.tsv\n",
        "test: ignore observations",
    );
    let (id, wt, _) = change_with_patchset(&repo, "change-only-checks");
    let command = "printf 'arc-check-timings/1\\nchange-witness\\t25\\tpass\\n' > checks.tsv";
    repo.commit(&wt, ".arc/gates.toml", &format!("[gates.base]\ncommand='true'\n[gates.added]\ncommand={command:?}\nbudget='1s'\ntimings='checks.tsv'\n"), "test: declare an added gate");
    repo.arc(&wt).args(["snapshot", &id]).assert().success();
    repo.arc(&wt)
        .env("ARC_TEST_COMMAND_RUN_MS", "2000")
        .args(["verify", "--gate", "added"])
        .assert()
        .code(1);
    let report = stdout(
        repo.arc(&repo.root)
            .args(["gates", "over", &id, "--gate", "added"]),
    );
    assert!(report.contains("added cost kinds"), "{report}");
    assert!(
        report.contains("change-witness")
            && report.contains("never failed in 1 runs, costs 0.025 seconds"),
        "{report}"
    );
}

fn change_events(repo: &Repo, id: &str) -> Vec<Value> {
    let mut paths: Vec<_> = fs::read_dir(event_dir(repo, id))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    paths.sort();
    paths
        .iter()
        .map(|path| serde_json::from_slice(&fs::read(path).unwrap()).unwrap())
        .collect()
}

/// Claim: every event an arc command writes names that command's invocation,
/// `inv-` and a lowercase ULID shared by all of its events, how long it had
/// been running, and the gate run and preparation time it had recorded, a
/// receipt counting its own. Rejects an unstamped event, an id per event or
/// shared across commands, a running time longer than the command took or
/// running backwards within it, and gate time a receipt leaves out.
#[test]
fn each_event_names_its_command_invocation_and_running_time() {
    let repo = declared("true");
    let (id, wt, _) = change_with_patchset(&repo, "stamped");
    let started = std::time::Instant::now();
    repo.arc(&wt)
        .env("ARC_TEST_COMMAND_RUN_MS", "1000")
        .env("ARC_TEST_COMMAND_PREPARE_MS", "300")
        .args(["verify", "--all"])
        .assert()
        .success();
    let wall_ms = started.elapsed().as_millis() as u64;
    let events = change_events(&repo, &id);
    for event in &events {
        let invocation = event["invocation_id"].as_str().unwrap_or_default();
        let ulid = invocation.strip_prefix("inv-").unwrap_or_default();
        assert!(ulid.len() == 26 && ulid == ulid.to_lowercase(), "{event}");
        assert!(event["invocation_elapsed_ms"].is_u64(), "{event}");
        assert!(event["invocation_gated_ms"].is_u64(), "{event}");
    }
    let of = |kind: &str| {
        events
            .iter()
            .find(|event| event["event_type"] == kind)
            .unwrap()
    };
    let (opened, run, recorded) = (
        of("change-opened"),
        of("verification-run-started"),
        of("verification-recorded"),
    );
    assert_eq!(run["invocation_id"], recorded["invocation_id"]);
    assert_ne!(opened["invocation_id"], recorded["invocation_id"]);
    assert_ne!(
        of("patchset-added")["invocation_id"],
        recorded["invocation_id"]
    );
    let elapsed = |event: &Value| event["invocation_elapsed_ms"].as_u64().unwrap();
    assert!(elapsed(run) <= elapsed(recorded), "{run} {recorded}");
    assert!(elapsed(recorded) <= wall_ms, "{recorded} ran {wall_ms}ms");
    assert_eq!(run["invocation_gated_ms"], 0, "{run}");
    assert_eq!(recorded["invocation_gated_ms"], 1300, "{recorded}");
}

fn close_at(repo: &Repo, id: &str, at: chrono::DateTime<chrono::Utc>) {
    copy_event(repo, id, "patchset-added", |v| {
        v["event_type"] = json!("change-closed");
        v["outcome"] = json!("integrated");
        v["created_at"] = json!(at);
    });
}

/// Claim: a landing pays every executed integration gate, including failed reruns
/// and removed declarations, exactly once. Rejects charging reuse, publication,
/// attestation or denied admission, substituting legacy duration for run_ms,
/// or claiming a window percentile that missing measurements could change.
#[test]
fn landing_cost_counts_executions_and_preserves_missing_measurements() {
    let repo = declared("true");
    let (id, wt, _) = change_with_patchset(&repo, "paid");
    repo.arc(&wt).args(["verify", "--all"]).assert().success();
    rewrite_event(&repo, &id, "verification-recorded", |v| {
        v["run_ms"] = json!(20);
    });
    repo.arc(&wt)
        .args(["verify", "--all", "--skip-green"])
        .assert()
        .success();
    repo.arc(&wt)
        .args(["verify", "--all", "--event", "publication"])
        .assert()
        .success();
    copy_event(&repo, &id, "verification-recorded", |v| {
        v["gate"] = json!("removed-gate");
        if v["work_identity"].is_object() {
            v["work_identity"]["gate"] = json!("removed-gate");
        }
        v.as_object_mut().unwrap().remove("run_id");
        v["result"] = json!("fail");
        v["run_ms"] = json!(30);
    });
    copy_event(&repo, &id, "verification-recorded", |v| {
        v["result"] = json!("not-admitted");
        v["run_ms"] = json!(9000);
    });
    copy_event(&repo, &id, "verification-recorded", |v| {
        v["attested"] = json!(true);
        v["result"] = json!("pass");
    });
    close_at(&repo, &id, chrono::Utc::now());
    let (zero, _, _) = change_with_patchset(&repo, "zero-paid");
    close_at(&repo, &zero, chrono::Utc::now());
    let (legacy, legacy_wt, _) = change_with_patchset(&repo, "unknown-paid");
    repo.arc(&legacy_wt)
        .args(["verify", "--all"])
        .assert()
        .success();
    rewrite_event(&repo, &legacy, "verification-recorded", |v| {
        v.as_object_mut().unwrap().remove("run_ms");
        v["duration_ms"] = json!(5000);
    });
    close_at(&repo, &legacy, chrono::Utc::now());
    let before = tree_bytes(&repo.root.join(".git/arc"));
    let report = json_stdout(repo.arc(&wt).args(["gates", "--json"]));
    let landing = &report["landing"];
    assert_eq!(landing["landings"], 3);
    assert_eq!(landing["unmeasured"], 1);
    assert_eq!(landing["timing"]["samples"], 2);
    assert!(landing["timing"]["median_ms"].is_null());
    assert!(landing["timing"]["p90_ms"].is_null());
    assert!(landing["timing"]["worst_ms"].is_null());
    assert_eq!(landing["zero_execution_share"], 1.0 / 3.0);
    let paid = landing["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["change_id"] == id)
        .unwrap();
    assert_eq!(paid["executions"], 2);
    assert_eq!(paid["run_ms"], 50);
    assert!(landing["last_7_days"]["paid_ms"].is_null());
    assert_eq!(landing["last_30_days"]["measured_ms"], 50);
    assert_eq!(landing["last_30_days"]["unmeasured"], 1);
    let text = stdout(repo.arc(&wt).arg("gates"));
    assert!(text.contains("3 landings, 1 unmeasured"), "{text}");
    assert!(text.contains("paid -; measured 0.050s"), "{text}");
    assert_eq!(before, tree_bytes(&repo.root.join(".git/arc")));
}

/// Rewrite the running time of every event of `id` from its shipped patchset
/// on: `elapsed` names it by event type, and any other event reads 50ms.
fn set_running_times(repo: &Repo, id: &str, elapsed: &[(&str, u64)]) {
    let mut paths: Vec<_> = fs::read_dir(event_dir(repo, id))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    paths.sort();
    let mut started = false;
    for path in paths {
        let mut value: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let kind = value["event_type"].as_str().unwrap().to_string();
        started |= kind == "patchset-added";
        if !started {
            continue;
        }
        let ms = elapsed
            .iter()
            .find(|(named, _)| *named == kind)
            .map_or(50, |(_, ms)| *ms);
        value["invocation_elapsed_ms"] = json!(ms);
        fs::write(&path, json_file_bytes(&value)).unwrap();
    }
}

/// A landing whose snapshot ran 400ms, whose verify ran 2500ms around a
/// 1000ms gate with 300ms preparation, and whose integration ran 700ms.
fn timed_landing(repo: &Repo, slug: &str) -> (String, PathBuf) {
    let (id, wt, _) = change_with_patchset(repo, slug);
    repo.arc(&wt)
        .env("ARC_TEST_COMMAND_RUN_MS", "1000")
        .env("ARC_TEST_COMMAND_PREPARE_MS", "300")
        .args(["verify", "--all"])
        .assert()
        .success();
    close_at(repo, &id, chrono::Utc::now());
    rewrite_event(repo, &id, "change-closed", |v| {
        v["invocation_id"] = json!(format!(
            "inv-{}",
            ulid::Ulid::new().to_string().to_lowercase()
        ));
    });
    set_running_times(
        repo,
        &id,
        &[
            ("patchset-added", 400),
            ("verification-run-started", 100),
            ("verification-recorded", 2500),
            ("change-closed", 700),
        ],
    );
    (id, wt)
}

/// Claim: a landing's own time is, for each command from the one that
/// recorded the shipped patchset through the integration event, its running
/// time at the change's last event in it less the gate run and preparation
/// time it had recorded by then, summed; landing time adds gate and preparation, in `arc gates`
/// per landing, window and period, text and JSON, and in `arc show`, while
/// the landing budget keeps judging gate time. Rejects summing every event's
/// running time, a command's first event standing for it, gate or
/// preparation time counted twice, and a budget judging the sum.
#[test]
fn landing_time_is_gate_preparation_and_each_commands_longest_running_time() {
    let repo = Repo::new();
    repo.redeclare_gates("[budget]\nlanding = '2s'\n[gates.unit]\ncommand = 'true'\n");
    let (id, wt) = timed_landing(&repo, "timed");
    let report = json_stdout(repo.arc(&wt).args(["gates", "--json"]));
    let l = &report["landing"];
    let change = &l["changes"][0];
    assert_eq!(change["run_ms"], 1000, "{change}");
    assert_eq!(change["prepare_ms"], 300, "{change}");
    assert_eq!(
        change["own_ms"],
        400 + (2500 - 1000 - 300) + 700,
        "{change}"
    );
    assert_eq!(change["total_ms"], 3600, "{change}");
    assert_eq!(l["own"]["median_ms"], 2300, "{l}");
    assert_eq!(l["total"]["median_ms"], 3600, "{l}");
    assert_eq!(l["own_unmeasured"], 0);
    assert_eq!(l["median_exceeds_budget"], false, "{l}");
    assert_eq!(l["last_7_days"]["own_paid_ms"], 2300);
    assert_eq!(l["last_7_days"]["total_paid_ms"], 3600);
    let text = stdout(repo.arc(&wt).arg("gates"));
    assert!(
        text.contains("arc's own commands: 0 unmeasured; median 2.300s, p90 2.300s"),
        "{text}"
    );
    assert!(
        text.contains("landing time (gate, preparation and arc's own): 0 unmeasured; median 3.600s, p90 3.600s; reported, not budgeted: the landing budget judges gate time"),
        "{text}"
    );
    assert!(
        text.contains("arc's own paid 2.300s; measured 2.300s; 0 unmeasured; landing time paid 3.600s; 0 unmeasured"),
        "{text}"
    );
    let shown = json_stdout(repo.arc(&wt).args(["show", &id, "--json"]));
    assert_eq!(
        shown["landing_time"],
        json!({"gate_ms": 1000, "prepare_ms": 300, "own_ms": 2300, "total_ms": 3600})
    );
    let text = stdout(repo.arc(&wt).args(["show", &id]));
    assert!(
        text.contains("## Landing time\n\ngate 1.000s, preparation 0.300s, arc's own commands 2.300s: landing time 3.600s; reported, not budgeted: the landing budget judges gate time"),
        "{text}"
    );
}

/// Claim: a landing with an event that lacks part of the invocation stamp
/// has no own time or landing time, its events still load, and the window
/// states a percentile or a period total of either only when no value the
/// unmeasured landing could hold would change it. Rejects reading a partly
/// stamped event as measured or as zero, a window median the unmeasured
/// landing could move, and a refusal to read such history.
#[test]
fn a_landing_with_unstamped_events_reads_unmeasured() {
    let repo = Repo::new();
    repo.redeclare_gates("[gates.unit]\ncommand = 'true'\n");
    let (_, wt) = timed_landing(&repo, "stamped");
    let (legacy, _) = timed_landing(&repo, "legacy");
    rewrite_event(&repo, &legacy, "verification-run-started", |v| {
        v.as_object_mut().unwrap().remove("invocation_gated_ms");
    });
    let report = json_stdout(repo.arc(&wt).args(["gates", "--json"]));
    assert_eq!(report["failures"], json!([]), "{report}");
    let l = &report["landing"];
    let row = |change: &str| {
        l["changes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["change_id"] == change)
            .unwrap()
            .clone()
    };
    let unstamped = row(&legacy);
    assert!(unstamped["own_ms"].is_null(), "{unstamped}");
    assert!(unstamped["total_ms"].is_null(), "{unstamped}");
    assert_eq!(unstamped["run_ms"], 1000, "{unstamped}");
    assert_eq!(l["own_unmeasured"], 1, "{l}");
    assert_eq!(l["own"]["samples"], 1, "{l}");
    assert!(l["own"]["median_ms"].is_null(), "{l}");
    assert!(l["total"]["median_ms"].is_null(), "{l}");
    assert_eq!(l["timing"]["median_ms"], 1000, "{l}");
    assert!(l["last_7_days"]["own_paid_ms"].is_null(), "{l}");
    assert!(l["last_7_days"]["total_paid_ms"].is_null(), "{l}");
    assert_eq!(l["last_7_days"]["measured_own_ms"], 2300, "{l}");
    let shown = json_stdout(repo.arc(&wt).args(["show", &legacy, "--json"]));
    assert!(shown["landing_time"]["own_ms"].is_null(), "{shown}");
    assert_eq!(shown["landing_time"]["gate_ms"], 1000, "{shown}");
}

/// Claim: landing declarations are destination-owned, combined with the operator
/// by minimum, and only advise on excessive median cost. Rejects change-head
/// overrides, required per-gate budgets, raise requirements or a doctor error.
#[test]
fn landing_budget_is_destination_owned_and_advisory() {
    let repo = Repo::new();
    repo.redeclare_gates("[budget]\nlanding = '10ms'\n[gates.unit]\ncommand = 'true'\n");
    let (id, wt, _) = change_with_patchset(&repo, "typical");
    repo.arc(&wt).args(["verify", "--all"]).assert().success();
    rewrite_event(&repo, &id, "verification-recorded", |v| {
        v["run_ms"] = json!(50);
    });
    close_at(&repo, &id, chrono::Utc::now());
    let (_, open, _) = change_with_patchset(&repo, "advisory-edit");
    fs::write(
        open.join(".arc/gates.toml"),
        "[budget]\nlanding = '999s'\n[gates.unit]\ncommand = 'true'\n",
    )
    .unwrap();
    git(&open, &["add", ".arc/gates.toml"]);
    git(&open, &["commit", "-qm", "test: edit typical budget"]);
    repo.arc(&open).args(["verify", "--all"]).assert().success();
    let report = json_stdout(repo.arc(&open).args(["gates", "--json"]));
    assert_eq!(report["landing"]["budget_destination"], "master");
    assert_eq!(report["landing"]["budget_ms"], 10);
    assert_eq!(report["landing"]["median_exceeds_budget"], true);
    assert_eq!(report["budget_errors"], json!([]));
    assert_eq!(report["budget_declared"], false);
    let doctor = json_stdout_any_status(repo.arc(&open).args(["doctor", "--json"]));
    assert!(
        doctor["advice"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["code"] == "landing-budget-exceeded"),
        "{doctor}"
    );
    assert!(
        !doctor["problems"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["code"] == "gate-budget-invalid"),
        "{doctor}"
    );
    repo.declare_gates_locally("[budget]\nlanding = '5ms'\n");
    let report = json_stdout(repo.arc(&open).args(["gates", "--json"]));
    assert_eq!(report["landing"]["budget_ms"], 5);
    repo.declare_gates_locally("[budget]\nlanding = '20ms'\n");
    let report = json_stdout(repo.arc(&open).args(["gates", "--json"]));
    assert_eq!(report["landing"]["budget_ms"], 10);
}

/// Claim: `arc gates` reports the preparation each landing paid beside its gate
/// time, from prepare_ms on the same receipts, per landing, per gate and in the
/// 7/30-day totals, and the advisory landing budget judges gate time alone.
/// Rejects a report that hides preparation, a preparation percentile an
/// unmeasured landing could change, and a landing budget judging preparation.
#[test]
fn landing_cost_reports_preparation_beside_gate_time() {
    let repo = Repo::new();
    repo.redeclare_gates("[budget]\nlanding = '10ms'\n[gates.unit]\ncommand = 'true'\n");
    let land = |slug: &str, prepare_ms: Option<u64>| {
        let (id, wt, _) = change_with_patchset(&repo, slug);
        repo.arc(&wt).args(["verify", "--all"]).assert().success();
        rewrite_event(&repo, &id, "verification-recorded", |v| {
            v["run_ms"] = json!(5);
            match prepare_ms {
                Some(ms) => v["prepare_ms"] = json!(ms),
                None => {
                    v.as_object_mut().unwrap().remove("prepare_ms");
                }
            }
        });
        close_at(&repo, &id, chrono::Utc::now());
        wt
    };
    let wt = land("prepared", Some(300));
    let report = json_stdout(repo.arc(&wt).args(["gates", "--json"]));
    let l = &report["landing"];
    assert_eq!(l["timing"]["median_ms"], 5);
    assert_eq!(l["preparation"]["median_ms"], 300);
    assert_eq!(l["prepare_unmeasured"], 0);
    assert_eq!(l["median_exceeds_budget"], false);
    assert_eq!(l["last_7_days"]["prepare_paid_ms"], 300);
    assert_eq!(l["changes"][0]["prepare_ms"], 300);
    let unit = report["gates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["name"] == "unit")
        .unwrap();
    assert_eq!(unit["history"]["preparation"]["median_ms"], 300);
    let text = stdout(repo.arc(&wt).arg("gates"));
    assert!(
        text.contains("preparation: 0 unmeasured; median 0.300s, p90 0.300s; outside the landing budget, which judges gate time"),
        "{text}"
    );
    assert!(
        text.contains("preparation paid 0.300s; measured 0.300s; 0 unmeasured"),
        "{text}"
    );

    land("unprepared", None);
    let report = json_stdout(repo.arc(&wt).args(["gates", "--json"]));
    let l = &report["landing"];
    assert_eq!(l["timing"]["median_ms"], 5);
    assert_eq!(l["prepare_unmeasured"], 1);
    assert!(l["preparation"]["median_ms"].is_null(), "{l}");
    assert!(l["last_30_days"]["prepare_paid_ms"].is_null(), "{l}");
    assert_eq!(l["last_30_days"]["measured_prepare_ms"], 300);
    assert_eq!(l["last_30_days"]["prepare_unmeasured"], 1);
}

/// Claim: reports use the latest 100 landings while 7/30-day totals include every
/// landing in each period. Rejects an unbounded median, execution-date charging,
/// oldest-first selection, missing zero landings or a zero median for no history.
#[test]
fn landing_window_and_calendar_periods_are_independent() {
    let repo = declared("true");
    let empty = json_stdout(repo.arc(&repo.root).args(["gates", "--json"]));
    assert!(empty["landing"]["timing"]["median_ms"].is_null());
    assert!(empty["landing"]["zero_execution_share"].is_null());
    let (id, wt, _) = change_with_patchset(&repo, "window");
    repo.arc(&wt).args(["verify", "--all"]).assert().success();
    let now = chrono::Utc::now();
    rewrite_event(&repo, &id, "verification-recorded", |v| {
        v["run_ms"] = json!(1000);
        v["created_at"] = json!(now - chrono::Duration::days(60));
    });
    close_at(&repo, &id, now - chrono::Duration::days(10));
    let template = fs::read_dir(event_dir(&repo, &id))
        .unwrap()
        .map(|e| serde_json::from_slice::<Value>(&fs::read(e.unwrap().path()).unwrap()).unwrap())
        .collect::<Vec<_>>();
    for i in 0..101 {
        let change = format!("window-{i}");
        let dir = event_dir(&repo, &change);
        fs::create_dir_all(&dir).unwrap();
        for e in template
            .iter()
            .filter(|e| e["event_type"] == "change-opened" || e["event_type"] == "change-closed")
        {
            let mut e = e.clone();
            let event_id = ulid::Ulid::new().to_string();
            e["event_id"] = json!(event_id);
            e["change_id"] = json!(change);
            e["created_at"] = json!(now - chrono::Duration::hours(i + 1));
            fs::write(
                dir.join(format!("{event_id}.json")),
                serde_json::to_vec(&e).unwrap(),
            )
            .unwrap();
        }
    }
    let report = json_stdout(repo.arc(&wt).args(["gates", "--json"]));
    let l = &report["landing"];
    assert_eq!(l["window"], 100);
    assert_eq!(l["landings"], 100);
    assert_eq!(l["timing"]["median_ms"], 0);
    assert_eq!(l["timing"]["p90_ms"], 0);
    assert_eq!(l["zero_execution_share"], 1.0);
    assert_eq!(l["last_7_days"]["landings"], 101);
    assert_eq!(l["last_7_days"]["paid_ms"], 0);
    assert_eq!(l["last_30_days"]["landings"], 102);
    assert_eq!(l["last_30_days"]["paid_ms"], 1000);
}

/// Claim: each completed stack member is a landing and shared execution is paid
/// once by its recording member. Rejects missing derived closures or duplicating
/// the shared receipt across members.
#[test]
fn landing_stack_members_charge_shared_execution_once() {
    let repo = declared("true");
    let (a, a_wt, a_head) = change_with_patchset(&repo, "paid-stack-a");
    let b = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "paid-stack-b",
        "--base",
        &a_head,
    ])));
    let b_wt = repo.home.join(".worktrees/repo-paid-stack-b");
    repo.commit(&b_wt, "stack-b.txt", "b\n", "test: stack member");
    repo.arc(&b_wt).args(["snapshot", &b]).assert().success();
    for (id, wt) in [(&a, &a_wt), (&b, &b_wt)] {
        repo.arc(wt)
            .args(["review", id, "--verdict", "approved"])
            .assert()
            .success();
    }
    repo.arc(&repo.root)
        .args(["land", "--together", &a, &b])
        .assert()
        .success();
    rewrite_event(&repo, &b, "verification-recorded", |v| {
        v["run_ms"] = json!(20);
    });
    let report = json_stdout(repo.arc(&repo.root).args(["gates", "--json"]));
    assert_eq!(report["landing"]["landings"], 2);
    assert_eq!(report["landing"]["zero_execution_share"], 0.5);
    assert_eq!(report["landing"]["timing"]["median_ms"], 0);
    assert_eq!(report["landing"]["timing"]["p90_ms"], 20);
    assert_eq!(report["landing"]["last_30_days"]["paid_ms"], 20);
}

/// Claim: workspace projects rank by measured paid time in 30 days, expose the
/// total and landing distribution, and retain unreadable projects as unobserved.
/// Rejects registry order, caller-ledger substitution or an unreadable zero cost.
#[test]
fn workspace_ranks_paid_landings_and_retains_unobserved_projects() {
    let repo = Repo::new();
    repo.redeclare_gates("[budget]\ntotal='2s'\n[gates.unit]\ncommand='true'\nbudget='1s'\n");
    let (id, wt, _) = change_with_patchset(&repo, "cheap-paid");
    repo.arc(&wt).args(["verify", "--all"]).assert().success();
    rewrite_event(&repo, &id, "verification-recorded", |v| {
        v["run_ms"] = json!(10);
    });
    close_at(&repo, &id, chrono::Utc::now());
    let other = repo.home.join("expensive");
    git(
        &repo.home,
        &[
            "clone",
            "-q",
            repo.root.to_str().unwrap(),
            other.to_str().unwrap(),
        ],
    );
    let expensive = opened_change_id(&stdout(repo.arc(&other).args([
        "begin",
        "expensive-paid",
        "--no-worktree",
    ])));
    repo.arc(&other)
        .args(["verify", "--all"])
        .assert()
        .success();
    let other_events = other
        .join(".git/arc/changes")
        .join(&expensive)
        .join("events");
    let mut receipt = None;
    for entry in fs::read_dir(&other_events).unwrap() {
        let path = entry.unwrap().path();
        let mut e: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        if e["event_type"] == "verification-recorded" {
            e["run_ms"] = json!(1000);
            fs::write(path, serde_json::to_vec(&e).unwrap()).unwrap();
            receipt = Some(e);
        }
    }
    let mut e = receipt.unwrap();
    e["event_type"] = json!("change-closed");
    e["event_id"] = json!(ulid::Ulid::new().to_string());
    e["outcome"] = json!("integrated");
    e["created_at"] = json!(chrono::Utc::now());
    fs::write(
        other_events.join(format!("{}.json", e["event_id"].as_str().unwrap())),
        serde_json::to_vec(&e).unwrap(),
    )
    .unwrap();
    let report =
        json_stdout(
            repo.arc(&repo.root)
                .args(["workspace", "gates", "--global", "--json"]),
        );
    let projects = report["projects"].as_array().unwrap();
    assert_eq!(projects[0]["anchor"], other.to_str().unwrap());
    assert_eq!(projects[0]["report"]["budget_rules"]["total"], 2000);
    assert_eq!(
        projects[0]["report"]["landing"]["timing"]["median_ms"],
        1000
    );
    assert_eq!(
        projects[0]["report"]["landing"]["last_7_days"]["paid_ms"],
        1000
    );
    assert_eq!(
        projects[1]["report"]["landing"]["last_30_days"]["paid_ms"],
        10
    );
    fs::write(other.join(".git/arc/config.json"), "malformed").unwrap();
    let report = json_stdout_any_status(repo.arc(&repo.root).args([
        "workspace",
        "gates",
        "--global",
        "--json",
    ]));
    assert_eq!(report["collection"]["failed"], 1);
    assert!(report["projects"][1]["report"].is_null());
    let text = stdout_any_status(
        repo.arc(&repo.root)
            .args(["workspace", "gates", "--global"]),
    );
    assert!(text.contains("unobserved"), "{text}");
}

/// Claim: landing percentiles describe the full window only when unknown costs
/// cannot change their values, and an unknown median has no budget judgment.
/// Rejects a measured-only zero median or p90, an invented worst cost, or a
/// budget verdict guessed from zero-execution samples in incomplete history.
#[test]
fn landing_percentiles_require_determined_window_positions() {
    let repo = Repo::new();
    repo.redeclare_gates("[budget]\nlanding='1ms'\n[gates.unit]\ncommand='true'\n");
    let (zero, wt, _) = change_with_patchset(&repo, "known-zero");
    close_at(&repo, &zero, chrono::Utc::now());
    for slug in ["unknown-one", "unknown-two"] {
        let (id, unknown, _) = change_with_patchset(&repo, slug);
        repo.arc(&unknown)
            .args(["verify", "--all"])
            .assert()
            .success();
        rewrite_event(&repo, &id, "verification-recorded", |v| {
            v.as_object_mut().unwrap().remove("run_ms");
        });
        close_at(&repo, &id, chrono::Utc::now());
    }
    let report = json_stdout(repo.arc(&wt).args(["gates", "--json"]));
    let landing = &report["landing"];
    assert_eq!(landing["landings"], 3);
    assert_eq!(landing["unmeasured"], 2);
    assert_eq!(landing["timing"]["samples"], 1);
    assert!(landing["timing"]["median_ms"].is_null(), "{landing}");
    assert!(landing["timing"]["p90_ms"].is_null(), "{landing}");
    assert!(landing["timing"]["worst_ms"].is_null(), "{landing}");
    assert!(landing.get("median_exceeds_budget").is_none(), "{landing}");
    let text = stdout(repo.arc(&wt).arg("gates"));
    assert!(
        text.contains("3 landings, 2 unmeasured; median unmeasured, p90 unmeasured"),
        "{text}"
    );
    let doctor = json_stdout_any_status(repo.arc(&wt).args(["doctor", "--json"]));
    assert!(
        !doctor["advice"]
            .as_array()
            .unwrap()
            .iter()
            .any(|finding| finding["code"] == "landing-budget-exceeded"),
        "{doctor}"
    );
    for index in 0..17 {
        let (id, _, _) = change_with_patchset(&repo, &format!("extra-zero-{index}"));
        close_at(&repo, &id, chrono::Utc::now());
        if index == 1 || index == 16 {
            let report = json_stdout(repo.arc(&wt).args(["gates", "--json"]));
            let landing = &report["landing"];
            assert_eq!(landing["timing"]["median_ms"], 0, "{landing}");
            assert_eq!(landing["median_exceeds_budget"], false, "{landing}");
            if index == 1 {
                assert!(landing["timing"]["p90_ms"].is_null(), "{landing}");
            } else {
                assert_eq!(landing["timing"]["p90_ms"], 0, "{landing}");
            }
            assert!(landing["timing"]["worst_ms"].is_null(), "{landing}");
        }
    }
}

fn comparison_fixture() -> (Repo, String, String) {
    let repo = Repo::new();
    repo.redeclare_gates(
        r#"[budget]
total = '10s'
[gates.unit]
command = 'if [ -n "$ARC_TEST_COMPARE_MARKER" ]; then touch "$ARC_TEST_COMPARE_MARKER"; fi; test ! -e broken.txt || { echo private-diagnostic; exit 1; }'
environment = 'if [ -n "$ARC_TEST_COMPARE_MARKER" ]; then touch "$ARC_TEST_COMPARE_MARKER"; fi; printf %s "$ARC_TEST_ENV"'
budget = '5s'
timeout = '3s'
"#,
    );
    let (base, clean, _) = change_with_patchset(&repo, "clean");
    let (head, broken, _) = change_with_patchset(&repo, "broken");
    for (path, success) in [(&clean, true), (&broken, false)] {
        let run = repo
            .arc(path)
            .env("ARC_TEST_ENV", "one")
            .args(["verify", "--all", "--rerun"])
            .assert();
        if success {
            run.success();
        } else {
            run.code(1);
        }
    }
    (repo, base, head)
}

fn last_reference(repo: &Repo, id: &str, kind: &str) -> String {
    let event = fs::read_dir(event_dir(repo, id))
        .unwrap()
        .filter_map(|entry| {
            let value: Value =
                serde_json::from_slice(&fs::read(entry.unwrap().path()).unwrap()).unwrap();
            (value["event_type"] == kind).then(|| value["event_id"].as_str().unwrap().to_owned())
        })
        .max()
        .unwrap();
    format!("{id}:{event}")
}

fn compare(repo: &Repo, base: &str, head: &str) -> Value {
    let marker = repo.home.join("unexpected-execution");
    let report = json_stdout(
        repo.arc(&repo.root)
            .env("ARC_TEST_COMPARE_MARKER", &marker)
            .args(["gates", "compare", base, head, "--json"]),
    );
    assert!(
        !marker.exists(),
        "comparison executed the gate or its environment probe"
    );
    report
}

#[test]
fn compare_direct_runs_is_offline_and_environment_sensitive() {
    let (repo, clean, broken) = comparison_fixture();
    let base = last_reference(&repo, &clean, "verification-run-started");
    let head = last_reference(&repo, &broken, "verification-run-started");
    let event = last_reference(&repo, &broken, "verification-recorded");
    let decision = || {
        let check = json_stdout_any_status(
            repo.arc(&repo.root)
                .env("ARC_TEST_ENV", "one")
                .args(["check", &broken, "--json"]),
        );
        let show = json_stdout(repo.arc(&repo.root).args(["show", &broken, "--json"]));
        (check["gates"].clone(), show["verifications"].clone())
    };
    let previous = decision();
    assert!(previous.0.is_array() && previous.1.is_array());
    let git = repo.root.join(".git");
    let before = tree_bytes(&git);
    let report = compare(&repo, &base, &head);
    assert_eq!(report["schema"], "arc-gate-comparison/1");
    assert_eq!(
        report["pairs"][0]["outcome"], "new-failure-candidate",
        "{report}"
    );
    assert_eq!(report["base"]["observations"]["unit"]["observed"], true);
    assert_eq!(report["head"]["observations"]["unit"]["exit_code"], 1);
    assert_eq!(report["coverage"], "required-set-unknown");
    assert!(!report.to_string().contains("private-diagnostic"));
    let text = stdout(
        repo.arc(&repo.root)
            .args(["gates", "compare", &base, &event]),
    );
    assert!(
        text.contains("new-failure-candidate") && text.contains("required-set-unknown"),
        "{text}"
    );
    assert_eq!(before, tree_bytes(&git));
    assert_eq!(previous, decision());
    rewrite_event(&repo, &broken, "verification-recorded", |v| {
        v["environment"]["identity"] = json!(format!("sha256:{}", "a".repeat(64)));
    });
    let pair = &compare(&repo, &base, &event)["pairs"][0];
    assert_eq!(pair["outcome"], "incomparable");
    assert_eq!(pair["reasons"], json!(["environment-mismatch"]));
}

#[test]
fn compare_never_promotes_reuse_or_absent_controls() {
    let (repo, clean, broken) = comparison_fixture();
    let first = last_reference(&repo, &clean, "verification-run-started");
    let head = last_reference(&repo, &broken, "verification-run-started");
    let path = repo.home.join(".worktrees/repo-clean");
    repo.arc(&path)
        .env("ARC_TEST_ENV", "one")
        .args(["verify", "--all", "--skip-green"])
        .assert()
        .success();
    let reused = last_reference(&repo, &clean, "verification-reused");
    let report = compare(&repo, &reused, &head);
    assert_eq!(report["base"]["observations"]["unit"]["kind"], "reused");
    assert_eq!(report["base"]["observations"]["unit"]["observed"], false);
    assert_eq!(report["pairs"][0]["outcome"], "incomparable");
    assert_eq!(
        compare(&repo, &first, &head)["pairs"][0]["outcome"],
        "new-failure-candidate"
    );
    let missing = compare(&repo, &repo.head(&repo.root), &head);
    assert_eq!(missing["coverage"], "incomplete");
    assert_eq!(missing["pairs"][0]["reasons"], json!(["missing-base"]));
    assert_eq!(missing["head"]["observations"]["unit"]["result"], "fail");
}

#[test]
fn compare_distinguishes_missing_recording_from_missing_terminal() {
    let (repo, clean, broken) = comparison_fixture();
    let base = last_reference(&repo, &clean, "verification-run-started");
    let head = last_reference(&repo, &broken, "verification-run-started");
    rewrite_event(&repo, &broken, "verification-recorded", |v| {
        v.as_object_mut().unwrap().remove("tested_tree");
    });
    let legacy = compare(&repo, &base, &head);
    assert_eq!(legacy["pairs"][0]["outcome"], "incomparable");
    assert_eq!(
        legacy["head"]["observations"]["unit"]["reasons"],
        json!(["missing-tested-tree"])
    );
    copy_event(&repo, &broken, "verification-run-started", |_| {});
    let interrupted = last_reference(&repo, &broken, "verification-run-started");
    let report = compare(&repo, &base, &interrupted);
    assert_eq!(
        report["head"]["observations"]["unit"]["kind"],
        "missing-terminal"
    );
    assert_eq!(report["coverage"], "incomplete");
    assert_eq!(report["pairs"][0]["outcome"], "incomparable");
}

#[test]
fn compare_requires_matching_context_and_clean_direct_evidence() {
    let (repo, clean, broken) = comparison_fixture();
    let base = last_reference(&repo, &clean, "verification-run-started");
    let head = last_reference(&repo, &broken, "verification-run-started");
    let event = last_reference(&repo, &broken, "verification-recorded");
    let path = event_dir(&repo, &broken).join(format!("{}.json", event.split_once(':').unwrap().1));
    let original: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for (key, value, reason) in [
        ("command", json!("true"), "command-mismatch"),
        (
            "declaration",
            json!(format!("sha256:{}", "b".repeat(64))),
            "declaration-mismatch",
        ),
        (
            "target_revision",
            json!(repo.head(&repo.home.join(".worktrees/repo-clean"))),
            "binding-mismatch",
        ),
        ("hostname", json!("another-host"), "runner-mismatch"),
        ("execution_limit_ms", json!(2), "limit-mismatch"),
        ("worktree_dirty", json!(true), "dirty-tree"),
        ("tree_moved", json!(true), "tree-moved"),
        ("attested", json!(true), "attested"),
        ("result", json!("not-admitted"), "not-admitted"),
        ("environment", Value::Null, "unverified-environment"),
        ("run_ms", Value::Null, "missing-execution"),
    ] {
        let mut changed = original.clone();
        // Replay validates the redundant work identity and tree facts first.
        if matches!(key, "declaration" | "hostname") && changed["work_identity"].is_object() {
            changed["work_identity"][key] = value.clone();
        }
        if changed["work_tree"].is_object() {
            match key {
                "worktree_dirty" => changed["work_tree"]["clean"] = json!(false),
                "tree_moved" => changed["work_tree"]["unmoved"] = json!(false),
                _ => {}
            }
        }
        changed[key] = value;
        fs::write(&path, serde_json::to_vec(&changed).unwrap()).unwrap();
        let report = compare(&repo, &base, &head);
        let pair = &report["pairs"][0];
        assert_eq!(pair["outcome"], "incomparable", "{key}: {pair}");
        assert!(
            pair["reasons"].as_array().unwrap().contains(&json!(reason)),
            "{key}: {pair}"
        );
    }
    fs::write(&path, serde_json::to_vec(&original).unwrap()).unwrap();
    rewrite_event(&repo, &broken, "verification-run-started", |v| {
        v["mode"] = json!("parallel");
    });
    assert_eq!(
        compare(&repo, &base, &head)["pairs"][0]["reasons"],
        json!(["mode-mismatch"])
    );
}

#[test]
fn compare_revision_only_does_not_create_a_store_or_guess_a_run() {
    let repo = Repo::new();
    let revision = repo.head(&repo.root);
    let git = repo.root.join(".git");
    let before = tree_bytes(&git);
    let report = json_stdout(repo.arc(&repo.root).env("ARC_SESSION", "unknown").args([
        "gates",
        "--json",
        "compare",
        &revision,
        &"0".repeat(40),
    ]));
    assert_eq!(report["pairs"], json!([]));
    assert_eq!(report["coverage"], "incomplete");
    assert_eq!(report["base"]["reasons"], json!(["no-receipt-selected"]));
    repo.arc(&repo.root)
        .args(["gates", "compare", "HEAD", &revision])
        .assert()
        .failure();
    assert_eq!(before, tree_bytes(&git));
}

#[test]
fn compare_probe_phases_keep_their_expected_results() {
    let repo = Repo::new();
    let id = opened_change_id(&stdout(repo.arc(&repo.root).args(["begin", "phases"])));
    let wt = repo.home.join(".worktrees/repo-phases");
    let base = repo.head(&wt);
    repo.arc(&wt)
        .args([
            "brief",
            &id,
            "--body-file",
            "-",
            "--probes-json",
            r#"[{"name":"marker","command":"test -f marker"}]"#,
        ])
        .write_stdin("marker contract\n")
        .assert()
        .success();
    repo.arc(&wt)
        .args(["verify", "--probe", "marker", "--probe-phase", "baseline"])
        .assert()
        .success();
    let baseline = last_reference(&repo, &id, "verification-recorded");
    repo.commit(&wt, "marker", "present\n", "test: add marker");
    repo.arc(&wt).arg("snapshot").assert().success();
    repo.arc(&wt)
        .args(["verify", "--probe", "marker"])
        .assert()
        .success();
    let final_run = last_reference(&repo, &id, "verification-recorded");
    let report = compare(&repo, &baseline, &final_run);
    let pair = &report["pairs"][0];
    let name = pair["name"].as_str().unwrap();
    assert_eq!(pair["outcome"], "incomparable");
    assert_eq!(
        report["base"]["observations"][name]["required_revision"],
        base
    );
    assert_eq!(
        report["head"]["observations"][name]["required_revision"],
        repo.head(&wt)
    );
    assert_eq!(
        report["base"]["observations"][name]["expected_result"],
        "fail"
    );
    assert_eq!(
        report["head"]["observations"][name]["expected_result"],
        "pass"
    );
}

#[test]
fn compare_matching_gaps_do_not_establish_matching_inputs() {
    let (repo, clean, broken) = comparison_fixture();
    let base = last_reference(&repo, &clean, "verification-recorded");
    let head = last_reference(&repo, &broken, "verification-recorded");
    assert_eq!(
        compare(&repo, &head, &base)["pairs"][0]["outcome"],
        "recovery-candidate"
    );
    for change in [&clean, &broken] {
        rewrite_event(&repo, change, "verification-recorded", |v| {
            let fields = v.as_object_mut().unwrap();
            for key in [
                "environment",
                "declaration",
                "work_identity",
                "work_reference",
            ] {
                fields.remove(key);
            }
        });
    }
    let report = compare(&repo, &base, &head);
    assert_eq!(report["pairs"][0]["outcome"], "incomparable");
    assert_eq!(
        report["pairs"][0]["reasons"],
        json!(["missing-declaration", "unverified-environment"])
    );
    let wrong_change = format!("{clean}:{}", head.split_once(':').unwrap().1);
    repo.arc(&repo.root)
        .args(["gates", "compare", &base, &wrong_change])
        .assert()
        .failure();
}

// The gate emits the same one-line commitment as the runner. It gets no
// manifest path or values from the reader.
fn check_repo() -> Repo {
    let repo = Repo::new();
    repo.redeclare_gates(r#"[gates.unit]
command = '''
set -eu
test -z "${ARC_TEST_COMPARE_MARKER:-}" || touch "$ARC_TEST_COMPARE_MARKER"
umask 077
printf '{"tested_tree":"%s","captured_ms":%s,%s\n' "$(git rev-parse HEAD^{tree})" "$(date +%s%3N)" "$ARC_CHECK_BODY" >"$ARC_CHECK_PATH"
printf 'arc-checks/1 %s\n' "$(sha256sum <"$ARC_CHECK_PATH" | cut -d' ' -f1)"
exit "$ARC_CHECK_EXIT"
'''
environment = 'printf fixed'
timeout = '5s'
"#);
    repo
}

pub(crate) fn check_manifest(actual: Option<i64>) -> Value {
    let mut test = json!({
        "target":"cli", "name":"module::a_check", "requested":true, "outcome":"pass",
        "exit_code":0, "observed_sha256":"a".repeat(64), "truncated":false,
        "definition":format!("sha256:{}", "b".repeat(64)),
    });
    if let Some(actual) = actual {
        test["outcome"] = json!("fail");
        test["exit_code"] = json!(101);
        test["diagnostic"] = json!({"kind":"assertion","location":"tests/test.rs:9:4",
            "assertion":"private-diagnostic", "actual":actual.to_string(), "expected":"13"});
    }
    json!({"schema":"arc-checks/1", "scope":"invariants", "profile":"dev",
        "runner":format!("sha256:{}", "c".repeat(64)), "workers":2, "order":"isolated",
        "inventory_count":1, "complete":true, "checks":[test]})
}

struct CheckReceipt {
    reference: String,
    spec: String,
    path: PathBuf,
}

fn record_checks(repo: &Repo, slug: &str, manifest: Value, exit: i32) -> CheckReceipt {
    let (id, wt, _) = change_with_patchset(repo, slug);
    let path = repo.home.join(format!("private-{slug}"));
    repo.arc(&wt)
        .env("ARC_CHECK_PATH", &path)
        .env("ARC_CHECK_BODY", &manifest.to_string()[1..])
        .env("ARC_CHECK_EXIT", exit.to_string())
        .args(["verify", "--all", "--rerun"])
        .assert()
        .code(exit);
    let reference = last_reference(repo, &id, "verification-run-started");
    let terminal = last_reference(repo, &id, "verification-recorded");
    let event = terminal.split_once(':').unwrap().1;
    let data: Value = serde_json::from_slice(
        &fs::read(event_dir(repo, &id).join(format!("{event}.json"))).unwrap(),
    )
    .unwrap();
    let store = data["repository_id"].as_str().unwrap();
    let run = data["run_id"].as_str().unwrap();
    let spec = format!("{store}:{run}:{event}:{}", path.display());
    CheckReceipt {
        reference,
        spec,
        path,
    }
}

fn check_report(repo: &Repo, a: &CheckReceipt, b: &CheckReceipt) -> Value {
    let marker = repo.home.join("unexpected-execution");
    let report = json_stdout(
        repo.arc(&repo.root)
            .env("ARC_TEST_COMPARE_MARKER", &marker)
            .args([
                "gates",
                "compare",
                &a.reference,
                &b.reference,
                "--base-checks",
                &a.spec,
                "--head-checks",
                &b.spec,
                "--json",
            ]),
    );
    assert!(!marker.exists());
    let text = report.to_string();
    assert!(!text.contains("private-") && !text.contains("tests/test.rs") && text.len() < 32768);
    report
}

#[test]
fn compare_checks_binds_the_whole_output_and_preserves_diagnostic_values() {
    let repo = check_repo();
    let a = record_checks(&repo, "baseline", check_manifest(Some(16)), 1);
    let mut b = record_checks(&repo, "worse", check_manifest(Some(17)), 1);
    let clean = record_checks(&repo, "clean", check_manifest(None), 0);
    b.reference = last_reference(
        &repo,
        b.reference.split_once(':').unwrap().0,
        "verification-recorded",
    );
    let before = tree_bytes(&repo.root.join(".git"));
    for (base, head, expected) in [
        (&a, &a, "matching-failure-symptom"),
        (&a, &b, "changed-failure"),
        (&clean, &clean, "both-passed"),
        (&clean, &b, "new-failure-candidate"),
        (&a, &clean, "recovery-candidate"),
    ] {
        let report = check_report(&repo, base, head);
        let checks = &report["checks"];
        assert_eq!(checks["pairs"][0]["outcome"], expected, "{report}");
        assert_eq!(checks["attribution"], "explicit");
        assert_eq!(checks["coverage"], "requested-only");
    }
    let report = check_report(&repo, &a, &b);
    let pair = &report["checks"]["pairs"][0];
    assert_eq!(report["pairs"][0]["outcome"], "both-failed");
    assert_eq!(pair["base"]["actual"], 16);
    assert_eq!(pair["head"]["actual"], 17);
    assert_eq!(pair["head"]["expected"], 13);
    assert_eq!(pair["head"]["exit_code"], 101);
    assert_ne!(pair["base"]["signature"], pair["head"]["signature"]);
    let text = stdout(repo.arc(&repo.root).args([
        "gates",
        "compare",
        &a.reference,
        &b.reference,
        "--base-checks",
        &a.spec,
        "--head-checks",
        &b.spec,
    ]));
    assert!(
        text.contains("actual 16 expected 13")
            && text.contains("actual 17 expected 13")
            && text.contains("changed-failure")
            && !text.contains("private-"),
        "{text}"
    );
    assert_eq!(before, tree_bytes(&repo.root.join(".git")));
    let ordinary = compare(&repo, &a.reference, &b.reference);
    assert!(ordinary.get("checks").is_none());
    assert_eq!(ordinary["pairs"], report["pairs"]);
}

// Recommit the bytes to the fixture's observed digest to exercise validation
// behind the digest boundary. The retained tail deliberately stays unchanged.
fn replace_checks(repo: &Repo, side: &CheckReceipt, data: &Value) {
    use sha2::{Digest, Sha256};
    let bytes = serde_json::to_vec(data).unwrap();
    fs::write(&side.path, &bytes).unwrap();
    let line = format!("arc-checks/1 {:x}\n", Sha256::digest(bytes));
    rewrite_event(
        repo,
        side.reference.split_once(':').unwrap().0,
        "verification-recorded",
        |v| {
            v["output_artifact"]["observed_sha256"] =
                json!(format!("{:x}", Sha256::digest(line.as_bytes())));
        },
    );
}

#[test]
fn compare_checks_keeps_absence_selection_and_failure_phase_distinct() {
    let repo = check_repo();
    let a = record_checks(&repo, "baseline", check_manifest(Some(16)), 1);
    let b = record_checks(&repo, "variant", check_manifest(Some(16)), 1);
    let original: Value = serde_json::from_slice(&fs::read(&b.path).unwrap()).unwrap();
    for (field, value, reason) in [
        ("truncated", json!(true), "truncated"),
        ("diagnostic", Value::Null, "missing-diagnostic"),
        (
            "definition",
            json!(format!("sha256:{}", "d".repeat(64))),
            "changed-test",
        ),
    ] {
        let mut m = original.clone();
        m["checks"][0][field] = value;
        replace_checks(&repo, &b, &m);
        let report = check_report(&repo, &a, &b);
        let row = &report["checks"]["pairs"][0];
        assert_eq!(row["outcome"], "unresolved", "{report}");
        assert_eq!(row["reasons"][0], reason);
    }
    let mut missing = original.clone();
    missing["checks"][0]["diagnostic"]
        .as_object_mut()
        .unwrap()
        .remove("assertion");
    replace_checks(&repo, &b, &missing);
    let report = check_report(&repo, &a, &b);
    assert_eq!(
        report["checks"]["pairs"][0]["reasons"],
        json!(["missing-diagnostic"])
    );
    for phase in [
        "ignored",
        "zero",
        "unexecuted",
        "aborted",
        "build",
        "setup",
        "timeout",
        "lock",
        "resource",
        "parser",
        "excluded",
    ] {
        let mut m = original.clone();
        let c = &mut m["checks"][0];
        c["outcome"] = json!(phase);
        c["exit_code"] = Value::Null;
        c["diagnostic"] = Value::Null;
        c["requested"] = json!(phase != "excluded");
        if phase == "aborted" {
            c["signal"] = json!(9);
        }
        replace_checks(&repo, &b, &m);
        let report = check_report(&repo, &a, &b);
        let checks = &report["checks"];
        assert_eq!(checks["coverage"], "incomplete", "{report}");
        let row = &checks["pairs"][0];
        assert_eq!(row["outcome"], "unresolved");
        assert_eq!(row["head"]["outcome"], phase);
        if phase == "aborted" {
            assert_eq!(row["head"]["signal"], 9);
        }
        if phase == "excluded" {
            assert!(checks["reasons"]
                .as_array()
                .unwrap()
                .contains(&json!("selection-mismatch")));
        }
    }
    let mut m = original.clone();
    m["checks"] = json!([]);
    replace_checks(&repo, &b, &m);
    let report = check_report(&repo, &a, &b);
    assert_eq!(report["checks"]["head"]["status"], "incomplete-inventory");
    assert_eq!(report["checks"]["unmatched"], 1);
    assert_eq!(report["checks"]["pairs"][0]["reasons"][0], "missing-head");
    m = original.clone();
    m["order"] = json!("unknown");
    m["checks"][0]["target"] = json!("unit");
    replace_checks(&repo, &b, &m);
    let report = check_report(&repo, &a, &b);
    assert_eq!(report["checks"]["unmatched"], 2);
    assert_eq!(
        report["checks"]["reasons"],
        json!(["unknown-order", "selection-mismatch"])
    );
}

#[test]
fn compare_checks_never_promotes_stale_ambiguous_or_foreign_evidence() {
    use std::os::unix::fs::PermissionsExt;
    let repo = check_repo();
    let a = record_checks(&repo, "baseline", check_manifest(Some(16)), 1);
    let mut b = record_checks(&repo, "variant", check_manifest(Some(16)), 1);
    let original: Value = serde_json::from_slice(&fs::read(&b.path).unwrap()).unwrap();
    let status = |side: &CheckReceipt, expected: &str| {
        let report = check_report(&repo, &a, side);
        assert_eq!(report["checks"]["head"]["status"], expected, "{report}");
        assert_eq!(report["checks"]["pairs"][0]["outcome"], "unresolved");
        assert_eq!(report["pairs"][0]["outcome"], "both-failed");
    };
    for (key, value, reason) in [
        ("captured_ms", json!(0), "expired"),
        ("captured_ms", json!(i64::MAX), "outside-run"),
        ("tested_tree", json!("0".repeat(40)), "wrong-tree"),
        (
            "checks",
            json!([original["checks"][0], original["checks"][0]]),
            "duplicate-check",
        ),
        ("complete", json!(false), "incomplete-inventory"),
        ("inventory_count", json!(513), "invalid-manifest"),
    ] {
        let mut m = original.clone();
        m[key] = value;
        replace_checks(&repo, &b, &m);
        status(&b, reason);
    }
    let spec = b.spec.clone();
    for (index, reason) in ["foreign-store", "wrong-run", "wrong-terminal"]
        .iter()
        .enumerate()
    {
        let mut segments = spec.splitn(4, ':').collect::<Vec<_>>();
        segments[index] = "foreign";
        b.spec = segments.join(":");
        status(&b, reason);
    }
    b.spec = spec;
    fs::write(&b.path, b"private-tamper").unwrap();
    status(&b, "digest-mismatch");
    fs::write(&b.path, vec![0u8; 1_048_577]).unwrap();
    status(&b, "oversized");
    fs::set_permissions(&b.path, fs::Permissions::from_mode(0o644)).unwrap();
    status(&b, "not-private");
    fs::remove_file(&b.path).unwrap();
    status(&b, "unavailable");
    std::os::unix::fs::symlink(&a.path, &b.path).unwrap();
    status(&b, "unavailable");
    let report = json_stdout(repo.arc(&repo.root).args([
        "gates",
        "compare",
        &a.reference,
        &b.reference,
        "--base-checks",
        &a.spec,
        "--json",
    ]));
    assert_eq!(report["checks"]["head"]["status"], "not-supplied");
}

#[test]
fn compare_checks_keeps_parent_gaps_and_explicit_interruptions() {
    let repo = check_repo();
    let a = record_checks(&repo, "baseline", check_manifest(Some(16)), 1);
    let b = record_checks(&repo, "variant", check_manifest(Some(16)), 1);
    let original: Value = serde_json::from_slice(&fs::read(&b.path).unwrap()).unwrap();
    for phase in ["build", "setup", "lock", "timeout", "resource", "parser"] {
        let mut data = original.clone();
        data["interruption"] = json!({"phase":phase,"signal":9});
        replace_checks(&repo, &b, &data);
        let report = check_report(&repo, &a, &b);
        assert_eq!(report["checks"]["head"]["interruption"]["phase"], phase);
        assert_eq!(report["checks"]["head"]["interruption"]["signal"], 9);
        assert_eq!(report["checks"]["pairs"][0]["outcome"], "unresolved");
    }
    for (field, value, reason) in [
        ("scope", json!("other"), "scope-mismatch"),
        ("workers", json!(1), "worker-mismatch"),
        ("profile", json!("other"), "check-profile-mismatch"),
        (
            "runner",
            json!(format!("sha256:{}", "a".repeat(64))),
            "check-runner-mismatch",
        ),
    ] {
        let mut data = original.clone();
        data[field] = value;
        replace_checks(&repo, &b, &data);
        let report = check_report(&repo, &a, &b);
        assert_eq!(report["checks"]["reasons"], json!([reason]));
        assert_eq!(report["checks"]["pairs"][0]["outcome"], "unresolved");
    }
    replace_checks(&repo, &b, &original);
    for side in [&a, &b] {
        rewrite_event(
            &repo,
            side.reference.split_once(':').unwrap().0,
            "verification-recorded",
            |event| {
                event.as_object_mut().unwrap().remove("environment");
                event.as_object_mut().unwrap().remove("target_revision");
            },
        );
    }
    let report = check_report(&repo, &a, &b);
    assert_eq!(
        report["pairs"][0]["reasons"],
        json!(["unverified-environment", "missing-target"])
    );
    assert_eq!(report["checks"]["reasons"], report["pairs"][0]["reasons"]);
    assert_eq!(report["checks"]["pairs"][0]["outcome"], "unresolved");
}

fn pair_request(repo: &Repo, id: &str) -> AssertCommand {
    let mut cmd = repo.arc(&repo.root);
    cmd.args(["gates", "pair", id, "--gate", "unit", "--json"]);
    cmd
}

fn pair_refusal(cmd: &mut AssertCommand) -> Value {
    let output = cmd.output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["schema"], "arc-gate-pair/1");
    assert!(report["stop"].is_string(), "{report}");
    assert_eq!(report["comparison"], "unresolved");
    report
}

/// A preview cannot run even a destination probe. Its token must cover the
/// whole selection and target commit, including a move with an identical tree.
#[test]
fn pair_requires_separate_fresh_authorization_and_preserves_the_ledger() {
    let repo = Repo::new();
    repo.redeclare_gates(
        "[gates.unit]\ncommand='touch ran'\nenvironment='touch probed'\ntimeout='2s'\n",
    );
    let (id, wt, head) = change_with_patchset(&repo, "paired");
    let before = tree_bytes(&repo.root.join(".git/arc"));
    for flags in [
        vec![],
        vec!["--preview", "--execute", "x"],
        vec!["--preview", "--seconds", "0"],
        vec!["--preview", "--seconds", "61"],
        vec!["--preview", "--after", "test"],
    ] {
        pair_request(&repo, &id).args(flags).assert().code(2);
    }
    let preview = json_stdout(pair_request(&repo, &id).arg("--preview"));
    assert_eq!(
        preview["basis"]["subjects"][0]["revision"],
        repo.head(&repo.root)
    );
    assert_eq!(preview["basis"]["subjects"][1]["revision"], head);
    assert_eq!(preview["basis"]["limits"]["launch_ms"], 2000);
    assert_eq!(preview["basis"]["jobs"].as_array().unwrap().len(), 4);
    assert_eq!(preview["attempts"], json!([]));
    let token = preview["token"].as_str().unwrap();
    let changed =
        pair_refusal(pair_request(&repo, &id).args(["--execute", token, "--seconds", "28"]));
    assert!(changed["stop"].as_str().unwrap().contains("drift"));
    git(
        &repo.root,
        &[
            "commit",
            "--allow-empty",
            "-qm",
            "test: advance destination",
        ],
    );
    let stale = pair_refusal(pair_request(&repo, &id).args(["--execute", token]));
    assert!(stale["attempts"]
        .as_array()
        .unwrap()
        .iter()
        .all(|a| a["status"] == "skipped"));
    assert_eq!(before, tree_bytes(&repo.root.join(".git/arc")));
    for path in [&wt, &repo.root] {
        assert!(!path.join("ran").exists() && !path.join("probed").exists());
    }
}

/// A changed declaration, a missing exact harness and a symlink cannot
/// nominate programs or supply a checkout for a paired command.
#[test]
fn pair_refuses_changed_commands_missing_runners_and_symlink_inputs() {
    let repo = declared("./absent");
    let (id, wt, _) = change_with_patchset(&repo, "unsupported");
    let missing = pair_refusal(pair_request(&repo, &id).args(["--preview", "--check", "unit:a"]));
    assert!(
        missing["stop"]
            .as_str()
            .unwrap()
            .contains("unavailable standalone runner"),
        "{missing}"
    );
    std::os::unix::fs::symlink("/", wt.join("out")).unwrap();
    repo.commit(&wt, "fixture", "ok", "test: symlink");
    stdout(repo.arc(&wt).args(["snapshot", &id]));
    let linked = pair_refusal(pair_request(&repo, &id).arg("--preview"));
    assert!(
        linked["stop"].as_str().unwrap().contains("regular source"),
        "{linked}"
    );
    repo.commit(
        &wt,
        ".arc/gates.toml",
        "[gates.unit]\ncommand='true'\n",
        "test: substitute command",
    );
    stdout(repo.arc(&wt).args(["snapshot", &id]));
    let changed = pair_refusal(pair_request(&repo, &id).arg("--preview"));
    assert!(
        changed["stop"]
            .as_str()
            .unwrap()
            .contains("declaration mismatch"),
        "{changed}"
    );
}

/// The diagnostic shares gate admission with verification. An occupied
/// exclusive name cannot be bypassed, even for the first preparation.
#[test]
fn pair_admission_refusal_keeps_both_sides_unexecuted() {
    use std::os::fd::AsRawFd;
    let repo = Repo::new();
    repo.redeclare_gates("[gates.unit]\ncommand='true'\nexclusive='serial'\nadmission='100ms'\n");
    let (id, _, _) = change_with_patchset(&repo, "busy");
    let preview = json_stdout(pair_request(&repo, &id).arg("--preview"));
    let locks = repo.home.join(".local/ai/arc/exclusive");
    fs::create_dir_all(&locks).unwrap();
    let lock =
        fs::File::create(locks.join(format!("{}.lock", hex::encode(Sha256::digest(b"serial")))))
            .unwrap();
    // SAFETY: the fixture retains its open lock through execution.
    assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);
    let result = pair_refusal(
        pair_request(&repo, &id).args(["--execute", preview["token"].as_str().unwrap()]),
    );
    assert_eq!(result["stop"], "not-admitted", "{result}");
    assert_eq!(result["attempts"].as_array().unwrap().len(), 2);
    assert!(result["attempts"]
        .as_array()
        .unwrap()
        .iter()
        .all(|a| a["status"] == "skipped"));
}

/// Load above twice the core count must stop both sides before setup.
#[cfg(debug_assertions)]
#[test]
fn pair_load_pressure_keeps_both_sides_unexecuted() {
    let repo = declared("true");
    let (id, _, _) = change_with_patchset(&repo, "overloaded");
    let preview = json_stdout(pair_request(&repo, &id).arg("--preview"));
    let result = pair_refusal(
        pair_request(&repo, &id)
            .env("ARC_TEST_PAIR_LOAD_AND_CORES", "[2.01,1]")
            .args(["--execute", preview["token"].as_str().unwrap()]),
    );
    assert_eq!(result["stop"], "load pressure", "{result}");
    let attempts = result["attempts"].as_array().unwrap();
    assert_eq!(attempts.len(), 2);
    assert!(attempts
        .iter()
        .all(|a| a["status"] == "skipped" && a["phase"].is_null()));
}

/// An inherited Landlock domain can deny namespace setup. No fallback may
/// invoke the project directly in the caller's checkout or shared temporary root.
#[test]
fn pair_requires_the_private_namespace_before_running_project_code() {
    let repo = declared(
        "test \"$PWD\" = /src && test ! -d .git && test \"$HOME\" = /tmp && ! touch created",
    );
    let (id, _, _) = change_with_patchset(&repo, "isolated");
    let preview = json_stdout(pair_request(&repo, &id).arg("--preview"));
    let before = tree_bytes(&repo.root);
    let result = json_stdout_any_status(
        pair_request(&repo, &id)
            .env("ARC_TEST_PAIR_LOAD_AND_CORES", "[2,1]")
            .args(["--execute", preview["token"].as_str().unwrap()]),
    );
    if result["stop"].is_null() {
        assert!(
            result["attempts"]
                .as_array()
                .unwrap()
                .iter()
                .all(|a| a["status"] == "pass"),
            "{result}"
        );
    } else {
        assert_eq!(result["stop"], "isolation or setup unavailable", "{result}");
        assert_eq!(result["attempts"][0]["phase"], "setup");
        assert_eq!(result["attempts"][1]["status"], "skipped");
    }
    assert_eq!(before, tree_bytes(&repo.root));
}

/// Claim: `arc gates` reconstructs deduplicated overrun observations, groups by
/// comparable gate identity, links shared multi-member landings to one execution
/// and one landed tree, excludes failures/timeouts/attestations/unmeasured runs
/// and interrupted landings while surfacing explicit join gaps, leaves the
/// ledger untouched, and preserves existing strict over-budget refusal.
#[test]
fn overrun_observations_group_deduplicate_reconstruct_landings_and_preserve_strict_eligibility() {
    let repo = Repo::new();
    repo.redeclare_gates(
        "[gates.unit]\ncommand = \"true\"\nbudget = \"1s\"\n[budget]\ntotal = \"1s\"\n",
    );

    // 1. Repeated genuine runs on the same tree + strict eligibility negative control.
    let (alpha, alpha_wt, _) = change_with_patchset(&repo, "alpha");
    repo.arc(&alpha_wt)
        .args(["review", &alpha, "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&alpha_wt)
        .args(["verify", "--gate", "unit"])
        .assert()
        .success();
    // Exact equality (1000ms == 1000ms) is strictly on-time, not an overrun.
    rewrite_event(&repo, &alpha, "verification-recorded", |v| {
        v["run_ms"] = json!(1000);
        v["budget_at_run"]["run_ms"] = json!(1000);
        v["budget_at_run"]["excess_ms"] = json!(0);
        v["budget_at_run"]["verdict"] = json!("within-budget");
    });
    // Second genuine re-execution on the exact same tree, strictly over budget (+500ms).
    repo.arc(&alpha_wt)
        .args(["verify", "--gate", "unit", "--rerun"])
        .assert()
        .success();
    // Mark the second verification as a slow pass judged over-budget so strict
    // eligibility refusal is exercised deterministically.
    rewrite_event(&repo, &alpha, "verification-recorded", |v| {
        v["result"] = json!("pass");
        v["exit_code"] = json!(0);
        v["run_ms"] = json!(1500);
        v["budget_at_run"]["run_ms"] = json!(1500);
        v["budget_at_run"]["excess_ms"] = json!(500);
        v["budget_at_run"]["verdict"] = json!("over-budget");
    });

    // Negative control: S1 is read-only observation only; a slow over-budget
    // pass under legacy/strict policy MUST still fail readiness and refuse integration.
    let check = json_stdout_any_status(repo.arc(&repo.root).args(["check", &alpha, "--json"]));
    assert_eq!(
        check["ready"], false,
        "strict budget refusal must hold: {check}"
    );
    repo.arc(&repo.root)
        .args(["land", &alpha])
        .assert()
        .failure();

    // 2. Shared multi-member landing via `arc land` (1 execution, 1 landed tree, 2 members).
    let (land_a, land_a_wt, _) = change_with_patchset(&repo, "land-a");
    repo.arc(&land_a_wt)
        .args(["review", &land_a, "--verdict", "approved"])
        .assert()
        .success();
    let (land_b, land_b_wt, _) = change_with_patchset(&repo, "land-b");
    repo.arc(&land_b_wt)
        .args(["review", &land_b, "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["land", "--together", &land_a, &land_b])
        .assert()
        .success();

    // 3. Open the historical change and the v2 declaration/budget change via
    // normal CLI commands before injecting synthetic raw-event fixtures.
    let (legacy, _, _) = change_with_patchset(&repo, "legacy-hist");
    repo.redeclare_gates(
        "[gates.unit]\ncommand = \"true # v2\"\nbudget = \"2s\"\n[budget]\ntotal = \"2s\"\n",
    );
    let (v2, v2_wt, _) = change_with_patchset(&repo, "v2-chg");
    repo.arc(&v2_wt)
        .args(["verify", "--gate", "unit"])
        .assert()
        .success();
    rewrite_event(&repo, &v2, "verification-recorded", |v| {
        v["run_ms"] = json!(900);
        v["budget_at_run"]["run_ms"] = json!(900);
        v["budget_at_run"]["excess_ms"] = json!(0);
        v["budget_at_run"]["verdict"] = json!("within-budget");
    });

    // 4. Mark the shared landing's verification receipt as a slow suspended pass
    // (with a valid bounded suspension matching gate_budget::judge) and
    // duplicate the exact receipt (same origin + gate + run_id, new event_id)
    // onto land_a to simulate an imported duplicate receipt.
    let mut shared_receipt: Option<Value> = None;
    for cid in [&land_a, &land_b] {
        let dir = event_dir(&repo, cid);
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let mut val: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            if val["event_type"] == "verification-recorded" && val["gate"] == "unit" {
                val["run_ms"] = json!(1250);
                val["budget_at_run"]["run_ms"] = json!(1250);
                val["budget_at_run"]["excess_ms"] = json!(250);
                val["budget_at_run"]["verdict"] = json!("suspended");
                val["budget_at_run"]["suspension"] = json!({
                    "event_id": "01J00000000000000000000000",
                    "actor": "operator",
                    "reason": "fixture busy host",
                    "since": "2026-12-12T00:00:00Z",
                    "until": "2026-12-12T01:00:00Z",
                    "gates": ["unit"]
                });
                fs::write(&path, serde_json::to_vec(&val).unwrap()).unwrap();
                shared_receipt = Some(val);
            }
        }
    }
    let mut dup = shared_receipt.expect("shared landing recorded one unit receipt");
    let dup_id = ulid::Ulid::new().to_string();
    dup["event_id"] = json!(dup_id);
    dup["change_id"] = json!(land_a);
    fs::write(
        event_dir(&repo, &land_a).join(format!("{dup_id}.json")),
        serde_json::to_vec(&dup).unwrap(),
    )
    .unwrap();

    // 5. Non-qualifying runs (over-budget failure, timeout, attestation, unmeasured)
    // plus an interrupted landing attempt and a legacy closed integration (join gap).
    copy_event(&repo, &alpha, "verification-recorded", |v| {
        v["run_id"] = json!("run-failed-over");
        v["result"] = json!("fail");
        v["exit_code"] = json!(1);
        v["run_ms"] = json!(1800);
        v["budget_at_run"]["run_ms"] = json!(1800);
        v["budget_at_run"]["excess_ms"] = json!(800);
        v["budget_at_run"]["verdict"] = json!("over-budget");
    });
    copy_event(&repo, &alpha, "verification-recorded", |v| {
        v["run_id"] = json!("run-timed-out");
        v["result"] = json!("fail");
        v["exit_code"] = json!(124);
        v["timed_out"] = json!(true);
        v["run_ms"] = json!(10000);
        v["budget_at_run"]["run_ms"] = json!(10000);
        v["budget_at_run"]["excess_ms"] = json!(9000);
        v["budget_at_run"]["verdict"] = json!("over-budget");
    });
    copy_event(&repo, &alpha, "verification-recorded", |v| {
        v["run_id"] = json!("run-attested");
        v["result"] = json!("pass");
        v["timed_out"] = json!(false);
        v["attested"] = json!(true);
        v.as_object_mut().unwrap().remove("exit_code");
        v["run_ms"] = json!(1600);
    });
    copy_event(&repo, &alpha, "verification-recorded", |v| {
        v["run_id"] = json!("run-unmeasured");
        v["result"] = json!("pass");
        v["timed_out"] = json!(false);
        v["attested"] = json!(false);
        v["exit_code"] = json!(0);
        v.as_object_mut().unwrap().remove("run_ms");
        v["budget_at_run"]["run_ms"] = Value::Null;
        v["budget_at_run"]["verdict"] = json!("unmeasured");
    });

    // Interrupted landing-prepared in repository events (never completed/abandoned).
    let repo_id =
        serde_json::from_slice::<Value>(&fs::read(repo.root.join(".git/arc/config.json")).unwrap())
            .unwrap()["repository_id"]
            .as_str()
            .unwrap()
            .to_string();
    let repo_events_dir = repo.root.join(".git/arc/repository/events");
    fs::create_dir_all(&repo_events_dir).unwrap();
    let prep_id = ulid::Ulid::new().to_string();
    fs::write(
        repo_events_dir.join(format!("{prep_id}.json")),
        serde_json::to_vec(&json!({
            "schema_version": 15,
            "event_id": prep_id,
            "repository_id": repo_id,
            "change_id": "repository",
            "actor": "tester",
            "created_at": "2026-12-12T00:00:00Z",
            "event_type": "landing-prepared",
            "attempt": "land-interrupted-1",
            "target_branch": "master",
            "target_before": "0000000000000000000000000000000000000000",
            "members": []
        }))
        .unwrap(),
    )
    .unwrap();

    // Legacy closed integration without direct receipt link.
    let closed_id = ulid::Ulid::new().to_string();
    fs::write(
        event_dir(&repo, &legacy).join(format!("{closed_id}.json")),
        serde_json::to_vec(&json!({
            "schema_version": 15,
            "event_id": closed_id,
            "repository_id": repo_id,
            "change_id": legacy,
            "actor": "tester",
            "created_at": "2026-12-12T00:00:01Z",
            "event_type": "change-closed",
            "outcome": "integrated",
            "integrated_commit": "1111111111111111111111111111111111111111"
        }))
        .unwrap(),
    )
    .unwrap();

    // Read-only invariant: `arc gates` writes nothing to `.git/arc`.
    let before = tree_bytes(&repo.root.join(".git/arc"));
    let report = json_stdout(repo.arc(&repo.root).args(["gates", "--json"]));
    let text = stdout(repo.arc(&repo.root).arg("gates"));
    assert_eq!(before, tree_bytes(&repo.root.join(".git/arc")));
    assert_eq!(report["schema"], "arc-gates/1");

    let overruns = &report["overruns"];
    let groups = overruns["groups"].as_array().unwrap();
    assert_eq!(
        groups.len(),
        2,
        "budget/command change splits groups: {overruns}"
    );

    // Group 0: the 1s group (sorted first because it has 2 slow passes).
    let g1 = &groups[0];
    assert_eq!(g1["key"]["gate"], "unit");
    assert_eq!(g1["key"]["target_branch"], "master");
    assert_eq!(g1["key"]["budget_ms"], 1000);
    assert_eq!(g1["key"]["policy_mode"], "legacy-strict");
    assert_eq!(g1["qualifying_passes"], 3, "{g1}");
    assert_eq!(g1["on_time_passes"], 1, "{g1}");
    assert_eq!(g1["slow_passes"], 2, "{g1}");
    assert_eq!(g1["slow_by_outcome"]["over_budget"], 1, "{g1}");
    assert_eq!(g1["slow_by_outcome"]["excused"], 0, "{g1}");
    assert_eq!(g1["slow_by_outcome"]["suspended"], 1, "{g1}");
    assert_eq!(g1["excluded"]["failed"], 1, "{g1}");
    assert_eq!(g1["excluded"]["timed_out"], 1, "{g1}");
    assert_eq!(g1["excluded"]["attested"], 1, "{g1}");
    assert_eq!(g1["excluded"]["unmeasured"], 1, "{g1}");
    // Shared landing: 1 execution, 1 landed tree, 2 landed changes!
    assert_eq!(g1["distinct_landed_trees"], 1, "{g1}");
    assert_eq!(g1["distinct_slow_landed_trees"], 1, "{g1}");
    assert_eq!(g1["landed_executions"], 1, "{g1}");
    let landed_changes: Vec<&str> = g1["landed_changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(landed_changes.len(), 2, "{g1}");
    assert!(landed_changes.contains(&land_a.as_str()));
    assert!(landed_changes.contains(&land_b.as_str()));

    // Group 1: the 2s v2 group.
    let g2 = &groups[1];
    assert_eq!(g2["key"]["budget_ms"], 2000);
    assert_eq!(g2["qualifying_passes"], 1);
    assert_eq!(g2["slow_passes"], 0);

    // Excluded landings and explicit join gaps.
    assert_eq!(overruns["excluded_landings"]["interrupted_attempts"], 1);
    assert_eq!(overruns["join_gaps"]["legacy_closed_integrations"], 1);
    assert!(text.contains("overruns:"), "{text}");
    assert!(text.contains("join gaps: 1 legacy-closed"), "{text}");
}

/// Claim: `arc gates` and `arc workspace gates` derive and render the D4–D6
/// active performance item lifecycle (opening on 1st advisory landing,
/// escalating priority on `>=3/10` unexplained or `>=2x` target without
/// blocking, recovering after 5 successive within-target distinct landed trees,
/// and reopening while preserving history) with zero journal writes and zero
/// review-debt changes.
#[test]
fn gates_and_workspace_gates_project_performance_items_priority_recovery_and_reopening() {
    let repo = Repo::new();
    repo.redeclare_gates(
        "[gates.unit]\ncommand = 'true'\nbudget = '10s'\nbudget_mode = 'advisory'\n",
    );
    let land_one = |slug: &str, run_ms: u64| {
        let (id, wt, _) = change_with_patchset(&repo, slug);
        let out = repo
            .arc(&wt)
            .env("ARC_TEST_COMMAND_RUN_MS", run_ms.to_string())
            .args(["verify", "--all"])
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "verify {slug} ({run_ms}ms) failed: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        repo.arc(&wt)
            .args(["review", "--verdict", "approved"])
            .assert()
            .success();
        repo.arc(&repo.root).args(["land", &id]).assert().success();
        String::from_utf8_lossy(&out.stderr).into_owned()
    };

    // 3 unexplained advisory overrun landings -> opens on 1st, escalates priority on 3rd, never blocks!
    let w1 = land_one("adv-1", 12_000);
    assert!(w1.contains("warning: gate unit: accepted over advisory budget"));
    land_one("adv-2", 12_500);
    land_one("adv-3", 13_000);
    let r_pri = json_stdout(repo.arc(&repo.root).args(["gates", "--json"]));
    let p_items = r_pri["overruns"]["performance_items"].as_array().unwrap();
    assert_eq!(p_items.len(), 1, "{r_pri}");
    assert_eq!(p_items[0]["state"], "active");
    assert_eq!(p_items[0]["priority"], true);
    assert_eq!(
        p_items[0]["priority_reasons"],
        json!(["recurring-unexplained"])
    );
    assert_eq!(p_items[0]["recent_unexplained_advisory_trees"], 3);

    // 5 successive within-target distinct landed trees -> recovers!
    for i in 1..=5 {
        land_one(&format!("ok-{i}"), 8_000);
    }
    let r_rec = json_stdout(repo.arc(&repo.root).args(["gates", "--json"]));
    let rec_item = &r_rec["overruns"]["performance_items"][0];
    assert_eq!(rec_item["state"], "recovered", "{rec_item}");
    assert_eq!(rec_item["priority"], false);
    assert_eq!(rec_item["consecutive_within_target_trees"], 5);

    // Reopen with a >=2x target (21s vs 10s) run -> immediate priority warning + reopened!
    let w_reopen = land_one("reopen-2x", 21_000);
    assert!(
        w_reopen.contains("warning (priority: >=2x target): gate unit"),
        "expected >=2x warning, got: {w_reopen}"
    );
    let r_reopen = json_stdout(repo.arc(&repo.root).args(["gates", "--json"]));
    let text = stdout(repo.arc(&repo.root).arg("gates"));
    let item = &r_reopen["overruns"]["performance_items"][0];
    assert_eq!(item["state"], "active", "{item}");
    assert_eq!(item["reopened_count"], 1);
    assert_eq!(item["priority"], true);
    assert!(
        item["priority_reasons"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "double-target-run"),
        "{item}"
    );
    assert_eq!(item["lifetime_advisory_overrun_trees"], 4);
    assert_eq!(item["peak_excess_ms"], 11_000);
    assert!(
        text.contains("performance items: 1 active (1 priority), 0 recovered"),
        "{text}"
    );
    assert!(text.contains("[PRIORITY:"), "{text}");

    // Workspace projection surfaces compact performance items too!
    let ws = json_stdout(
        repo.arc(&repo.root)
            .args(["workspace", "gates", "--here", "--json"]),
    );
    assert_eq!(ws["schema"], "arc-workspace-gates/1");
    assert_eq!(ws["performance_items"].as_array().unwrap().len(), 1, "{ws}");
    assert_eq!(ws["performance_items"][0]["state"], "active");
    assert_eq!(ws["performance_items"][0]["priority"], true);
    let ws_text = stdout(repo.arc(&repo.root).args(["workspace", "gates", "--here"]));
    assert!(
        ws_text.contains("workspace performance items: 1 active (1 priority), 0 recovered"),
        "{ws_text}"
    );

    // Zero review debt created by advisory overruns (D4).
    let catchup = json_stdout(repo.arc(&repo.root).args(["catchup", "--json"]));
    assert_eq!(
        catchup["outstanding_debt"].as_array().map_or(0, Vec::len),
        0,
        "advisory overruns must never create review debt: {catchup}"
    );
}

/// Claim: `arc gates` and `arc stats --round-trip` deduplicate multi-member
/// atomic landings via `unique_stage_receipts`, compute exact lower median and
/// nearest-rank p90 on known stage distributions (n = 1, 2, 4, 10), and report
/// explicit unknown counts, coverage, and uncertainty on incomplete/legacy
/// samples without imputing missing values as 0 ms.
/// Rejects double-charging stack members, zero-imputing missing stages or CPU,
/// or using upper-middle/interpolated percentiles.
#[test]
fn landing_stage_distributions_use_exact_percentiles_deduplicate_stacks_and_surface_uncertainty() {
    let repo = Repo::new();
    repo.redeclare_gates("[gates.unit]\ncommand = 'true'\n");

    // Land a 3-member atomic stack so `landing-completed` produces one shared
    // landing attempt across three changes.
    let (m1, wt1, _) = change_with_patchset(&repo, "stack-1");
    repo.arc(&wt1)
        .args(["review", &m1, "--verdict", "approved"])
        .assert()
        .success();

    stdout(repo.arc(&repo.root).args([
        "begin",
        "stack-2",
        "--base",
        "arc/stack-1",
        "--blocked-by",
        &m1,
    ]));
    let wt2 = repo.home.join(".worktrees").join("repo-stack-2");
    repo.commit(&wt2, "stack-2.txt", "stack-2\n", "feat: stack 2");
    stdout(repo.arc(&wt2).args(["snapshot", "stack-2"]));
    let m2 = json_stdout(repo.arc(&wt2).args(["show", "stack-2", "--json"]))["change_id"]
        .as_str()
        .unwrap()
        .to_string();
    repo.arc(&wt2)
        .args(["review", &m2, "--verdict", "approved"])
        .assert()
        .success();

    stdout(repo.arc(&repo.root).args([
        "begin",
        "stack-3",
        "--base",
        "arc/stack-2",
        "--blocked-by",
        &m2,
    ]));
    let wt3 = repo.home.join(".worktrees").join("repo-stack-3");
    repo.commit(&wt3, "stack-3.txt", "stack-3\n", "feat: stack 3");
    stdout(repo.arc(&wt3).args(["snapshot", "stack-3"]));
    let m3 = json_stdout(repo.arc(&wt3).args(["show", "stack-3", "--json"]))["change_id"]
        .as_str()
        .unwrap()
        .to_string();
    repo.arc(&wt3)
        .args(["review", &m3, "--verdict", "approved"])
        .assert()
        .success();

    repo.arc(&repo.root)
        .args(["land", "--together", &m1, &m2, &m3])
        .assert()
        .success();

    // Pin exact stage_timings on the shared landing-completed repository event.
    let repo_events_dir = repo.root.join(".git/arc/repository/events");
    let mut updated_landing = false;
    for entry in fs::read_dir(&repo_events_dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let mut val: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        if val["event_type"] == "landing-completed" {
            val["stage_timings"] = json!({
                "lock_wait": {"start_offset_ms": 0, "elapsed_ms": 10},
                "verification": {
                    "kind": "executed",
                    "span": {"start_offset_ms": 10, "elapsed_ms": 100},
                    "admission_ms": 5,
                    "prepare_ms": 20,
                    "run_ms": 75,
                    "executed_gates": 1,
                    "reused_gates": 0
                },
                "ref_update": {"start_offset_ms": 110, "elapsed_ms": 15}
            });
            fs::write(&path, serde_json::to_vec(&val).unwrap()).unwrap();
            updated_landing = true;
        }
    }
    assert!(
        updated_landing,
        "expected landing-completed repository event"
    );

    // n = 1 unique landing (3 landed changes, 2 deduplicated stack members).
    let g1 = json_stdout(repo.arc(&repo.root).args(["gates", "--json"]));
    let s1 = &g1["landing"]["stages"];
    assert_eq!(s1["unique_landings"], 1, "{s1}");
    assert_eq!(s1["landed_changes"], 3, "{s1}");
    assert_eq!(s1["deduplicated_members"], 2, "{s1}");
    assert_eq!(s1["lock_wait"]["population"], 1);
    assert_eq!(s1["lock_wait"]["samples"], 1);
    assert_eq!(s1["lock_wait"]["median_ms"], 10);
    assert_eq!(s1["lock_wait"]["p90_ms"], 10);
    assert_eq!(s1["hooks"]["samples"], 0);
    assert_eq!(s1["hooks"]["unknown"], 1);
    assert_eq!(s1["hooks"]["uncertain"], true);
    assert!(s1["hooks"]["median_ms"].is_null());
    assert_eq!(s1["push"]["samples"], 0);
    assert_eq!(s1["push"]["unknown"], 1);
    assert_eq!(s1["verification_kinds"]["executed"], 1);

    // Add 9 standalone landings with lock_wait = 20, 30, ..., 100 ms so we test
    // exact n = 2, n = 4, and n = 10 distributions through the CLI.
    let add_single_landing = |slug: &str, lock_ms: u64, kind: &str, hooks_ms: Option<u64>| {
        let (id, wt, _) = change_with_patchset(&repo, slug);
        repo.arc(&wt).args(["verify", "--all"]).assert().success();
        repo.arc(&wt)
            .args(["review", &id, "--verdict", "approved"])
            .assert()
            .success();
        repo.arc(&repo.root).args(["land", &id]).assert().success();
        rewrite_event(&repo, &id, "change-integrated", |v| {
            let mut st = json!({
                "lock_wait": {"start_offset_ms": 0, "elapsed_ms": lock_ms},
                "verification": {
                    "kind": kind,
                    "span": {"start_offset_ms": lock_ms, "elapsed_ms": 50},
                    "admission_ms": 2,
                    "prepare_ms": 10,
                    "run_ms": if kind == "reused" { 0 } else { 38 },
                    "executed_gates": if kind == "reused" { 0 } else { 1 },
                    "reused_gates": if kind == "reused" { 1 } else { 0 }
                },
                "ref_update": {"start_offset_ms": lock_ms + 50, "elapsed_ms": 8}
            });
            if let Some(h) = hooks_ms {
                st["hooks"] = json!({"start_offset_ms": lock_ms + 58, "elapsed_ms": h});
            }
            v["stage_timings"] = st;
        });
        id
    };

    // n = 2: lock_wait = [10, 20] -> lower median 10, nearest-rank p90 = 20.
    add_single_landing("s-20", 20, "reused", Some(12));
    let g2 = json_stdout(repo.arc(&repo.root).args(["gates", "--json"]));
    assert_eq!(g2["landing"]["stages"]["unique_landings"], 2);
    assert_eq!(g2["landing"]["stages"]["lock_wait"]["median_ms"], 10);
    assert_eq!(g2["landing"]["stages"]["lock_wait"]["p90_ms"], 20);
    assert_eq!(g2["landing"]["stages"]["verification_kinds"]["executed"], 1);
    assert_eq!(g2["landing"]["stages"]["verification_kinds"]["reused"], 1);

    // n = 4: lock_wait = [10, 20, 30, 40] -> lower median 20, nearest-rank p90 = 40.
    add_single_landing("s-30", 30, "mixed", None);
    add_single_landing("s-40", 40, "none-required", None);
    let g4 = json_stdout(repo.arc(&repo.root).args(["gates", "--json"]));
    assert_eq!(g4["landing"]["stages"]["unique_landings"], 4);
    assert_eq!(g4["landing"]["stages"]["lock_wait"]["median_ms"], 20);
    assert_eq!(g4["landing"]["stages"]["lock_wait"]["p90_ms"], 40);

    // n = 10: lock_wait = [10..=100] -> lower median 50, nearest-rank p90 = 90.
    for val in [50, 60, 70, 80, 90, 100] {
        add_single_landing(&format!("s-{val}"), val, "executed", None);
    }
    let g10 = json_stdout(repo.arc(&repo.root).args(["gates", "--json"]));
    let s10 = &g10["landing"]["stages"];
    assert_eq!(s10["unique_landings"], 10);
    assert_eq!(s10["landed_changes"], 12);
    assert_eq!(s10["deduplicated_members"], 2);
    assert_eq!(s10["lock_wait"]["median_ms"], 50);
    assert_eq!(s10["lock_wait"]["p90_ms"], 90);
    assert_eq!(s10["lock_wait"]["worst_ms"], 100);
    assert_eq!(s10["lock_wait"]["uncertain"], false);
    assert_eq!(s10["lock_wait"]["determined_median_ms"], 50);
    assert_eq!(s10["lock_wait"]["determined_p90_ms"], 90);

    // Now add 1 legacy landing with stage_timings removed -> population 11,
    // 10 measured, 1 unknown, uncertain = true, observed median still 50 (NOT
    // shifted down by imputing 0 ms!).
    let legacy_id = add_single_landing("s-legacy", 999, "executed", None);
    rewrite_event(&repo, &legacy_id, "change-integrated", |v| {
        v.as_object_mut().unwrap().remove("stage_timings");
    });

    let g11 = json_stdout(repo.arc(&repo.root).args(["gates", "--json"]));
    let s11 = &g11["landing"]["stages"];
    assert_eq!(s11["unique_landings"], 11);
    assert_eq!(s11["legacy_without_stage_timings"], 1);
    assert_eq!(s11["verification_kinds"]["unknown"], 1);
    assert_eq!(s11["lock_wait"]["samples"], 10);
    assert_eq!(s11["lock_wait"]["unknown"], 1);
    assert_eq!(s11["lock_wait"]["uncertain"], true);
    assert_eq!(s11["lock_wait"]["median_ms"], 50);
    assert_eq!(s11["lock_wait"]["p90_ms"], 90);
    assert!(s11["lock_wait"].get("determined_median_ms").is_none());

    // `arc stats --round-trip --json` agrees on deduplicated unique landings,
    // percentiles, and uncertainty!
    let rt = json_stdout(
        repo.arc(&repo.root)
            .args(["stats", "--round-trip", "--json"]),
    );
    assert_eq!(rt["schema"], "arc-stats-round-trip/1");
    let rt_stages = &rt["aggregate"]["stages"];
    assert_eq!(rt_stages["unique_landings"], 11, "{rt_stages}");
    assert_eq!(rt_stages["landed_changes"], 13, "{rt_stages}");
    assert_eq!(rt_stages["deduplicated_members"], 2, "{rt_stages}");
    assert_eq!(rt_stages["legacy_without_stage_timings"], 1);
    assert_eq!(rt_stages["lock_wait"]["median_ms"], 50);
    assert_eq!(rt_stages["lock_wait"]["p90_ms"], 90);
    assert_eq!(rt_stages["lock_wait"]["uncertain"], true);

    let rt_text = stdout(repo.arc(&repo.root).args(["stats", "--round-trip"]));
    assert!(
        rt_text.contains("11 unique landings (13 landed changes, 2 deduplicated stack members); 1 legacy without stage timings"),
        "{rt_text}"
    );
    assert!(rt_text.contains("unknown (uncertain)"), "{rt_text}");
    assert!(rt_text.contains("gate timing coverage"), "{rt_text}");
}

/// Claim: `arc gates` separates incompatible commands and measurement
/// conditions into distinct `comparable_groups`, keeps preparation apart from
/// wall and CPU, counts excluded events explicitly, and honors `--since` and
/// `--gate` selectors while rejecting undeclared gates or subcommand conflicts.
#[test]
fn comparable_groups_separate_commands_conditions_and_honor_since_and_gate_selectors() {
    let repo = Repo::new();
    repo.redeclare_gates(
        "[gates.unit]\ncommand = 'true'\ntimeout = '5s'\n[gates.lint]\ncommand = 'true'\n",
    );
    let (c1, wt1, _) = change_with_patchset(&repo, "grp-cold");
    repo.arc(&wt1).args(["verify", "--all"]).assert().success();

    // Rewrite first unit run as a clean serial cold run with wall, CPU, and prepare.
    rewrite_event(&repo, &c1, "verification-recorded", |v| {
        if v["gate"] == "unit" {
            v["created_at"] = json!("2026-12-10T10:00:00Z");
            v["run_ms"] = json!(100);
            v["cpu_user_ms"] = json!(60);
            v["cpu_system_ms"] = json!(20);
            v["prepare_ms"] = json!(350);
            v.as_object_mut().unwrap().remove("tree_cpu_ms");
        }
    });

    // Copy a second unit run with a DIFFERENT command ("echo alt") and NO CPU ->
    // must form a separate comparable group with cpu.unknown = 1, uncertain = true.
    copy_event(&repo, &c1, "verification-recorded", |v| {
        v["gate"] = json!("unit");
        v["command"] = json!("echo alt");
        v["created_at"] = json!("2026-12-10T11:00:00Z");
        v["run_ms"] = json!(250);
        v["prepare_ms"] = json!(40);
        for key in [
            "cpu_user_ms",
            "cpu_system_ms",
            "tree_cpu_ms",
            "work_identity",
        ] {
            v.as_object_mut().unwrap().remove(key);
        }
    });

    // Copy a third unit run matching command='true' but marked concurrent ->
    // separate comparable group from serial.
    copy_event(&repo, &c1, "verification-recorded", |v| {
        v["gate"] = json!("unit");
        v["command"] = json!("true");
        v["created_at"] = json!("2026-12-10T12:00:00Z");
        v["run_ms"] = json!(180);
        v["cpu_user_ms"] = json!(90);
        v["cpu_system_ms"] = json!(10);
        v["prepare_ms"] = json!(15);
        v.as_object_mut().unwrap().remove("tree_cpu_ms");
        v.as_object_mut().unwrap().remove("work_identity");
        let host = v["hostname"].as_str().unwrap_or("localhost").to_string();
        let store_id = v["repository_id"].as_str().unwrap_or("repo-1").to_string();
        v["concurrent_batch"] = json!({
            "batch_id": "b-1",
            "acceptance": {
                "id": "acc-1",
                "producing_store": store_id,
                "host": host,
                "members": {"unit": "decl"}
            }
        });
    });

    // Copy an OLD run before 2026-12-01 to verify --since excludes it cleanly.
    copy_event(&repo, &c1, "verification-recorded", |v| {
        v["gate"] = json!("unit");
        v["command"] = json!("true");
        v["created_at"] = json!("2026-01-01T00:00:00Z");
        v["run_ms"] = json!(9999);
        v.as_object_mut().unwrap().remove("work_identity");
    });

    // Copy a work_copied receipt -> counted in excluded.copied_receipts, never double-counted.
    copy_event(&repo, &c1, "verification-recorded", |v| {
        v["gate"] = json!("unit");
        v["command"] = json!("true");
        v["created_at"] = json!("2026-12-10T13:00:00Z");
        v["run_ms"] = json!(100);
        v["work_copied"] = json!(true);
        v.as_object_mut().unwrap().remove("work_identity");
    });

    let report = json_stdout(repo.arc(&repo.root).args([
        "gates",
        "--since",
        "2026-12-01",
        "--gate",
        "unit",
        "--json",
    ]));
    assert_eq!(report["period"]["since_input"], "2026-12-01");
    assert_eq!(report["selector"]["gate"], "unit");
    assert_eq!(report["selector"]["excluded_gates"], 1);
    assert_eq!(report["gates"].as_array().unwrap().len(), 1);

    let unit = &report["gates"][0];
    assert_eq!(unit["name"], "unit");
    let cov = &unit["coverage"];
    assert_eq!(cov["runs"], 3, "{cov}");
    assert_eq!(cov["wall"]["samples"], 3);
    assert_eq!(cov["wall"]["unknown"], 0);
    assert_eq!(cov["wall"]["median_ms"], 180);
    assert_eq!(cov["wall"]["p90_ms"], 250);
    assert_eq!(cov["cpu"]["samples"], 2);
    assert_eq!(cov["cpu"]["unknown"], 1);
    assert_eq!(cov["cpu"]["uncertain"], true);
    assert_eq!(cov["cpu"]["median_ms"], 80);
    assert_eq!(cov["cpu"]["p90_ms"], 100);
    assert_eq!(cov["excluded"]["outside_period"], 1);
    assert_eq!(cov["excluded"]["copied_receipts"], 1);

    let groups = unit["comparable_groups"].as_array().unwrap();
    assert_eq!(
        groups.len(),
        3,
        "expected 3 distinct comparable groups: {groups:?}"
    );
    assert!(
        groups.iter().any(|g| g["key"]["command"] == "echo alt"
            && g["matches_current_declaration"] == false
            && g["cpu"]["unknown"] == 1
            && g["cpu"]["uncertain"] == true),
        "{groups:?}"
    );
    assert!(
        groups.iter().any(|g| g["key"]["command"] == "true"
            && g["key"]["execution_mode"] == "serial"
            && g["wall"]["median_ms"] == 100
            && g["prepare"]["median_ms"] == 350),
        "{groups:?}"
    );
    assert!(
        groups.iter().any(|g| g["key"]["command"] == "true"
            && g["key"]["execution_mode"] == "concurrent"
            && g["wall"]["median_ms"] == 180
            && g["prepare"]["median_ms"] == 15),
        "{groups:?}"
    );

    // Undeclared --gate fails cleanly; --since on subcommand fails cleanly.
    repo.arc(&repo.root)
        .args(["gates", "--gate", "nonexistent"])
        .assert()
        .failure();
    repo.arc(&repo.root)
        .args(["gates", "--since", "7d", "paths"])
        .assert()
        .failure();
}

/// Claim: `arc show` (text and `--json`) surfaces landing `stage_timings` and
/// gate wall/CPU durations cleanly while preserving legacy `landing_time`
/// compatibility and reporting honest unknowns on legacy/incomplete changes.
#[test]
fn show_surfaces_stage_timings_and_gate_wall_cpu_with_honest_legacy_gaps() {
    let repo = Repo::new();
    repo.redeclare_gates("[gates.unit]\ncommand = 'true'\n");

    let (modern, wt, _) = change_with_patchset(&repo, "show-modern");
    repo.arc(&wt).args(["verify", "--all"]).assert().success();
    rewrite_event(&repo, &modern, "verification-recorded", |v| {
        v["run_ms"] = json!(145);
        v["prepare_ms"] = json!(35);
        v["cpu_user_ms"] = json!(90);
        v["cpu_system_ms"] = json!(15);
        v.as_object_mut().unwrap().remove("tree_cpu_ms");
    });
    repo.arc(&wt)
        .args(["review", &modern, "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["land", &modern])
        .assert()
        .success();

    let shown_json = json_stdout(repo.arc(&repo.root).args(["show", &modern, "--json"]));
    assert_eq!(shown_json["schema"], "arc-state/3");
    assert!(shown_json["closure"]["stage_timings"].is_object());
    assert_eq!(shown_json["timing_summary"]["stage_timings_recorded"], true);
    assert_eq!(shown_json["timing_summary"]["verifications"]["runs"], 1);
    assert_eq!(
        shown_json["timing_summary"]["verifications"]["wall"]["median_ms"],
        145
    );
    assert_eq!(
        shown_json["timing_summary"]["verifications"]["cpu"]["median_ms"],
        105
    );
    assert_eq!(
        shown_json["timing_summary"]["verifications"]["prepare"]["median_ms"],
        35
    );

    let shown_text = stdout(repo.arc(&repo.root).args(["show", &modern]));
    assert!(
        shown_text.contains("landing stages: lock_wait"),
        "{shown_text}"
    );
    assert!(
        shown_text
            .contains("timing: wall 0.145s, CPU 0.105s (user 0.090s, sys 0.015s), prepare 0.035s"),
        "{shown_text}"
    );

    // Legacy integrated change without stage_timings and with legacy duration_ms only.
    let (legacy, wt_l, _) = change_with_patchset(&repo, "show-legacy");
    repo.arc(&wt_l).args(["verify", "--all"]).assert().success();
    repo.arc(&wt_l)
        .args(["review", &legacy, "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["land", &legacy])
        .assert()
        .success();
    rewrite_event(&repo, &legacy, "verification-recorded", |v| {
        for key in [
            "run_ms",
            "prepare_ms",
            "cpu_user_ms",
            "cpu_system_ms",
            "tree_cpu_ms",
        ] {
            v.as_object_mut().unwrap().remove(key);
        }
        v["duration_ms"] = json!(420);
    });
    rewrite_event(&repo, &legacy, "change-integrated", |v| {
        v.as_object_mut().unwrap().remove("stage_timings");
    });

    let leg_json = json_stdout(repo.arc(&repo.root).args(["show", &legacy, "--json"]));
    assert!(leg_json["closure"].get("stage_timings").is_none());
    assert_eq!(leg_json["timing_summary"]["stage_timings_recorded"], false);
    assert!(leg_json["timing_summary"].get("stage_timings").is_none());
    assert_eq!(
        leg_json["timing_summary"]["verifications"]["legacy_duration_samples"],
        1
    );
    assert_eq!(
        leg_json["timing_summary"]["verifications"]["wall"]["unknown"],
        1
    );
    assert_eq!(
        leg_json["timing_summary"]["verifications"]["cpu"]["unknown"],
        1
    );
    assert!(leg_json["timing_summary"]["verifications"]["wall"]["median_ms"].is_null());

    let leg_text = stdout(repo.arc(&repo.root).args(["show", &legacy]));
    assert!(
        leg_text.contains("landing stages: unrecorded"),
        "{leg_text}"
    );
    assert!(
        leg_text.contains("wall unmeasured (legacy duration 0.420s includes preparation and waiting), CPU unmeasured"),
        "{leg_text}"
    );
}

/// Claim: a mixed cold (ordinary checkout) and warm (leased pool slot) fixture
/// records cold vs warm preparation and command execution costs separately
/// across `arc gates` and `arc stats --round-trip` without conflating them.
#[test]
fn mixed_cold_and_warm_fixture_records_preparation_and_execution_separately() {
    let repo = Repo::new();
    repo.redeclare_gates("[gates.unit]\ncommand = 'true'\n");

    let land_case = |slug: &str, warm_slot: bool, prep_ms: u64, run_ms: u64, cpu_ms: u64| {
        let (id, wt, _) = change_with_patchset(&repo, slug);
        if warm_slot {
            // Append a SlotLeased event before verification to model a warm-slot checkout.
            let dir = event_dir(&repo, &id);
            let mut files: Vec<_> = fs::read_dir(&dir)
                .unwrap()
                .map(|e| e.unwrap().path())
                .collect();
            files.sort();
            let last: Value =
                serde_json::from_slice(&fs::read(files.last().unwrap()).unwrap()).unwrap();
            let next_id = ulid::Ulid::from(
                u128::from(
                    last["event_id"]
                        .as_str()
                        .unwrap()
                        .parse::<ulid::Ulid>()
                        .unwrap(),
                ) + 1,
            )
            .to_string();
            let leased = json!({
                "schema_version": last["schema_version"],
                "event_id": next_id,
                "repository_id": last["repository_id"],
                "change_id": id,
                "actor": "tester",
                "created_at": last["created_at"],
                "event_type": "slot-leased",
                "root": repo.home.join(".slots").to_string_lossy(),
                "slot": "slot-01",
                "path": wt.to_string_lossy(),
                "token": format!("tok-{slug}")
            });
            fs::write(
                dir.join(format!("{next_id}.json")),
                serde_json::to_vec(&leased).unwrap(),
            )
            .unwrap();
        }
        repo.arc(&wt).args(["verify", "--all"]).assert().success();
        rewrite_event(&repo, &id, "verification-recorded", |v| {
            v["run_ms"] = json!(run_ms);
            v["prepare_ms"] = json!(prep_ms);
            v["cpu_user_ms"] = json!(cpu_ms);
            v["cpu_system_ms"] = json!(5);
            v.as_object_mut().unwrap().remove("tree_cpu_ms");
        });
        repo.arc(&wt)
            .args(["review", &id, "--verdict", "approved"])
            .assert()
            .success();
        repo.arc(&repo.root).args(["land", &id]).assert().success();
        rewrite_event(&repo, &id, "change-integrated", |v| {
            v["stage_timings"] = json!({
                "lock_wait": {"start_offset_ms": 0, "elapsed_ms": 4},
                "verification": {
                    "kind": "executed",
                    "span": {"start_offset_ms": 4, "elapsed_ms": prep_ms + run_ms},
                    "admission_ms": 0,
                    "prepare_ms": prep_ms,
                    "run_ms": run_ms,
                    "executed_gates": 1,
                    "reused_gates": 0
                },
                "ref_update": {"start_offset_ms": 4 + prep_ms + run_ms, "elapsed_ms": 5}
            });
        });
    };

    // 2 cold landings (high preparation: 600ms, 800ms) + 2 warm-slot landings (low preparation: 15ms, 25ms)
    land_case("cold-1", false, 600, 120, 95);
    land_case("cold-2", false, 800, 140, 110);
    land_case("warm-1", true, 15, 115, 90);
    land_case("warm-2", true, 25, 130, 100);

    let gates = json_stdout(repo.arc(&repo.root).args(["gates", "--json"]));
    let cw = &gates["landing"]["stages"]["cold_vs_warm"];
    assert_eq!(cw["cold"]["landings"], 2, "{cw}");
    assert_eq!(cw["cold"]["verification_prepare"]["median_ms"], 600);
    assert_eq!(cw["cold"]["verification_prepare"]["p90_ms"], 800);
    assert_eq!(cw["cold"]["verification_run"]["median_ms"], 120);
    assert_eq!(cw["warm"]["landings"], 2, "{cw}");
    assert_eq!(cw["warm"]["verification_prepare"]["median_ms"], 15);
    assert_eq!(cw["warm"]["verification_prepare"]["p90_ms"], 25);
    assert_eq!(cw["warm"]["verification_run"]["median_ms"], 115);

    // Comparable groups on `unit` keep cold and warm-slot checkouts strictly separate.
    let groups = gates["gates"][0]["comparable_groups"].as_array().unwrap();
    assert_eq!(groups.len(), 2, "{groups:?}");
    let cold_group = groups
        .iter()
        .find(|g| g["key"]["checkout"] == "cold")
        .expect("cold comparable group");
    let warm_group = groups
        .iter()
        .find(|g| g["key"]["checkout"] == "warm-slot")
        .expect("warm comparable group");
    assert_eq!(cold_group["prepare"]["median_ms"], 600);
    assert_eq!(cold_group["wall"]["median_ms"], 120);
    assert_eq!(warm_group["prepare"]["median_ms"], 15);
    assert_eq!(warm_group["wall"]["median_ms"], 115);

    // `arc stats --round-trip --json` separates cold vs warm preparation cost too.
    let rt = json_stdout(
        repo.arc(&repo.root)
            .args(["stats", "--round-trip", "--json"]),
    );
    let cov = &rt["aggregate"]["gate_timing_coverage"];
    assert_eq!(cov["executed_runs"], 4);
    assert_eq!(cov["prepare_cold"]["samples"], 2);
    assert_eq!(cov["prepare_cold"]["median_ms"], 600);
    assert_eq!(cov["prepare_cold"]["p90_ms"], 800);
    assert_eq!(cov["prepare_warm"]["samples"], 2);
    assert_eq!(cov["prepare_warm"]["median_ms"], 15);
    assert_eq!(cov["prepare_warm"]["p90_ms"], 25);
    assert_eq!(
        rt["aggregate"]["stages"]["cold_vs_warm"]["cold"]["landings"],
        2
    );
    assert_eq!(
        rt["aggregate"]["stages"]["cold_vs_warm"]["warm"]["landings"],
        2
    );
}
