//! Assessed policy without a dated ladder keeps agent reads as findings.

use super::common::*;
use super::ineligible_review::{debt_of, snapshotted};

const ASSESSED: &str = "[policy]\nforbid_self_approval = true\nreview_clearance = \"assessed\"\n";

pub(super) fn repo_with_policy(policy: &str) -> Repo {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(repo.root.join(".arc/policy.toml"), policy).unwrap();
    git(&repo.root, &["add", ".arc/policy.toml"]);
    git(&repo.root, &["commit", "-m", "policy"]);
    repo
}

pub(super) fn assessed_repo() -> Repo {
    repo_with_policy(ASSESSED)
}

/// A change that integrated without a review, owing one.
fn owed(repo: &Repo, slug: &str) {
    snapshotted(repo, slug);
    repo.arc(&repo.root)
        .args(["integrate", slug, "--debt", "nobody read it"])
        .assert()
        .success();
}

fn audit(repo: &Repo, slug: &str, actor: &str, model: Option<&str>) -> String {
    let mut command = repo.arc(&repo.root);
    command.env("ARC_ACTOR", actor);
    if let Some(model) = model {
        command.args(["--model", model]);
    }
    command.args(["audit", slug, "--verdict", "approved"]);
    stdout(&mut command)
}

fn assert_findings_read(repo: &Repo, slug: &str, output: &str, reason: &str) {
    assert!(output.contains("still owes"), "{output}");
    assert!(output.contains("findings read"), "{output}");
    assert!(output.contains("target review ladder"), "{output}");
    let debt = debt_of(repo, slug);
    assert!(debt["discharged_by"].is_null(), "{debt}");
    let read = &debt["findings_reads"][0];
    assert_eq!(read["kind"], "findings", "{debt}");
    assert_eq!(read["reason"], reason, "{debt}");
    assert_eq!(
        read["remedy"], "a person's review or a clearing read under a target review ladder",
        "{debt}"
    );
    let status = json_stdout(repo.arc(&repo.root).args(["status", slug, "--json"]));
    assert_eq!(status["debt_outstanding"], true, "{status}");
    let show = json_stdout(repo.arc(&repo.root).args(["show", slug, "--json"]));
    assert_eq!(
        show["debt"]["findings_reads"][0]["kind"], "findings",
        "{show}"
    );
    let text = stdout(repo.arc(&repo.root).args(["show", slug]));
    assert!(text.contains("findings read"), "{text}");
    assert!(text.contains(reason), "{text}");
}

#[test]
fn an_agent_audit_without_a_ladder_is_a_findings_read() {
    let repo = assessed_repo();
    owed(&repo, "bare");
    let output = audit(&repo, "bare", "Auditor", Some("fixture-other#high"));
    assert_findings_read(&repo, "bare", &output, "no-ladder");

    let legacy = repo_with_policy("[policy]\nforbid_self_approval = true\n");
    owed(&legacy, "bare");
    let output = audit(&legacy, "bare", "Auditor", Some("fixture-other#high"));
    assert!(output.contains("debt discharged"), "{output}");
}

#[test]
fn an_agent_without_a_model_or_effort_is_a_findings_read() {
    let repo = assessed_repo();
    owed(&repo, "nomodel");
    let output = audit(&repo, "nomodel", "Auditor", None);
    assert_findings_read(&repo, "nomodel", &output, "model-unrecorded");

    owed(&repo, "noeffort");
    let output = audit(&repo, "noeffort", "Auditor", Some("fixture-other"));
    assert_findings_read(&repo, "noeffort", &output, "effort-unrecorded");
}

#[test]
fn a_person_audit_is_judged_by_authorship_alone() {
    let repo = assessed_repo();
    owed(&repo, "person");
    let output = audit(&repo, "person", "Pat Reviewer <pat@example.com>", None);
    assert!(output.contains("debt discharged"), "{output}");
}

#[test]
fn an_independent_person_clears_an_ineligible_review_debt() {
    let repo = assessed_repo();
    snapshotted(&repo, "pdebt");
    approve(&repo, "pdebt");
    repo.arc(&repo.root)
        .args([
            "integrate",
            "pdebt",
            "--debt",
            "a findings seat approved it",
        ])
        .assert()
        .success();
    assert_eq!(debt_of(&repo, "pdebt")["missing"], "ineligible-review");
    let output = audit(&repo, "pdebt", "Pat Reviewer <pat@example.com>", None);
    assert!(output.contains("debt discharged"), "{output}");
    assert_eq!(debt_of(&repo, "pdebt")["standing"], "discharged");
}

/// Claim: a comment-only audit by a clearing seat still discharges nothing,
/// and a changes-requested one by the same seat fulfils the review without
/// approving it. Rejects clearance turning a comment into a discharge.
#[test]
fn a_comment_only_audit_by_a_clearing_seat_still_does_not_discharge() {
    let repo = assessed_repo();
    owed(&repo, "comment");
    let record = |verdict: &str| {
        stdout(
            repo.arc(&repo.root)
                .env("ARC_ACTOR", "Pat Reviewer <pat@example.com>")
                .args(["audit", "comment", "--verdict", verdict]),
        )
    };
    let output = record("comment-only");
    assert!(output.contains("comment-only"), "{output}");
    let debt = debt_of(&repo, "comment");
    assert!(debt["discharged_by"].is_null(), "{debt}");
    assert!(debt.get("findings_reads").is_none(), "{debt}");

    let output = record("changes-requested");
    assert!(output.contains("debt discharged"), "{output}");
    let explain = stdout(repo.arc(&repo.root).args(["explain", "comment"]));
    assert!(explain.contains("fulfilled, not approved"), "{explain}");
}

/// Claim: the stricter reading wins: the operator policy alone turns the
/// rule on, and a project file that does not name the key cannot turn it
/// off. Rejects a key honoured only in `.arc/policy.toml`.
#[test]
fn the_operator_policy_alone_turns_the_rule_on() {
    let repo = repo_with_policy("[policy]\nforbid_self_approval = true\n");
    let operator = repo.root.join(".git/arc/operator-policy.toml");
    owed(&repo, "operator");
    fs::write(&operator, "[policy]\nreview_clearance = \"assessed\"\n").unwrap();
    let output = audit(&repo, "operator", "Auditor", Some("fixture-other#high"));
    assert_findings_read(&repo, "operator", &output, "no-ladder");
}

/// Claim: `review_clearance` accepts only `assessed`. Rejects a typo read as
/// the key's absence, which would silently keep the weaker rule.
#[test]
fn an_unknown_clearance_value_is_refused() {
    let repo = repo_with_policy("[policy]\nreview_clearance = \"assesed\"\n");
    repo.arc(&repo.root)
        .args(["begin", "typo"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("review_clearance"));
}

/// The head of `slug`'s change branch.
fn change_head(repo: &Repo, slug: &str) -> String {
    let worktree = repo.home.join(".worktrees").join(format!("repo-{slug}"));
    repo.head(&worktree)
}

fn event_line(output: &str) -> String {
    output
        .lines()
        .find_map(|line| line.strip_prefix("event: "))
        .unwrap_or_else(|| panic!("no event line in {output}"))
        .trim()
        .to_string()
}

fn approve(repo: &Repo, slug: &str) -> String {
    let mut command = repo.arc(&repo.root);
    command
        .env("ARC_ACTOR", "Reviewer")
        .args(["--model", "fixture-other#high"])
        .args(["review", slug, "--verdict", "approved"]);
    event_line(&stdout(&mut command))
}

fn status_of(repo: &Repo, slug: &str) -> serde_json::Value {
    json_stdout(repo.arc(&repo.root).args(["status", slug, "--json"]))
}

/// Claim: under the policy an approval that does not clear satisfies no
/// integration gate, and `--debt` lands it owing an `ineligible-review` debt
/// that names the read. Rejects a findings seat approving a landing that owes
/// nothing.
#[test]
fn a_findings_only_approval_cannot_integrate_without_debt() {
    let repo = assessed_repo();
    snapshotted(&repo, "findings");
    let read = approve(&repo, "findings");
    let status = status_of(&repo, "findings");
    let reason = status["approval_rejection_reason"]
        .as_str()
        .unwrap_or_default();
    assert!(reason.contains("findings read"), "{status}");
    let check = json_stdout_any_status(repo.arc(&repo.root).args(["check", "findings", "--json"]));
    let assessed = &check["verdict_assessments"][0];
    assert_eq!(assessed["kind"], "findings", "{check}");
    assert_eq!(assessed["findings_reason"], "no-ladder", "{check}");
    repo.arc(&repo.root)
        .args(["integrate", "findings"])
        .assert()
        .failure();

    repo.arc(&repo.root)
        .args([
            "integrate",
            "findings",
            "--debt",
            "a findings seat approved it",
        ])
        .assert()
        .success();
    let debt = debt_of(&repo, "findings");
    assert_eq!(debt["missing"], "ineligible-review", "{debt}");
    assert_eq!(debt["ineligible"]["read"], read.as_str(), "{debt}");
    assert_eq!(debt["ineligible"]["findings"], "no-ladder", "{debt}");
    assert_eq!(debt["standing"], "owed", "{debt}");
}

/// Claim: a findings-only approval waived by a landing keeps the same read,
/// reason and qualifiers as `integrate --debt`. Rejects a
/// completion that keeps the debt kind but drops the read that caused it.
#[test]
fn a_landing_keeps_the_same_ineligible_read_as_integrate_debt() {
    let mut debts = Vec::new();
    for (args, command) in [
        (vec!["integrate"], "integrate"),
        (vec!["integrate", "--together"], "integrate --together"),
    ] {
        let repo = assessed_repo();
        repo.redeclare_gates("[gates.smoke]\ncommand = \"true\"\n");
        snapshotted(&repo, "findings");
        let read = approve(&repo, "findings");
        repo.arc(&repo.root)
            .args(["verify", "findings", "--all"])
            .assert()
            .success();
        repo.arc(&repo.root)
            .args(args)
            .args(["findings", "--debt", "findings read needs clearance"])
            .assert()
            .success();
        let debt = debt_of(&repo, "findings");
        assert_eq!(debt["missing"], "ineligible-review", "{command}: {debt}");
        assert_eq!(debt["ineligible"]["read"], read, "{command}: {debt}");
        let mut ineligible = debt["ineligible"].clone();
        ineligible.as_object_mut().unwrap().remove("read");
        debts.push(ineligible);
    }
    assert_eq!(debts[0], debts[1]);
    assert_eq!(debts[1]["findings"], "no-ladder");
    assert_eq!(debts[1]["qualifiers"], serde_json::json!([]));
}

/// Claim: an external verdict lacks a local judgment, so under the policy it
/// is a findings read: it lands only with `--debt`, which names it. Rejects
/// an external approval supplying a clearance-free, debt-free landing.
#[test]
fn an_external_approval_cannot_integrate_without_debt() {
    // Without `forbid_self_approval`, an external approval alone gates this
    // surface; only the clearance policy can refuse it.
    let repo = repo_with_policy("[policy]\nreview_clearance = \"assessed\"\n");
    snapshotted(&repo, "external");
    let head = change_head(&repo, "external");
    let read = event_line(&stdout(repo.arc(&repo.root).args([
        "rounds",
        "external",
        "verdict",
        "external",
        "--verdict",
        "approved",
        "--decided-by",
        "Upstream Maintainer",
        "--reference",
        "https://example.invalid/pr/1",
        "--revision",
        &head,
    ])));
    let status = status_of(&repo, "external");
    assert_eq!(status["has_valid_approval"], false, "{status}");
    repo.arc(&repo.root)
        .args(["integrate", "external"])
        .assert()
        .failure();

    repo.arc(&repo.root)
        .args(["integrate", "external", "--debt", "decided upstream"])
        .assert()
        .success();
    let debt = debt_of(&repo, "external");
    assert_eq!(debt["missing"], "ineligible-review", "{debt}");
    assert_eq!(debt["ineligible"]["read"], read.as_str(), "{debt}");
}

/// Claim: a waiver never lifts a refusal under the policy. Rejects `--debt`
/// landing a change whose current verdict requests changes.
#[test]
fn a_debt_never_lands_over_a_refusal() {
    let repo = assessed_repo();
    snapshotted(&repo, "refused");
    approve(&repo, "refused");
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Pat Reviewer <pat@example.com>")
        .args(["review", "refused", "--verdict", "changes-requested"])
        .args(["--cause", "executor"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["integrate", "refused", "--debt", "owed anyway"])
        .assert()
        .failure();
    assert_eq!(status_of(&repo, "refused")["state"], "open");
}

/// Claim: `arc doctor` lists, as advice, each debt the policy leaves owed
/// that would be discharged without it, naming the read. Rejects a policy
/// switch that silently reopens debt nobody is told about.
#[test]
fn doctor_lists_the_debts_the_policy_leaves_owed() {
    let repo = assessed_repo();
    owed(&repo, "reopened");
    let output = audit(&repo, "reopened", "Auditor", Some("fixture-other#high"));
    let read = event_line(&output);
    let doctor = json_stdout_any_status(repo.arc(&repo.root).args(["doctor", "--json"]));
    let advice = doctor["advice"].as_array().unwrap();
    let entry = advice
        .iter()
        .find(|finding| finding["code"] == "clearance-keeps-debt-owed")
        .unwrap_or_else(|| panic!("no clearance advice in {doctor}"));
    let detail = entry["detail"].as_str().unwrap();
    assert!(detail.contains("reopened"), "{detail}");
    assert!(detail.contains(&read), "{detail}");
    assert!(
        !doctor["problems"]
            .as_array()
            .unwrap()
            .iter()
            .any(|finding| finding["code"] == "clearance-keeps-debt-owed"),
        "advice, never a problem: {doctor}"
    );

    owed(&repo, "cleared");
    audit(&repo, "cleared", "Pat Reviewer <pat@example.com>", None);
    let doctor = json_stdout_any_status(repo.arc(&repo.root).args(["doctor", "--json"]));
    let named: Vec<_> = doctor["advice"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|finding| finding["code"] == "clearance-keeps-debt-owed")
        .filter(|finding| finding["detail"].as_str().unwrap().contains("cleared-"))
        .collect();
    assert!(named.is_empty(), "a cleared debt is not reopened: {doctor}");
}

/// Claim: integration approval and derived debt use destination and operator
/// clearance alone. Rejects an unmerged invoking checkout imposing assessed
/// clearance on the same approval when the destination omits it.
#[test]
fn integration_clearance_is_independent_of_the_invoking_checkout() {
    let repo = repo_with_policy("[policy]\nforbid_self_approval = true\n");
    snapshotted(&repo, "destination");
    approve(&repo, "destination");
    let caller = repo.home.join("assessed-caller");
    git(
        &repo.root,
        &["worktree", "add", "-b", "caller", caller.to_str().unwrap()],
    );
    repo.commit(&caller, ".arc/policy.toml", ASSESSED, "assessed caller");

    let plan = |cwd: &Path, debt: bool| {
        let mut command = repo.arc(cwd);
        command.args(["integrate", "destination", "--dry-run", "--json"]);
        if debt {
            command.args(["--debt", "independent review remains owed"]);
        }
        json_stdout(&mut command)
    };
    assert_eq!(plan(&repo.root, false), plan(&caller, false));
    let ordinary = plan(&repo.root, true);
    assert_eq!(ordinary["debt"]["kind"], "independent-review", "{ordinary}");
    assert_eq!(ordinary, plan(&caller, true));
    repo.arc(&caller)
        .args(["integrate", "destination"])
        .assert()
        .success();
    assert!(debt_of(&repo, "destination").is_null());
}
