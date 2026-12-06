use super::common::{git, git_out, json_stdout, stdout, Repo};
use serde_json::Value;
use std::fs;
use std::path::PathBuf;

fn upstream_clone(repo: &Repo, policy: &str, gates: &str) -> PathBuf {
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(repo.root.join(".arc/policy.toml"), policy).unwrap();
    fs::write(repo.root.join(".arc/gates.toml"), gates).unwrap();
    git(&repo.root, &["add", ".arc/policy.toml", ".arc/gates.toml"]);
    git(
        &repo.root,
        &["commit", "-m", "test: declare upstream policy"],
    );

    let clone = repo.home.join("upstream-clone");
    git(
        &repo.root,
        &[
            "clone",
            repo.root.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    git(&clone, &["config", "user.name", "Tester"]);
    git(&clone, &["config", "user.email", "tester@example.invalid"]);
    git(&clone, &["config", "commit.gpgsign", "false"]);
    clone
}

fn arc_output(repo: &Repo, cwd: &std::path::Path, args: &[&str]) -> String {
    let output = repo.arc(cwd).args(args).output().unwrap();
    assert!(
        output.status.success(),
        "arc {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn write_operator_policy(repo: &Repo, clone: &std::path::Path, text: &str) {
    let source = repo.home.join("operator-policy.toml");
    fs::write(&source, text).unwrap();
    arc_output(
        repo,
        clone,
        &["policy", "write", "--body-file", source.to_str().unwrap()],
    );
}

#[test]
fn audit_policy_show_includes_effective_environment_probe() {
    let repo = Repo::new();
    write_operator_policy(
        &repo,
        &repo.root,
        "[gates.build]\ncommand = \"true\"\nenvironment = \"printf host\"\n",
    );
    let view = arc_output(&repo, &repo.root, &["policy", "show"]);
    let gate = view
        .lines()
        .find(|line| line.starts_with("gate build:"))
        .unwrap();
    assert!(gate.contains("environment = \"printf host\""), "{view}");
    assert!(
        gate.contains("<git-common-dir>/arc/operator-policy.toml"),
        "{view}"
    );
}

pub(super) fn operator_policy_unions_with_project_policy_without_tracked_changes() {
    let repo = Repo::new();
    let clone = upstream_clone(
        &repo,
        "[policy]\nforbid_self_approval = false\n\n[danger]\npaths = [\"project-danger.rs\"]\n",
        "[gates.project]\ncommand = \"true\"\n\n[gates.shared]\ncommand = \"true\"\nprofiles = [\"local\"]\ntimeout = \"30s\"\n",
    );
    write_operator_policy(
        &repo,
        &clone,
        "[policy]\nforbid_self_approval = true\nrequire_declared_actor = true\n\n[danger]\npaths = [\"operator-danger.rs\"]\n\n[gates.operator]\ncommand = \"true\"\n\n[gates.shared]\ncommand = \"true\"\nprofiles = [\"release\"]\ntimeout = \"2m\"\n",
    );

    let operator_path = clone.join(".git/arc/operator-policy.toml");
    assert!(operator_path.is_file());
    assert_eq!(
        arc_output(&repo, &clone, &["policy", "path"]).trim(),
        operator_path.to_str().unwrap()
    );
    assert_eq!(git_out(&clone, &["status", "--porcelain"]), "");
    assert!(!git_out(&clone, &["ls-files"])
        .lines()
        .any(|path| path.contains("operator-policy")));
    let undeclared = repo
        .arc(&clone)
        .env_remove("ARC_ACTOR")
        .args(["begin", "operator-requires-actor"])
        .output()
        .unwrap();
    assert!(!undeclared.status.success());
    assert!(String::from_utf8_lossy(&undeclared.stderr)
        .contains("<git-common-dir>/arc/operator-policy.toml"));
    assert_eq!(git_out(&clone, &["status", "--porcelain"]), "");

    let policy_view = arc_output(&repo, &clone, &["policy", "show"]);
    assert!(policy_view.contains(".arc/policy.toml"));
    assert!(policy_view.contains("<git-common-dir>/arc/operator-policy.toml"));
    assert!(policy_view.contains("profiles = local, release; timeout = 30"));
    assert_eq!(git_out(&clone, &["status", "--porcelain"]), "");

    let begin = arc_output(&repo, &clone, &["begin", "policy-union"]);
    assert_eq!(git_out(&clone, &["status", "--porcelain"]), "");
    let worktree = PathBuf::from(
        begin
            .lines()
            .find_map(|line| line.strip_prefix("worktree: "))
            .unwrap(),
    );
    repo.commit(
        &worktree,
        "operator-danger.rs",
        "dangerous operator path\n",
        "test: touch operator danger path",
    );
    arc_output(&repo, &worktree, &["snapshot", "policy-union"]);

    let verification = arc_output(
        &repo,
        &worktree,
        &["verify", "policy-union", "--gate", "operator"],
    );
    assert!(verification
        .contains("gate: operator (declared by <git-common-dir>/arc/operator-policy.toml)"));
    let markdown = arc_output(&repo, &worktree, &["show", "policy-union"]);
    assert!(markdown.contains("## Policy declarations"));
    assert!(markdown.contains("danger.paths[\"operator-danger.rs\"]"));
    assert!(markdown.contains("<git-common-dir>/arc/operator-policy.toml"));

    let status = arc_output(&repo, &worktree, &["status", "policy-union"]);
    let status: Value = serde_json::from_str(&status).unwrap();
    assert_eq!(status["schema"], "arc-status/27");
    assert_eq!(status["danger"]["dangerous"], true);
    let gates = status["gates"].as_array().unwrap();
    for name in ["project", "operator", "shared"] {
        assert!(gates.iter().any(|gate| gate["name"] == name));
    }
    let shared = gates.iter().find(|gate| gate["name"] == "shared").unwrap();
    let declared_by = shared["declared_by"].as_array().unwrap();
    assert!(declared_by.contains(&Value::String(".arc/gates.toml".into())));
    assert!(declared_by.contains(&Value::String(
        "<git-common-dir>/arc/operator-policy.toml".into()
    )));
    let danger_sources = status["policy_sources"]["danger.paths[\"operator-danger.rs\"]"]
        .as_array()
        .unwrap();
    assert!(danger_sources.contains(&Value::String(
        "<git-common-dir>/arc/operator-policy.toml".into()
    )));
    let enabled_sources = status["policy_sources"]["policy.forbid_self_approval=true"]
        .as_array()
        .unwrap();
    assert_eq!(
        enabled_sources,
        &[Value::String(
            "<git-common-dir>/arc/operator-policy.toml".into()
        )]
    );
    let actor_sources = status["policy_sources"]["policy.require_declared_actor=true"]
        .as_array()
        .unwrap();
    assert_eq!(actor_sources, enabled_sources);
    assert_eq!(git_out(&clone, &["status", "--porcelain"]), "");
    assert_eq!(git_out(&worktree, &["status", "--porcelain"]), "");
}

pub(super) fn conflicting_gate_commands_are_reported_and_refused() {
    let repo = Repo::new();
    let clone = upstream_clone(&repo, "", "[gates.build]\ncommand = \"true\"\n");
    let begin = arc_output(&repo, &clone, &["begin", "policy-conflict"]);
    let change = begin
        .lines()
        .find_map(|line| line.strip_prefix("change: "))
        .unwrap()
        .to_string();
    write_operator_policy(&repo, &clone, "[gates.build]\ncommand = \"false\"\n");

    let doctor = repo
        .arc(&clone)
        .args(["doctor", "--json"])
        .output()
        .unwrap();
    assert_eq!(doctor.status.code(), Some(1));
    let doctor: Value = serde_json::from_slice(&doctor.stdout).unwrap();
    let conflict = doctor["problems"]
        .as_array()
        .unwrap()
        .iter()
        .find(|problem| problem["code"] == "gate-declaration-conflict")
        .unwrap();
    let detail = conflict["detail"].as_str().unwrap();
    assert!(detail.contains(".arc/gates.toml"));
    assert!(detail.contains("<git-common-dir>/arc/operator-policy.toml"));

    repo.arc(&clone)
        .args(["check", &change])
        .assert()
        .failure()
        .stderr(predicates::str::contains(".arc/gates.toml"))
        .stderr(predicates::str::contains(
            "<git-common-dir>/arc/operator-policy.toml",
        ));
    assert_eq!(git_out(&clone, &["status", "--porcelain"]), "");
}

pub(super) fn layered_gates_take_the_stricter_timeout_and_refuse_a_different_environment() {
    let repo = Repo::new();
    let clone = upstream_clone(
        &repo,
        "",
        "[gates.build]\ncommand = \"true\"\ntimeout = \"5m\"\n\n[gates.probed]\ncommand = \"true\"\nenvironment = \"echo project\"\n",
    );
    let begin = arc_output(&repo, &clone, &["begin", "policy-layers"]);
    let change = begin
        .lines()
        .find_map(|line| line.strip_prefix("change: "))
        .unwrap()
        .to_string();
    write_operator_policy(
        &repo,
        &clone,
        "[gates.build]\ncommand = \"true\"\ntimeout = \"1m\"\n\n[gates.probed]\ncommand = \"true\"\nenvironment = \"echo operator\"\n",
    );

    let view = arc_output(&repo, &clone, &["policy", "show"]);
    assert!(
        view.contains("gate build: command = \"true\"; profiles = all; timeout = 60;"),
        "{view}"
    );
    assert!(
        view.contains("environment probe \"echo operator\""),
        "{view}"
    );
    repo.arc(&clone)
        .args(["check", &change])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "environment probe \"echo project\"",
        ));
}

#[test]
fn operator_policy_is_written_owner_only_whatever_the_umask() {
    use std::os::unix::fs::PermissionsExt;
    let repo = Repo::new();
    let source = repo.home.join("operator-policy.toml");
    fs::write(&source, "[gates.build]\ncommand = \"true\"\n").unwrap();
    let path = PathBuf::from(arc_output(&repo, &repo.root, &["policy", "path"]).trim());
    for _ in 0..2 {
        repo.arc_under_umask(&repo.root, "000")
            .args(["policy", "write", "--body-file", source.to_str().unwrap()])
            .assert()
            .success();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    }
}

/// Claim: a declared danger path requires a verdict from somebody other than
/// the author only where `forbid_self_approval` is on; with it off, the
/// author's own approval of a change touching that path satisfies the gate
/// and the change integrates. Rejects a gate that treats danger alone as
/// forbidding self-approval, and one that ignores danger under the policy.
#[test]
fn danger_requires_an_independent_verdict_only_under_forbid_self_approval() {
    for forbid in [false, true] {
        let repo = Repo::new();
        fs::create_dir_all(repo.root.join(".arc")).unwrap();
        fs::write(
            repo.root.join(".arc/policy.toml"),
            format!(
                "[policy]\nforbid_self_approval = {forbid}\n\n[danger]\npaths = [\"danger.txt\"]\n"
            ),
        )
        .unwrap();
        git(&repo.root, &["add", ".arc/policy.toml"]);
        git(&repo.root, &["commit", "-m", "policy"]);
        stdout(repo.arc(&repo.root).args(["begin", "risky"]));
        let worktree = repo.home.join(".worktrees").join("repo-risky");
        repo.commit(&worktree, "danger.txt", "danger\n", "feat: danger");
        stdout(repo.arc(&worktree).args(["snapshot", "risky"]));
        stdout(
            repo.arc(&worktree)
                .args(["review", "risky", "--verdict", "approved"]),
        );

        let status = json_stdout(repo.arc(&repo.root).args(["status", "risky", "--json"]));
        assert_eq!(status["danger"]["dangerous"], true, "{status}");
        assert_eq!(status["has_valid_approval"], !forbid, "{status}");
        let integrated = repo
            .arc(&repo.root)
            .args(["integrate", "risky"])
            .output()
            .unwrap();
        assert_eq!(
            integrated.status.success(),
            !forbid,
            "forbid={forbid}: {integrated:?}"
        );
        if forbid {
            let reason = status["approval_rejection_reason"]
                .as_str()
                .unwrap_or_default();
            assert!(reason.contains("self-approval"), "{status}");
        }
    }
}

#[test]
fn policy_scope_growth_advisory_thresholds_emit_advisory_and_never_block_integration() {
    let repo = Repo::new();

    // Invalid factor (<= 1.0) is refused by `policy write`.
    let bad = repo.home.join("bad-policy.toml");
    fs::write(&bad, "[policy]\nscope_growth_advisory_factor = 1.0\n").unwrap();
    repo.arc(&repo.root)
        .args(["policy", "write", "--body-file", bad.to_str().unwrap()])
        .assert()
        .failure();

    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/policy.toml"),
        "[policy]\nscope_growth_advisory_factor = 2.0\nscope_growth_advisory_lines = 10\nscope_new_files_advisory = 2\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/policy.toml"]);
    git(
        &repo.root,
        &["commit", "-m", "test: add advisory scope policy"],
    );

    let shown = arc_output(&repo, &repo.root, &["policy", "show"]);
    assert!(
        shown.contains("policy.scope_growth_advisory_factor = 2 (declared by .arc/policy.toml)"),
        "{shown}"
    );
    assert!(
        shown.contains("policy.scope_growth_advisory_lines = 10 (declared by .arc/policy.toml)"),
        "{shown}"
    );
    assert!(
        shown.contains("policy.scope_new_files_advisory = 2 (declared by .arc/policy.toml)"),
        "{shown}"
    );

    let begin = arc_output(&repo, &repo.root, &["begin", "advisory-growth"]);
    let change_id = begin
        .lines()
        .find_map(|line| line.strip_prefix("change: "))
        .unwrap()
        .to_string();
    let worktree = PathBuf::from(
        begin
            .lines()
            .find_map(|line| line.strip_prefix("worktree: "))
            .unwrap(),
    );

    // ps-01: 5 lines.
    repo.commit(&worktree, "a.rs", "1\n2\n3\n4\n5\n", "feat: 5 lines");
    arc_output(&repo, &worktree, &["snapshot", "advisory-growth"]);
    repo.arc(&worktree)
        .env("ARC_ACTOR", "reviewer")
        .args([
            "review",
            "advisory-growth",
            "--verdict",
            "changes-requested",
            "--cause",
            "executor",
        ])
        .assert()
        .success();

    // ps-02: +6 lines (total 11 = 2.2x), +1 new file -> below 10-line floor and 2-new-file threshold.
    repo.commit(&worktree, "b.rs", "1\n2\n3\n4\n5\n6\n", "feat: small fix");
    arc_output(&repo, &worktree, &["snapshot", "advisory-growth"]);
    let status2 = json_stdout(repo.arc(&worktree).args(["status", "advisory-growth"]));
    let has_growth2 = status2["advisories"]
        .as_array()
        .is_some_and(|list| list.iter().any(|item| item["code"] == "scope-growth"));
    assert!(
        !has_growth2,
        "line floor must suppress small-fix noise: {status2}"
    );
    assert!(status2["scope_drift"]["scope_expanded"].is_null());

    // ps-03: +10 more lines (total 21 = 4.2x, +16 added) and 2 new files -> trips both thresholds.
    repo.commit(
        &worktree,
        "c.rs",
        "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n",
        "feat: larger expansion",
    );
    arc_output(&repo, &worktree, &["snapshot", "advisory-growth"]);
    let status3 = json_stdout(repo.arc(&worktree).args(["status", "advisory-growth"]));
    let has_growth3 = status3["advisories"]
        .as_array()
        .is_some_and(|list| list.iter().any(|item| item["code"] == "scope-growth"));
    assert!(has_growth3, "expected scope-growth advisory: {status3}");
    assert_eq!(status3["scope_drift"]["scope_expanded"], true);

    let catchup = json_stdout(repo.arc(&repo.root).args(["catchup", "--json"]));
    assert!(
        catchup["ledger"]["needs-review"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["change_id"] == change_id && row["scope_expanded"] == true),
        "{catchup}"
    );

    // Purely advisory: approval still allows check and integrate to succeed.
    repo.arc(&worktree)
        .env("ARC_ACTOR", "reviewer")
        .args(["review", "advisory-growth", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&worktree)
        .args(["check", "advisory-growth"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["integrate", "advisory-growth"])
        .assert()
        .success();
}

#[test]
fn review_final_round_max_lines_layers_minimum_and_rejects_zero() {
    let repo = Repo::new();

    // Zero is rejected (NonZeroU64).
    let bad = repo.home.join("bad-max-lines.toml");
    fs::write(&bad, "[review]\nfinal_round_max_lines = 0\n").unwrap();
    repo.arc(&repo.root)
        .args(["policy", "write", "--body-file", bad.to_str().unwrap()])
        .assert()
        .failure();

    // Project sets 100, operator sets 35 -> minimum 35 wins and overridden 100 is declared.
    let clone = upstream_clone(
        &repo,
        "[review]\nrounds = 1\nfinal_round_max_lines = 100\n",
        "",
    );
    write_operator_policy(&repo, &clone, "[review]\nfinal_round_max_lines = 35\n");
    let shown = arc_output(&repo, &clone, &["policy", "show"]);
    assert!(
        shown.contains("review.rounds = 1 (declared by .arc/policy.toml)"),
        "{shown}"
    );
    assert!(
        shown.contains(
            "review.final_round_max_lines = 35 (declared by <git-common-dir>/arc/operator-policy.toml)"
        ),
        "{shown}"
    );
    assert!(
        shown
            .contains("declaration review.final_round_max_lines=100: declared by .arc/policy.toml"),
        "{shown}"
    );

    // Operator raises to 200 -> stricter project minimum 100 wins.
    write_operator_policy(&repo, &clone, "[review]\nfinal_round_max_lines = 200\n");
    let shown2 = arc_output(&repo, &clone, &["policy", "show"]);
    assert!(
        shown2.contains("review.final_round_max_lines = 100 (declared by .arc/policy.toml)"),
        "{shown2}"
    );
    assert!(
        shown2.contains(
            "declaration review.final_round_max_lines=200: declared by <git-common-dir>/arc/operator-policy.toml"
        ),
        "{shown2}"
    );
}
