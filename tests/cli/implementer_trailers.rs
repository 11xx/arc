use super::common::*;

const SOL: &str = "codex:gpt-6.1-sol#medium";
const SONNET: &str = "claude:claude-sonnet-5-5#high";

fn repo_with_policy(policy: &str) -> Repo {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(repo.root.join(".arc/policy.toml"), policy).unwrap();
    git(&repo.root, &["add", ".arc/policy.toml"]);
    git(&repo.root, &["commit", "-m", "policy"]);
    repo
}

fn repo_forbidding_self_approval() -> Repo {
    repo_with_policy("[policy]\nforbid_self_approval = true\n")
}

/// A change whose commits carry the given `Implemented-by` values, one list
/// per commit, snapshotted by the invoking lead.
fn trailed_change(repo: &Repo, slug: &str, commits: &[&[&str]]) -> String {
    let change_id = opened_change_id(&stdout(repo.arc(&repo.root).args(["begin", slug])));
    let worktree = repo.home.join(".worktrees").join(format!("repo-{slug}"));
    for (index, trailers) in commits.iter().enumerate() {
        let mut message = format!("feat: {slug} step {index}");
        if !trailers.is_empty() {
            message.push('\n');
            for value in *trailers {
                message.push_str(&format!("\nImplemented-by: {value}"));
            }
        }
        repo.commit(
            &worktree,
            &format!("{slug}-{index}.txt"),
            "work\n",
            &message,
        );
    }
    stdout(
        repo.arc(&worktree)
            .env("ARC_HARNESS", "codex")
            .env("ARC_MODEL", "gpt-6.1-sol#medium")
            .args(["snapshot", slug]),
    );
    change_id
}

fn integrate_with_debt(repo: &Repo, slug: &str) {
    repo.arc(&repo.root)
        .args(["integrate", slug, "--debt", "nobody looked"])
        .assert()
        .success();
}

fn debt_of(repo: &Repo, slug: &str) -> serde_json::Value {
    json_stdout(repo.arc(&repo.root).args(["status", slug, "--json"]))["debt"].clone()
}

#[test]
fn production_names_the_trailer_implementers_beside_the_recorder() {
    let repo = repo_forbidding_self_approval();
    let change = trailed_change(&repo, "lead", &[&[SOL], &[SOL, SONNET]]);
    integrate_with_debt(&repo, "lead");

    let debt = debt_of(&repo, "lead");
    let production = &debt["production"];
    assert_eq!(production["implementer"]["actor"], "tester", "{debt}");
    assert_eq!(
        production["trailer_implementers"],
        serde_json::json!([SOL, SONNET]),
        "{debt}"
    );
    let note = format!("Implemented-by trailers: {SOL}, {SONNET}");
    let catchup = stdout(repo.arc(&repo.root).args(["catchup"]));
    assert!(catchup.contains(&note), "{catchup}");
    let catchup_json = json_stdout(repo.arc(&repo.root).args(["catchup", "--json"]));
    assert_eq!(
        catchup_json["ledger"]["debt-owed"][0]["debt_production"]["trailer_implementers"],
        serde_json::json!([SOL, SONNET]),
        "{catchup_json}"
    );
    let explain = stdout(repo.arc(&repo.root).args(["explain", &change]));
    assert!(explain.contains(&note), "{explain}");
    let show = stdout(repo.arc(&repo.root).args(["show", "lead"]));
    assert!(show.contains(&note), "{show}");
    let backlog = stdout(repo.arc(&repo.root).args(["workspace", "backlog"]));
    assert!(backlog.contains(&note), "{backlog}");
}

#[test]
fn a_range_without_implemented_by_lines_records_an_empty_list() {
    let repo = repo_forbidding_self_approval();
    let change = trailed_change(&repo, "bare", &[&[]]);
    integrate_with_debt(&repo, "bare");

    let debt = debt_of(&repo, "bare");
    assert_eq!(
        debt["production"]["trailer_implementers"],
        serde_json::json!([]),
        "{debt}"
    );
    for text in [
        stdout(repo.arc(&repo.root).args(["show", "bare"])),
        stdout(repo.arc(&repo.root).args(["catchup"])),
        stdout(repo.arc(&repo.root).args(["explain", &change])),
    ] {
        assert!(text.contains("no Implemented-by trailers"), "{text}");
    }
}

#[test]
fn trailers_naming_only_the_recorder_are_not_repeated() {
    let repo = repo_forbidding_self_approval();
    stdout(repo.arc(&repo.root).args(["begin", "own"]));
    let worktree = repo.home.join(".worktrees").join("repo-own");
    repo.commit(
        &worktree,
        "own.txt",
        "work\n",
        &format!("feat: own\n\nImplemented-by: {SOL}"),
    );
    stdout(
        repo.arc(&worktree)
            .args(["--harness", "codex", "--model", "gpt-6.1-sol#medium"])
            .args(["snapshot", "own"]),
    );
    integrate_with_debt(&repo, "own");

    let debt = debt_of(&repo, "own");
    assert_eq!(
        debt["production"]["trailer_implementers"],
        serde_json::json!([SOL]),
        "{debt}"
    );
    let show = stdout(repo.arc(&repo.root).args(["show", "own"]));
    assert!(!show.contains("Implemented-by trailers"), "{show}");
}

#[test]
fn a_production_record_without_the_list_reads_as_before() {
    let repo = repo_forbidding_self_approval();
    let change = trailed_change(&repo, "older", &[&[SOL]]);
    integrate_with_debt(&repo, "older");
    rewrite_event(&repo, &change, "debt-declared", |event| {
        event["production"]
            .as_object_mut()
            .unwrap()
            .remove("trailer_implementers");
    });

    let debt = debt_of(&repo, "older");
    assert!(
        debt["production"].get("trailer_implementers").is_none(),
        "{debt}"
    );
    for text in [
        stdout(repo.arc(&repo.root).args(["show", "older"])),
        stdout(repo.arc(&repo.root).args(["catchup"])),
        stdout(repo.arc(&repo.root).args(["explain", &change])),
    ] {
        assert!(text.contains("implemented by"), "{text}");
        assert!(!text.contains("Implemented-by"), "{text}");
    }
}

fn audit_as(repo: &Repo, slug: &str, model: &str, verdict: &str) -> assert_cmd::assert::Assert {
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Auditor")
        .args(["--model", model, "audit", slug, "--verdict", verdict])
        .assert()
}

#[test]
fn an_audit_by_the_implementers_model_at_another_effort_warns() {
    let repo = repo_with_policy("[policy]\nforbid_self_approval = false\n");
    trailed_change(&repo, "warned", &[&[SOL]]);
    integrate_with_debt(&repo, "warned");

    audit_as(&repo, "warned", "gpt-6.1-sol#xhigh", "approved")
        .success()
        .stderr(predicates::str::contains("ledger"))
        .stderr(predicates::str::contains("gpt-6.1-sol"));
    let debt = debt_of(&repo, "warned");
    assert_eq!(debt["standing"], "owed", "{debt}");
    assert!(debt["discharged_by"].is_null(), "{debt}");
    assert!(
        stdout(repo.arc(&repo.root).args(["query", "--debt"])).contains("warned"),
        "same-model audit removed the change from the debt queue"
    );

    audit_as(&repo, "warned", "fixture-opus#medium", "approved").success();
    assert_eq!(debt_of(&repo, "warned")["standing"], "discharged");
}

#[test]
fn a_same_model_read_never_discharges_debt_regardless_of_policy_effort_or_verdict() {
    for policy in ["", "[policy]\nforbid_self_approval = false\n"] {
        for model in ["gpt-6.1-sol#low", "gpt-6.1-sol#xhigh"] {
            for verdict in ["approved", "changes-requested"] {
                let repo = repo_with_policy(policy);
                trailed_change(&repo, "read", &[&[SONNET, SOL]]);
                integrate_with_debt(&repo, "read");
                audit_as(&repo, "read", model, verdict).success();
                let debt = debt_of(&repo, "read");
                assert_eq!(
                    debt["standing"], "owed",
                    "{policy:?} {model} {verdict}: {debt}"
                );
                assert!(debt["discharged_by"].is_null(), "{debt}");
            }
        }
    }
}

/// Claim: a reader under the implementer's model is a self-review under any
/// actor name, on a production record written before it kept
/// `trailer_implementers` too. Rejects a distinct actor label alone making a
/// same-model approval independent and discharging the debt.
#[test]
fn a_same_model_reader_under_another_actor_leaves_a_legacy_debt_owed() {
    let repo = repo_with_policy("[policy]\nforbid_self_approval = false\n");
    let change = trailed_change(&repo, "legacy", &[&[SOL]]);
    integrate_with_debt(&repo, "legacy");
    rewrite_event(&repo, &change, "debt-declared", |event| {
        event["production"]
            .as_object_mut()
            .unwrap()
            .remove("trailer_implementers");
    });
    audit_as(&repo, "legacy", "gpt-6.1-sol#xhigh", "approved").success();
    assert_eq!(debt_of(&repo, "legacy")["standing"], "owed");
    audit_as(&repo, "legacy", "fixture-opus#medium", "approved").success();
    assert_eq!(debt_of(&repo, "legacy")["standing"], "discharged");
}

#[test]
fn a_same_model_verdict_may_authorize_integration_but_leaves_review_debt_owed() {
    let repo = repo_with_policy("[policy]\nforbid_self_approval = false\n");
    trailed_change(&repo, "verdict", &[&[SOL]]);
    repo.arc(&repo.root)
        .args([
            "debt",
            "verdict",
            "--kind",
            "independent-review",
            "--reason",
            "independent read owed",
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Reviewer")
        .args([
            "--model",
            "gpt-6.1-sol#xhigh",
            "review",
            "verdict",
            "--verdict",
            "approved",
        ])
        .assert()
        .success()
        .stderr(predicates::str::contains("ledger"));
    let status = json_stdout(repo.arc(&repo.root).args(["status", "verdict", "--json"]));
    assert_eq!(status["has_valid_approval"], true, "{status}");
    assert_ne!(status["approval_waived_by_debt"], true, "{status}");
    repo.arc(&repo.root)
        .args(["integrate", "verdict"])
        .assert()
        .success();
    let debt = debt_of(&repo, "verdict");
    assert_eq!(debt["standing"], "owed", "{debt}");
    assert!(debt["discharged_by"].is_null(), "{debt}");
}

#[test]
fn an_audit_by_another_model_does_not_warn() {
    let repo = repo_with_policy("[policy]\nforbid_self_approval = false\n");
    trailed_change(&repo, "other", &[&[SOL]]);
    integrate_with_debt(&repo, "other");

    audit_as(&repo, "other", "fixture-opus#medium", "approved")
        .success()
        .stderr(predicates::str::contains("ledger").not());
}

#[test]
fn an_audit_by_the_implementers_model_is_refused_under_the_refusing_policy() {
    let repo = repo_forbidding_self_approval();
    trailed_change(&repo, "refused", &[&[SOL]]);
    integrate_with_debt(&repo, "refused");

    audit_as(&repo, "refused", "gpt-6.1-sol#xhigh", "approved")
        .failure()
        .stderr(predicates::str::contains("ledger"))
        .stderr(predicates::str::contains("--model '<model>'"));
    assert_eq!(
        debt_of(&repo, "refused")["discharged_by"],
        serde_json::Value::Null
    );

    // Raising problems needs no independence.
    audit_as(&repo, "refused", "gpt-6.1-sol#xhigh", "changes-requested").success();
    audit_as(&repo, "refused", "fixture-opus#medium", "approved").success();
}

#[test]
fn a_review_by_the_implementers_model_warns_and_cannot_gate_under_the_policy() {
    let repo = repo_forbidding_self_approval();
    trailed_change(&repo, "reviewed", &[&[SOL]]);
    let output = repo
        .arc(&repo.root)
        .env("ARC_ACTOR", "Reviewer")
        .args(["--model", "gpt-6.1-sol#xhigh"])
        .args(["review", "reviewed", "--verdict", "approved"])
        .assert()
        .success()
        .stderr(predicates::str::contains("ledger"))
        .get_output()
        .clone();
    let out = String::from_utf8_lossy(&output.stdout);
    assert!(out.contains("does not gate"), "{out}");
    repo.arc(&repo.root)
        .args(["integrate", "reviewed"])
        .assert()
        .failure();

    // Another model gates.
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Other")
        .args(["--model", "fixture-opus#medium"])
        .args(["review", "reviewed", "--verdict", "approved"])
        .assert()
        .success()
        .stderr(predicates::str::contains("ledger").not());
    repo.arc(&repo.root)
        .args(["integrate", "reviewed"])
        .assert()
        .success();
}

#[test]
fn a_review_by_the_implementers_model_warns_where_policy_permits_it() {
    let repo = repo_with_policy("[policy]\nforbid_self_approval = false\n");
    trailed_change(&repo, "lenient", &[&[SOL]]);
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Reviewer")
        .args(["--model", "gpt-6.1-sol#xhigh"])
        .args(["review", "lenient", "--verdict", "approved"])
        .assert()
        .success()
        .stderr(predicates::str::contains("ledger"));
    repo.arc(&repo.root)
        .args(["integrate", "lenient"])
        .assert()
        .success();
}

#[test]
fn a_distinct_model_can_discharge_debt_for_multiple_implementers() {
    let repo = repo_forbidding_self_approval();
    trailed_change(&repo, "kinds", &[&[SOL], &[SONNET]]);
    integrate_with_debt(&repo, "kinds");
    audit_as(&repo, "kinds", "fixture-opus#medium", "approved").success();
    let status = json_stdout(repo.arc(&repo.root).args(["status", "kinds", "--json"]));
    assert_eq!(status["debt_outstanding"], false, "{status}");
}
