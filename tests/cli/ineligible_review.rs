use super::common::*;

const SAME_FAMILY_REVIEWER: &str = "fixture-opus#medium";

pub(super) fn repo_forbidding_self_approval() -> Repo {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/policy.toml"),
        "[policy]\nforbid_self_approval = true\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/policy.toml"]);
    git(&repo.root, &["commit", "-m", "policy"]);
    repo
}

/// A snapshotted change at its own file, so two changes never collide.
pub(super) fn snapshotted(repo: &Repo, slug: &str) {
    stdout(repo.arc(&repo.root).args(["begin", slug]));
    let worktree = repo.home.join(".worktrees").join(format!("repo-{slug}"));
    repo.commit(
        &worktree,
        &format!("{slug}.txt"),
        "work\n",
        &format!("feat: {slug}"),
    );
    stdout(repo.arc(&worktree).args(["snapshot", slug]));
}

fn event_of(output: &str) -> String {
    output
        .lines()
        .find_map(|line| line.strip_prefix("event: "))
        .unwrap_or_else(|| panic!("no event line in {output}"))
        .trim()
        .to_string()
}

/// One approving read of the change by a named reviewer at a model string.
pub(super) fn read_by(repo: &Repo, slug: &str, reviewer: &str, model: &str) -> String {
    event_of(&stdout(
        repo.arc(&repo.root).env("ARC_ACTOR", reviewer).args([
            "--model",
            model,
            "review",
            slug,
            "--verdict",
            "approved",
        ]),
    ))
}

/// A change read once, by a reviewer routing would not count independent.
pub(super) fn read_change(repo: &Repo, slug: &str) -> String {
    snapshotted(repo, slug);
    read_by(repo, slug, "Reviewer", SAME_FAMILY_REVIEWER)
}

fn integrate_ineligible(repo: &Repo, slug: &str, extra: &[&str]) -> assert_cmd::assert::Assert {
    repo.arc(&repo.root)
        .args([
            "integrate",
            slug,
            "--debt",
            "same-family read only",
            "--kind",
            "ineligible-review",
        ])
        .args(extra)
        .assert()
}

pub(super) fn debt_of(repo: &Repo, slug: &str) -> serde_json::Value {
    json_stdout(repo.arc(&repo.root).args(["status", slug, "--json"]))["debt"].clone()
}

#[test]
fn a_declared_integration_records_the_read_and_its_qualifiers() {
    let repo = repo_forbidding_self_approval();
    let read = read_change(&repo, "declared");
    integrate_ineligible(
        &repo,
        "declared",
        &[
            "--qualifier",
            "same-family",
            "--qualifier",
            "below-floor",
            "--qualifier",
            "same-family",
        ],
    )
    .success();

    let debt = debt_of(&repo, "declared");
    assert_eq!(debt["missing"], "ineligible-review", "{debt}");
    let record = &debt["ineligible"];
    assert_eq!(record["read"], read.as_str(), "{debt}");
    // Closed-set order, deduplicated, whatever order the flags came in.
    assert_eq!(
        record["qualifiers"],
        serde_json::json!(["same-family", "below-floor"]),
        "{debt}"
    );
    assert_eq!(record["reviewer"], "Reviewer", "{debt}");
    assert_eq!(record["reviewer_model"], SAME_FAMILY_REVIEWER, "{debt}");
    let status = json_stdout(repo.arc(&repo.root).args(["status", "declared", "--json"]));
    assert_eq!(status["debt_outstanding"], true, "{status}");
}

#[test]
fn read_names_another_verdict_of_the_same_patchset() {
    let repo = repo_forbidding_self_approval();
    let first = read_change(&repo, "named");
    let second = read_by(&repo, "named", "Second", "fixture-haiku#low");
    assert_ne!(first, second);
    integrate_ineligible(
        &repo,
        "named",
        &["--qualifier", "below-floor", "--read", &first],
    )
    .success();
    assert_eq!(
        debt_of(&repo, "named")["ineligible"]["read"],
        first.as_str()
    );

    let repo = repo_forbidding_self_approval();
    read_change(&repo, "stranger");
    integrate_ineligible(
        &repo,
        "stranger",
        &["--qualifier", "below-floor", "--read", "01NOSUCHEVENT"],
    )
    .failure()
    .stderr(predicates::str::contains("01NOSUCHEVENT"));
}

#[test]
fn it_refuses_without_a_verdict_to_name() {
    let repo = repo_forbidding_self_approval();
    snapshotted(&repo, "unread");
    integrate_ineligible(&repo, "unread", &["--qualifier", "same-model"])
        .failure()
        .stderr(predicates::str::contains("no verdict"));
    assert!(debt_of(&repo, "unread").is_null());
}

#[test]
fn it_refuses_an_unknown_qualifier() {
    let repo = repo_forbidding_self_approval();
    read_change(&repo, "unknown");
    integrate_ineligible(&repo, "unknown", &["--qualifier", "smaller-brain"]).failure();
    assert!(debt_of(&repo, "unknown").is_null());
}

#[test]
fn it_requires_a_qualifier() {
    let repo = repo_forbidding_self_approval();
    read_change(&repo, "shape");
    integrate_ineligible(&repo, "shape", &[])
        .failure()
        .stderr(predicates::str::contains("--qualifier"));
    assert!(debt_of(&repo, "shape").is_null());
}

#[test]
fn read_flags_are_refused_on_any_other_kind() {
    let repo = repo_forbidding_self_approval();
    read_change(&repo, "other");
    repo.arc(&repo.root)
        .args([
            "integrate",
            "other",
            "--debt",
            "x",
            "--kind",
            "independent-review",
            "--qualifier",
            "same-model",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("ineligible-review"));
}

fn owed_change(repo: &Repo, slug: &str) {
    read_change(repo, slug);
    integrate_ineligible(repo, slug, &["--qualifier", "same-family"]).success();
}

#[test]
fn authors_cannot_audit_their_own_work() {
    let repo = repo_forbidding_self_approval();
    owed_change(&repo, "self");
    // `tester` snapshotted the work: the existing independence rule still binds.
    repo.arc(&repo.root)
        .args(["audit", "self", "--verdict", "approved"])
        .assert()
        .failure();
}

#[test]
fn other_kinds_discharge_exactly_as_before() {
    let repo = repo_forbidding_self_approval();
    read_change(&repo, "plain");
    repo.arc(&repo.root)
        .args(["integrate", "plain", "--debt", "owed"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Auditor")
        .args(["audit", "plain", "--verdict", "approved"])
        .assert()
        .success();
    let status = json_stdout(repo.arc(&repo.root).args(["status", "plain", "--json"]));
    assert_eq!(status["debt_outstanding"], false, "{status}");
    assert!(status["debt"].get("ineligible").is_none(), "{status}");
}

#[test]
fn reads_show_the_qualifiers_and_reviewer() {
    let repo = repo_forbidding_self_approval();
    owed_change(&repo, "shown");

    let catchup = json_stdout(repo.arc(&repo.root).args(["catchup", "--json"]));
    let inbox = &catchup["ledger"];
    let row = &inbox["debt-owed"][0];
    assert_eq!(row["debt_missing"], "ineligible-review", "{inbox}");
    assert_eq!(
        row["debt_ineligible"]["qualifiers"],
        serde_json::json!(["same-family"]),
        "{row}"
    );
    assert_eq!(inbox["debt-owed-by-kind"][0]["kind"], "ineligible-review");

    let line = "ineligible read: same-family; reviewer Reviewer (fixture-opus#medium)";
    let text = stdout(repo.arc(&repo.root).args(["catchup"]));
    assert!(text.contains(line), "catchup: {text}");

    let rows = json_stdout(repo.arc(&repo.root).args(["list", "--debt", "--json"]));
    assert_eq!(rows["schema"], "arc-debt-list/1", "{rows}");
    assert_eq!(
        rows["items"][0]["debt"]["coverage"][0]["model"], SAME_FAMILY_REVIEWER,
        "{rows}"
    );

    let backlog = json_stdout(
        repo.arc(&repo.root)
            .args(["workspace", "backlog", "--json"]),
    );
    let project = backlog["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["anchor"].as_str().unwrap().ends_with("repo"))
        .unwrap_or_else(|| panic!("project missing: {backlog}"));
    let debt = &project["debt_owed"][0];
    assert_eq!(debt["missing"], "ineligible-review", "{debt}");
    let text = stdout(repo.arc(&repo.root).args(["workspace", "backlog"]));
    assert!(text.contains(line), "{text}");

    let explained = json_stdout(repo.arc(&repo.root).args(["explain", "shown", "--json"]));
    let rows = explained["coverage_at_acceptance"]["rows"]
        .as_array()
        .unwrap_or_else(|| panic!("{explained}"));
    let debt = rows.iter().find(|row| row["item"] == "debt").unwrap();
    assert_eq!(
        debt["ineligible"]["qualifiers"],
        serde_json::json!(["same-family"])
    );
    let text = stdout(repo.arc(&repo.root).args(["explain", "shown"]));
    assert!(text.contains(line), "{text}");

    let touching = repo.home.join(".worktrees/repo-touches");
    stdout(repo.arc(&repo.root).args(["begin", "touches"]));
    repo.commit(&touching, "shown.txt", "work\nmore\n", "feat: touches");
    stdout(repo.arc(&touching).args(["snapshot", "touches"]));
    let advisory = stdout_any_status(repo.arc(&touching).args(["check", "touches"]));
    assert!(advisory.contains(line), "{advisory}");
    let show = stdout(repo.arc(&repo.root).args(["show", "shown"]));
    assert!(show.contains("same-family"), "{show}");
}

#[test]
fn within_the_kind_a_below_floor_read_is_worked_first() {
    let repo = repo_forbidding_self_approval();
    // The older debt has the milder qualifier, so age alone would put it first.
    read_change(&repo, "mild");
    integrate_ineligible(&repo, "mild", &["--qualifier", "same-family"]).success();
    read_change(&repo, "weak");
    integrate_ineligible(
        &repo,
        "weak",
        &["--qualifier", "same-family", "--qualifier", "below-floor"],
    )
    .success();

    let order = stdout(repo.arc(&repo.root).args(["list", "--debt"]));
    let mut lines = order.lines();
    let first = json_stdout(repo.arc(&repo.root).args(["status", "weak", "--json"]));
    assert_eq!(
        lines.next().unwrap().split_whitespace().next().unwrap(),
        first["change_id"].as_str().unwrap()
    );
}

#[test]
fn a_kind_weaker_than_independent_review_and_stronger_than_contributor_only_sorts_between() {
    let repo = repo_forbidding_self_approval();
    owed_change(&repo, "named-read");
    read_change(&repo, "independent");
    repo.arc(&repo.root)
        .args([
            "integrate",
            "independent",
            "--debt",
            "x",
            "--kind",
            "independent-review",
        ])
        .assert()
        .success();
    read_change(&repo, "contrib");
    repo.arc(&repo.root)
        .args([
            "integrate",
            "contrib",
            "--debt",
            "x",
            "--kind",
            "contributor-only",
        ])
        .assert()
        .success();
    let catchup = json_stdout(repo.arc(&repo.root).args(["catchup", "--json"]));
    let inbox = &catchup["ledger"];
    let kinds: Vec<&str> = inbox["debt-owed-by-kind"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["kind"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        [
            "contributor-only",
            "ineligible-review",
            "independent-review"
        ],
        "{inbox}"
    );
}

#[test]
fn arc_debt_after_integration_takes_the_same_inputs() {
    let repo = repo_forbidding_self_approval();
    read_change(&repo, "late");
    repo.arc(&repo.root)
        .args(["integrate", "late", "--debt", "first"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "debt",
            "late",
            "--reason",
            "named",
            "--kind",
            "ineligible-review",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("--qualifier"));
    repo.arc(&repo.root)
        .args([
            "debt",
            "late",
            "--reason",
            "named",
            "--kind",
            "ineligible-review",
            "--qualifier",
            "floor-unknown",
        ])
        .assert()
        .success();
    assert_eq!(
        debt_of(&repo, "late")["ineligible"]["qualifiers"],
        serde_json::json!(["floor-unknown"])
    );
}

/// A repository whose destination policy asks for clearance.
fn repo_assessing_clearance() -> Repo {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/policy.toml"),
        "[policy]\nforbid_self_approval = true\nreview_clearance = \"assessed\"\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/policy.toml"]);
    git(&repo.root, &["commit", "-m", "policy"]);
    repo
}

/// An independent verdict without a ladder only discharges under legacy policy.
#[test]
fn a_verdict_without_a_ladder_is_listed_only_under_assessed_clearance() {
    for (repo, listed) in [
        (repo_forbidding_self_approval(), false),
        (repo_assessing_clearance(), true),
    ] {
        read_change(&repo, "listed");
        repo.arc(&repo.root)
            .args(["debt", "listed", "--reason", "same-family read only"])
            .args(["--kind", "ineligible-review", "--qualifier", "same-family"])
            .assert()
            .success();
        let verdict = read_by(&repo, "listed", "Other", "fixture-other#high");
        repo.arc(&repo.root)
            .args(["integrate", "listed"])
            .assert()
            .success();
        let status = json_stdout(repo.arc(&repo.root).args(["status", "listed", "--json"]));
        assert_eq!(status["debt_outstanding"], listed, "{status}");
        let reads = status["debt"]["findings_reads"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let row = reads
            .iter()
            .find(|read| read["event_id"] == verdict.as_str());
        assert_eq!(row.is_some(), listed, "{status}");
        if let Some(row) = row {
            assert_eq!(row["source"], "verdict", "{row}");
            assert_eq!(row["reason"], "no-ladder", "{row}");
        }
        assert!(
            status["debt"]["ineligible"]["later_reads"]
                .as_array()
                .is_none_or(|reads| reads.is_empty()),
            "{status}"
        );
    }
}
