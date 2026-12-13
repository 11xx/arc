//! Must-land-together relations and `arc land`: changes that reach their
//! target in one guarded transition, or not at all.

use crate::common::*;
use serde_json::{json, Value};

mod preview;

/// A repository declaring one gate every change passes.
fn gated_repo() -> Repo {
    let repo = Repo::new();
    repo.redeclare_gates("[gates.smoke]\ncommand = \"test -f README.md\"\n");
    repo
}

/// Open a change on `base` (the target tip when absent), commit one file,
/// snapshot, and approve it. Gates are left to the caller.
fn reviewed_change(repo: &Repo, slug: &str, base: Option<&str>) -> (String, PathBuf, String) {
    let mut args = vec!["begin", slug];
    if let Some(base) = base {
        args.extend(["--base", base]);
    }
    let change_id = opened_change_id(&stdout(repo.arc(&repo.root).args(&args)));
    let worktree = repo.home.join(".worktrees").join(format!("repo-{slug}"));
    repo.commit(
        &worktree,
        &format!("{slug}.txt"),
        &format!("{slug}\n"),
        &format!("feat: {slug}"),
    );
    stdout(repo.arc(&worktree).args(["snapshot", slug]));
    repo.arc(&worktree)
        .args(["review", slug, "--verdict", "approved"])
        .assert()
        .success();
    let head = repo.head(&worktree);
    (change_id, worktree, head)
}

/// A reviewed change with its gates green at its own head.
fn ready_change(repo: &Repo, slug: &str) -> (String, PathBuf, String) {
    let (change_id, worktree, head) = reviewed_change(repo, slug, None);
    repo.arc(&worktree)
        .args(["verify", slug, "--all"])
        .assert()
        .success();
    (change_id, worktree, head)
}

fn relate(repo: &Repo, a: &str, b: &str) {
    repo.arc(&repo.root)
        .args(["metadata", a, "--lands-with", b])
        .assert()
        .success();
}

fn status(repo: &Repo, change: &str) -> Value {
    json_stdout_any_status(repo.arc(&repo.root).args(["status", change]))
}

fn stderr_of(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Claim: a change whose must-land-together partner is still open cannot
/// integrate alone by any path, and each refusal names `arc land` with every
/// open member. Rejects: `integrate`, a queue, `check` or an asserted
/// closure treating the relation as advisory.
#[test]
fn a_change_with_an_open_partner_integrates_only_together() {
    let repo = gated_repo();
    let (a, _, _) = ready_change(&repo, "alpha");
    let (b, _, _) = ready_change(&repo, "beta");
    relate(&repo, &a, &b);

    let check = repo.arc(&repo.root).args(["check", &a]).output().unwrap();
    assert_eq!(check.status.code(), Some(19), "{}", stderr_of(&check));

    let report = status(&repo, &a);
    assert_eq!(report["lands_with"]["members"][0]["change_id"], b.as_str());
    assert_eq!(report["lands_with"]["members"][0]["status"], "open");
    assert_eq!(report["next_action"], "land_together");

    let alone = repo
        .arc(&repo.root)
        .args(["integrate", &a])
        .output()
        .unwrap();
    assert_eq!(alone.status.code(), Some(19), "{}", stderr_of(&alone));
    let mut pair = [a.clone(), b.clone()];
    pair.sort();
    let remedy = format!("arc land {} {}", pair[0], pair[1]);
    assert!(
        String::from_utf8_lossy(&alone.stderr).contains(&remedy),
        "{}",
        stderr_of(&alone)
    );

    let queue = repo
        .arc(&repo.root)
        .args(["integrate", &a, &b])
        .output()
        .unwrap();
    assert_eq!(queue.status.code(), Some(19), "{}", stderr_of(&queue));

    let target = git_out(&repo.root, &["rev-parse", "master"]);
    let head = status(&repo, &b)["current_head"]
        .as_str()
        .unwrap()
        .to_string();
    let asserted = repo
        .arc(&repo.root)
        .args(["close", &b, "--assert-integrated", &head])
        .output()
        .unwrap();
    assert!(!asserted.status.success());
    assert!(
        stderr_of(&asserted).contains(&remedy),
        "{}",
        stderr_of(&asserted)
    );

    assert_eq!(git_out(&repo.root, &["rev-parse", "master"]), target);
    assert!(status(&repo, &a)["closure"].is_null());
    assert!(status(&repo, &b)["closure"].is_null());
}

/// Claim: components are the transitive closure of relations, and a member
/// closed without integrating wedges the rest until the relation is
/// withdrawn with a reason. Rejects: a direct-edges-only reading, and a
/// wedged component that lets a member land as if the abandoned one had.
#[test]
fn an_abandoned_member_wedges_its_component_until_the_relation_is_withdrawn() {
    let repo = gated_repo();
    let (a, _, _) = ready_change(&repo, "alpha");
    let (b, _, _) = ready_change(&repo, "beta");
    let (c, _, _) = ready_change(&repo, "gamma");
    relate(&repo, &a, &b);
    relate(&repo, &b, &c);

    let members: Vec<String> = status(&repo, &a)["lands_with"]["members"]
        .as_array()
        .unwrap()
        .iter()
        .map(|member| member["change_id"].as_str().unwrap().to_string())
        .collect();
    let mut expected = vec![b.clone(), c.clone()];
    expected.sort();
    assert_eq!(members, expected);

    repo.arc(&repo.root)
        .args(["close", &c, "--abandoned"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["metadata", &a, "--remove-lands-with", &b])
        .assert()
        .failure()
        .stderr(predicates::str::contains("--reason"));
    repo.arc(&repo.root)
        .args([
            "metadata",
            &b,
            "--remove-lands-with",
            &a,
            "--reason",
            "a ships first",
        ])
        .assert()
        .success();

    let wedged = repo
        .arc(&repo.root)
        .args(["integrate", &b])
        .output()
        .unwrap();
    assert_eq!(wedged.status.code(), Some(19), "{}", stderr_of(&wedged));
    assert!(
        stderr_of(&wedged).contains(&format!("--remove-lands-with {c}")),
        "{}",
        stderr_of(&wedged)
    );

    repo.arc(&repo.root)
        .args(["integrate", &a])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "metadata",
            &b,
            "--remove-lands-with",
            &c,
            "--reason",
            "gamma was dropped",
        ])
        .assert()
        .success();
    // Free of its component, beta answers to the next blocker: alpha moved
    // the fast-forward target under it.
    let freed = repo.arc(&repo.root).args(["check", &b]).output().unwrap();
    assert_eq!(freed.status.code(), Some(11), "{}", stderr_of(&freed));
}

/// Claim: a relation names two open changes with one target, and is one
/// repository event. Rejects: relating a closed change or a change to
/// itself, and a relation stored on only one change's ledger.
#[test]
fn a_relation_is_one_repository_event_between_open_changes() {
    let repo = gated_repo();
    let (a, _, _) = ready_change(&repo, "alpha");
    let (b, _, _) = ready_change(&repo, "beta");
    let (c, _, _) = ready_change(&repo, "gamma");
    repo.arc(&repo.root)
        .args(["metadata", &a, "--lands-with", &a])
        .assert()
        .failure();
    repo.arc(&repo.root)
        .args(["close", &c, "--abandoned"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["metadata", &a, "--lands-with", &c])
        .assert()
        .failure()
        .stderr(predicates::str::contains("closed"));
    relate(&repo, &a, &b);
    repo.arc(&repo.root)
        .args(["metadata", &b, "--lands-with", &a])
        .assert()
        .failure()
        .stderr(predicates::str::contains("already lands with"));

    let events: Vec<Value> = stdout(repo.arc(&repo.root).args(["events", "--repository"]))
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .filter(|event: &Value| event["event_type"] == "lands-with-declared")
        .collect();
    assert_eq!(events.len(), 1);
    let mut pair = vec![a.clone(), b.clone()];
    pair.sort();
    assert_eq!(events[0]["changes"], serde_json::json!(pair));
    assert_eq!(
        status(&repo, &b)["lands_with"]["members"][0]["change_id"],
        a.as_str()
    );
}

/// A two-member stack: `lower` on the target tip, `upper` on `lower`'s head,
/// each reviewed at its own patchset with no gate run anywhere yet.
fn stack(repo: &Repo) -> ((String, PathBuf, String), (String, PathBuf, String)) {
    let lower = reviewed_change(repo, "lower", None);
    let upper = reviewed_change(repo, "upper", Some(&lower.2));
    (lower, upper)
}

/// Claim: an empty required-gate union refuses both planning and execution
/// before an attempt exists. Rejects: a prepared stack that fails late and
/// a composed landing prepared without any required gate.
fn empty_gate_landing_refuses_before_preparation(composed: bool) {
    let repo = Repo::new();
    let ((lower, _, _), (upper, _, _)) = if composed {
        (
            reviewed_change(&repo, "lower", None),
            reviewed_change(&repo, "upper", None),
        )
    } else {
        stack(&repo)
    };
    let before = repo.head(&repo.root);
    let events_before = repository_events(&repo);
    let args = [
        "land",
        &lower,
        &upper,
        "--debt",
        "replayed context needs review",
    ];
    let dry = repo
        .arc(&repo.root)
        .args(args)
        .args(["--dry-run", "--json"])
        .output()
        .unwrap();
    let run = repo.arc(&repo.root).args(args).output().unwrap();
    assert_eq!(
        repo.head(&repo.root),
        before,
        "an empty gate set moved the target"
    );
    assert_eq!(
        repository_events(&repo),
        events_before,
        "an empty gate set prepared a landing attempt: {}",
        stderr_of(&run)
    );
    for output in [dry, run] {
        assert_eq!(output.status.code(), Some(5), "{}", stderr_of(&output));
        assert!(
            stderr_of(&output).contains("no required gates"),
            "{}",
            stderr_of(&output)
        );
        assert!(
            output.stdout.is_empty(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
    for change in [&lower, &upper] {
        let report = status(&repo, change);
        assert!(report["closure"].is_null(), "{report}");
        assert!(report["pending_landing"].is_null(), "{report}");
    }
    let intents = repo.root.join(".git/arc/landing-intents");
    assert!(!intents.exists() || fs::read_dir(intents).unwrap().next().is_none());
}

#[test]
fn an_empty_gate_stack_refuses_before_preparing_an_attempt() {
    empty_gate_landing_refuses_before_preparation(false);
}

#[test]
fn an_empty_gate_composition_refuses_before_preparing_an_attempt() {
    empty_gate_landing_refuses_before_preparation(true);
}

fn repository_events(repo: &Repo) -> Vec<Value> {
    stdout(repo.arc(&repo.root).args(["events", "--repository"]))
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn change_events(repo: &Repo, change: &str) -> Vec<Value> {
    stdout(repo.arc(&repo.root).args(["events", "--change", change]))
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// Claim: a stack lands with one gate run at the top head; both members read
/// integrated via the landing, each keeping its own approval and its own
/// integrated range, and the round-trip statistics list both. Rejects: a gate
/// run per member, a member closed through another's verdict, and a member
/// whose integrated diff shows the whole landing.
#[test]
fn a_stack_lands_with_one_gate_run_and_each_member_keeps_its_own_range() {
    let repo = gated_repo();
    let ((lower, _, lower_head), (upper, _, upper_head)) = stack(&repo);
    let before = git_out(&repo.root, &["rev-parse", "master"]);

    let landed = repo
        .arc(&repo.root)
        .args(["land", &lower, &upper])
        .output()
        .unwrap();
    assert!(landed.status.success(), "{}", stderr_of(&landed));
    assert_eq!(git_out(&repo.root, &["rev-parse", "master"]), upper_head);
    assert_eq!(git_out(&repo.root, &["rev-parse", "HEAD"]), upper_head);

    // One gate run, recorded on the top member and naming the attempt.
    let runs: Vec<Value> = [&lower, &upper]
        .iter()
        .flat_map(|change| change_events(&repo, change))
        .filter(|event| event["event_type"] == "verification-recorded")
        .collect();
    assert_eq!(runs.len(), 1, "{runs:?}");
    let attempt = runs[0]["landing"].as_str().unwrap().to_string();
    assert_eq!(runs[0]["revision"], upper_head.as_str());

    let completions: Vec<Value> = repository_events(&repo)
        .into_iter()
        .filter(|event| event["event_type"] == "landing-completed")
        .collect();
    assert_eq!(completions.len(), 1);
    assert_eq!(completions[0]["attempt"], attempt.as_str());

    for (change, base, head) in [
        (&lower, &before, &lower_head),
        (&upper, &lower_head, &upper_head),
    ] {
        let report = status(&repo, change);
        let closure = &report["closure"];
        assert_eq!(closure["outcome"], "integrated", "{report}");
        assert_eq!(closure["integration"], "guarded");
        assert_eq!(closure["landing"]["attempt"], attempt.as_str());
        assert_eq!(closure["target_before"], before.as_str());
        assert_eq!(closure["range_base"], base.as_str());
        assert_eq!(closure["integrated_commit"], head.as_str());
        let verdict = closure["authorization"]["verdict_event_id"]
            .as_str()
            .unwrap();
        assert!(
            change_events(&repo, change)
                .iter()
                .any(|event| event["event_id"] == verdict
                    && event["event_type"] == "verdict-recorded")
        );

        let diff = stdout(
            repo.arc(&repo.root)
                .args(["diff", change, "--integrated", "--stat"]),
        );
        assert!(
            diff.contains(&format!("{}.txt", report["slug"].as_str().unwrap())),
            "{diff}"
        );
        assert_eq!(diff.matches(".txt").count(), 1, "{change}: {diff}");
    }

    let stats = json_stdout(
        repo.arc(&repo.root)
            .args(["stats", "--round-trip", "--json"]),
    );
    let listed = stats.to_string();
    assert!(
        listed.contains(&lower) && listed.contains(&upper),
        "{stats}"
    );
}

/// Claim: each stack member's own landing time leaves out the gate run its
/// landing command recorded on the top member's ledger, and `arc show`
/// states the figure `arc gates` reports for each member. Rejects counting
/// that gate run inside a lower member's own time, and a show figure that
/// differs from the gates report for the same member.
#[test]
fn a_stack_members_own_time_excludes_the_gate_its_landing_ran_elsewhere() {
    let repo = gated_repo();
    let ((lower, _, _), (upper, _, _)) = stack(&repo);
    // A gate run longer than the landing command leaves it no own time.
    repo.arc(&repo.root)
        .env("ARC_TEST_COMMAND_RUN_MS", "600000")
        .args(["land", &lower, &upper])
        .assert()
        .success();
    let lander = repository_events(&repo)
        .into_iter()
        .find(|event| event["event_type"] == "landing-completed")
        .unwrap()["invocation_id"]
        .clone();
    assert!(lander.is_string(), "{lander}");
    let gates = json_stdout(repo.arc(&repo.root).args(["gates", "--json"]));
    for change in [&lower, &upper] {
        let mut commands = std::collections::BTreeMap::new();
        for event in change_events(&repo, change)
            .iter()
            .skip_while(|event| event["event_type"] != "patchset-added")
            .filter(|event| event["invocation_id"] != lander)
        {
            let longest = commands
                .entry(event["invocation_id"].to_string())
                .or_insert(0);
            *longest = event["invocation_elapsed_ms"]
                .as_u64()
                .unwrap()
                .max(*longest);
        }
        let own: u64 = commands.values().sum();
        let row = gates["landing"]["changes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["change_id"] == change.as_str())
            .unwrap();
        assert_eq!(row["own_ms"], own, "{change}: {row}");
        let shown = json_stdout(repo.arc(&repo.root).args(["show", change, "--json"]));
        let figure = &shown["landing_time"];
        assert_eq!(figure["own_ms"], own, "{change}: {figure}");
        assert_eq!(figure["total_ms"], row["total_ms"], "{change}: {figure}");
    }
}

const LANDER: &str = "019a0000-0000-7000-8000-0000000000d4";

/// A Claude recording with one request, so the lander's session reads.
fn lander_recording(repo: &Repo) {
    let path = repo
        .home
        .join(".claude/projects/-fixture-project")
        .join(format!("{LANDER}.jsonl"));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let lines = [
        serde_json::json!({"type": "user", "sessionId": LANDER, "uuid": "prompt-1", "timestamp": "2026-01-01T10:00:00Z", "cwd": "/fixture/project", "message": {"role": "user", "content": "Land."}}),
        serde_json::json!({"type": "assistant", "sessionId": LANDER, "uuid": "assistant-1", "requestId": "request-1", "timestamp": "2026-01-01T10:00:01Z", "cwd": "/fixture/project",
            "message": {"role": "assistant", "model": "claude-opus-5-5", "content": [{"type": "text", "text": "Landed."}],
                "usage": {"input_tokens": 9, "output_tokens": 3, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0}}}),
    ];
    let body: String = lines.iter().map(|line| format!("{line}\n")).collect();
    fs::write(path, body).unwrap();
}

/// Claim: the session that ran a landing is each member's integrator in cost
/// attribution, as the session that ran `integrate` is, and its footprint
/// selects every member it landed. Rejects a reader that looks only at a
/// member's own events, where the lander appears on no member but the top
/// one, whose gate run it recorded.
#[test]
fn the_lander_is_each_members_integrator_in_cost_attribution() {
    let repo = gated_repo();
    lander_recording(&repo);
    let ((lower, _, _), (upper, _, _)) = stack(&repo);
    repo.arc(&repo.root)
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", LANDER)
        .env_remove("ARC_ACTOR")
        .args(["land", &lower, &upper])
        .assert()
        .success();
    let key = format!("claude:{LANDER}");
    for change in [&lower, &upper] {
        let view = json_stdout(
            repo.arc(&repo.root)
                .args(["cost", "show", "--json", change]),
        );
        let row = view["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["key"] == key.as_str())
            .unwrap_or_else(|| panic!("{change}: no lander row: {view:#}"));
        assert!(
            row["roles"]
                .as_array()
                .unwrap()
                .iter()
                .any(|role| role == "integrator"),
            "{change}: {row:#}"
        );
    }
    let footprint =
        json_stdout(
            repo.arc(&repo.root)
                .args(["cost", "show", "--json", "--footprint", &key]),
        );
    let selected = footprint["work"].to_string();
    assert!(selected.contains(&lower), "{footprint:#}");
}

/// Claim: every member's declarations are read at the revision the landing
/// started from, so a member that weakens policy does not govern the members
/// landed beside it. Rejects a closure that records a member's own range
/// base as its policy anchor, under which the later member's author could
/// approve their own audit.
#[test]
fn a_member_weakening_policy_does_not_govern_the_audits_of_a_later_member() {
    let repo = gated_repo();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/policy.toml"),
        "[policy]\nforbid_self_approval = true\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/policy.toml"]);
    git(
        &repo.root,
        &["commit", "-q", "-m", "policy: forbid self-approval"],
    );
    let reviewer = |cwd: &Path, slug: &str| {
        repo.arc(cwd)
            .env("ARC_ACTOR", "reviewer")
            .env("ARC_SESSION", "session-r")
            .args(["review", slug, "--verdict", "approved"])
            .assert()
            .success();
    };

    let lower = opened_change_id(&stdout(repo.arc(&repo.root).args(["begin", "lower"])));
    let lower_tree = repo.home.join(".worktrees/repo-lower");
    fs::write(
        lower_tree.join(".arc/policy.toml"),
        "[policy]\nforbid_self_approval = false\n",
    )
    .unwrap();
    git(
        &lower_tree,
        &["commit", "-q", "-am", "policy: allow self-approval"],
    );
    stdout(repo.arc(&lower_tree).args(["snapshot", "lower"]));
    reviewer(&lower_tree, "lower");
    let lower_head = repo.head(&lower_tree);

    let upper = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "upper",
        "--base",
        &lower_head,
    ])));
    let upper_tree = repo.home.join(".worktrees/repo-upper");
    repo.commit(&upper_tree, "upper.txt", "upper\n", "feat: upper");
    stdout(repo.arc(&upper_tree).args(["snapshot", "upper"]));
    reviewer(&upper_tree, "upper");

    let landed = repo
        .arc(&repo.root)
        .args(["land", &lower, &upper])
        .output()
        .unwrap();
    assert!(landed.status.success(), "{}", stderr_of(&landed));

    let audit = repo
        .arc(&repo.root)
        .args(["audit", &upper, "--verdict", "approved"])
        .output()
        .unwrap();
    assert!(
        !audit.status.success(),
        "the upper author approved its own audit"
    );
    assert!(
        stderr_of(&audit).contains("policy declared by .arc/policy.toml"),
        "{}",
        stderr_of(&audit)
    );

    let diff = stdout(
        repo.arc(&repo.root)
            .args(["diff", &upper, "--integrated", "--stat"]),
    );
    assert!(
        diff.contains("upper.txt") && !diff.contains("policy.toml"),
        "{diff}"
    );

    // An independent audit of the member's own landed revision records.
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "reviewer")
        .env("ARC_SESSION", "session-r")
        .args(["audit", &upper, "--verdict", "approved"])
        .assert()
        .success()
        .stdout(predicates::str::contains(repo.head(&upper_tree)));
}

/// Claim: members related as must-land-together integrate only in one landing
/// naming both. Rejects `integrate` of one member and a landing of one
/// member alone.
#[test]
fn related_members_land_only_together() {
    let repo = gated_repo();
    let ((lower, _, _), (upper, _, upper_head)) = stack(&repo);
    relate(&repo, &lower, &upper);
    let before = git_out(&repo.root, &["rev-parse", "master"]);

    let alone = repo
        .arc(&repo.root)
        .args(["integrate", &lower])
        .output()
        .unwrap();
    assert_eq!(alone.status.code(), Some(19), "{}", stderr_of(&alone));
    let single = repo
        .arc(&repo.root)
        .args(["land", &lower])
        .output()
        .unwrap();
    assert_eq!(single.status.code(), Some(19), "{}", stderr_of(&single));
    assert!(
        stderr_of(&single).contains(&upper),
        "{}",
        stderr_of(&single)
    );
    assert_eq!(git_out(&repo.root, &["rev-parse", "master"]), before);

    repo.arc(&repo.root)
        .args(["land", &lower, &upper])
        .assert()
        .success();
    assert_eq!(git_out(&repo.root, &["rev-parse", "master"]), upper_head);
    for change in [&lower, &upper] {
        assert_eq!(status(&repo, change)["closure"]["outcome"], "integrated");
    }
}

/// Claim: a gate only the top member declares runs at the top head, and its
/// failure closes nothing and leaves no member pending. Rejects a landing
/// that runs only the gates the first member declares, and an attempt left
/// holding its members after a failed gate.
#[test]
fn a_gate_the_top_member_adds_fails_and_nothing_closes() {
    let repo = gated_repo();
    let (lower, _, lower_head) = reviewed_change(&repo, "lower", None);
    let upper = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "upper",
        "--base",
        &lower_head,
    ])));
    let upper_tree = repo.home.join(".worktrees/repo-upper");
    fs::write(
        upper_tree.join(".arc/gates.toml"),
        "[gates.smoke]\ncommand = \"test -f README.md\"\n\n[gates.strict]\ncommand = \"false\"\n",
    )
    .unwrap();
    git(
        &upper_tree,
        &["commit", "-q", "-am", "feat: require strict"],
    );
    stdout(repo.arc(&upper_tree).args(["snapshot", "upper"]));
    repo.arc(&upper_tree)
        .args(["review", "upper", "--verdict", "approved"])
        .assert()
        .success();
    let before = git_out(&repo.root, &["rev-parse", "master"]);

    let plan =
        json_stdout(
            repo.arc(&repo.root)
                .args(["land", &lower, &upper, "--dry-run", "--json"]),
        );
    assert_eq!(plan["schema"], "arc-landing-plan/1");
    assert_eq!(
        plan["gates"]["strict"]["required_by"],
        serde_json::json!([upper])
    );

    let landed = repo
        .arc(&repo.root)
        .args(["land", &lower, &upper])
        .output()
        .unwrap();
    assert_eq!(landed.status.code(), Some(5), "{}", stderr_of(&landed));
    assert_eq!(git_out(&repo.root, &["rev-parse", "master"]), before);
    for change in [&lower, &upper] {
        let report = status(&repo, change);
        assert!(report["closure"].is_null(), "{report}");
        assert!(report.get("pending_landing").is_none(), "{report}");
    }
    let failed: Vec<Value> = change_events(&repo, &upper)
        .into_iter()
        .filter(|event| event["event_type"] == "verification-recorded" && event["gate"] == "strict")
        .collect();
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0]["result"], "fail");
    assert!(repository_events(&repo)
        .iter()
        .any(|event| event["event_type"] == "landing-abandoned"));
}

/// Claim: a prerequisite that is an earlier member of the same landing is
/// satisfied by it, and the authorization basis says so; members land in
/// dependency order whatever order they are named in. Rejects reading the
/// prerequisite as unintegrated, a basis that names no landing, and landing
/// a member before its prerequisite.
#[test]
fn an_earlier_member_satisfies_a_prerequisite_inside_the_landing() {
    let repo = gated_repo();
    let (lower, _, lower_head) = reviewed_change(&repo, "lower", None);
    let upper = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "upper",
        "--base",
        &lower_head,
        "--blocked-by",
        &lower,
    ])));
    let upper_tree = repo.home.join(".worktrees/repo-upper");
    repo.commit(&upper_tree, "upper.txt", "upper\n", "feat: upper");
    stdout(repo.arc(&upper_tree).args(["snapshot", "upper"]));
    repo.arc(&upper_tree)
        .args(["review", "upper", "--verdict", "approved"])
        .assert()
        .success();

    repo.arc(&repo.root)
        .args(["land", &upper, &lower])
        .assert()
        .success();
    let report = status(&repo, &upper);
    assert_eq!(report["closure"]["range_base"], lower_head.as_str());
    let prerequisite = &report["closure"]["authorization"]["prerequisites"][0];
    assert_eq!(prerequisite["change_id"], lower.as_str());
    assert_eq!(prerequisite["integrated_commit"], lower_head.as_str());
    assert_eq!(
        prerequisite["landing"],
        report["closure"]["landing"]["attempt"]
    );
    assert_eq!(
        prerequisite["closure_event_id"],
        status(&repo, &lower)["closure"]["event_id"]
    );
}

/// Claim: `--debt` lands a member no approval covers and records the debt
/// `integrate --debt` would, derived from the completion and owed once the
/// member integrates. Rejects a landing that drops the unapproved member's
/// obligation, and one that lands it without `--debt`.
#[test]
fn debt_lands_an_unapproved_member_and_keeps_its_obligation() {
    let repo = gated_repo();
    let (lower, _, lower_head) = reviewed_change(&repo, "lower", None);
    let upper = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "upper",
        "--base",
        &lower_head,
    ])));
    let upper_tree = repo.home.join(".worktrees/repo-upper");
    repo.commit(&upper_tree, "upper.txt", "upper\n", "feat: upper");
    stdout(repo.arc(&upper_tree).args(["snapshot", "upper"]));

    let refused = repo
        .arc(&repo.root)
        .args(["land", &lower, &upper])
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(3), "{}", stderr_of(&refused));

    repo.arc(&repo.root)
        .args([
            "land",
            &lower,
            &upper,
            "--debt",
            "nobody read the upper slice",
        ])
        .assert()
        .success();
    let report = status(&repo, &upper);
    assert_eq!(report["closure"]["outcome"], "integrated");
    assert_eq!(report["debt"]["missing"], "nothing-read", "{report}");
    assert_eq!(report["debt_standing"], "owed", "{report}");
    assert_eq!(
        report["closure"]["authorization"]["audit_debt_event_id"],
        report["debt"]["event_id"]
    );
    assert!(status(&repo, &lower)["debt"].is_null());
}

#[test]
fn contested_request_blocks_landing_debt_on_a_stack_and_on_replay() {
    for replay in [false, true] {
        let repo = gated_repo();
        let (first, _, head) = reviewed_change(&repo, "first", None);
        let (second, _, _) = reviewed_change(&repo, "second", (!replay).then_some(&head));
        contest_verdict(&repo, &second);
        let target = repo.head(&repo.root);
        let args = ["land", &first, &second, "--debt", "review owed"];
        for extra in [&["--dry-run"][..], &[]] {
            repo.arc(&repo.root)
                .args(args)
                .args(extra)
                .assert()
                .code(3)
                .stderr(predicates::str::contains("superseding all"));
        }
        assert_eq!(repo.head(&repo.root), target);
        assert!(status(&repo, &second)["debt"].is_null());
    }
}

/// Wait until the landing's single gate run at the top head is recorded.
fn wait_for_gate_run(repo: &Repo, top: &str) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !change_events(repo, top)
        .iter()
        .any(|event| event["event_type"] == "verification-recorded" && event["landing"].is_string())
    {
        assert!(Instant::now() < deadline, "the landing never gated");
        thread::sleep(Duration::from_millis(20));
    }
}

/// Claim: whatever moves between the gate run and commit refuses the landing
/// at commit, naming the moved field, and closes nothing. Rejects a commit
/// that trusts the plan it gated: a moved target, a new commit on a member,
/// a changes-requested verdict, a hold, or a relation to a change outside
/// the landing.
#[test]
fn a_fact_that_moves_during_the_gate_refuses_commit_naming_it() {
    type Mutate = fn(&Repo, &str, &Path);
    let cases: [(&str, Mutate, &str); 5] = [
        (
            "target",
            |repo, _, _| repo.commit(&repo.root, "moved.txt", "moved\n", "chore: move target"),
            "target_before",
        ),
        (
            "commit",
            |repo, _, lower_tree| repo.commit(lower_tree, "late.txt", "late\n", "feat: late"),
            ".branch_head",
        ),
        (
            "verdict",
            |repo, lower, _| {
                repo.arc(&repo.root)
                    .env("ARC_ACTOR", "reviewer")
                    .env("ARC_SESSION", "session-r")
                    .args([
                        "review",
                        lower,
                        "--verdict",
                        "changes-requested",
                        "--cause",
                        "executor",
                        "--body",
                        "not yet",
                    ])
                    .assert()
                    .success();
            },
            ".verdicts",
        ),
        (
            "hold",
            |repo, lower, _| {
                repo.arc(&repo.root)
                    .args(["hold", lower, "--reason", "wait"])
                    .assert()
                    .success();
            },
            ".holds",
        ),
        (
            "relation",
            |repo, lower, _| {
                let (outside, _, _) = reviewed_change(repo, "outside", None);
                relate(repo, lower, &outside);
            },
            ".lands_with",
        ),
    ];
    for (name, mutate, field) in cases {
        let repo = gated_repo();
        let ((lower, lower_tree, _), (upper, _, _)) = stack(&repo);
        let before = git_out(&repo.root, &["rev-parse", "master"]);
        let release = repo.home.join("release-land");
        let mut child = spawn_arc_keeping_stderr_with_env(
            &repo,
            &repo.root,
            &["land", &lower, &upper],
            &[("ARC_LAND_PAUSE", release.to_str().unwrap())],
        );
        wait_for_gate_run(&repo, &upper);
        mutate(&repo, &lower, &lower_tree);
        fs::write(&release, "").unwrap();
        let status_code = wait_for_exit(&mut child);
        let stderr = child_stderr(&mut child);
        assert!(!status_code.success(), "{name}: landed anyway");
        let named = if field.starts_with('.') {
            format!("{lower}{field}")
        } else {
            field.to_string()
        };
        assert!(
            stderr.contains(&format!("{named} moved")),
            "{name}: {stderr}"
        );
        if name != "target" {
            assert_eq!(
                git_out(&repo.root, &["rev-parse", "master"]),
                before,
                "{name}"
            );
        }
        for change in [&lower, &upper] {
            let report = status(&repo, change);
            assert!(report["closure"].is_null(), "{name}: {report}");
            assert!(report.get("pending_landing").is_none(), "{name}: {report}");
        }
    }
}

/// The landing attempt the repository's prepared event names.
fn prepared_attempt(repo: &Repo) -> String {
    repository_events(repo)
        .into_iter()
        .find(|event| event["event_type"] == "landing-prepared")
        .and_then(|event| event["attempt"].as_str().map(str::to_string))
        .expect("a landing was prepared")
}

/// Claim: an attempt interrupted anywhere is finished or abandoned by
/// `--recover`, run twice, so that no member reads integrated unless the
/// target holds the landing and none stays open when it does. Rejects
/// recovery that publishes before arc's own ref transaction, that leaves a
/// moved target unclosed, or that changes anything on a second run.
/// A gate interruption targets the launcher independently of its command holder.
#[test]
fn recovery_after_every_crash_point_closes_exactly_what_landed() {
    for point in ["prepared", "gate", "authorized", "moved", "applied"] {
        let repo = Repo::new();
        repo.redeclare_gates(
            "[gates.smoke]\ncommand = \"if test -e \\\"$HOME/kill-lander\\\"; then kill -9 \\\"$(cat \\\"$HOME/lander.pid\\\")\\\"; fi; test -f README.md\"\n",
        );
        let ((lower, _, _), (upper, _, upper_head)) = stack(&repo);
        let before = git_out(&repo.root, &["rev-parse", "master"]);
        let kill = repo.home.join("kill-lander");
        let mut land = repo.arc_shell(
            &repo.root,
            &format!(
                "echo $$ > \"$HOME/lander.pid\"; exec \"$ARC_UNDER_TEST\" land {lower} {upper}"
            ),
        );
        if point == "gate" {
            fs::write(&kill, "").unwrap();
        } else {
            land.env("ARC_TEST_LANDING_CRASH", point);
        }
        let crashed = land.output().unwrap();
        assert!(
            !crashed.status.success(),
            "{point}: {}",
            stderr_of(&crashed)
        );
        let _ = fs::remove_file(&kill);
        let attempt = prepared_attempt(&repo);
        for change in [&lower, &upper] {
            assert_eq!(
                status(&repo, change)["pending_landing"],
                attempt.as_str(),
                "{point}"
            );
            let integrate = repo
                .arc(&repo.root)
                .args(["integrate", change])
                .output()
                .unwrap();
            assert_eq!(
                integrate.status.code(),
                Some(20),
                "{point}: {}",
                stderr_of(&integrate)
            );
        }

        for run in 0..2 {
            let recovered = repo
                .arc(&repo.root)
                .args(["land", "--recover", &attempt])
                .output()
                .unwrap();
            assert!(
                recovered.status.success(),
                "{point} run {run}: {}",
                stderr_of(&recovered)
            );
        }
        let landed = matches!(point, "moved" | "applied");
        let target = git_out(&repo.root, &["rev-parse", "master"]);
        assert_eq!(
            &target,
            if landed { &upper_head } else { &before },
            "{point}"
        );
        for change in [&lower, &upper] {
            let report = status(&repo, change);
            assert!(report.get("pending_landing").is_none(), "{point}: {report}");
            if landed {
                assert_eq!(
                    report["closure"]["landing"]["attempt"],
                    attempt.as_str(),
                    "{point}"
                );
            } else {
                assert!(report["closure"].is_null(), "{point}: {report}");
            }
        }
        // The target checkout holds exactly what the target does.
        assert_eq!(
            git_out(
                &repo.root,
                &["status", "--porcelain", "--untracked-files=no"]
            ),
            "",
            "{point}"
        );
        assert_eq!(repo.root.join("upper.txt").exists(), landed, "{point}");
        assert_eq!(
            git_out(&repo.root, &["for-each-ref", "refs/arc/landing-applied/"]),
            "",
            "{point}"
        );
    }
}

/// Claim: a target someone else moved to the top head before arc's own ref
/// transaction is not a landing, and recovery closes nothing; only an
/// operator's abandonment releases the members. Rejects recovery that infers
/// authorization from where the target stands.
#[test]
fn a_target_moved_by_someone_else_is_never_published_as_the_landing() {
    let repo = gated_repo();
    let ((lower, _, _), (upper, _, upper_head)) = stack(&repo);
    let crashed = repo
        .arc(&repo.root)
        .env("ARC_TEST_LANDING_CRASH", "authorized")
        .args(["land", &lower, &upper])
        .output()
        .unwrap();
    assert_eq!(crashed.status.code(), Some(86), "{}", stderr_of(&crashed));
    let attempt = prepared_attempt(&repo);
    git(
        &repo.root,
        &["update-ref", "refs/heads/master", &upper_head],
    );

    for _ in 0..2 {
        let recovered = repo
            .arc(&repo.root)
            .args(["land", "--recover", &attempt])
            .output()
            .unwrap();
        assert_eq!(
            recovered.status.code(),
            Some(1),
            "{}",
            stderr_of(&recovered)
        );
        assert!(
            stderr_of(&recovered).contains("did not authorize"),
            "{}",
            stderr_of(&recovered)
        );
    }
    assert!(!repository_events(&repo)
        .iter()
        .any(|event| event["event_type"] == "landing-completed"));
    for change in [&lower, &upper] {
        let report = status(&repo, change);
        assert!(report["closure"].is_null(), "{report}");
        assert_eq!(report["pending_landing"], attempt.as_str());
    }

    let close = repo
        .arc(&repo.root)
        .args(["close", &lower, "--abandoned"])
        .output()
        .unwrap();
    assert!(!close.status.success());
    assert!(
        stderr_of(&close).contains(&format!("arc land --recover {attempt}")),
        "{}",
        stderr_of(&close)
    );

    repo.arc(&repo.root)
        .args([
            "land",
            "--abandon",
            &attempt,
            "--reason",
            "the target moved outside arc",
        ])
        .assert()
        .success();
    for change in [&lower, &upper] {
        let report = status(&repo, change);
        assert!(report["closure"].is_null(), "{report}");
        assert!(report.get("pending_landing").is_none(), "{report}");
    }
}

/// Claim: a commit-bound gate that passed at another commit holding the top
/// head's tree runs again at the top head, while a tree-bound gate's pass at
/// that tree is reused. Rejects reuse by tree alone, under which a history
/// the gate would refuse lands on another commit's pass.
#[test]
fn a_commit_bound_gate_passed_at_a_same_tree_commit_runs_again() {
    let repo = Repo::new();
    repo.redeclare_gates(
        "[gates.smoke]\ncommand = \"test -f README.md\"\n\n[gates.history]\ncommand = \"git log -1 --format=%s | grep -q good\"\nbinds = \"commit\"\n",
    );
    let (lower, _, lower_head) = reviewed_change(&repo, "lower", None);
    let upper = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "upper",
        "--base",
        &lower_head,
    ])));
    let upper_tree = repo.home.join(".worktrees/repo-upper");
    repo.commit(&upper_tree, "upper.txt", "upper\n", "feat: upper good");
    stdout(repo.arc(&upper_tree).args(["snapshot", "upper"]));
    repo.arc(&upper_tree)
        .args(["verify", "upper", "--all"])
        .assert()
        .success();
    git(
        &upper_tree,
        &["commit", "-q", "--amend", "-m", "feat: upper"],
    );
    stdout(repo.arc(&upper_tree).args(["snapshot", "upper"]));
    repo.arc(&upper_tree)
        .args(["review", "upper", "--verdict", "approved"])
        .assert()
        .success();
    let before = git_out(&repo.root, &["rev-parse", "master"]);

    let landed = repo
        .arc(&repo.root)
        .args(["land", &lower, &upper])
        .output()
        .unwrap();
    assert_eq!(landed.status.code(), Some(5), "{}", stderr_of(&landed));
    assert_eq!(git_out(&repo.root, &["rev-parse", "master"]), before);
    let attempt = prepared_attempt(&repo);
    let events = change_events(&repo, &upper);
    let history: Vec<&Value> = events
        .iter()
        .filter(|event| {
            event["event_type"] == "verification-recorded"
                && event["gate"] == "history"
                && event["landing"] == attempt.as_str()
        })
        .collect();
    assert_eq!(history.len(), 1, "{events:?}");
    assert_eq!(history[0]["result"], "fail");
    assert!(events
        .iter()
        .any(|event| event["event_type"] == "verification-reused" && event["gate"] == "smoke"));
    assert!(!events
        .iter()
        .any(|event| event["event_type"] == "verification-recorded"
            && event["gate"] == "smoke"
            && event["landing"] == attempt.as_str()));
}

/// Claim: one member exported alone carries the completion that closed it,
/// and reads integrated via the landing where it is imported, with its own
/// range; an attempt still pending is not exported. Rejects an export that
/// leaves the member open on arrival, and one that ships a pending attempt
/// another store could never finish.
#[test]
fn an_exported_member_arrives_integrated_via_its_landing() {
    let repo = gated_repo();
    let ((lower, _, lower_head), (upper, _, _)) = stack(&repo);
    let before = git_out(&repo.root, &["rev-parse", "master"]);
    repo.arc(&repo.root)
        .args(["land", &lower, &upper])
        .assert()
        .success();
    let bundle = repo.home.join("lower.json");
    repo.arc(&repo.root)
        .args(["export", &lower, "--output", bundle.to_str().unwrap()])
        .assert()
        .success();

    let recipient = Repo::new();
    deliver_git_objects(&repo, &recipient);
    let imported = recipient
        .arc(&recipient.root)
        .args(["import", bundle.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(imported.status.success(), "{}", stderr_of(&imported));
    let closure = json_stdout_any_status(recipient.arc(&recipient.root).args(["status", &lower]))
        ["closure"]
        .clone();
    assert_eq!(closure["outcome"], "integrated", "{closure}");
    assert!(closure["landing"]["attempt"].is_string(), "{closure}");
    assert_eq!(closure["range_base"], before.as_str());
    assert_eq!(closure["integrated_commit"], lower_head.as_str());

    // A pending attempt stays local.
    let other = gated_repo();
    let ((low, _, _), (up, _, _)) = stack(&other);
    other
        .arc(&other.root)
        .env("ARC_TEST_LANDING_CRASH", "prepared")
        .args(["land", &low, &up])
        .assert()
        .failure();
    let pending = other.home.join("pending.json");
    other
        .arc(&other.root)
        .args(["export", &low, "--output", pending.to_str().unwrap()])
        .assert()
        .success();
    let shipped: Value = serde_json::from_slice(&fs::read(&pending).unwrap()).unwrap();
    assert!(!shipped["repository_events"]
        .as_array()
        .is_some_and(|events| events
            .iter()
            .any(|event| event["event_type"] == "landing-prepared")));
}

/// Claim: a target whose history is squashed refuses a landing of more than
/// one commit, and a target that integrates with merge commits refuses the
/// fast-forward a stack landing makes. Rejects installing several commits
/// where one is required, or moving a merge-shaped target as a fast-forward.
#[test]
fn a_squash_or_merge_target_refuses_a_multi_commit_landing() {
    for (policy, needle) in [
        ("[integration]\nhistory = 'squash'\n", "squash"),
        ("[defaults.integration]\nshape = 'no-ff'\n", "merge commit"),
    ] {
        let repo = gated_repo();
        fs::create_dir_all(repo.root.join(".arc")).unwrap();
        fs::write(repo.root.join(".arc/policy.toml"), policy).unwrap();
        git(&repo.root, &["add", ".arc/policy.toml"]);
        git(&repo.root, &["commit", "-q", "-m", "policy: history"]);
        let ((lower, _, _), (upper, _, _)) = stack(&repo);
        let before = git_out(&repo.root, &["rev-parse", "master"]);
        let refused = repo
            .arc(&repo.root)
            .args(["land", &lower, &upper])
            .output()
            .unwrap();
        assert!(!refused.status.success(), "{needle}");
        assert!(
            stderr_of(&refused).contains(needle),
            "{}",
            stderr_of(&refused)
        );
        assert_eq!(git_out(&repo.root, &["rev-parse", "master"]), before);
    }
}

/// Claim: `--target` lands every member on the named branch, as `integrate
/// --into` does for one change, and their closures name it. Rejects a flag
/// that can only repeat the recorded target, and a landing that moves the
/// recorded target instead of the named one.
#[test]
fn target_lands_every_member_on_the_named_branch() {
    let repo = gated_repo();
    git(&repo.root, &["branch", "release", "master"]);
    let ((lower, _, _), (upper, _, upper_head)) = stack(&repo);
    let master = git_out(&repo.root, &["rev-parse", "master"]);
    repo.arc(&repo.root)
        .args(["land", &lower, &upper, "--target", "release"])
        .assert()
        .success();
    assert_eq!(git_out(&repo.root, &["rev-parse", "release"]), upper_head);
    assert_eq!(git_out(&repo.root, &["rev-parse", "master"]), master);
    for change in [&lower, &upper] {
        assert_eq!(status(&repo, change)["closure"]["target_branch"], "release");
    }
}

/// Claim: a stack's gate union comes from its selected destination, even
/// when its recorded target declares the opposite result. Rejects running
/// the recorded target's gates or leaving destination gates unrun.
#[test]
fn a_stack_verifies_the_selected_destinations_gate_union() {
    for destination_passes in [true, false] {
        let repo = Repo::new();
        repo.redeclare_gates(&format!(
            "[gates.destination]\ncommand = \"{}\"\n",
            if destination_passes { "true" } else { "false" }
        ));
        git(&repo.root, &["branch", "release", "master"]);
        let release = git_out(&repo.root, &["rev-parse", "release"]);
        repo.redeclare_gates(&format!(
            "[gates.recorded]\ncommand = \"{}\"\n",
            if destination_passes { "false" } else { "true" }
        ));
        let master = repo.head(&repo.root);
        let (lower, _, lower_head) = reviewed_change(&repo, "lower", Some(&release));
        let (upper, _, upper_head) = reviewed_change(&repo, "upper", Some(&lower_head));
        let plan = json_stdout(repo.arc(&repo.root).args([
            "land",
            &lower,
            &upper,
            "--target",
            "release",
            "--dry-run",
            "--json",
        ]));
        assert_eq!(plan["shape"], "stack", "{plan}");
        let landed = repo
            .arc(&repo.root)
            .args(["land", &lower, &upper, "--target", "release"])
            .output()
            .unwrap();
        assert_eq!(
            landed.status.success(),
            destination_passes,
            "{}",
            stderr_of(&landed)
        );
        assert_eq!(git_out(&repo.root, &["rev-parse", "master"]), master);
        assert_eq!(
            git_out(&repo.root, &["rev-parse", "release"]),
            if destination_passes {
                upper_head.as_str()
            } else {
                release.as_str()
            }
        );
        let runs: Vec<_> = change_events(&repo, &upper)
            .into_iter()
            .filter(|event| event["event_type"] == "verification-recorded")
            .collect();
        assert_eq!(runs.len(), 1, "{runs:?}");
        assert_eq!(runs[0]["gate"], "destination");
        assert_eq!(runs[0]["revision"], upper_head);
        assert!(runs[0]["landing"].is_string());
        for change in [&lower, &upper] {
            assert_eq!(
                status(&repo, change)["closure"].is_null(),
                !destination_passes
            );
        }
    }
}

/// The member's own events recorded before its landing completed: the last
/// one is a point `--at` reads the member still open at.
fn last_event_before_landing(repo: &Repo, change: &str) -> String {
    let completion = repository_events(repo)
        .into_iter()
        .find(|event| event["event_type"] == "landing-completed")
        .expect("a completed landing")["event_id"]
        .as_str()
        .unwrap()
        .to_string();
    change_events(repo, change)
        .into_iter()
        .map(|event| event["event_id"].as_str().unwrap().to_string())
        .rfind(|id| *id < completion)
        .expect("events before the landing")
}

/// Claim: every reader of a change's closure sees a landed member as
/// integrated through its landing: `doctor` judges it as closed, a receipt
/// after integration binds to its landed commit, and `--at` a point before
/// the completion shows it open. Rejects readers that reduce the member's
/// own events alone, where `doctor` reports its removed branch as a missing
/// open branch and the receipt refuses the member as open, and an `--at`
/// replay that joins a completion recorded after the point it reads.
#[test]
fn a_landed_member_reads_integrated_to_every_reader_and_open_before_it() {
    let repo = gated_repo();
    let ((lower, lower_tree, lower_head), (upper, _, _)) = stack(&repo);
    repo.arc(&repo.root)
        .args(["land", &lower, &upper])
        .assert()
        .success();

    // `--at` an event before the completion: open, and not pending either.
    let before = last_event_before_landing(&repo, &lower);
    let then = json_stdout_any_status(
        repo.arc(&repo.root)
            .args(["status", &lower, "--at", &before]),
    );
    assert!(then["closure"].is_null(), "{then}");
    assert!(then["pending_landing"].is_null(), "{then}");
    let shown = json_stdout(
        repo.arc(&repo.root)
            .args(["show", &lower, "--at", &before, "--json"]),
    );
    assert!(
        shown["round_trip"]["local_integration_revision"].is_null(),
        "{shown}"
    );
    let shown = json_stdout(repo.arc(&repo.root).args(["show", &lower, "--json"]));
    assert_eq!(
        shown["round_trip"]["local_integration_revision"],
        lower_head.as_str(),
        "{shown}"
    );

    // `doctor` judges the member closed: its branch may go.
    let branch = status(&repo, &lower)["branch"]
        .as_str()
        .unwrap()
        .to_string();
    git(
        &repo.root,
        &[
            "worktree",
            "remove",
            "--force",
            lower_tree.to_str().unwrap(),
        ],
    );
    git(&repo.root, &["branch", "-D", &branch]);
    let doctor = json_stdout_any_status(repo.arc(&repo.root).args(["doctor", "--json"]));
    assert!(
        !doctor["advice"]
            .as_array()
            .unwrap()
            .iter()
            .any(|finding| finding["code"] == "missing-open-branch"),
        "{doctor:#}"
    );

    // A receipt after integration binds to the member's landed commit.
    let receipt = repo
        .arc(&repo.root)
        .args([
            "verify",
            &lower,
            "--gate",
            "smoke",
            "--attest",
            "--after-integration",
            "--result",
            "pass",
            "--tested-revision",
            &lower_head,
            "--execution-host",
            "ci-host-1",
            "--runner",
            "watch-job-1",
        ])
        .output()
        .unwrap();
    assert!(receipt.status.success(), "{}", stderr_of(&receipt));
    assert!(
        String::from_utf8_lossy(&receipt.stdout)
            .contains(&format!("for integrated commit {lower_head}")),
        "{}",
        String::from_utf8_lossy(&receipt.stdout)
    );
}

/// Claim: a landed member's export carrying work recorded after its landing
/// imports, judged as following the closure its landing derived. Rejects an
/// import that reads the member's own events alone, where an audit of what
/// shipped reads as post-integration work before the change integrated.
#[test]
fn an_audited_landed_member_imports_with_its_audit() {
    let repo = gated_repo();
    let ((lower, _, _), (upper, _, _)) = stack(&repo);
    repo.arc(&repo.root)
        .args(["land", &lower, &upper])
        .assert()
        .success();
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "auditor")
        .args([
            "audit",
            &lower,
            "--verdict",
            "approved",
            "--body",
            "read it",
        ])
        .assert()
        .success();
    let bundle = repo.home.join("lower.json");
    repo.arc(&repo.root)
        .args(["export", &lower, "--output", bundle.to_str().unwrap()])
        .assert()
        .success();
    let recipient = Repo::new();
    deliver_git_objects(&repo, &recipient);
    let imported = recipient
        .arc(&recipient.root)
        .args(["import", bundle.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(imported.status.success(), "{}", stderr_of(&imported));
    let report = json_stdout_any_status(recipient.arc(&recipient.root).args(["status", &lower]));
    assert_eq!(report["closure"]["outcome"], "integrated", "{report}");
}

/// Claim: `replayed-unread` is derived by a landing and never declared.
/// Rejects a caller asserting the kind by hand, which would name a replay
/// arc never performed.
#[test]
fn replayed_unread_is_never_declared() {
    let repo = gated_repo();
    let (change, _, _) = reviewed_change(&repo, "solo", None);
    for args in [
        vec![
            "debt",
            change.as_str(),
            "--reason",
            "r",
            "--kind",
            "replayed-unread",
        ],
        vec![
            "integrate",
            change.as_str(),
            "--debt",
            "r",
            "--kind",
            "replayed-unread",
        ],
    ] {
        let refused = repo.arc(&repo.root).args(&args).output().unwrap();
        assert!(!refused.status.success(), "{args:?}");
        assert!(
            stderr_of(&refused).contains("replayed-unread is derived, never declared"),
            "{args:?}: {}",
            stderr_of(&refused)
        );
    }
    assert!(status(&repo, &change)["debt"].is_null());
}

/// Two approved changes, each on the target as it is now, both touching
/// their own file.
fn independent(repo: &Repo) -> ((String, PathBuf, String), (String, PathBuf, String)) {
    let first = reviewed_change(repo, "first", None);
    let second = reviewed_change(repo, "second", None);
    (first, second)
}

fn verdict_of(repo: &Repo, change: &str) -> String {
    change_events(repo, change)
        .into_iter()
        .rev()
        .find(|event| event["event_type"] == "verdict-recorded")
        .expect("a verdict")["event_id"]
        .as_str()
        .unwrap()
        .to_string()
}

/// Claim: members that do not stack land composed: each is replayed in
/// landing order onto the head the members before it left, and a member
/// whose exact patchset was approved on another base can land under
/// explicit `--debt`, carrying `replayed-unread` naming that approval, while a member
/// that stands where it lands carries none. Each member's closure is its own
/// range in the composed history. Rejects landing the replayed member on an
/// approval that never read its new base, debt on a member that was not
/// replayed, a rewrite map naming trial commits, and a member whose
/// integrated diff shows another member's work.
#[test]
fn explicit_replay_debt_names_the_context_of_the_replayed_member() {
    let repo = gated_repo();
    let ((first, _, first_head), (second, _, second_head)) = independent(&repo);
    let before = git_out(&repo.root, &["rev-parse", "master"]);

    let carry =
        json_stdout(
            repo.arc(&repo.root)
                .args(["land", &first, &second, "--dry-run", "--json"]),
        );
    assert_eq!(
        carry["members"][1]["replayed_approval"],
        verdict_of(&repo, &second)
    );
    assert!(carry["members"][1]["planned_debt"].is_null());
    assert_eq!(git_out(&repo.root, &["rev-parse", "master"]), before);
    assert!(!repository_events(&repo)
        .iter()
        .any(|event| event["event_type"] == "landing-prepared"));

    let plan = json_stdout(repo.arc(&repo.root).args([
        "land",
        &first,
        &second,
        "--debt",
        "context unread",
        "--dry-run",
        "--json",
    ]));
    assert_eq!(plan["shape"], "composed", "{plan:#}");
    assert_eq!(plan["members"][0]["replayed"], false);
    assert_eq!(plan["members"][1]["replayed"], true);
    assert!(plan["target_after"].is_null(), "{plan:#}");

    let landed = repo
        .arc(&repo.root)
        .args(["land", &first, &second, "--debt", "context unread"])
        .output()
        .unwrap();
    assert!(landed.status.success(), "{}", stderr_of(&landed));
    let after = git_out(&repo.root, &["rev-parse", "master"]);
    assert_ne!(after, second_head);
    assert_eq!(git_out(&repo.root, &["rev-parse", "master^"]), first_head);
    assert_eq!(git_out(&repo.root, &["rev-parse", "HEAD"]), after);

    let first_report = status(&repo, &first);
    assert_eq!(first_report["closure"]["outcome"], "integrated");
    assert_eq!(first_report["closure"]["range_base"], before.as_str());
    assert_eq!(
        first_report["closure"]["integrated_commit"],
        first_head.as_str()
    );
    assert!(first_report["debt"].is_null(), "{first_report}");

    let second_report = status(&repo, &second);
    let closure = &second_report["closure"];
    assert_eq!(closure["outcome"], "integrated", "{second_report}");
    assert_eq!(closure["target_before"], before.as_str());
    assert_eq!(closure["range_base"], first_head.as_str());
    assert_eq!(closure["integrated_commit"], after.as_str());
    assert_eq!(closure["source_head"], second_head.as_str());
    assert_eq!(
        closure["landing"]["attempt"],
        first_report["closure"]["landing"]["attempt"]
    );
    let debt = &second_report["debt"];
    assert_eq!(debt["missing"], "replayed-unread", "{second_report}");
    assert_eq!(
        debt["replayed"]["approval"],
        verdict_of(&repo, &second).as_str()
    );
    assert_eq!(debt["replayed"]["base"], before.as_str());
    assert_eq!(debt["replayed"]["parent"], first_head.as_str());
    assert_eq!(second_report["debt_standing"], "owed", "{second_report}");

    let completion = repository_events(&repo)
        .into_iter()
        .find(|event| event["event_type"] == "landing-completed")
        .unwrap();
    assert_eq!(
        completion["members"][1]["debt"]["replayed"]["approval"],
        verdict_of(&repo, &second).as_str()
    );
    assert!(completion["members"][0]["debt"].is_null());
    assert!(!repository_events(&repo)
        .iter()
        .any(|event| event["event_type"] == "history-rewritten"));
    assert_eq!(
        git_out(&repo.root, &["for-each-ref", "refs/arc/landing"]),
        ""
    );
    let diff = stdout(
        repo.arc(&repo.root)
            .args(["diff", &second, "--integrated", "--stat"]),
    );
    assert!(
        diff.contains("second.txt") && !diff.contains("first.txt"),
        "{diff}"
    );
}

#[test]
fn composed_landing_carries_only_identical_edits() {
    let repo = gated_repo();
    let ((first, _, _), (second, _, _)) = independent(&repo);
    stdout(repo.arc(&repo.root).args(["land", &first, &second]));
    let landed = status(&repo, &second);
    assert_eq!(
        landed["closure"]["authorization"]["replayed_approval"]["kind"], "replayed-identical",
        "{landed}"
    );
    assert_eq!(
        landed["closure"]["authorization"]["verdict_event_id"],
        verdict_of(&repo, &second)
    );
    assert!(landed["debt"].is_null(), "{landed}");

    let original = (1..=20)
        .map(|line| format!("line {line}\n"))
        .collect::<String>();
    repo.commit(&repo.root, "shared.txt", &original, "feat: shared file");
    let (first, first_tree, _) = reviewed_change(&repo, "earlier", None);
    let (second, second_tree, _) = reviewed_change(&repo, "later", None);
    for (change, worktree, before, after) in [
        (&first, &first_tree, "line 1\n", "earlier change\n"),
        (&second, &second_tree, "line 20\n", "later change\n"),
    ] {
        repo.commit(
            worktree,
            "shared.txt",
            &original.replace(before, after),
            "feat: edit shared file",
        );
        stdout(repo.arc(worktree).args(["snapshot", change]));
        stdout(
            repo.arc(worktree)
                .args(["review", change, "--verdict", "approved"]),
        );
    }
    let before = repo.head(&repo.root);
    let refused = repo
        .arc(&repo.root)
        .args(["land", &first, &second])
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(3), "{}", stderr_of(&refused));
    assert!(
        stderr_of(&refused).contains("replayed-unread"),
        "{}",
        stderr_of(&refused)
    );
    assert_eq!(repo.head(&repo.root), before);
    assert!(status(&repo, &first)["closure"].is_null());
    assert!(status(&repo, &second)["closure"].is_null());
}

/// Claim: a `replayed-unread` debt is discharged by a clearing audit of the
/// revision that landed. Rejects an obligation an audit of what landed
/// leaves owed.
#[test]
fn an_audit_of_the_landed_revision_discharges_replayed_unread() {
    let repo = gated_repo();
    let ((first, _, _), (second, _, _)) = independent(&repo);
    repo.arc(&repo.root)
        .args(["land", &first, &second, "--debt", "context unread"])
        .assert()
        .success();
    assert_eq!(status(&repo, &second)["debt_standing"], "owed");
    let audited = repo
        .arc(&repo.root)
        .env("ARC_ACTOR", "auditor")
        .args([
            "audit",
            &second,
            "--verdict",
            "approved",
            "--body",
            "read it landed",
        ])
        .output()
        .unwrap();
    assert!(audited.status.success(), "{}", stderr_of(&audited));
    let report = status(&repo, &second);
    assert_eq!(report["debt_standing"], "discharged", "{report}");
    assert_eq!(
        report["debt"]["discharged_by_event_id"]
            .as_str()
            .map(|id| change_events(&repo, &second)
                .iter()
                .any(|event| event["event_id"] == id
                    && event["event_type"] == "audit-verdict-recorded")),
        Some(true),
        "{report}"
    );
}

/// Claim: a member that conflicts when replayed stops the attempt: nothing
/// closes, the target does not move, and the refusal names the member with
/// `arc rebase`. Rejects resolving a conflict inside a landing, and an
/// attempt that closes the members before the conflict.
#[test]
fn a_member_that_conflicts_on_replay_closes_nothing_and_names_the_rebase() {
    let repo = gated_repo();
    let mut changes = Vec::new();
    for slug in ["left", "right"] {
        let change_id = opened_change_id(&stdout(repo.arc(&repo.root).args(["begin", slug])));
        let worktree = repo.home.join(".worktrees").join(format!("repo-{slug}"));
        repo.commit(
            &worktree,
            "shared.txt",
            &format!("{slug}\n"),
            &format!("feat: {slug}"),
        );
        stdout(repo.arc(&worktree).args(["snapshot", slug]));
        repo.arc(&worktree)
            .args(["review", slug, "--verdict", "approved"])
            .assert()
            .success();
        changes.push(change_id);
    }
    let before = git_out(&repo.root, &["rev-parse", "master"]);
    let refused = repo
        .arc(&repo.root)
        .args(["land", &changes[0], &changes[1], "--debt", "context unread"])
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(11), "{}", stderr_of(&refused));
    assert!(
        stderr_of(&refused).contains(&format!("arc rebase {}", changes[1])),
        "{}",
        stderr_of(&refused)
    );
    assert_eq!(git_out(&repo.root, &["rev-parse", "master"]), before);
    for change in &changes {
        let report = status(&repo, change);
        assert!(report["closure"].is_null(), "{report}");
        assert!(report["pending_landing"].is_null(), "{report}");
    }
    assert!(repository_events(&repo)
        .iter()
        .any(|event| event["event_type"] == "landing-abandoned"));
    assert_eq!(
        git_out(&repo.root, &["for-each-ref", "refs/arc/landing"]),
        ""
    );
}

/// Claim: a composed attempt whose gate fails at the composed head closes
/// nothing and leaves no trace in revision resolution: each member's
/// patchsets read as before, no rewrite map names a trial commit, and the
/// only ref holding the trial head is the pin of the gate evidence that
/// cites it. Rejects publishing the replay's correspondence as a rewrite,
/// which would make every reader follow a member's head to commits that
/// never landed, and a landing pin outliving its attempt.
#[test]
fn a_failed_composed_attempt_leaves_no_trial_commit_in_revision_resolution() {
    let repo = Repo::new();
    repo.redeclare_gates(
        "[gates.alone]\ncommand = \"test ! -f first.txt || test ! -f second.txt\"\n",
    );
    let ((first, _, _), (second, _, _)) = independent(&repo);
    let shown = |change: &str| {
        json_stdout(repo.arc(&repo.root).args(["show", change, "--json"]))["patchsets"].clone()
    };
    let before = [shown(&first), shown(&second)];
    let master = git_out(&repo.root, &["rev-parse", "master"]);
    let failed = repo
        .arc(&repo.root)
        .args(["land", &first, &second, "--debt", "context unread"])
        .output()
        .unwrap();
    assert_eq!(failed.status.code(), Some(5), "{}", stderr_of(&failed));
    let trial = String::from_utf8_lossy(&failed.stdout)
        .lines()
        .find_map(|line| line.strip_prefix("composed: ").map(str::to_string))
        .expect("the attempt composed a head");
    assert_eq!(git_out(&repo.root, &["rev-parse", "master"]), master);
    assert_eq!([shown(&first), shown(&second)], before);
    for change in [&first, &second] {
        assert!(status(&repo, change)["closure"].is_null());
    }
    assert!(!repository_events(&repo)
        .iter()
        .any(|event| event["event_type"] == "history-rewritten"));
    assert_eq!(
        git_out(&repo.root, &["for-each-ref", "refs/arc/landing"]),
        ""
    );
    assert_eq!(
        git_out(
            &repo.root,
            &["for-each-ref", "--format=%(refname)", "--contains", &trial]
        ),
        format!("refs/arc/tree/{second}/landing-{trial}"),
        "a ref other than the evidence pin holds the trial head {trial}"
    );
}

/// Claim: a composed attempt gates in a checkout it owns: a slot it leases
/// when the repository declares `[slots]`, released once the gates ran,
/// and otherwise a worktree of its own, removed afterwards. Rejects gating
/// in a member's checkout, which holds no composed head, and an attempt
/// that keeps its slot or leaves its worktree behind.
#[test]
fn a_composed_attempt_gates_in_a_checkout_it_owns_and_gives_it_back() {
    let repo = gated_repo();
    let ((first, _, _), (second, _, _)) = independent(&repo);
    repo.arc(&repo.root)
        .args(["land", &first, &second, "--debt", "context unread"])
        .assert()
        .success();
    let leftovers: Vec<String> = fs::read_dir(repo.home.join(".worktrees"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains("landing-"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");

    let repo = gated_repo();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/worktrees.toml"),
        "[slots]\nsize = 1\nretain = [\"target\"]\n",
    )
    .unwrap();
    git(&repo.root, &["add", "-A"]);
    git(&repo.root, &["commit", "-m", "test: declare a slot pool"]);
    let ((first, _, _), (second, _, _)) = independent(&repo);
    let landed = repo
        .arc(&repo.root)
        .args(["land", &first, &second, "--debt", "context unread"])
        .output()
        .unwrap();
    assert!(landed.status.success(), "{}", stderr_of(&landed));
    let slot = repo.home.join(".worktrees/repo-slots/slot-01");
    assert!(
        String::from_utf8_lossy(&landed.stdout)
            .contains(&format!("slot: slot-01 at {}", slot.display())),
        "{}",
        String::from_utf8_lossy(&landed.stdout)
    );
    let run = change_events(&repo, &second)
        .into_iter()
        .rev()
        .find(|event| event["event_type"] == "verification-recorded")
        .unwrap();
    assert_eq!(
        run["revision"],
        git_out(&repo.root, &["rev-parse", "master"]).as_str()
    );
    let slots = json_stdout(repo.arc(&repo.root).args(["slots", "status", "--json"]));
    assert!(slots["slots"][0]["lease"].is_null(), "{slots:#}");
    assert_eq!(
        git_out(&slot, &["rev-parse", "HEAD"]),
        git_out(&repo.root, &["rev-parse", "master"])
    );
}

/// Approved changes on the target as it is now, one file each.
fn approved(repo: &Repo, slugs: &[&str]) -> Vec<String> {
    slugs
        .iter()
        .map(|slug| reviewed_change(repo, slug, None).0)
        .collect()
}

fn prepared_parents(repo: &Repo) -> Vec<Option<String>> {
    repository_events(repo)
        .into_iter()
        .filter(|event| event["event_type"] == "landing-prepared")
        .map(|event| event["parent"].as_str().map(str::to_string))
        .collect()
}

/// Claim: a landing whose gate fails splits only when `--max-attempts`
/// allows, between components in halves of their dependency order, each
/// child a new attempt naming its parent; only the members of children that
/// landed close, and every attempt is reported. Without the budget the
/// refusal names the split option and its 2n-1 bound. Rejects closing a
/// member of a failed attempt, exceeding the budget, and a child that does
/// not name the attempt it was split from.
#[test]
fn a_failed_landing_splits_within_its_budget_and_closes_only_what_landed() {
    let repo = Repo::new();
    repo.redeclare_gates("[gates.no-d]\ncommand = \"test ! -f d.txt\"\n");
    let members = approved(&repo, &["a", "b", "c", "d"]);
    let mut args = vec!["land"];
    args.extend(members.iter().map(String::as_str));
    args.extend(["--debt", "context unread"]);

    let alone = repo.arc(&repo.root).args(&args).output().unwrap();
    assert_eq!(alone.status.code(), Some(5), "{}", stderr_of(&alone));
    assert!(
        stderr_of(&alone).contains("--max-attempts") && stderr_of(&alone).contains("at most 7"),
        "{}",
        stderr_of(&alone)
    );
    assert_eq!(prepared_parents(&repo).len(), 1);

    let split = repo
        .arc(&repo.root)
        .args(&args)
        .args(["--max-attempts", "3"])
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&split.stdout).into_owned();
    assert_eq!(split.status.code(), Some(5), "{out}{}", stderr_of(&split));
    assert!(out.contains("landing attempts (3 of at most 3)"), "{out}");
    assert_eq!(out.matches(": landed").count(), 1, "{out}");
    assert!(
        out.contains(&format!("{} {}: landed", members[0], members[1])),
        "{out}"
    );
    for (index, member) in members.iter().enumerate() {
        let report = status(&repo, member);
        assert_eq!(
            report["closure"]["outcome"].as_str(),
            (index < 2).then_some("integrated"),
            "{member}: {report}"
        );
    }
    let parents = prepared_parents(&repo);
    assert_eq!(parents.len(), 4, "{parents:?}");
    assert!(parents[1].is_none());
    assert!(
        parents[2].is_some() && parents[2] == parents[3],
        "{parents:?}"
    );
}

/// Rewrite the running time of each event file in `dir` to what `at`
/// answers for it.
fn retime(dir: &Path, mut at: impl FnMut(&Value) -> Option<u64>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let mut value: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        if let Some(ms) = at(&value) {
            value["invocation_elapsed_ms"] = json!(ms);
            fs::write(&path, json_file_bytes(&value)).unwrap();
        }
    }
}

fn figures(repo: &Repo, change: &str) -> (Value, Value) {
    let gates = json_stdout(repo.arc(&repo.root).args(["gates", "--json"]));
    let row = gates["landing"]["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["change_id"] == change)
        .unwrap()
        .clone();
    let shown = json_stdout(repo.arc(&repo.root).args(["show", change, "--json"]));
    (row, shown["landing_time"].clone())
}

/// Every command that wrote `change`'s events except `command` ran no time.
fn only_command_counts(repo: &Repo, change: &str, command: &Value) {
    retime(
        &repo
            .root
            .join(".git/arc/changes")
            .join(change)
            .join("events"),
        |event| (event["invocation_id"] != *command).then_some(0),
    );
}

/// Claim: a member a split landing closed counts that landing command up to
/// its own completion, less the gate runs the command had recorded by then
/// on any member's ledger, and `arc gates` and `arc show` agree: a failed
/// parent gate of 1s, the prefix gate of 1s and the prefix completion at 4s
/// give the prefix member 2s, whatever the command runs after it. Rejects
/// subtracting the suffix gate the command ran after the member landed,
/// leaving out the parent gate recorded on another member's ledger, and two
/// figures for one landing.
#[test]
fn a_split_landing_counts_each_member_up_to_its_own_completion() {
    let repo = Repo::new();
    repo.redeclare_gates("[gates.no-d]\ncommand = \"test ! -f d.txt\"\n");
    let members = approved(&repo, &["a", "d"]);
    let (a, d) = (&members[0], &members[1]);
    let split = repo
        .arc(&repo.root)
        .env("ARC_TEST_COMMAND_RUN_MS", "1000")
        .env("ARC_TEST_COMMAND_PREPARE_MS", "0")
        .args([
            "land",
            a,
            d,
            "--debt",
            "context unread",
            "--max-attempts",
            "3",
        ])
        .output()
        .unwrap();
    assert_eq!(split.status.code(), Some(5), "{}", stderr_of(&split));
    assert_eq!(status(&repo, a)["closure"]["outcome"], "integrated");
    assert!(status(&repo, d)["closure"].is_null());
    let completion = repository_events(&repo)
        .into_iter()
        .find(|event| event["event_type"] == "landing-completed")
        .unwrap();
    assert_eq!(completion["invocation_gated_ms"], 2000, "{completion}");
    let lander = &completion["invocation_id"];
    retime(&repo.root.join(".git/arc/repository/events"), |event| {
        (event["event_type"] == "landing-completed").then_some(4000)
    });
    retime(
        &repo.root.join(".git/arc/changes").join(a).join("events"),
        |event| (event["invocation_id"] == *lander).then_some(3000),
    );
    only_command_counts(&repo, a, lander);

    let (row, shown) = figures(&repo, a);
    assert_eq!(row["own_ms"], 4000 - 1000 - 1000, "{row}");
    assert_eq!(shown["own_ms"], 2000, "{shown}");
    assert_eq!(shown["gate_ms"], 1000, "{shown}");
}

/// Claim: of changes one `arc integrate` queue integrates, each counts the
/// queue command up to its own integration, less every gate run the command
/// had recorded by then, whichever change it ran for: A's gate of 1s, B's
/// gate of 1s and B's integration at 4s give B 2s, in `arc gates` and
/// `arc show`. Rejects leaving A's gate, recorded on A's ledger, inside B's
/// own time.
#[test]
fn an_integration_queue_counts_each_change_up_to_its_own_integration() {
    let repo = gated_repo();
    let ((first, _, _), (second, _, _)) = stack(&repo);
    let (first, second) = (&first, &second);
    repo.arc(&repo.root)
        .env("ARC_TEST_COMMAND_RUN_MS", "1000")
        .env("ARC_TEST_COMMAND_PREPARE_MS", "0")
        .args(["integrate", first, second])
        .assert()
        .success();
    let integrated = change_events(&repo, second)
        .into_iter()
        .find(|event| event["event_type"] == "change-integrated")
        .unwrap();
    assert_eq!(integrated["invocation_gated_ms"], 2000, "{integrated}");
    let queue = &integrated["invocation_id"];
    retime(
        &repo
            .root
            .join(".git/arc/changes")
            .join(second)
            .join("events"),
        |event| {
            (event["invocation_id"] == *queue).then(|| {
                if event["event_type"] == "change-integrated" {
                    4000
                } else {
                    3000
                }
            })
        },
    );
    only_command_counts(&repo, second, queue);

    let (row, shown) = figures(&repo, second);
    assert_eq!(row["own_ms"], 4000 - 1000 - 1000, "{row}");
    assert_eq!(shown["own_ms"], 2000, "{shown}");
    assert_eq!(shown["gate_ms"], 1000, "{shown}");
}

/// Claim: a change's landing figure comes from its own events alone, so a
/// landing partner whose ledger this store does not hold, as after a
/// member-only import, changes nothing: `arc show` reads as before and both
/// commands state the same figure with and without the partner's history,
/// stamped or not. Rejects `arc show` failing on the absent change, and a
/// figure that depends on another change's ledger.
#[test]
fn a_landing_figure_does_not_need_its_partners_ledger() {
    let repo = gated_repo();
    let ((lower, _, _), (upper, _, _)) = stack(&repo);
    repo.arc(&repo.root)
        .args(["land", &lower, &upper])
        .assert()
        .success();
    let (row, shown) = figures(&repo, &lower);
    assert!(shown["own_ms"].is_u64(), "{shown}");
    assert_eq!(row["own_ms"], shown["own_ms"]);
    fs::remove_dir_all(repo.root.join(".git/arc/changes").join(&upper)).unwrap();
    let text = stdout(repo.arc(&repo.root).args(["show", &lower]));
    assert!(text.contains("## Landing time"), "{text}");
    assert_eq!(figures(&repo, &lower), (row, shown));

    for dir in [
        repo.root.join(".git/arc/repository/events"),
        repo.root
            .join(".git/arc/changes")
            .join(&lower)
            .join("events"),
    ] {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let mut value: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            let object = value.as_object_mut().unwrap();
            for field in [
                "invocation_id",
                "invocation_elapsed_ms",
                "invocation_gated_ms",
            ] {
                object.remove(field);
            }
            fs::write(&path, json_file_bytes(&value)).unwrap();
        }
    }
    let (row, shown) = figures(&repo, &lower);
    assert!(
        shown["own_ms"].is_null() && row["own_ms"].is_null(),
        "{shown}"
    );
}

/// Claim: a landing whose must-land-together components and prerequisites
/// form a cycle once contracted cannot be split, and says so. Rejects a
/// split that separates a component or lands a member before its
/// prerequisite.
#[test]
fn a_contracted_cycle_makes_a_landing_unsplittable() {
    let repo = Repo::new();
    repo.redeclare_gates("[gates.never]\ncommand = \"false\"\n");
    let a = reviewed_change(&repo, "a", None).0;
    let b = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "b",
        "--blocked-by",
        &a,
    ])));
    let b_tree = repo.home.join(".worktrees/repo-b");
    repo.commit(&b_tree, "b.txt", "b\n", "feat: b");
    stdout(repo.arc(&b_tree).args(["snapshot", "b"]));
    repo.arc(&b_tree)
        .args(["review", "b", "--verdict", "approved"])
        .assert()
        .success();
    let c = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "c",
        "--blocked-by",
        &b,
    ])));
    let c_tree = repo.home.join(".worktrees/repo-c");
    repo.commit(&c_tree, "c.txt", "c\n", "feat: c");
    stdout(repo.arc(&c_tree).args(["snapshot", "c"]));
    repo.arc(&c_tree)
        .args(["review", "c", "--verdict", "approved"])
        .assert()
        .success();
    relate(&repo, &a, &c);

    let refused = repo
        .arc(&repo.root)
        .args([
            "land",
            &a,
            &b,
            &c,
            "--debt",
            "context unread",
            "--max-attempts",
            "3",
        ])
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(5), "{}", stderr_of(&refused));
    assert!(
        stderr_of(&refused).contains("unsplittable"),
        "{}",
        stderr_of(&refused)
    );
    assert_eq!(prepared_parents(&repo).len(), 1);
    for change in [&a, &b, &c] {
        assert!(status(&repo, change)["closure"].is_null());
    }
}

/// Grant the publisher `channel` exactly `roles` for the bundle's origin,
/// with the fixture's actor allowed to hold privileged ones.
fn enroll_publisher(receiver: &Repo, bundle: &Path, roles: &[&str]) {
    let value: Value = serde_json::from_slice(&fs::read(bundle).unwrap()).unwrap();
    let source = value["source_replica_id"]
        .as_str()
        .unwrap_or_else(|| value["repository_id"].as_str().unwrap())
        .to_string();
    let origin = value["repository_id"].as_str().unwrap();
    receiver.declare_gates_locally(&format!(
        "[[replica.publishers]]\nprincipal='channel'\nsource_replica_id='{source}'\n\
         [[replica.publishers.origins]]\nreplica_id='{origin}'\nroles={}\nactors=['tester']\n",
        serde_json::to_string(roles).unwrap()
    ));
}

fn import_from_publisher(receiver: &Repo, bundle: &Path) -> std::process::Output {
    use sha2::Digest;
    let digest = hex::encode(sha2::Sha256::digest(fs::read(bundle).unwrap()));
    receiver
        .arc(&receiver.root)
        .args([
            "import",
            bundle.to_str().unwrap(),
            "--publisher",
            "channel",
            "--received-sha256",
            &digest,
        ])
        .output()
        .unwrap()
}

fn export_to(repo: &Repo, change: &str, name: &str) -> PathBuf {
    let bundle = repo.home.join(name);
    repo.arc(&repo.root)
        .args(["export", change, "--output", bundle.to_str().unwrap()])
        .assert()
        .success();
    bundle
}

/// Claim: after a split landing in which one member landed and every
/// attempt holding the other failed, each member exported alone arrives as
/// it left: the landed one integrated via its landing with its own range,
/// the other open with its patchsets untouched. On neither side does any
/// trial commit, or any member's own head, resolve through a rewrite.
/// Rejects an import that leaves a landed member open, and a landing whose
/// trial correspondence leaks into revision resolution on either store.
#[test]
fn a_split_landing_travels_member_by_member_without_its_trial_commits() {
    let repo = Repo::new();
    repo.redeclare_gates("[gates.no-second]\ncommand = \"test ! -f second.txt\"\n");
    let ((first, _, first_head), (second, _, second_head)) = independent(&repo);
    let landed = repo
        .arc(&repo.root)
        .args([
            "land",
            &first,
            &second,
            "--debt",
            "context unread",
            "--max-attempts",
            "3",
        ])
        .output()
        .unwrap();
    let out = String::from_utf8_lossy(&landed.stdout).into_owned();
    assert_eq!(landed.status.code(), Some(5), "{out}{}", stderr_of(&landed));
    let trials: Vec<String> = out
        .lines()
        .filter_map(|line| line.strip_prefix("composed: ").map(str::to_string))
        .collect();
    assert!(!trials.is_empty(), "{out}");
    let attempt = status(&repo, &first)["closure"]["landing"]["attempt"]
        .as_str()
        .expect("first landed via its landing")
        .to_string();
    let second_patchsets =
        json_stdout(repo.arc(&repo.root).args(["show", &second, "--json"]))["patchsets"].clone();

    let no_trial_resolves = |side: &Repo| {
        for revision in trials.iter().chain([&first_head, &second_head]) {
            let resolved = side
                .arc(&side.root)
                .args(["history", "resolve", revision])
                .output()
                .unwrap();
            assert_eq!(
                resolved.status.code(),
                Some(2),
                "{revision} resolved to {}",
                String::from_utf8_lossy(&resolved.stdout)
            );
        }
        assert!(!repository_events(side)
            .iter()
            .any(|event| event["event_type"] == "history-rewritten"));
    };
    no_trial_resolves(&repo);

    let first_bundle = export_to(&repo, &first, "first.json");
    let second_bundle = export_to(&repo, &second, "second.json");
    let recipient = Repo::new();
    deliver_git_objects(&repo, &recipient);
    for bundle in [&first_bundle, &second_bundle] {
        let imported = recipient
            .arc(&recipient.root)
            .args(["import", bundle.to_str().unwrap()])
            .output()
            .unwrap();
        assert!(imported.status.success(), "{}", stderr_of(&imported));
    }
    let closure = status(&recipient, &first)["closure"].clone();
    assert_eq!(closure["outcome"], "integrated", "{closure}");
    assert_eq!(closure["landing"]["attempt"], attempt.as_str(), "{closure}");
    assert_eq!(closure["integrated_commit"], first_head.as_str());
    assert!(status(&recipient, &second)["closure"].is_null());
    assert_eq!(
        json_stdout(
            recipient
                .arc(&recipient.root)
                .args(["show", &second, "--json"])
        )["patchsets"],
        second_patchsets
    );
    no_trial_resolves(&recipient);
}

/// Claim: a completion is admitted with the integration capability alone
/// when it carries no debt, and repeat admission changes nothing; one that
/// carries a member's debt also needs debt-input or waiver, and without it
/// the whole import refuses naming the missing capability, publishing
/// neither the closure nor the obligation. Rejects a completion widening an
/// integration-only publisher's authority to declaring debt.
#[test]
fn a_completion_needs_debt_authority_only_when_it_carries_debt() {
    let repo = gated_repo();
    let ((lower, _, _), (upper, _, _)) = stack(&repo);
    repo.arc(&repo.root)
        .args(["land", &lower, &upper])
        .assert()
        .success();
    let clean = export_to(&repo, &lower, "clean.json");
    let receiver = Repo::new();
    deliver_git_objects(&repo, &receiver);
    enroll_publisher(&receiver, &clean, &["facts", "review-input", "integration"]);
    for _ in 0..2 {
        let imported = import_from_publisher(&receiver, &clean);
        assert!(imported.status.success(), "{}", stderr_of(&imported));
        assert_eq!(
            status(&receiver, &lower)["closure"]["outcome"],
            "integrated"
        );
    }
    let held = change_events(&receiver, &lower).len();
    assert_eq!(held, change_events(&repo, &lower).len());

    let repo = gated_repo();
    let (lower, _, lower_head) = reviewed_change(&repo, "lower", None);
    let upper = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "upper",
        "--base",
        &lower_head,
    ])));
    let upper_tree = repo.home.join(".worktrees/repo-upper");
    repo.commit(&upper_tree, "upper.txt", "upper\n", "feat: upper");
    stdout(repo.arc(&upper_tree).args(["snapshot", "upper"]));
    repo.arc(&repo.root)
        .args([
            "land",
            &lower,
            &upper,
            "--debt",
            "nobody read the upper slice",
        ])
        .assert()
        .success();
    let completion = repository_events(&repo)
        .into_iter()
        .find(|event| event["event_type"] == "landing-completed")
        .unwrap();
    let indebted = export_to(&repo, &upper, "indebted.json");
    let receiver = Repo::new();
    deliver_git_objects(&repo, &receiver);
    enroll_publisher(
        &receiver,
        &indebted,
        &["facts", "review-input", "integration"],
    );
    let refused = import_from_publisher(&receiver, &indebted);
    assert_eq!(refused.status.code(), Some(18), "{}", stderr_of(&refused));
    let stderr = stderr_of(&refused);
    assert!(
        stderr.contains(completion["event_id"].as_str().unwrap())
            && stderr.contains("DebtInput")
            && stderr.contains("Waiver"),
        "{stderr}"
    );
    assert!(!receiver.root.join(".git/arc/changes").exists());

    enroll_publisher(
        &receiver,
        &indebted,
        &["facts", "review-input", "integration", "debt-input"],
    );
    for _ in 0..2 {
        let imported = import_from_publisher(&receiver, &indebted);
        assert!(imported.status.success(), "{}", stderr_of(&imported));
        let report = status(&receiver, &upper);
        assert_eq!(report["closure"]["outcome"], "integrated", "{report}");
        assert_eq!(report["debt"]["missing"], "nothing-read", "{report}");
    }
}

/// Claim: a completion confers integration and never rewrite authority. A
/// composed member whose landing replayed it arrives integrated through a
/// publisher holding no rewrite capability, and none of its original
/// commits resolves to what it landed as; a rewrite map smuggled beside the
/// completion still needs the rewrite capability. Rejects the completion's
/// correspondence standing in for a rewrite the publisher could not record.
#[test]
fn a_completion_confers_integration_never_rewrite_authority() {
    let repo = gated_repo();
    let ((first, _, _), (second, _, second_head)) = independent(&repo);
    repo.arc(&repo.root)
        .args(["land", &first, &second, "--debt", "context unread"])
        .assert()
        .success();
    let landed_as = status(&repo, &second)["closure"]["integrated_commit"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(landed_as, second_head);
    let bundle = export_to(&repo, &second, "second.json");
    let receiver = Repo::new();
    deliver_git_objects(&repo, &receiver);
    let roles = ["facts", "review-input", "integration", "debt-input"];
    enroll_publisher(&receiver, &bundle, &roles);
    let imported = import_from_publisher(&receiver, &bundle);
    assert!(imported.status.success(), "{}", stderr_of(&imported));
    assert_eq!(
        status(&receiver, &second)["closure"]["integrated_commit"],
        landed_as.as_str()
    );
    receiver
        .arc(&receiver.root)
        .args(["history", "resolve", &second_head])
        .assert()
        .code(2);

    let mut value: Value = serde_json::from_slice(&fs::read(&bundle).unwrap()).unwrap();
    let completion = value["repository_events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["event_type"] == "landing-completed")
        .unwrap()
        .clone();
    let mut rewrite = completion.clone();
    let object = rewrite.as_object_mut().unwrap();
    object.retain(|key, _| {
        matches!(
            key.as_str(),
            "schema_version"
                | "event_id"
                | "repository_id"
                | "change_id"
                | "actor"
                | "created_at"
                | "harness"
                | "session"
                | "model"
        )
    });
    object.insert(
        "event_id".into(),
        json!(format!("{}Z", completion["event_id"].as_str().unwrap())),
    );
    object.insert("event_type".into(), json!("history-rewritten"));
    object.insert(
        "mapping".into(),
        json!({ second_head.clone(): landed_as.clone() }),
    );
    object.insert("reason".into(), json!("the landing replayed it"));
    value["repository_events"]
        .as_array_mut()
        .unwrap()
        .push(rewrite);
    refresh_bundle_checksum(&mut value);
    let smuggled = repo.home.join("smuggled.json");
    fs::write(&smuggled, serde_json::to_vec(&value).unwrap()).unwrap();
    let receiver = Repo::new();
    deliver_git_objects(&repo, &receiver);
    enroll_publisher(&receiver, &smuggled, &roles);
    let refused = import_from_publisher(&receiver, &smuggled);
    assert_eq!(refused.status.code(), Some(18), "{}", stderr_of(&refused));
    assert!(
        stderr_of(&refused).contains("Rewrite"),
        "{}",
        stderr_of(&refused)
    );
}

/// Claim: `replayed-unread` arrives only inside a landing's completion. A
/// change ledger declaring it is refused on import, naming the event, with
/// nothing imported; the same member's derived debt travels with its
/// completion. Rejects an import publishing a replay arc never performed.
#[test]
fn an_imported_declaration_of_replayed_unread_is_refused() {
    let repo = gated_repo();
    let ((first, _, _), (second, _, _)) = independent(&repo);
    repo.arc(&repo.root)
        .args(["land", &first, &second, "--debt", "context unread"])
        .assert()
        .success();
    let derived = status(&repo, &second)["debt"].clone();
    assert_eq!(derived["missing"], "replayed-unread", "{derived}");
    let bundle = export_to(&repo, &second, "second.json");

    let mut value: Value = serde_json::from_slice(&fs::read(&bundle).unwrap()).unwrap();
    let mut forged = value["events"][0].clone();
    let object = forged.as_object_mut().unwrap();
    object.retain(|key, _| {
        matches!(
            key.as_str(),
            "schema_version"
                | "event_id"
                | "repository_id"
                | "change_id"
                | "actor"
                | "created_at"
                | "harness"
                | "session"
        )
    });
    object.insert("event_id".into(), json!("ZZZZ-forged-replayed"));
    object.insert("event_type".into(), json!("debt-declared"));
    object.insert("reason".into(), json!("a replay nobody performed"));
    object.insert("patchset_id".into(), json!("ps-01"));
    object.insert("missing".into(), json!("replayed-unread"));
    value["events"].as_array_mut().unwrap().push(forged);
    value["event_count"] = json!(value["events"].as_array().unwrap().len());
    refresh_bundle_checksum(&mut value);
    let forged_bundle = repo.home.join("forged.json");
    fs::write(&forged_bundle, serde_json::to_vec(&value).unwrap()).unwrap();

    let recipient = Repo::new();
    deliver_git_objects(&repo, &recipient);
    let refused = recipient
        .arc(&recipient.root)
        .args(["import", forged_bundle.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!refused.status.success());
    assert!(
        stderr_of(&refused).contains("ZZZZ-forged-replayed")
            && stderr_of(&refused).contains("replayed-unread"),
        "{}",
        stderr_of(&refused)
    );
    assert!(!recipient.root.join(".git/arc/changes").exists());

    let imported = recipient
        .arc(&recipient.root)
        .args(["import", bundle.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(imported.status.success(), "{}", stderr_of(&imported));
    let arrived = status(&recipient, &second)["debt"].clone();
    assert_eq!(arrived["missing"], "replayed-unread", "{arrived}");
    assert_eq!(arrived["replayed"], derived["replayed"], "{arrived}");
}

/// Claim: once a landing has read its frontier for the last time, a
/// relation writer cannot extend the component until the completion is
/// published: it waits on the graph lock and then finds the member closed.
/// A graph-then-change metadata writer waiting beside it forms no lock
/// cycle with the landing's commit. Rejects a must-land-together relation
/// written between a landing's final check and its completion, which would
/// leave an open partner behind a member that landed without it.
#[test]
fn a_relation_written_during_commit_follows_the_completion() {
    let repo = gated_repo();
    let ((lower, _, _), (upper, _, _)) = stack(&repo);
    let (other, _, _) = reviewed_change(&repo, "other", None);
    let mut landing = spawn_arc_at_rendezvous(
        &repo,
        &repo.root,
        &["land", &lower, &upper],
        "landing-revalidated",
        &[],
    );
    let mut relation = spawn_arc_keeping_stderr(
        &repo,
        &repo.root,
        &["metadata", &lower, "--lands-with", &other],
        "session-a",
    );
    let mut ordering = spawn_arc_keeping_stderr(
        &repo,
        &repo.root,
        &["metadata", &other, "--blocked-by", &lower],
        "session-a",
    );
    assert_waiting_on_transition_lock(&mut [&mut relation, &mut ordering]);
    assert!(!repository_events(&repo)
        .iter()
        .any(|event| event["event_type"] == "lands-with-declared"));

    release_lock_wait(&mut landing);
    assert!(wait_for_exit(&mut landing).success());
    let relation_status = wait_for_exit(&mut relation);
    let relation_stderr = child_stderr(&mut relation);
    assert!(!relation_status.success(), "{relation_stderr}");
    assert!(
        wait_for_exit(&mut ordering).success(),
        "{}",
        child_stderr(&mut ordering)
    );

    let events = repository_events(&repo);
    let completion = events
        .iter()
        .position(|event| event["event_type"] == "landing-completed")
        .expect("the landing completed");
    assert!(!events[..completion]
        .iter()
        .any(|event| event["event_type"] == "lands-with-declared"));
    assert!(
        status(&repo, &other)["lands_with"].is_null(),
        "{relation_stderr}"
    );
    assert_eq!(status(&repo, &lower)["closure"]["outcome"], "integrated");
}

/// Claim: a composed attempt interrupted after its replay, before any gate
/// ran, is abandoned by `--recover`, and a second run changes nothing: both
/// members read open and not pending, the target never moved, and neither
/// the composed head's pin nor the intent survives. Interrupted once its
/// target moved, recovery publishes the composed head and releases the
/// same pin. Rejects recovery that keeps a trial head pinned, publishes a
/// replay the target never received, or acts again on a second run.
#[test]
fn recovery_at_the_composed_crash_point_runs_twice_to_the_same_end() {
    for point in ["composed", "applied"] {
        let repo = gated_repo();
        let ((first, _, _), (second, _, _)) = independent(&repo);
        let before = git_out(&repo.root, &["rev-parse", "master"]);
        let crashed = repo
            .arc(&repo.root)
            .env("ARC_TEST_LANDING_CRASH", point)
            .args(["land", &first, &second, "--debt", "context unread"])
            .output()
            .unwrap();
        assert_eq!(
            crashed.status.code(),
            Some(86),
            "{point}: {}",
            stderr_of(&crashed)
        );
        let composed = String::from_utf8_lossy(&crashed.stdout)
            .lines()
            .find_map(|line| line.strip_prefix("composed: ").map(str::to_string))
            .expect("the attempt composed a head");
        let attempt = prepared_attempt(&repo);
        let intent = repo
            .root
            .join(format!(".git/arc/landing-intents/{attempt}.json"));
        assert!(intent.exists(), "{point}");
        assert_ne!(
            git_out(&repo.root, &["for-each-ref", "refs/arc/landing/"]),
            "",
            "{point}: the composed head is pinned while the attempt is pending"
        );
        for change in [&first, &second] {
            assert_eq!(status(&repo, change)["pending_landing"], attempt.as_str());
        }

        let mut after_first = None;
        for run in 0..2 {
            let recovered = repo
                .arc(&repo.root)
                .args(["land", "--recover", &attempt])
                .output()
                .unwrap();
            assert!(
                recovered.status.success(),
                "{point} run {run}: {}",
                stderr_of(&recovered)
            );
            let observed = (
                repository_events(&repo).len(),
                change_events(&repo, &first).len(),
                change_events(&repo, &second).len(),
                git_out(&repo.root, &["rev-parse", "master"]),
            );
            match &after_first {
                None => after_first = Some(observed),
                Some(previous) => assert_eq!(previous, &observed, "{point}: second run acted"),
            }
        }
        let landed = point == "applied";
        assert_eq!(
            git_out(&repo.root, &["rev-parse", "master"]),
            if landed {
                composed.clone()
            } else {
                before.clone()
            },
            "{point}"
        );
        for change in [&first, &second] {
            let report = status(&repo, change);
            assert!(report.get("pending_landing").is_none(), "{point}: {report}");
            assert_eq!(report["closure"].is_null(), !landed, "{point}: {report}");
        }
        assert_eq!(
            git_out(
                &repo.root,
                &[
                    "for-each-ref",
                    "refs/arc/landing/",
                    "refs/arc/landing-applied/"
                ]
            ),
            "",
            "{point}"
        );
        assert!(!intent.exists(), "{point}");
        assert_eq!(
            git_out(
                &repo.root,
                &["status", "--porcelain", "--untracked-files=no"]
            ),
            "",
            "{point}"
        );
    }
}

/// Claim: a slot leased by a landing attempt names that attempt as its
/// holder, and while the attempt is pending neither `arc slots release` nor
/// `arc slots recover` frees it: each refuses naming the attempt and its
/// recovery, which frees the slot. Rejects treating a live attempt as an
/// absent change and freeing the checkout its gates run in.
#[test]
fn a_slot_a_pending_landing_holds_is_not_released_under_it() {
    let repo = Repo::new();
    repo.redeclare_gates(
        "[gates.smoke]\ncommand = \"touch \\\"$HOME/gating\\\"; while ! test -e \\\"$HOME/go\\\"; do sleep 0.05; done; test -f README.md\"\n",
    );
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/worktrees.toml"),
        "[slots]\nsize = 1\nretain = [\"target\"]\n",
    )
    .unwrap();
    git(&repo.root, &["add", "-A"]);
    git(&repo.root, &["commit", "-m", "test: declare a slot pool"]);
    let ((first, _, _), (second, _, _)) = independent(&repo);
    // The lander dies while its gate runs in the slot, as a crash there
    // would leave it: the lease stays with the attempt.
    let mut lander = spawn_arc(
        &repo,
        &repo.root,
        &["land", &first, &second, "--debt", "context unread"],
    );
    let deadline = Instant::now() + HANG_BOUND;
    while !repo.home.join("gating").exists() {
        assert!(Instant::now() < deadline, "the landing never gated");
        thread::sleep(Duration::from_millis(20));
    }
    lander.kill().unwrap();
    lander.wait().unwrap();
    fs::write(repo.home.join("go"), "").unwrap();
    let attempt = prepared_attempt(&repo);

    let lease = |repo: &Repo| {
        json_stdout(repo.arc(&repo.root).args(["slots", "status", "--json"]))["slots"][0].clone()
    };
    while lease(&repo)["in_use"] == true {
        assert!(
            Instant::now() < deadline,
            "the orphaned gate never finished"
        );
        thread::sleep(Duration::from_millis(20));
    }
    let held = lease(&repo);
    assert_eq!(held["lease"]["change_id"], attempt.as_str(), "{held:#}");
    assert_eq!(held["holder"]["state"], "landing-pending", "{held:#}");
    let token = held["lease"]["token"].as_str().unwrap().to_string();
    for verb in ["release", "recover"] {
        let refused = repo
            .arc(&repo.root)
            .args(["slots", verb, "slot-01", "--token", &token])
            .output()
            .unwrap();
        assert!(!refused.status.success(), "{verb}: {}", stderr_of(&refused));
        assert!(
            stderr_of(&refused).contains(&attempt)
                && stderr_of(&refused).contains("arc land --recover"),
            "{verb}: {}",
            stderr_of(&refused)
        );
        assert_eq!(lease(&repo)["lease"]["token"], token.as_str(), "{verb}");
    }

    repo.arc(&repo.root)
        .args(["land", "--recover", &attempt])
        .assert()
        .success();
    assert!(lease(&repo)["lease"].is_null());
}

/// Claim: an audit of a replayed member resolves its extent against the
/// range the landing replayed it as, from the composed parent to the
/// integrated revision, so a whole audit of that range discharges
/// `replayed-unread` and a scoped one stays partial coverage. Rejects
/// resolving the extent against the original patchset, whose base the
/// approval already read and whose diff is not the context the debt owes.
#[test]
fn an_extent_of_a_replayed_member_is_the_range_it_landed_as() {
    let repo = gated_repo();
    let ((first, _, first_head), (second, _, _)) = independent(&repo);
    repo.arc(&repo.root)
        .args(["land", &first, &second, "--debt", "context unread"])
        .assert()
        .success();
    let after = git_out(&repo.root, &["rev-parse", "master"]);
    let audit = |extent: &[&str]| -> String {
        let output = stdout(
            repo.arc(&repo.root)
                .env("ARC_ACTOR", "auditor")
                .args(["audit", &second, "--verdict", "approved"])
                .args(extent),
        );
        output
            .lines()
            .find_map(|line| line.strip_prefix("event: "))
            .unwrap()
            .trim()
            .to_string()
    };
    let extent_of = |event: &str| {
        change_events(&repo, &second)
            .into_iter()
            .find(|recorded| recorded["event_id"] == event)
            .unwrap()["extent"]
            .clone()
    };

    let scoped = audit(&["--extent-paths", "second.txt"]);
    let report = status(&repo, &second);
    assert_eq!(report["debt_standing"], "owed", "{report}");
    assert_eq!(
        report["debt"]["partial_coverage"][0]["reason"], "obligation-extent-not-established",
        "{report}"
    );
    assert_eq!(extent_of(&scoped)["base"], first_head.as_str());

    let whole = audit(&["--extent", "whole"]);
    let extent = extent_of(&whole);
    assert_eq!(extent["base"], first_head.as_str(), "{extent}");
    assert_eq!(extent["revision"], after.as_str(), "{extent}");
    let report = status(&repo, &second);
    assert_eq!(report["debt_standing"], "discharged", "{report}");
    assert_eq!(report["debt"]["discharged_by_event_id"], whole.as_str());
    assert_eq!(report["debt"]["discharge_extent"], "covered", "{report}");

    let assurance = json_stdout(
        repo.arc(&repo.root)
            .args(["query", "--assurance", "--json"]),
    );
    let row = assurance["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["change_id"] == second.as_str())
        .unwrap();
    let coverage_of = |event: &str| {
        row["reads"]
            .as_array()
            .unwrap()
            .iter()
            .find(|read| read["event"] == event)
            .unwrap()["coverage"]
            .clone()
    };
    assert_eq!(coverage_of(&scoped), "partial", "{row}");
    assert_eq!(coverage_of(&whole), "whole", "{row}");
}

/// Claim: an approval of a replayed member's original patchset read the edit,
/// never the context it landed in, so assurance lists it with
/// `counts: false` and coverage `edit-only` and the member stays `owed`
/// until an audit of what landed counts; a member that landed where its
/// approval read it keeps counting that approval. Rejects a landed member
/// reading as assured on an approval nobody made of the landed range, and
/// rejects refusing the approval of a member that was not replayed. Replacing
/// the debt preserves the replayed verdict's coverage and counting status.
#[test]
fn an_approval_of_a_replayed_members_edit_does_not_count_toward_its_assurance() {
    let repo = gated_repo();
    let ((first, _, _), (second, _, _)) = independent(&repo);
    repo.arc(&repo.root)
        .args(["land", &first, &second, "--debt", "context unread"])
        .assert()
        .success();
    let approval = verdict_of(&repo, &second);
    let kept = verdict_of(&repo, &first);
    let row_of = |report: &Value, change: &str| -> Value {
        report["changes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["change_id"] == change)
            .unwrap_or_else(|| panic!("no row for {change} in {report}"))
            .clone()
    };
    let read_of = |row: &Value, event: &str| -> Value {
        row["reads"]
            .as_array()
            .unwrap()
            .iter()
            .find(|read| read["event"] == event)
            .unwrap_or_else(|| panic!("no read {event} in {row}"))
            .clone()
    };
    let assurance = |extra: &[&str]| {
        json_stdout(
            repo.arc(&repo.root)
                .args(["query", "--assurance", "--json"])
                .args(extra),
        )
    };

    let report = assurance(&["--stale"]);
    let row = row_of(&report, &second);
    let read = read_of(&row, &approval);
    assert_eq!(read["counts"], false, "{row}");
    assert_eq!(read["coverage"], "edit-only", "{row}");
    assert_eq!(row["assurance"]["standing"], "owed", "{row}");

    let read = read_of(&row_of(&assurance(&[]), &first), &kept);
    assert_eq!(read["counts"], true, "{read}");
    assert_eq!(read["coverage"], "not-established", "{read}");

    // Replacing the obligation cannot make a verdict on the original edit
    // count as a read of the range that landed.
    repo.arc(&repo.root)
        .args(["debt", &second, "--reason", "landed context remains unread"])
        .assert()
        .success();
    assert!(status(&repo, &second)["debt"]["replayed"].is_null());
    let row = row_of(&assurance(&["--stale"]), &second);
    let read = read_of(&row, &approval);
    assert_eq!(read["counts"], false, "{row}");
    assert_eq!(read["coverage"], "edit-only", "{row}");
    assert_eq!(row["assurance"]["standing"], "owed", "{row}");

    let audited = stdout(repo.arc(&repo.root).env("ARC_ACTOR", "auditor").args([
        "audit",
        &second,
        "--verdict",
        "approved",
    ]));
    let audit = audited
        .lines()
        .find_map(|line| line.strip_prefix("event: "))
        .unwrap()
        .trim()
        .to_string();
    let row = row_of(&assurance(&[]), &second);
    let read = read_of(&row, &audit);
    assert_eq!(read["counts"], true, "{row}");
    assert_eq!(read["coverage"], "not-established", "{row}");
    assert_eq!(read_of(&row, &approval)["counts"], false, "{row}");
}

/// A repository declaring `gate` and a pool of two slots, one leased by an
/// open change that takes no part in any landing, and two independent
/// approved changes whose landing is composed. Returns the bystander and
/// the two members.
fn slotted_landing(gate: &str) -> (Repo, String, (String, String)) {
    let repo = Repo::new();
    repo.redeclare_gates(&format!("[gates.smoke]\ncommand = {gate:?}\n"));
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/worktrees.toml"),
        "[slots]\nsize = 2\nretain = [\"target\"]\n",
    )
    .unwrap();
    git(&repo.root, &["add", "-A"]);
    git(&repo.root, &["commit", "-m", "test: declare a slot pool"]);
    let bystander = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "bystander",
        "--slot",
    ])));
    let ((first, _, _), (second, _, _)) = independent(&repo);
    (repo, bystander, (first, second))
}

fn slot_views(repo: &Repo) -> Vec<Value> {
    json_stdout(repo.arc(&repo.root).args(["slots", "status", "--json"]))["slots"]
        .as_array()
        .unwrap()
        .clone()
}

fn slot_leased_to(repo: &Repo, holder: &str) -> Option<Value> {
    slot_views(repo)
        .into_iter()
        .find(|view| view["lease"]["change_id"] == holder)
}

/// Claim: `arc land --recover` frees the slot lease its attempt holds,
/// whether recovery abandons the attempt or publishes it, leaving that
/// checkout detached where it stands, as integration leaves a change's slot;
/// a slot leased to anything else keeps its lease and token. Rejects a
/// recovered attempt that leaves its lease for the operator to release, and
/// a recovery that frees a lease the attempt does not hold.
#[test]
fn recovery_frees_the_slot_its_attempt_holds_and_no_other() {
    use std::os::fd::AsRawFd;
    for outcome in ["abandoned", "published"] {
        let (repo, bystander, (first, second)) = slotted_landing(
            "touch \"$HOME/gating\"; while ! test -e \"$HOME/go\"; do sleep 0.05; done; test -f README.md",
        );
        let bystanding = slot_leased_to(&repo, &bystander).expect("the bystander holds a slot");
        let land = ["land", &first, &second, "--debt", "context unread"];
        let deadline = Instant::now() + HANG_BOUND;
        let crash: &[(&str, &str)] = if outcome == "abandoned" {
            &[]
        } else {
            &[("ARC_TEST_LANDING_CRASH", "applied")]
        };
        let mut lander = spawn_arc_keeping_stderr_with_env(&repo, &repo.root, &land, crash);
        while !repo.home.join("gating").exists() {
            assert!(Instant::now() < deadline, "the landing never gated");
            thread::sleep(Duration::from_millis(20));
        }
        let attempt = prepared_attempt(&repo);
        let held = slot_leased_to(&repo, &attempt).expect("the attempt holds its gate slot");
        let mut composed = None;
        if outcome == "abandoned" {
            // The lander dies while its gate runs in the slot.
            lander.kill().unwrap();
            lander.wait().unwrap();
            fs::write(repo.home.join("go"), "").unwrap();
        } else {
            // A command still running in the slot when the gate ends keeps
            // the lease with the attempt through its commit; the lander then
            // dies once the target is applied.
            let user =
                fs::File::open(format!("{}.use.lock", held["path"].as_str().unwrap())).unwrap();
            // SAFETY: this test owns the descriptor until `user` drops.
            assert_eq!(
                unsafe { libc::flock(user.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) },
                0
            );
            fs::write(repo.home.join("go"), "").unwrap();
            let exited = wait_for_exit(&mut lander);
            assert_eq!(exited.code(), Some(86), "{}", child_stderr(&mut lander));
            composed = child_stdout(&mut lander)
                .lines()
                .find_map(|line| line.strip_prefix("composed: ").map(str::to_string));
            assert!(composed.is_some());
            drop(user);
        }
        assert_eq!(
            slot_leased_to(&repo, &attempt).map(|view| view["name"].clone()),
            Some(held["name"].clone()),
            "{outcome}: the attempt still holds its slot before recovery"
        );
        while slot_leased_to(&repo, &attempt).unwrap()["in_use"] == true {
            assert!(
                Instant::now() < deadline,
                "the orphaned gate never finished"
            );
            thread::sleep(Duration::from_millis(20));
        }
        let checkout = PathBuf::from(held["path"].as_str().unwrap());
        let head_before = git_out(&checkout, &["rev-parse", "HEAD"]);

        for run in 0..2 {
            let recovered = repo
                .arc(&repo.root)
                .args(["land", "--recover", &attempt])
                .output()
                .unwrap();
            assert!(
                recovered.status.success(),
                "{outcome} run {run}: {}",
                stderr_of(&recovered)
            );
        }
        let landed = !status(&repo, &second)["closure"].is_null();
        assert_eq!(landed, outcome == "published", "{outcome}");
        if let Some(composed) = &composed {
            assert_eq!(&git_out(&repo.root, &["rev-parse", "master"]), composed);
        }

        let released = slot_views(&repo)
            .into_iter()
            .find(|view| view["name"] == held["name"])
            .unwrap();
        assert!(
            released["lease"].is_null(),
            "{outcome}: recovery left the attempt's lease: {released:#}"
        );
        assert!(checkout.exists(), "{outcome}: the checkout is kept");
        assert_eq!(
            git_out(&checkout, &["rev-parse", "HEAD"]),
            head_before,
            "{outcome}: the checkout stays where it stood"
        );
        assert!(
            !Command::new("git")
                .current_dir(&checkout)
                .args(["symbolic-ref", "-q", "HEAD"])
                .status()
                .unwrap()
                .success(),
            "{outcome}: the checkout is detached"
        );
        let untouched = slot_leased_to(&repo, &bystander).expect("the bystander keeps its slot");
        assert_eq!(untouched["name"], bystanding["name"], "{outcome}");
        assert_eq!(
            untouched["lease"]["token"], bystanding["lease"]["token"],
            "{outcome}: another holder's lease is untouched"
        );
    }
}

/// `bundle` with the member `change` of its one landing completion edited
/// by `edit`, written beside it as `name`.
fn forged_completion(
    repo: &Repo,
    bundle: &Path,
    change: &str,
    name: &str,
    edit: impl Fn(&mut Value),
) -> PathBuf {
    let mut value: Value = serde_json::from_slice(&fs::read(bundle).unwrap()).unwrap();
    let completion = value["repository_events"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|event| event["event_type"] == "landing-completed")
        .expect("the bundle carries its completion");
    let member = completion["members"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|member| member["change_id"] == change)
        .unwrap();
    edit(member);
    refresh_bundle_checksum(&mut value);
    let forged = repo.home.join(name);
    fs::write(&forged, serde_json::to_vec(&value).unwrap()).unwrap();
    forged
}

fn import(receiver: &Repo, bundle: &Path) -> std::process::Output {
    receiver
        .arc(&receiver.root)
        .args(["import", bundle.to_str().unwrap()])
        .output()
        .unwrap()
}

/// Claim: import refuses a landing completion that names a member at a
/// patchset, or at a source head, the member's ledger at the receiver does
/// not hold, naming the member and the patchset, and writes nothing. That
/// holds for the change the bundle carries and for another member the
/// receiver already holds. Rejects deriving a closure that claims a
/// patchset the receiver never recorded.
#[test]
fn an_imported_completion_names_only_patchsets_the_receiver_holds() {
    let repo = gated_repo();
    let (first, second) = stack(&repo);
    let (first, second_worktree) = (first.0, second.1.clone());
    let second = second.0;
    let recipient = Repo::new();
    deliver_git_objects(&repo, &recipient);
    let early = export_to(&repo, &second, "second-early.json");
    let imported = import(&recipient, &early);
    assert!(imported.status.success(), "{}", stderr_of(&imported));

    // The second member moves on to a patchset the recipient never sees.
    repo.commit(&second_worktree, "more.txt", "more\n", "feat: more");
    stdout(repo.arc(&second_worktree).args(["snapshot", &second]));
    repo.arc(&second_worktree)
        .args(["review", &second, "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["land", &first, &second])
        .assert()
        .success();
    let first_bundle = export_to(&repo, &first, "first.json");
    let second_bundle = export_to(&repo, &second, "second.json");
    let first_head = git_out(&repo.root, &["rev-parse", "master~2"]);

    let fresh = Repo::new();
    deliver_git_objects(&repo, &fresh);
    let refusals = [
        (
            forged_completion(&repo, &second_bundle, &second, "patchset.json", |member| {
                member["source_patchset_id"] = json!("ps-09")
            }),
            vec![second.as_str(), "ps-09"],
        ),
        (
            forged_completion(&repo, &second_bundle, &second, "head.json", |member| {
                member["source_head"] = json!(first_head)
            }),
            vec![second.as_str(), "ps-02", first_head.as_str()],
        ),
    ];
    for (forged, named) in &refusals {
        let refused = import(&fresh, forged);
        assert!(!refused.status.success(), "{}", forged.display());
        let stderr = stderr_of(&refused);
        assert!(
            named.iter().all(|name| stderr.contains(name)),
            "{named:?}: {stderr}"
        );
        assert!(!fresh.root.join(".git/arc/changes").exists(), "{stderr}");
    }

    // The recipient holds the second member at its first patchset only: a
    // completion closing it at its second refuses until that arrives.
    deliver_git_objects(&repo, &recipient);
    let refused = import(&recipient, &first_bundle);
    assert!(!refused.status.success());
    assert!(
        stderr_of(&refused).contains(&second) && stderr_of(&refused).contains("ps-02"),
        "{}",
        stderr_of(&refused)
    );
    assert!(
        !recipient
            .arc(&recipient.root)
            .args(["status", &first])
            .output()
            .unwrap()
            .status
            .success(),
        "the refused import wrote the first member"
    );
    assert!(status(&recipient, &second)["closure"].is_null());
    for bundle in [&second_bundle, &first_bundle] {
        let imported = import(&recipient, bundle);
        assert!(imported.status.success(), "{}", stderr_of(&imported));
    }
    for change in [&first, &second] {
        assert_eq!(
            status(&recipient, change)["closure"]["outcome"],
            "integrated"
        );
    }
}

/// Claim: a held partner's existing patchset follows admitted signature-only rewrites
/// arriving with another member's completion. Rejects requiring a newer
/// partner patchset merely because its recorded head has a signed successor.
#[test]
fn a_held_partner_follows_rewrites_imported_with_the_completion() {
    let repo = gated_repo();
    let ((lower, lower_tree, old_lower), (upper, upper_tree, _)) = stack(&repo);
    let recipient = Repo::new();
    deliver_git_objects(&repo, &recipient);
    let early = export_to(&repo, &lower, "lower-before-signing.json");
    let imported = import(&recipient, &early);
    assert!(imported.status.success(), "{}", stderr_of(&imported));
    let held = status(&recipient, &lower);
    assert_eq!(held["latest_patchset"]["head"], old_lower);

    let key = repo.home.join("signing-key");
    assert!(Command::new("ssh-keygen")
        .args(["-q", "-t", "ed25519", "-N", "", "-f"])
        .arg(&key)
        .status()
        .unwrap()
        .success());
    git(&repo.root, &["config", "gpg.format", "ssh"]);
    repo.arc(&upper_tree)
        .args(["rewrite", "sign", "--include-shared", "--key"])
        .arg(&key)
        .assert()
        .success();
    let signed_lower = repo.head(&lower_tree);
    assert_ne!(signed_lower, old_lower);
    repo.arc(&repo.root)
        .args(["land", &lower, &upper])
        .assert()
        .success();
    let bundle = export_to(&repo, &upper, "upper-completed.json");
    let value: Value = serde_json::from_slice(&fs::read(&bundle).unwrap()).unwrap();
    let completion = value["repository_events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["event_type"] == "landing-completed")
        .unwrap();
    let partner = completion["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|member| member["change_id"] == lower)
        .unwrap();
    assert_eq!(partner["source_patchset_id"], "ps-01");
    assert_eq!(partner["source_head"], signed_lower);
    deliver_git_objects(&repo, &recipient);
    let refused = import(&recipient, &bundle);
    assert!(!refused.status.success());
    assert!(
        stderr_of(&refused).contains("source head"),
        "{}",
        stderr_of(&refused)
    );
    assert_eq!(
        status(&recipient, &lower)["latest_patchset"]["head"],
        old_lower
    );
    enroll_publisher(
        &recipient,
        &bundle,
        &["facts", "review-input", "integration", "rewrite"],
    );
    for _ in 0..2 {
        let imported = import_from_publisher(&recipient, &bundle);
        assert!(imported.status.success(), "{}", stderr_of(&imported));
        for change in [&lower, &upper] {
            assert_eq!(
                status(&recipient, change)["closure"]["outcome"],
                "integrated"
            );
        }
        let held = status(&recipient, &lower);
        assert_eq!(held["latest_patchset"]["head"], signed_lower);
        assert_eq!(held["closure"]["source_patchset_id"], "ps-01");
        assert_eq!(held["closure"]["source_head"], signed_lower);
    }
}

/// Claim: assurance reads a member landed by replay from the range it
/// landed as, the composed parent to its integrated revision: its live
/// fraction measures those commits at the target and its exposure is read
/// from them, even when nothing holds the commits it was snapshotted as; its
/// authors and an audit's implementers still resolve. Rejects reading the
/// original patchset's `base..head`, whose commits the target never
/// contains.
#[test]
fn assurance_reads_a_replayed_member_from_the_range_it_landed_as() {
    let repo = gated_repo();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/policy.toml"),
        "[danger]\npaths = [\"danger/**\"]\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/policy.toml"]);
    git(&repo.root, &["commit", "-m", "test: declare a danger path"]);
    let (first, _, _) = reviewed_change(&repo, "first", None);
    let second = opened_change_id(&stdout(repo.arc(&repo.root).args(["begin", "second"])));
    let worktree = repo.home.join(".worktrees/repo-second");
    fs::create_dir_all(worktree.join("danger")).unwrap();
    repo.commit(
        &worktree,
        "danger/second.txt",
        "one\ntwo\nthree\n",
        "feat: second\n\nImplemented-by: claude:claude-sonnet-5-5#high",
    );
    stdout(repo.arc(&worktree).args(["snapshot", "second"]));
    repo.arc(&worktree)
        .args(["review", "second", "--verdict", "approved"])
        .assert()
        .success();
    let original = repo.head(&worktree);
    repo.arc(&repo.root)
        .args(["land", &first, &second, "--debt", "context unread"])
        .assert()
        .success();
    assert_eq!(status(&repo, &second)["debt"]["missing"], "replayed-unread");

    // Nothing holds the commits the member was snapshotted as.
    git(
        &repo.root,
        &["worktree", "remove", "--force", worktree.to_str().unwrap()],
    );
    let holding = git_out(
        &repo.root,
        &[
            "for-each-ref",
            "--contains",
            &original,
            "--format=%(refname)",
        ],
    );
    for name in holding.lines().filter(|name| !name.is_empty()) {
        git(&repo.root, &["update-ref", "-d", name]);
    }
    git(&repo.root, &["reflog", "expire", "--expire=now", "--all"]);
    git(&repo.root, &["gc", "--prune=now", "--quiet"]);
    assert!(!Command::new("git")
        .current_dir(&repo.root)
        .args(["cat-file", "-e", &format!("{original}^{{commit}}")])
        .status()
        .unwrap()
        .success());

    // An audit of the landed revision counts, so assurance places the
    // member's authors, and the audit reads them from what it judges.
    let audited = repo
        .arc(&repo.root)
        .env("ARC_ACTOR", "auditor")
        .args(["audit", &second, "--verdict", "approved"])
        .output()
        .unwrap();
    assert!(audited.status.success(), "{}", stderr_of(&audited));
    assert!(
        !stderr_of(&audited).contains("could not read the Implemented-by trailers"),
        "{}",
        stderr_of(&audited)
    );

    // Routing knows no auditor model, so the member stays listed under
    // `--stale`, the view that judges it.
    let report =
        json_stdout(
            repo.arc(&repo.root)
                .args(["query", "--assurance", "--json", "--stale"]),
        );
    let row = report["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["change_id"] == second.as_str())
        .unwrap_or_else(|| panic!("no row for {second} in {report}"))
        .clone();
    let components = &row["assurance"]["components"];
    let live = &components["live_fraction"];
    assert!(live["reason"].is_null(), "{row:#}");
    assert_eq!(live["added"], 3, "{row:#}");
    assert_eq!(live["live"], 3, "{row:#}");
    let exposure = &components["exposure"];
    assert_eq!(exposure["state"], "touched", "{row:#}");
    assert_eq!(exposure["paths"], 1, "{row:#}");
    assert_eq!(
        row["assurance"]["authors"],
        json!(["claude-sonnet-5-5#high"]),
        "{row:#}"
    );
}

/// Claim: `arc cost show --commit` locates every commit a member landed by
/// replay installed on its target to that member, at its place among those
/// commits, and the commits it was snapshotted as still locate to it as the
/// commits the landing replayed. Rejects reading a replayed member's
/// commits from its patchset's `base..head` alone, which leaves every landed
/// commit but the integrated one recorded by no change.
#[test]
fn every_commit_a_replayed_member_landed_as_locates_to_it() {
    let repo = gated_repo();
    let (first, _, _) = reviewed_change(&repo, "first", None);
    let second = opened_change_id(&stdout(repo.arc(&repo.root).args(["begin", "second"])));
    let worktree = repo.home.join(".worktrees/repo-second");
    repo.commit(&worktree, "second-a.txt", "a\n", "feat: second a");
    repo.commit(&worktree, "second-b.txt", "b\n", "feat: second b");
    stdout(repo.arc(&worktree).args(["snapshot", "second"]));
    repo.arc(&worktree)
        .args(["review", "second", "--verdict", "approved"])
        .assert()
        .success();
    let original = git_out(&worktree, &["rev-list", "--reverse", "HEAD~2..HEAD"]);
    repo.arc(&repo.root)
        .args(["land", &first, &second, "--debt", "context unread"])
        .assert()
        .success();
    let landed = git_out(&repo.root, &["rev-list", "--reverse", "master~2..master"]);
    let landed: Vec<&str> = landed.lines().collect();
    assert_eq!(landed.len(), 2);
    assert!(original.lines().all(|commit| !landed.contains(&commit)));

    let located = |commit: &str| {
        let output = repo
            .arc(&repo.root)
            .args(["cost", "show", "--commit", commit, "--json"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{commit}: {}", stderr_of(&output));
        serde_json::from_slice::<Value>(&output.stdout).unwrap()
    };
    for (index, commit) in landed.iter().enumerate() {
        let view = located(commit);
        assert_eq!(view["change"]["id"], second.as_str(), "{view:#}");
        assert_eq!(
            view["position"],
            json!({"index": index + 1, "of": 2}),
            "{view:#}"
        );
        let siblings: Vec<&str> = view["commits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|sibling| sibling["sha"].as_str().unwrap())
            .collect();
        assert_eq!(siblings, landed, "{view:#}");
    }
    for commit in original.lines() {
        let view = located(commit);
        assert_eq!(view["change"]["id"], second.as_str(), "{view:#}");
        assert_eq!(view["position"]["role"], "replayed", "{view:#}");
    }

    // The member's notes go on the commits it landed as.
    repo.arc(&repo.root)
        .args(["cost", "note", &second])
        .assert()
        .success();
    let noted = git_out(&repo.root, &["notes", "--ref=arc-cost", "list"]);
    for commit in &landed {
        assert!(noted.contains(commit), "{commit} is not noted: {noted}");
    }
}

/// Two independent changes, the first approved and the second never
/// reviewed, landed composed with `--debt`: the second is replayed onto the
/// first and owes the review nobody gave. Returns both ids, the first's
/// head and the composed head.
fn unapproved_replayed(repo: &Repo) -> (String, String, String, String) {
    let (first, _, first_head) = reviewed_change(repo, "first", None);
    let second = opened_change_id(&stdout(repo.arc(&repo.root).args(["begin", "second"])));
    let worktree = repo.home.join(".worktrees/repo-second");
    repo.commit(&worktree, "second.txt", "second\n", "feat: second");
    stdout(repo.arc(&worktree).args(["snapshot", "second"]));
    repo.arc(&repo.root)
        .args(["land", &first, &second, "--debt", "nobody reviewed it"])
        .assert()
        .success();
    let after = git_out(&repo.root, &["rev-parse", "master"]);
    (first, second, first_head, after)
}

fn audit_event(repo: &Repo, change: &str, extent: &[&str]) -> String {
    stdout(
        repo.arc(&repo.root)
            .env("ARC_ACTOR", "auditor")
            .args(["audit", change, "--verdict", "approved"])
            .args(extent),
    )
    .lines()
    .find_map(|line| line.strip_prefix("event: "))
    .unwrap()
    .trim()
    .to_string()
}

fn extent_of(repo: &Repo, change: &str, event: &str) -> Value {
    change_events(repo, change)
        .into_iter()
        .find(|recorded| recorded["event_id"] == event)
        .unwrap()["extent"]
        .clone()
}

/// Claim: a member landed by replay without an approval, whose debt is
/// a missing-approval kind and names no replay, resolves an audit's extent,
/// and an extent its debt names, against the range it landed as, from the
/// composed parent to the integrated revision: what shipped. A whole audit
/// of that range discharges the debt, and a debt naming a path of it is
/// discharged by an audit reading that path there. Rejects resolving either
/// against the original patchset, whose base the target never had, which
/// leaves a debt declared on one range uncoverable by an audit of the other.
#[test]
fn an_unapproved_replayed_members_extents_resolve_against_its_landed_range() {
    let repo = gated_repo();
    let (_, second, first_head, after) = unapproved_replayed(&repo);
    let report = status(&repo, &second);
    assert_ne!(report["debt"]["missing"], "replayed-unread", "{report}");
    assert!(report["debt"]["replayed"].is_null(), "{report}");

    let scoped = audit_event(&repo, &second, &["--extent-paths", "second.txt"]);
    let extent = extent_of(&repo, &second, &scoped);
    assert_eq!(extent["base"], first_head.as_str(), "{extent}");
    assert_eq!(extent["revision"], after.as_str(), "{extent}");
    assert_eq!(status(&repo, &second)["debt_standing"], "owed");

    let whole = audit_event(&repo, &second, &["--extent", "whole"]);
    let report = status(&repo, &second);
    assert_eq!(report["debt_standing"], "discharged", "{report}");
    assert_eq!(report["debt"]["discharged_by_event_id"], whole.as_str());
    assert_eq!(report["debt"]["discharge_extent"], "covered", "{report}");

    // A debt declared after the landing names a path of what shipped, and
    // an audit reading that path discharges it.
    let repo = gated_repo();
    let (_, second, first_head, after) = unapproved_replayed(&repo);
    repo.arc(&repo.root)
        .args([
            "debt",
            &second,
            "--reason",
            "second.txt needs a read",
            "--extent-paths",
            "second.txt",
        ])
        .assert()
        .success();
    let report = status(&repo, &second);
    let declared = &report["debt"]["extent"];
    assert_eq!(declared["base"], first_head.as_str(), "{report}");
    assert_eq!(declared["revision"], after.as_str(), "{report}");
    let scoped = audit_event(&repo, &second, &["--extent-paths", "second.txt"]);
    let report = status(&repo, &second);
    assert_eq!(report["debt_standing"], "discharged", "{report}");
    assert_eq!(report["debt"]["discharged_by_event_id"], scoped.as_str());
    assert_eq!(report["debt"]["discharge_extent"], "covered", "{report}");
}

/// Claim: a stack member, which lands as the commits it was snapshotted
/// as, resolves an audit's extent against its patchset's `base..head`.
/// Rejects moving a member whose landed range is its patchset's onto any
/// other subject.
#[test]
fn a_stack_members_extent_is_its_patchset_range() {
    let repo = gated_repo();
    let ((lower, _, lower_head), (upper, worktree, upper_head)) = stack(&repo);
    let _ = worktree;
    repo.arc(&repo.root)
        .args(["land", &lower, &upper])
        .assert()
        .success();
    let whole = audit_event(&repo, &upper, &["--extent", "whole"]);
    let extent = extent_of(&repo, &upper, &whole);
    assert_eq!(extent["base"], lower_head.as_str(), "{extent}");
    assert_eq!(extent["revision"], upper_head.as_str(), "{extent}");
}

/// Two gated repositories (`host` and `ext`) sharing one sandboxed home and
/// workspace registry.
struct CrossRepoFixture {
    base: Repo,
    host: PathBuf,
    ext: PathBuf,
}

impl CrossRepoFixture {
    fn new() -> Self {
        let base = Repo::new();
        let host = base.home.join("host");
        let ext = base.home.join("ext");
        for dir in [&host, &ext] {
            seed("sha1").copy_to(dir);
            fs::create_dir_all(dir.join(".arc")).unwrap();
            fs::write(
                dir.join(".arc/gates.toml"),
                "[gates.smoke]\ncommand = \"test -f README.md\"\n",
            )
            .unwrap();
            git(dir, &["add", ".arc/gates.toml"]);
            git(dir, &["commit", "-q", "-m", "test: declare gates"]);
        }
        Self { base, host, ext }
    }

    fn arc(&self, cwd: &Path) -> AssertCommand {
        self.base.arc(cwd)
    }

    fn open_reviewed(&self, repo_dir: &Path, slug: &str) -> (String, PathBuf, String) {
        let repo_name = repo_dir.file_name().unwrap().to_str().unwrap();
        let change_id = opened_change_id(&stdout(self.arc(repo_dir).args(["begin", slug])));
        let worktree = self
            .base
            .home
            .join(".worktrees")
            .join(format!("{repo_name}-{slug}"));
        self.base.commit(
            &worktree,
            &format!("{slug}.txt"),
            &format!("{slug}\n"),
            &format!("feat: {slug}"),
        );
        stdout(self.arc(&worktree).args(["snapshot", slug]));
        self.arc(&worktree)
            .args(["review", slug, "--verdict", "approved"])
            .assert()
            .success();
        let head = self.base.head(&worktree);
        (change_id, worktree, head)
    }

    fn open_ready(&self, repo_dir: &Path, slug: &str) -> (String, PathBuf, String) {
        let (change_id, worktree, head) = self.open_reviewed(repo_dir, slug);
        self.arc(&worktree)
            .args(["verify", slug, "--all"])
            .assert()
            .success();
        (change_id, worktree, head)
    }

    fn store_format(&self, repo_dir: &Path) -> u64 {
        let cfg: Value =
            serde_json::from_slice(&fs::read(repo_dir.join(".git/arc/config.json")).unwrap())
                .unwrap();
        cfg["schema_version"].as_u64().unwrap()
    }

    fn status(&self, repo_dir: &Path, change: &str) -> Value {
        json_stdout_any_status(self.arc(repo_dir).args(["status", change]))
    }
}

/// Claim: `arc metadata <local> --lands-with <project>::<partner>` records
/// symmetric cross-repo events in both ledgers, stamps `STORE_FORMAT = 15`
/// only when a cross-repo relation is written or imported, refuses prefixing
/// the current repository or duplicating an active relation, and blocks solo
/// integration/check/assert-integrated/single-repo-land (exit 19) from both
/// repositories.
#[test]
fn cross_repo_lands_with_is_symmetric_blocks_both_repos_and_stamps_format_15() {
    let fx = CrossRepoFixture::new();
    let (host_chg, _, host_head) = fx.open_ready(&fx.host, "host-wire");
    let (ext_chg, _, _) = fx.open_ready(&fx.ext, "ext-wire");

    // Ordinary ledgers stay below store format 15 until a cross-repo event is written.
    assert!(
        fx.store_format(&fx.host) < 15,
        "host unexpectedly stamped format 15 before cross-repo write: {}",
        fx.store_format(&fx.host)
    );
    assert!(
        fx.store_format(&fx.ext) < 15,
        "ext unexpectedly stamped format 15 before cross-repo write: {}",
        fx.store_format(&fx.ext)
    );

    // Naming the current repository with `<project>::` is refused.
    let same_repo_prefix = fx
        .arc(&fx.host)
        .args([
            "metadata",
            &host_chg,
            "--lands-with",
            &format!("host::{host_chg}"),
        ])
        .output()
        .unwrap();
    assert!(!same_repo_prefix.status.success());
    assert!(
        stderr_of(&same_repo_prefix).contains("resolves to the current repository"),
        "{}",
        stderr_of(&same_repo_prefix)
    );

    // Declare symmetric cross-repo relation from host -> ext.
    fx.arc(&fx.host)
        .args([
            "metadata",
            &host_chg,
            "--lands-with",
            &format!("ext::{ext_chg}"),
        ])
        .assert()
        .success();

    // Both ledgers now carry store format 15.
    assert_eq!(fx.store_format(&fx.host), 15);
    assert_eq!(fx.store_format(&fx.ext), 15);

    // Duplicate declaration is refused cleanly from either side.
    let dup = fx
        .arc(&fx.ext)
        .args([
            "metadata",
            &ext_chg,
            "--lands-with",
            &format!("host::{host_chg}"),
        ])
        .output()
        .unwrap();
    assert!(!dup.status.success());
    assert!(
        stderr_of(&dup).contains("already lands with"),
        "{}",
        stderr_of(&dup)
    );

    // `arc metadata --json` exposes additive `cross_repo_lands_with`.
    let meta = json_stdout(fx.arc(&fx.host).args(["metadata", &host_chg, "--json"]));
    assert_eq!(meta["schema"], "arc-metadata/1");
    assert_eq!(
        meta["cross_repo_lands_with"][0]["partner_project"], "ext",
        "{meta}"
    );
    assert_eq!(
        meta["cross_repo_lands_with"][0]["partner_change_id"],
        ext_chg.as_str(),
        "{meta}"
    );

    // Both host and ext refuse solo check, integrate, assert-integrated, and solo land with exit 19.
    for (dir, local, partner_proj, partner_chg) in [
        (&fx.host, &host_chg, "ext", &ext_chg),
        (&fx.ext, &ext_chg, "host", &host_chg),
    ] {
        let check = fx.arc(dir).args(["check", local]).output().unwrap();
        assert_eq!(check.status.code(), Some(19), "{}", stderr_of(&check));

        let status = fx.status(dir, local);
        assert_eq!(
            status["lands_with"]["cross_repo_members"][0]["partner_project"], partner_proj,
            "{status}"
        );
        assert_eq!(
            status["lands_with"]["cross_repo_members"][0]["partner_change_id"],
            partner_chg.as_str(),
            "{status}"
        );
        assert_eq!(
            status["lands_with"]["cross_repo_members"][0]["status"], "open",
            "{status}"
        );
        assert_eq!(status["next_action"], "land_together", "{status}");

        let integrate = fx.arc(dir).args(["integrate", local]).output().unwrap();
        assert_eq!(
            integrate.status.code(),
            Some(19),
            "{}",
            stderr_of(&integrate)
        );
        let expected_remedy = format!("arc land {local} {partner_proj}::{partner_chg}");
        assert!(
            stderr_of(&integrate).contains(&expected_remedy),
            "expected remedy {expected_remedy:?} in:\n{}",
            stderr_of(&integrate)
        );

        let solo_land = fx.arc(dir).args(["land", local]).output().unwrap();
        assert_eq!(
            solo_land.status.code(),
            Some(19),
            "{}",
            stderr_of(&solo_land)
        );
        assert!(
            stderr_of(&solo_land).contains(&format!("{partner_proj}::{partner_chg}")),
            "{}",
            stderr_of(&solo_land)
        );
    }

    let asserted = fx
        .arc(&fx.host)
        .args(["close", &host_chg, "--assert-integrated", &host_head])
        .output()
        .unwrap();
    assert!(!asserted.status.success());
    assert!(
        stderr_of(&asserted).contains(&format!("ext::{ext_chg}")),
        "{}",
        stderr_of(&asserted)
    );

    // Exporting and importing a change with a cross-repo lands-with event stamps
    // store format 15 on the receiving ledger too.
    let bundle_path = fx.base.home.join("host-wire.json");
    fx.arc(&fx.host)
        .args([
            "export",
            &host_chg,
            "--output",
            bundle_path.to_str().unwrap(),
        ])
        .assert()
        .success();
    let receiver = Repo::new();
    let pack = fx.base.home.join("host-wire.bundle");
    git(
        &fx.host,
        &["bundle", "create", pack.to_str().unwrap(), "--all"],
    );
    git(
        &receiver.root,
        &["fetch", pack.to_str().unwrap(), "refs/*:refs/imported/*"],
    );
    receiver
        .arc(&receiver.root)
        .args(["begin", "seed", "--no-worktree"])
        .assert()
        .success();
    assert!(
        serde_json::from_slice::<Value>(
            &fs::read(receiver.root.join(".git/arc/config.json")).unwrap()
        )
        .unwrap()["schema_version"]
            .as_u64()
            .unwrap()
            < 15
    );
    receiver
        .arc(&receiver.root)
        .args(["import", bundle_path.to_str().unwrap()])
        .assert()
        .success();
    let receiver_cfg: Value =
        serde_json::from_slice(&fs::read(receiver.root.join(".git/arc/config.json")).unwrap())
            .unwrap();
    assert_eq!(receiver_cfg["schema_version"], 15, "{receiver_cfg}");
}

/// Claim: an abandoned cross-repo partner wedges the local change with exit 19
/// and `withdraw_lands_with`, and `--remove-lands-with --reason` clears both
/// sides and unblocks solo integration.
#[test]
fn cross_repo_wedged_abandoned_partner_and_withdrawal() {
    let fx = CrossRepoFixture::new();
    let (host_chg, _, _) = fx.open_ready(&fx.host, "host-a");
    let (ext_chg, _, _) = fx.open_ready(&fx.ext, "ext-a");

    fx.arc(&fx.host)
        .args([
            "metadata",
            &host_chg,
            "--lands-with",
            &format!("ext::{ext_chg}"),
        ])
        .assert()
        .success();

    // Abandon the partner in ext.
    fx.arc(&fx.ext)
        .args(["close", &ext_chg, "--abandoned"])
        .assert()
        .success();

    let report = fx.status(&fx.host, &host_chg);
    assert_eq!(
        report["lands_with"]["cross_repo_members"][0]["status"], "abandoned",
        "{report}"
    );
    assert_eq!(report["next_action"], "withdraw_lands_with", "{report}");

    let check = fx
        .arc(&fx.host)
        .args(["check", &host_chg])
        .output()
        .unwrap();
    assert_eq!(check.status.code(), Some(19), "{}", stderr_of(&check));

    // Missing --reason is refused.
    fx.arc(&fx.host)
        .args([
            "metadata",
            &host_chg,
            "--remove-lands-with",
            &format!("ext::{ext_chg}"),
        ])
        .assert()
        .failure();

    // Withdraw with reason clears the wedge and allows host integration.
    fx.arc(&fx.host)
        .args([
            "metadata",
            &host_chg,
            "--remove-lands-with",
            &format!("ext::{ext_chg}"),
            "--reason",
            "partner change abandoned",
        ])
        .assert()
        .success();

    fx.arc(&fx.host)
        .args(["integrate", &host_chg])
        .assert()
        .success();
}

/// Claim: when a cross-repo partner repository becomes missing/unreachable,
/// solo checks and integration fail closed with exit 19 naming the partner and
/// withdrawal remedy, and `--remove-lands-with --reason` still succeeds locally
/// so the change is never permanently wedged.
#[test]
fn cross_repo_unreachable_partner_fails_closed_and_allows_local_withdrawal() {
    let fx = CrossRepoFixture::new();
    let (host_chg, _, _) = fx.open_ready(&fx.host, "host-retire");
    let (ext_chg, _, _) = fx.open_ready(&fx.ext, "ext-retire");

    fx.arc(&fx.host)
        .args([
            "metadata",
            &host_chg,
            "--lands-with",
            &format!("ext::{ext_chg}"),
        ])
        .assert()
        .success();

    // Remove the partner repository directory entirely.
    fs::remove_dir_all(&fx.ext).unwrap();

    let report = fx.status(&fx.host, &host_chg);
    assert_eq!(
        report["lands_with"]["cross_repo_members"][0]["status"], "unreachable",
        "{report}"
    );
    assert_eq!(report["next_action"], "withdraw_lands_with", "{report}");

    let integrate = fx
        .arc(&fx.host)
        .args(["integrate", &host_chg])
        .output()
        .unwrap();
    assert_eq!(
        integrate.status.code(),
        Some(19),
        "{}",
        stderr_of(&integrate)
    );
    assert!(
        stderr_of(&integrate).contains(&format!("ext::{ext_chg}")),
        "{}",
        stderr_of(&integrate)
    );
    assert!(
        stderr_of(&integrate).contains("--remove-lands-with"),
        "{}",
        stderr_of(&integrate)
    );

    // Local withdrawal succeeds even with partner directory gone.
    fx.arc(&fx.host)
        .args([
            "metadata",
            &host_chg,
            "--remove-lands-with",
            &format!("ext::{ext_chg}"),
            "--reason",
            "partner repository retired",
        ])
        .assert()
        .success();

    fx.arc(&fx.host)
        .args(["integrate", &host_chg])
        .assert()
        .success();
}

/// Claim: cross-repo `arc land` Phase 1 preflight refuses with zero writes in
/// either repository whenever any partner is not ready (e.g. gates not green),
/// and `--dry-run --json` prints the ordered multi-repo plan without mutating
/// either repository.
#[test]
fn cross_repo_land_preflight_refuses_unready_side_with_zero_writes_and_dry_run_shows_order() {
    let fx = CrossRepoFixture::new();
    let (host_chg, _, _) = fx.open_ready(&fx.host, "host-preflight");
    // Reviewed in ext, but gates not yet verified.
    let (ext_chg, ext_wt, _) = fx.open_reviewed(&fx.ext, "ext-preflight");

    fx.arc(&fx.host)
        .args([
            "metadata",
            &host_chg,
            "--lands-with",
            &format!("ext::{ext_chg}"),
        ])
        .assert()
        .success();

    let host_before = fx.base.head(&fx.host);
    let ext_before = fx.base.head(&fx.ext);

    let dry_fail = fx
        .arc(&fx.host)
        .args(["land", &host_chg, &format!("ext::{ext_chg}"), "--dry-run"])
        .output()
        .unwrap();
    assert_eq!(dry_fail.status.code(), Some(5), "{}", stderr_of(&dry_fail));
    assert!(
        stderr_of(&dry_fail).contains(&format!("ext::{ext_chg}")),
        "{}",
        stderr_of(&dry_fail)
    );

    // Non-dry-run must also refuse with ZERO mutations in either repository.
    let real_fail = fx
        .arc(&fx.host)
        .args(["land", &host_chg, &format!("ext::{ext_chg}")])
        .output()
        .unwrap();
    assert_eq!(
        real_fail.status.code(),
        Some(5),
        "{}",
        stderr_of(&real_fail)
    );
    assert_eq!(fx.base.head(&fx.host), host_before);
    assert_eq!(fx.base.head(&fx.ext), ext_before);
    assert!(fx.status(&fx.host, &host_chg)["closure"].is_null());
    assert!(fx.status(&fx.ext, &ext_chg)["closure"].is_null());

    // Verify ext gates so both sides are ready; dry-run JSON shows declared order.
    fx.arc(&ext_wt)
        .args(["verify", &ext_chg, "--all"])
        .assert()
        .success();

    let plan_host_first = json_stdout(fx.arc(&fx.host).args([
        "land",
        &host_chg,
        &format!("ext::{ext_chg}"),
        "--dry-run",
        "--json",
    ]));
    assert_eq!(plan_host_first["schema"], "arc-multi-repo-landing-plan/1");
    assert_eq!(plan_host_first["repositories"][0]["project"], "host");
    assert_eq!(plan_host_first["repositories"][1]["project"], "ext");
    assert_eq!(fx.base.head(&fx.host), host_before);
    assert_eq!(fx.base.head(&fx.ext), ext_before);

    let plan_ext_first = json_stdout(fx.arc(&fx.host).args([
        "land",
        &format!("ext::{ext_chg}"),
        &host_chg,
        "--dry-run",
        "--json",
    ]));
    assert_eq!(plan_ext_first["repositories"][0]["project"], "ext");
    assert_eq!(plan_ext_first["repositories"][1]["project"], "host");
}

/// Claim: coordinated `arc land <chgA> <projB>::<chgB>` verifies closure under
/// same-repo and cross-repo edges and integrates both repositories in the
/// caller's declared order.
#[test]
fn cross_repo_land_integrates_both_repos_in_declared_order_and_checks_closure() {
    let fx = CrossRepoFixture::new();
    let (host_chg, _, host_head) = fx.open_ready(&fx.host, "host-order");
    let (ext_chg, _, ext_head) = fx.open_ready(&fx.ext, "ext-order");

    fx.arc(&fx.host)
        .args([
            "metadata",
            &host_chg,
            "--lands-with",
            &format!("ext::{ext_chg}"),
        ])
        .assert()
        .success();

    // Add a second local partner in host to verify closure refuses omitting it.
    let (host_companion, _, _) = fx.open_ready(&fx.host, "host-companion");
    fx.arc(&fx.host)
        .args(["metadata", &host_chg, "--lands-with", &host_companion])
        .assert()
        .success();

    let incomplete = fx
        .arc(&fx.host)
        .args(["land", &host_chg, &format!("ext::{ext_chg}")])
        .output()
        .unwrap();
    assert_eq!(
        incomplete.status.code(),
        Some(19),
        "{}",
        stderr_of(&incomplete)
    );
    assert!(
        stderr_of(&incomplete).contains(&host_companion),
        "{}",
        stderr_of(&incomplete)
    );

    // Withdraw the extra local edge so host_chg + ext_chg is closed.
    fx.arc(&fx.host)
        .args([
            "metadata",
            &host_chg,
            "--remove-lands-with",
            &host_companion,
            "--reason",
            "independent change",
        ])
        .assert()
        .success();

    // Land host first, then ext.
    let out = stdout(
        fx.arc(&fx.host)
            .args(["land", &host_chg, &format!("ext::{ext_chg}")]),
    );
    let pos_host = out.find("landed (1/2) host:").expect(&out);
    let pos_ext = out.find("landed (2/2) ext:").expect(&out);
    assert!(pos_host < pos_ext, "{out}");
    assert_eq!(fx.base.head(&fx.host), host_head);
    assert_eq!(fx.base.head(&fx.ext), ext_head);
    assert_eq!(
        fx.status(&fx.host, &host_chg)["closure"]["outcome"],
        "integrated"
    );
    assert_eq!(
        fx.status(&fx.ext, &ext_chg)["closure"]["outcome"],
        "integrated"
    );

    // Land a second pair in explicit reverse order: ext first, then host.
    let (host_2, _, host_2_head) = fx.open_ready(&fx.host, "host-rev");
    let (ext_2, _, ext_2_head) = fx.open_ready(&fx.ext, "ext-rev");
    fx.arc(&fx.host)
        .args([
            "metadata",
            &host_2,
            "--lands-with",
            &format!("ext::{ext_2}"),
        ])
        .assert()
        .success();

    let out_rev = stdout(
        fx.arc(&fx.host)
            .args(["land", &format!("ext::{ext_2}"), &host_2]),
    );
    let pos_ext2 = out_rev.find("landed (1/2) ext:").expect(&out_rev);
    let pos_host2 = out_rev.find("landed (2/2) host:").expect(&out_rev);
    assert!(pos_ext2 < pos_host2, "{out_rev}");
    assert_eq!(fx.base.head(&fx.ext), ext_2_head);
    assert_eq!(fx.base.head(&fx.host), host_2_head);
}

/// Claim: if repo 1 lands in Phase 2 and repo 2 fails at install time (e.g.
/// concurrent target movement), `arc land` prints a partial-landing recovery
/// report naming the landed repo/change/commit, the failing repo/change, and
/// exact recovery commands (`arc rebase` / `arc integrate`), and following that
/// recovery completes repo 2 cleanly because repo 1 is already `integrated`.
#[test]
fn cross_repo_land_partial_failure_prints_recovery_report_and_recovers() {
    let fx = CrossRepoFixture::new();
    let (host_chg, _, host_head) = fx.open_ready(&fx.host, "host-partial");
    let (ext_chg, ext_wt, _) = fx.open_ready(&fx.ext, "ext-partial");

    fx.arc(&fx.host)
        .args([
            "metadata",
            &host_chg,
            "--lands-with",
            &format!("ext::{ext_chg}"),
        ])
        .assert()
        .success();

    let release = fx.base.home.join("release-multi-land");
    let child = fx.base.spawn_arc_piped_with_env(
        &fx.host,
        &["land", &host_chg, &format!("ext::{ext_chg}")],
        &[("ARC_MULTI_LAND_PAUSE", &release)],
    );

    // Wait until host has landed its commit before simulating concurrent
    // target movement in ext.
    let deadline = Instant::now() + Duration::from_secs(30);
    while fx.base.head(&fx.host) != host_head {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for host to land before pause"
        );
        thread::sleep(Duration::from_millis(20));
    }

    // Advance ext's master concurrently while Phase 2 is paused.
    fx.base.commit(
        &fx.ext,
        "concurrent.txt",
        "moved\n",
        "feat: concurrent master advance",
    );
    fs::write(&release, "go\n").unwrap();

    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success());
    let err = stderr_of(&output);
    assert!(err.contains("Partial multi-repo landing"), "{err}");
    assert!(err.contains(&host_chg), "{err}");
    assert!(err.contains(&host_head), "{err}");
    assert!(err.contains(&ext_chg), "{err}");
    assert!(err.contains(&format!("arc rebase {ext_chg}")), "{err}");
    assert!(err.contains(&format!("arc integrate {ext_chg}")), "{err}");

    // Follow recovery in ext: rebase, verify, review/integrate (host is already
    // integrated so cross-repo lands-with is naturally satisfied).
    fx.arc(&ext_wt)
        .args(["rebase", &ext_chg])
        .assert()
        .success();
    fx.arc(&ext_wt)
        .args(["verify", &ext_chg, "--all"])
        .assert()
        .success();
    fx.arc(&fx.ext)
        .args(["integrate", &ext_chg])
        .assert()
        .success();
    assert_eq!(
        fx.status(&fx.ext, &ext_chg)["closure"]["outcome"],
        "integrated"
    );
}

/// Claim: composed `arc land` refuses with exit 24 when a member touches an
/// enforced excluded sibling, and refuses with exit 3 when a member's
/// final-round fixing commit is disqualified by touching a newly entered
/// `[danger]` path.
#[test]
fn composed_landing_respects_siblings_excluded_and_final_round_disqualifiers() {
    // (a) Enforced excluded sibling refuses `arc land` with exit 24.
    let repo = Repo::new();
    fs::write(repo.root.join("ok.txt"), "ok\n").unwrap();
    fs::write(repo.root.join("stable.txt"), "stable\n").unwrap();
    git(&repo.root, &["add", "ok.txt", "stable.txt"]);
    git(&repo.root, &["commit", "-m", "chore: seed land siblings"]);

    let change = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "land-excl",
        "--no-worktree",
    ])));
    let brief = "\
## Ledger
Composed landing exit 24 check.

## Siblings
```siblings
changed ok.txt
unaffected stable.txt -- do not touch
```

## Scope
Edit ok.txt.

## Out of scope
stable.txt.

## Acceptance
Composed land refuses with exit 24 when stable.txt is touched.
";
    stdout(
        repo.arc(&repo.root)
            .args([
                "brief",
                &change,
                "--scaffold",
                "bounded",
                "--body-file",
                "-",
            ])
            .write_stdin(brief),
    );
    fs::write(repo.root.join("ok.txt"), "ok edited\n").unwrap();
    fs::write(repo.root.join("stable.txt"), "touched\n").unwrap();
    git(&repo.root, &["add", "ok.txt", "stable.txt"]);
    git(&repo.root, &["commit", "-m", "feat: touch excluded"]);
    stdout(repo.arc(&repo.root).args(["snapshot", &change]));
    stdout(
        repo.arc(&repo.root)
            .args(["review", &change, "--verdict", "approved"]),
    );
    repo.arc(&repo.root)
        .args(["land", &change])
        .assert()
        .code(24);

    // (b) Final-round fixing commit touching a newly entered [danger] path refuses `arc land` with exit 3.
    let repo2 = Repo::new();
    fs::create_dir_all(repo2.root.join(".arc")).unwrap();
    fs::create_dir_all(repo2.root.join("danger")).unwrap();
    fs::write(
        repo2.root.join(".arc/policy.toml"),
        "[review]\nrounds = 1\n\n[danger]\npaths = [\"danger/**\"]\n",
    )
    .unwrap();
    fs::write(repo2.root.join("work.txt"), "v0\n").unwrap();
    fs::write(repo2.root.join("danger/auth.txt"), "auth\n").unwrap();
    git(
        &repo2.root,
        &["add", ".arc/policy.toml", "work.txt", "danger/auth.txt"],
    );
    git(&repo2.root, &["commit", "-m", "chore: seed danger land"]);
    let change2 = opened_change_id(&stdout(repo2.arc(&repo2.root).args([
        "begin",
        "land-danger-fix",
        "--no-worktree",
    ])));
    repo2.commit(&repo2.root, "work.txt", "v1\n", "feat: safe edit");
    stdout(repo2.arc(&repo2.root).args(["snapshot", &change2]));
    let review = stdout(
        repo2
            .arc(&repo2.root)
            .env("ARC_ACTOR", "reviewer")
            .args([
                "review",
                &change2,
                "--verdict",
                "changes-requested",
                "--cause",
                "executor",
                "--findings-json",
                "-",
            ])
            .write_stdin(r#"[{"summary":"Fix","severity":"major","blocking":true}]"#),
    );
    let finding = review
        .lines()
        .find_map(|line| line.strip_prefix("finding: "))
        .unwrap();
    fs::write(repo2.root.join("work.txt"), "v2\n").unwrap();
    fs::write(repo2.root.join("danger/auth.txt"), "auth touched\n").unwrap();
    git(&repo2.root, &["add", "work.txt", "danger/auth.txt"]);
    git(&repo2.root, &["commit", "-m", "fix: enter danger path"]);
    stdout(repo2.arc(&repo2.root).args([
        "resolve", &change2, finding, "--status", "resolved", "--commit", "HEAD",
    ]));
    stdout(repo2.arc(&repo2.root).args(["snapshot", &change2]));
    repo2
        .arc(&repo2.root)
        .args(["land", &change2])
        .assert()
        .code(3);
}

/// Claim: `arc land` records monotonic stage timings once on `landing-completed`
/// (shared across members without double-counting), distinguishes fresh gate
/// execution from reuse and preparation from run time, merges concurrent
/// parallel gate intervals without inflating totals, captures pre-publication
/// checkout hooks while refusing hook failure cleanly, keeps split child
/// receipts separate, and preserves `ref_update` gaps on interrupted recovery
/// before `applied`.
#[test]
fn land_stage_timings_cover_execution_reuse_parallel_hooks_split_and_recovery() {
    use std::os::unix::fs::PermissionsExt;

    // 1. Fresh execution (with preparation) vs reuse, shared across a 2-member stack.
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/gates.toml"),
        "[gates.smoke]\ncommand = \"sleep 0.12\"\n",
    )
    .unwrap();
    fs::write(
        repo.root.join(".arc/worktrees.toml"),
        "[prepare]\ncommand = 'sleep 0.15'\ntimeout = '5s'\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc"]);
    git(
        &repo.root,
        &["commit", "-m", "test: declare gates and prepare"],
    );
    let (a, _, a_head) = reviewed_change(&repo, "stack-a", None);
    let (b, _, _) = reviewed_change(&repo, "stack-b", Some(&a_head));
    repo.arc(&repo.root)
        .args(["land", &a, &b])
        .assert()
        .success();
    let completions: Vec<Value> = repository_events(&repo)
        .into_iter()
        .filter(|e| e["event_type"] == "landing-completed")
        .collect();
    assert_eq!(completions.len(), 1);
    let stages = &completions[0]["stage_timings"];
    assert_eq!(stages["verification"]["kind"], "executed", "{stages}");
    assert_eq!(stages["verification"]["executed_gates"], 1, "{stages}");
    assert_eq!(stages["verification"]["reused_gates"], 0, "{stages}");
    assert!(
        stages["verification"]["run_ms"].as_u64().unwrap() >= 100,
        "fresh execution run_ms missing: {stages}"
    );
    assert!(
        stages["verification"]["prepare_ms"].as_u64().unwrap() >= 100,
        "preparation time not separated: {stages}"
    );
    assert!(stages["lock_wait"]["elapsed_ms"].is_u64(), "{stages}");
    assert!(stages["ref_update"]["elapsed_ms"].is_u64(), "{stages}");
    assert!(stages.get("push").is_none(), "{stages}");
    // Both members share the exact same landing receipt & attempt (no double counting).
    let show_a = json_stdout(repo.arc(&repo.root).args(["show", &a, "--json"]));
    let show_b = json_stdout(repo.arc(&repo.root).args(["show", &b, "--json"]));
    assert_eq!(show_a["closure"]["stage_timings"], *stages);
    assert_eq!(show_b["closure"]["stage_timings"], *stages);
    assert_eq!(
        show_a["closure"]["landing"]["attempt"],
        show_b["closure"]["landing"]["attempt"]
    );

    // 2. Reuse: pre-verified stack head records `kind: "reused"` with `run_ms == 0`.
    let repo_reuse = gated_repo();
    let (r1, _, r1_head) = reviewed_change(&repo_reuse, "reuse-a", None);
    let (r2, r2_wt, _) = reviewed_change(&repo_reuse, "reuse-b", Some(&r1_head));
    repo_reuse
        .arc(&r2_wt)
        .args(["verify", &r2, "--all"])
        .assert()
        .success();
    repo_reuse
        .arc(&repo_reuse.root)
        .args(["land", &r1, &r2])
        .assert()
        .success();
    let reuse_completion = repository_events(&repo_reuse)
        .into_iter()
        .find(|e| e["event_type"] == "landing-completed")
        .unwrap();
    let reuse_stages = &reuse_completion["stage_timings"];
    assert_eq!(
        reuse_stages["verification"]["kind"], "reused",
        "{reuse_stages}"
    );
    assert_eq!(
        reuse_stages["verification"]["executed_gates"], 0,
        "{reuse_stages}"
    );
    assert_eq!(
        reuse_stages["verification"]["reused_gates"], 1,
        "{reuse_stages}"
    );
    assert_eq!(reuse_stages["verification"]["run_ms"], 0, "{reuse_stages}");
    assert!(
        reuse_stages["ref_update"]["elapsed_ms"].is_u64(),
        "{reuse_stages}"
    );

    // 3. Parallel concurrent checks do NOT inflate total stage wall time.
    let repo_par = Repo::new();
    repo_par.redeclare_gates(
        "[gates.pa]\ncommand = 'sleep ${GATE_SLEEP:-0}'\nconcurrent = true\nbudget = '10s'\ntimeout = '5s'\n\
         [gates.pb]\ncommand = 'sleep ${GATE_SLEEP:-0}'\nconcurrent = true\nbudget = '10s'\ntimeout = '5s'\n",
    );
    let (p1, p1_wt, _) = reviewed_change(&repo_par, "par-one", None);
    repo_par
        .arc(&p1_wt)
        .args(["gates", "measure", "--concurrent"])
        .assert()
        .success()
        .stdout(predicates::str::contains("concurrent batch accepted"));
    repo_par
        .arc(&repo_par.root)
        .env("GATE_SLEEP", "0.35")
        .args(["land", &p1])
        .assert()
        .success();
    let par_completion = repository_events(&repo_par)
        .into_iter()
        .find(|e| e["event_type"] == "landing-completed")
        .unwrap();
    let par_verif = &par_completion["stage_timings"]["verification"];
    assert_eq!(par_verif["kind"], "executed", "{par_verif}");
    assert_eq!(par_verif["executed_gates"], 2, "{par_verif}");
    let stage_run_ms = par_verif["run_ms"].as_u64().unwrap();
    let stage_span_ms = par_verif["span"]["elapsed_ms"].as_u64().unwrap();
    let par_show = json_stdout(repo_par.arc(&repo_par.root).args(["show", &p1, "--json"]));
    let indiv_sum: u64 = par_show["verifications"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v["run_ms"].as_u64())
        .sum();
    assert!(
        indiv_sum >= 600,
        "each concurrent gate should run >=300ms: sum={indiv_sum}"
    );
    assert!(
        stage_run_ms >= 300 && stage_run_ms < indiv_sum - 150,
        "concurrent intervals inflated verification.run_ms: stage_run_ms={stage_run_ms}, indiv_sum={indiv_sum}, {par_verif}"
    );
    assert!(
        stage_run_ms <= stage_span_ms + 5,
        "stage run_ms exceeded wall span: {par_verif}"
    );

    // 4. Pre-publication checkout hook measured on composed landing, and hook failure aborts cleanly.
    let repo_hook = gated_repo();
    let (h1, _, _) = reviewed_change(&repo_hook, "hook-a", None);
    let (h2, _, _) = reviewed_change(&repo_hook, "hook-b", None);
    let hook_path = repo_hook.root.join(".git/hooks/post-checkout");
    // Failing hook aborts composed landing cleanly with no LandingCompleted.
    fs::write(&hook_path, "#!/bin/sh\nexit 1\n").unwrap();
    fs::set_permissions(&hook_path, fs::Permissions::from_mode(0o755)).unwrap();
    let before_head = git_out(&repo_hook.root, &["rev-parse", "master"]);
    repo_hook
        .arc(&repo_hook.root)
        .args(["land", &h1, &h2, "--debt", "hook failure test"])
        .assert()
        .failure();
    assert_eq!(
        git_out(&repo_hook.root, &["rev-parse", "master"]),
        before_head
    );
    assert!(
        !repository_events(&repo_hook)
            .iter()
            .any(|e| e["event_type"] == "landing-completed"),
        "failed hook must not publish landing-completed"
    );
    // Succeeding slow hook records its monotonic span in `stage_timings.hooks`.
    fs::write(&hook_path, "#!/bin/sh\nsleep 0.15\n").unwrap();
    fs::set_permissions(&hook_path, fs::Permissions::from_mode(0o755)).unwrap();
    repo_hook
        .arc(&repo_hook.root)
        .args(["land", &h1, &h2, "--debt", "hook success test"])
        .assert()
        .success();
    let hook_completion = repository_events(&repo_hook)
        .into_iter()
        .find(|e| e["event_type"] == "landing-completed")
        .unwrap();
    let hook_stages = &hook_completion["stage_timings"];
    assert!(
        hook_stages["hooks"]["elapsed_ms"].as_u64().unwrap() >= 120,
        "pre-publication checkout hook not measured: {hook_stages}"
    );
    assert!(
        hook_stages["ref_update"]["elapsed_ms"].is_u64(),
        "{hook_stages}"
    );
    assert!(hook_stages.get("push").is_none(), "{hook_stages}");

    // 5. Split landing: prefix child records its own receipt without failing parent contamination.
    let repo_split = Repo::new();
    repo_split.redeclare_gates("[gates.no-d]\ncommand = \"test ! -f d.txt\"\n");
    let (sa, _, _) = reviewed_change(&repo_split, "a", None);
    let (sd, _, _) = reviewed_change(&repo_split, "d", None);
    let split = repo_split
        .arc(&repo_split.root)
        .args([
            "land",
            &sa,
            &sd,
            "--debt",
            "split timing",
            "--max-attempts",
            "3",
        ])
        .output()
        .unwrap();
    assert_eq!(split.status.code(), Some(5), "{}", stderr_of(&split));
    let split_completions: Vec<Value> = repository_events(&repo_split)
        .into_iter()
        .filter(|e| e["event_type"] == "landing-completed")
        .collect();
    assert_eq!(split_completions.len(), 1);
    let split_stages = &split_completions[0]["stage_timings"];
    assert_eq!(
        split_stages["verification"]["executed_gates"], 1,
        "{split_stages}"
    );
    assert!(
        split_stages["ref_update"]["elapsed_ms"].is_u64(),
        "{split_stages}"
    );
    assert_eq!(
        json_stdout(
            repo_split
                .arc(&repo_split.root)
                .args(["show", &sa, "--json"])
        )["closure"]["stage_timings"],
        *split_stages
    );

    // 6. Interrupted landing recovery preserves `ref_update` gap when crashed at `moved`,
    // and preserves recorded `ref_update` when crashed at `applied`.
    for (phase, expect_ref_update) in [("moved", false), ("applied", true)] {
        let repo_crash = gated_repo();
        let (c1, _, c1_head) = reviewed_change(&repo_crash, "crash-a", None);
        let (c2, _, _) = reviewed_change(&repo_crash, "crash-b", Some(&c1_head));
        let crashed = repo_crash
            .arc(&repo_crash.root)
            .env("ARC_TEST_LANDING_CRASH", phase)
            .args(["land", &c1, &c2])
            .output()
            .unwrap();
        assert_eq!(crashed.status.code(), Some(86), "{}", stderr_of(&crashed));
        let attempt = String::from_utf8_lossy(&crashed.stdout)
            .lines()
            .find_map(|line| line.strip_prefix("landing: "))
            .unwrap()
            .to_string();
        repo_crash
            .arc(&repo_crash.root)
            .args(["land", "--recover", &attempt])
            .assert()
            .success();
        let rec_completion = repository_events(&repo_crash)
            .into_iter()
            .find(|e| e["event_type"] == "landing-completed")
            .unwrap();
        let rec_stages = &rec_completion["stage_timings"];
        assert!(
            rec_stages["lock_wait"]["elapsed_ms"].is_u64(),
            "{phase}: {rec_stages}"
        );
        assert!(
            rec_stages["verification"]["span"]["elapsed_ms"].is_u64(),
            "{phase}: {rec_stages}"
        );
        assert_eq!(
            rec_stages.get("ref_update").is_some(),
            expect_ref_update,
            "crash at {phase}: {rec_stages}"
        );
    }
}
