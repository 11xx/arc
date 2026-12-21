//! The verification and landing commands create evidence only in the fixture.
//! Inventory comparisons bracket the separate diagnostic invocation.
use super::*;
use crate::gate_reports::check_manifest;

fn fixture(binding: &str) -> Repo {
    let repo = Repo::new();
    repo.redeclare_gates(&format!(r#"[gates.smoke]
binds = '{binding}'
environment = 'test -z "$MARKER" || touch "$MARKER"; printf %s "$CONTROL"'
timeout = '5s'
command = '''
set -eu
test -z "$MARKER" || touch "$MARKER"
umask 077
printf '{{"tested_tree":"%s","captured_ms":%s,%s\n' "$(git rev-parse HEAD^{{tree}})" "$(date +%s%3N)" "$BODY" >"$OBSERVATION"
printf 'arc-checks/1 %s\n' "$(sha256sum <"$OBSERVATION" | cut -d' ' -f1)"
exit "$GATE_EXIT"
'''
"#));
    repo
}

fn record(repo: &Repo, ids: &[&str], label: &str, control: &str, actual: Option<i64>) -> String {
    let owner = *ids.last().unwrap();
    let path = repo.home.join(format!("private-{label}"));
    let exit = if actual.is_some() { 1 } else { 0 };
    let mut command = repo.arc(&repo.root);
    command
        .env("MARKER", "")
        .env("CONTROL", control)
        .env("BODY", &check_manifest(actual).to_string()[1..])
        .env("GATE_EXIT", exit.to_string())
        .env("OBSERVATION", &path);
    if ids.len() > 1 {
        command
            .args(["integrate", "--together", "--no-trailers"])
            .args(ids)
            .assert()
            .code(5);
    } else {
        command.args(["verify", owner, "--all"]).assert().code(exit);
    }
    let terminal = change_events(repo, owner)
        .into_iter()
        .rev()
        .find(|e| e["event_type"] == "verification-recorded")
        .unwrap();
    format!(
        "{owner}:{}:{}:{}:{}",
        terminal["repository_id"].as_str().unwrap(),
        terminal["run_id"].as_str().unwrap(),
        terminal["event_id"].as_str().unwrap(),
        path.display()
    )
}

fn baseline(repo: &Repo) -> String {
    let id = opened_change_id(&stdout(repo.arc(&repo.root).args(["begin", "baseline"])));
    let wt = repo.home.join(".worktrees/repo-baseline");
    git(&wt, &["commit", "--allow-empty", "-m", "test: same tree"]);
    stdout(repo.arc(&wt).args(["snapshot"]));
    record(repo, &[&id], "baseline", "fixed", None)
}

fn diagnose(repo: &Repo, members: &[&str], cap: usize, inputs: &[(&str, &str)]) -> Value {
    let mut cmd = repo.arc(&repo.root);
    cmd.env("MARKER", repo.home.join("unexpected-execution"))
        .args([
            "integrate",
            "--together",
            "--preview",
            "--no-trailers",
            "--json",
            "--diagnose",
            "smoke:cli:module::a_check",
            "--max-comparisons",
            &cap.to_string(),
        ])
        .args(members);
    for (set, spec) in inputs {
        cmd.args(["--evidence", &format!("{set}={spec}")]);
    }
    let before = inventory(repo);
    let start = Instant::now();
    let report = json_stdout(&mut cmd);
    unchanged(repo, &before);
    let diagnosis = &report["repositories"][0]["diagnosis"];
    assert_eq!(diagnosis["schema"], "arc-composition-diagnosis/1");
    assert!(!report.to_string().contains("private-"));
    eprintln!(
        "diagnosis {:?} comparisons={} bytes={} unchanged_files={}",
        start.elapsed(),
        diagnosis["comparisons"],
        report.to_string().len(),
        before.len()
    );
    diagnosis.clone()
}

#[test]
fn independent_passes_and_joint_failure_need_all_matching_controls() {
    let repo = fixture("tree");
    let base = baseline(&repo);
    let ((a, _, _), (b, _, _)) = independent(&repo);
    let left = record(&repo, &[&a], "left", "fixed", None);
    let right = record(&repo, &[&b], "right", "fixed", None);
    let full = record(&repo, &[&a, &b], "both", "fixed", Some(16));
    let inputs: [(&str, &str); 4] = [("full", &full), ("base", &base), (&a, &left), (&b, &right)];
    let result = diagnose(&repo, &[&a, &b], 4, &inputs);
    assert_eq!(result["interaction_candidate"], true, "{result}");
    assert_eq!(result["comparisons"], 4);
    assert_eq!(result["duplicate_trees"], 0);
    assert_eq!(result["smallest_observed_failure"], json!([a, b]));
    assert_eq!(result["required_by"], json!([a, b]));
    assert!(result["observations"][0]["attempt"].is_string());
    assert_eq!(result["last_comparable_pass"], json!([b]));
    for index in 1..=3 {
        assert_eq!(result["observations"][index]["outcome"], "pass");
    }
    let before = inventory(&repo);
    let mut plain = repo.arc(&repo.root);
    plain.args([
        "integrate",
        "--together",
        &a,
        &b,
        "--preview",
        "--no-trailers",
        "--diagnose",
        "smoke:cli:module::a_check",
        "--max-comparisons",
        "4",
    ]);
    for (set, reference) in inputs {
        plain.args(["--evidence", &format!("{set}={reference}")]);
    }
    let text = stdout(&mut plain);
    assert!(
        text.contains("Interaction candidate = true")
            && text.contains("Last comparable pass")
            && !text.contains("private-")
    );
    unchanged(&repo, &before);
    let capped = diagnose(&repo, &[&a, &b], 3, &inputs);
    assert_eq!(capped["exhausted"], true);
    assert_eq!(capped["interaction_candidate"], false);
    assert_eq!(capped["smallest_observed_failure"], json!([a, b]));
    assert_eq!(capped["observations"][3]["outcome"], "cap-exhausted");
    assert!(capped["next_comparison"].is_null());
    let missing = diagnose(&repo, &[&a, &b], 4, &inputs[..3]);
    assert_eq!(missing["next_comparison"], json!([b]));
    assert_eq!(missing["interaction_candidate"], false);
    let changed = record(&repo, &[&b], "changed", "different", None);
    let mut altered = inputs;
    altered[3] = (&b, &changed);
    let changed_view = diagnose(&repo, &[&a, &b], 4, &altered);
    assert_eq!(changed_view["interaction_candidate"], false);
    assert_eq!(
        changed_view["observations"][3]["reasons"],
        json!(["environment-mismatch"])
    );
    fs::write(repo.home.join("private-right"), b"{}").unwrap();
    let bad = diagnose(&repo, &[&a, &b], 4, &inputs);
    assert_eq!(
        bad["observations"][3]["reasons"],
        json!(["digest-mismatch"])
    );
    assert_eq!(bad["interaction_candidate"], false);
    relate(&repo, &a, &b);
    let together = diagnose(&repo, &[&a, &b], 4, &inputs);
    assert_eq!(together["grouping"], "indivisible");
    assert_eq!(together["comparisons"], 2);
    assert_eq!(together["observations"][2]["outcome"], "illegal-subset");
    assert_eq!(together["interaction_candidate"], false);
}

#[test]
fn same_symptom_narrows_a_failure_but_a_different_assertion_does_not() {
    let repo = fixture("tree");
    let ((a, _, _), (b, _, _)) = independent(&repo);
    let left = record(&repo, &[&a], "left", "fixed", Some(16));
    let right = record(&repo, &[&b], "right", "fixed", Some(17));
    let full = record(&repo, &[&a, &b], "both", "fixed", Some(16));
    let inputs: [(&str, &str); 3] = [("full", &full), (&a, &left), (&b, &right)];
    let report = diagnose(&repo, &[&a, &b], 4, &inputs);
    assert_eq!(report["smallest_observed_failure"], json!([a]), "{report}");
    assert_eq!(report["observations"][3]["outcome"], "changed-failure");
    assert_eq!(report["next_comparison"], json!([]));
    let no_attempt = diagnose(&repo, &[&a, &b], 4, &[("full", &left)]);
    assert_eq!(
        no_attempt["observations"][0]["reasons"],
        json!(["missing-attempt"])
    );
    let foreign = full.replacen(':', ":foreign", 1);
    let wrong_store = diagnose(&repo, &[&a, &b], 4, &[("full", &foreign)]);
    assert_eq!(
        wrong_store["observations"][0]["reasons"],
        json!(["foreign-store"])
    );
    let switched = diagnose(&repo, &[&b, &a], 4, &inputs);
    assert_eq!(
        switched["observations"][0]["reasons"],
        json!(["attempt-mismatch"])
    );
    assert!(switched["smallest_observed_failure"].is_null());
    let changed = diagnose(&repo, &[&a, &b], 4, &[("full", &full), (&b, &left)]);
    assert_eq!(
        changed["observations"][2]["reasons"],
        json!(["tree-mismatch"])
    );
    git(
        &repo.root,
        &["commit", "--allow-empty", "-m", "test: advance target"],
    );
    let stale = diagnose(&repo, &[&a, &b], 4, &inputs);
    assert_eq!(
        stale["observations"][0]["reasons"],
        json!(["attempt-mismatch"])
    );
    assert!(stale["smallest_observed_failure"].is_null());
}

#[test]
fn prerequisite_closure_and_contracted_cycles_do_not_suggest_illegal_subsets() {
    let repo = fixture("tree");
    let ((a, _, _), (b, _, _)) = independent(&repo);
    let c = reviewed_change(&repo, "third", None).0;
    stdout(
        repo.arc(&repo.root)
            .args(["metadata", &b, "--blocked-by", &a]),
    );
    stdout(
        repo.arc(&repo.root)
            .args(["metadata", &c, "--blocked-by", &b]),
    );
    let full = record(&repo, &[&a, &b, &c], "full", "fixed", Some(16));
    let inputs: [(&str, &str); 3] = [("full", &full), (&b, "unavailable"), (&a, "unavailable")];
    let ordered = diagnose(&repo, &[&c, &b, &a], 5, &inputs);
    assert_eq!(ordered["observations"][0]["members"], json!([a, b, c]));
    assert_eq!(ordered["observations"][3]["members"], json!([a, b]));
    assert_eq!(ordered["observations"][4]["outcome"], "illegal-subset");
    assert_eq!(ordered["interaction_candidate"], false);
    relate(&repo, &a, &c);
    let cycle = diagnose(&repo, &[&c, &a, &b], 5, &inputs);
    assert_eq!(cycle["grouping"], "component-cycle");
    assert_eq!(cycle["observations"][2]["outcome"], "illegal-subset");
    assert_eq!(cycle["smallest_observed_failure"], json!([a, b, c]));
    assert_eq!(cycle["interaction_candidate"], false);
}

#[test]
fn diagnosis_is_confined_to_preview_even_on_conflict_and_with_a_busy_pool() {
    let repo = gated_repo();
    repo.commit(
        &repo.root,
        ".arc/worktrees.toml",
        "[slots]\nsize=1\nidentity='touch \"$HOME/identity\" && printf fixed'\n",
        "test: declare pool",
    );
    let a = reviewed_change(&repo, "first", None).0;
    let b = opened_change_id(&stdout(repo.arc(&repo.root).args(["begin", "other"])));
    let wt = repo.home.join(".worktrees/repo-other");
    repo.commit(&wt, "first.txt", "conflicting", "test: overlap");
    stdout(repo.arc(&wt).args(["snapshot"]));
    stdout(repo.arc(&wt).args(["review", "--verdict", "approved"]));
    stdout(repo.arc(&repo.root).args(["claim", &a]));
    stdout(repo.arc(&repo.root).args(["begin", "busy", "--slot"]));
    fs::remove_file(repo.home.join("identity")).unwrap();
    let before = inventory(&repo);
    let args = [
        "integrate",
        "--together",
        &a,
        &b,
        "--diagnose",
        "smoke:cli:test",
        "--max-comparisons",
        "4",
    ];
    for extra in [
        &[][..],
        &["--dry-run"],
        &["--max-attempts", "2"],
        &["--preview", "--max-attempts", "2"],
        &["--preview", "--recover", "id"],
    ] {
        repo.arc(&repo.root).args(args).args(extra).assert().code(2);
    }
    for cap in ["0", "33"] {
        repo.arc(&repo.root)
            .args(&args[..7])
            .args([cap, "--preview"])
            .assert()
            .code(2);
    }
    repo.arc(&repo.root)
        .args([
            "integrate",
            "--together",
            &a,
            &b,
            "--evidence",
            "full=missing",
        ])
        .assert()
        .code(2);
    let out = repo
        .arc(&repo.root)
        .args(args)
        .args(["--preview", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(11), "{}", stderr_of(&out));
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    let diagnosis = &report["repositories"][0]["diagnosis"];
    assert_eq!(diagnosis["observations"][0]["outcome"], "replay-conflict");
    assert!(diagnosis["next_comparison"].is_null());
    assert!(diagnosis["smallest_observed_failure"].is_null());
    unchanged(&repo, &before);
}

#[test]
fn budget_and_admission_are_not_check_failures() {
    for (command, expected) in [("exit 75", "not-admitted"), ("true", "budget-refusal")] {
        let repo = Repo::new();
        repo.redeclare_gates(&format!(
            "[gates.smoke]\ncommand='{command}'\nenvironment='printf fixed'\nbudget='5s'\n"
        ));
        let ((a, _, _), (b, _, _)) = independent(&repo);
        repo.arc(&repo.root)
            .env("ARC_TEST_COMMAND_RUN_MS", "6000")
            .args(["integrate", "--together", &a, &b, "--no-trailers"])
            .assert()
            .code(5);
        let terminal = change_events(&repo, &b)
            .into_iter()
            .rev()
            .find(|e| e["event_type"] == "verification-recorded")
            .unwrap();
        let spec = format!(
            "{b}:{}:{}:{}:missing",
            terminal["repository_id"].as_str().unwrap(),
            terminal["run_id"].as_str().unwrap(),
            terminal["event_id"].as_str().unwrap()
        );
        let result = diagnose(&repo, &[&a, &b], 4, &[("full", &spec)]);
        assert_eq!(result["observations"][0]["outcome"], expected, "{result}");
        assert!(result["smallest_observed_failure"].is_null());
    }
}

#[test]
fn same_tree_at_a_different_commit_cannot_answer_for_a_commit_gate() {
    let repo = fixture("commit");
    let base = baseline(&repo);
    let ((a, _, _), (b, _, _)) = stack(&repo);
    let full = record(&repo, &[&a, &b], "both", "fixed", Some(16));
    let result = diagnose(&repo, &[&a, &b], 4, &[("full", &full), ("base", &base)]);
    assert_eq!(result["binding"], "commit");
    assert_eq!(
        result["observations"][1]["reasons"],
        json!(["commit-mismatch"]),
        "{result}"
    );
    assert_eq!(result["interaction_candidate"], false);
}
