use super::common::*;

const MODEL_A: &str = "gpt-6.1-sol#xhigh";
const MODEL_B: &str = "claude-opus-5-5#high";
const MODEL_C: &str = "gemini-4.1-pro#high";
const IMPLEMENTER_A: &str = "codex:gpt-6.1-sol#xhigh";
const REVIEWER_B: &str = "Lead-B";

fn policy(forbid_self_approval: bool) -> Repo {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/policy.toml"),
        format!("[policy]\nforbid_self_approval = {forbid_self_approval}\n"),
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/policy.toml"]);
    git(&repo.root, &["commit", "-m", "policy"]);
    repo
}

fn plan_naming_lead(repo: &Repo) -> String {
    let body = "# Roles plan\nplanned-by: {\"actor\":\"Lead-B\",\"harness\":\"claude\",\"model\":\"claude-opus-5-5#high\"}\n\nDo the work.\n";
    let output = stdout(
        repo.arc(&repo.root)
            .env("ARC_ACTOR", "Plan-Author")
            .args(["journal", "plan", "review-role-plan", "--body-file", "-"])
            .write_stdin(body),
    );
    Path::new(output.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string()
}

fn begin_with_plan(repo: &Repo, slug: &str, plan: &str) -> PathBuf {
    stdout(repo.arc(&repo.root).args(["begin", slug]));
    let brief = repo.home.join(format!("{slug}-brief.md"));
    fs::write(&brief, "Do it as planned.\n").unwrap();
    repo.arc(&repo.root)
        .env("ARC_ACTOR", REVIEWER_B)
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", MODEL_B)
        .args([
            "brief",
            slug,
            "--plan-ref",
            plan,
            "--plan-slice",
            "one",
            "--body-file",
            brief.to_str().unwrap(),
        ])
        .assert()
        .success();
    repo.home.join(".worktrees").join(format!("repo-{slug}"))
}

fn status(repo: &Repo, slug: &str) -> serde_json::Value {
    json_stdout(repo.arc(&repo.root).args(["status", slug, "--json"]))
}

fn debt(repo: &Repo, slug: &str) -> serde_json::Value {
    status(repo, slug)["debt"].clone()
}

#[test]
fn a_planner_and_orchestrator_can_clear_work_implemented_for_another_model() {
    let repo = policy(true);
    let plan = plan_naming_lead(&repo);
    let worktree = begin_with_plan(&repo, "role-cleared", &plan);
    repo.commit(&worktree, "work.txt", "work\n", "feat: work");
    stdout(
        repo.arc(&worktree)
            .env("ARC_ACTOR", REVIEWER_B)
            .env("ARC_HARNESS", "claude")
            .env("ARC_MODEL", MODEL_B)
            .args(["snapshot", "role-cleared", "--on-behalf-of", IMPLEMENTER_A]),
    );
    repo.arc(&worktree)
        .env("ARC_ACTOR", REVIEWER_B)
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", MODEL_B)
        .args(["review", "role-cleared", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .env("ARC_ACTOR", REVIEWER_B)
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", MODEL_B)
        .args(["land", "role-cleared", "--debt", "a deeper read is owed"])
        .assert()
        .success();

    let before = debt(&repo, "role-cleared");
    assert_eq!(before["standing"], "owed", "{before}");
    assert_eq!(
        before["production"]["implementer"]["model"], MODEL_A,
        "{before}"
    );
    assert_eq!(
        before["production"]["orchestrator"]["actor"], REVIEWER_B,
        "{before}"
    );

    let output = stdout(
        repo.arc(&repo.root)
            .env("ARC_ACTOR", REVIEWER_B)
            .env("ARC_HARNESS", "claude")
            .env("ARC_MODEL", MODEL_B)
            .args(["audit", "role-cleared", "--verdict", "approved"]),
    );
    assert!(output.contains("debt discharged"), "{output}");
    let after = status(&repo, "role-cleared");
    assert_eq!(after["debt_outstanding"], false, "{after}");
    assert_eq!(
        after["audit_verdicts"][0]["held_roles"],
        serde_json::json!(["planner", "orchestrator"]),
        "{after}"
    );
}

/// Claim: an audit by the model that produced a change never discharges its
/// independent-review debt, even when the commits' Implemented-by trailers name
/// another implementer: the debt stays owed and the trailers are shown beside
/// it. Rejects trailers overriding the recorded producer when independence is
/// judged.
#[test]
fn an_implementer_can_never_clear_its_own_work_even_when_trailers_disagree() {
    let repo = policy(false);
    stdout(repo.arc(&repo.root).args(["begin", "role-refused"]));
    let worktree = repo.home.join(".worktrees/repo-role-refused");
    repo.commit(
        &worktree,
        "work.txt",
        "work\n",
        "feat: work\n\nImplemented-by: codex:gpt-6.1-sol#low",
    );
    stdout(
        repo.arc(&worktree)
            .env("ARC_ACTOR", REVIEWER_B)
            .env("ARC_HARNESS", "claude")
            .env("ARC_MODEL", MODEL_B)
            .args(["snapshot", "role-refused"]),
    );
    repo.arc(&worktree)
        .env("ARC_ACTOR", REVIEWER_B)
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", MODEL_B)
        .args(["review", "role-refused", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .env("ARC_ACTOR", REVIEWER_B)
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", MODEL_B)
        .args([
            "land",
            "role-refused",
            "--debt",
            "an independent read is owed",
        ])
        .assert()
        .success();

    let output = repo
        .arc(&repo.root)
        .env("ARC_ACTOR", "Auditor-X")
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", MODEL_B)
        .args(["audit", "role-refused", "--verdict", "approved"])
        .assert()
        .success()
        .stderr(predicates::str::contains("independent"))
        .get_output()
        .clone();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("still owes"), "{text}");
    let after = debt(&repo, "role-refused");
    assert_eq!(after["standing"], "owed", "{after}");
    assert!(after["discharged_by"].is_null(), "{after}");
    assert_eq!(
        after["production"]["trailer_implementers"],
        serde_json::json!(["codex:gpt-6.1-sol#low"]),
        "{after}"
    );
    let show = stdout(repo.arc(&repo.root).args(["show", "role-refused"]));
    assert!(
        show.contains("Implemented-by trailers: codex:gpt-6.1-sol#low"),
        "{show}"
    );
}

#[test]
fn a_rebased_snapshot_keeps_its_author_and_lists_the_landing_session_as_integrator() {
    let repo = policy(true);
    stdout(repo.arc(&repo.root).args(["begin", "role-rebased"]));
    let worktree = repo.home.join(".worktrees/repo-role-rebased");
    repo.commit(&worktree, "work.txt", "work\n", "feat: work");
    stdout(
        repo.arc(&worktree)
            .env("ARC_ACTOR", "Author-A")
            .env("ARC_HARNESS", "codex")
            .env("ARC_MODEL", MODEL_A)
            .args(["snapshot", "role-rebased"]),
    );
    let original = repo.head(&worktree);

    repo.commit(&repo.root, "target.txt", "target\n", "chore: target moves");
    repo.arc(&repo.root)
        .env("ARC_ACTOR", REVIEWER_B)
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", MODEL_B)
        .args(["rebase", "role-rebased"])
        .assert()
        .success();
    let rebased = status(&repo, "role-rebased");
    assert_ne!(rebased["latest_patchset"]["head"], original, "{rebased}");
    assert_eq!(rebased["latest_patchset"]["actor"], REVIEWER_B, "{rebased}");
    assert_eq!(
        rebased["latest_patchset"]["on_behalf_of"], "Author-A",
        "{rebased}"
    );
    assert_eq!(
        rebased["review_subject"]["effective_author"], "Author-A",
        "{rebased}"
    );

    repo.arc(&worktree)
        .env("ARC_ACTOR", REVIEWER_B)
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", MODEL_B)
        .args(["review", "role-rebased", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .env("ARC_ACTOR", REVIEWER_B)
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", MODEL_B)
        .args([
            "land",
            "role-rebased",
            "--debt",
            "an independent read is owed",
        ])
        .assert()
        .success();

    let after = debt(&repo, "role-rebased");
    assert_eq!(
        after["production"]["implementer"]["actor"], "Author-A",
        "{after}"
    );
    assert_eq!(
        after["production"]["integrator"]["actor"], REVIEWER_B,
        "{after}"
    );
    assert_eq!(
        status(&repo, "role-rebased")["review_subject"]["contributors"],
        serde_json::json!(["Author-A"]),
        "{after}"
    );
}

#[test]
fn a_debt_with_no_ledger_record_treats_trailers_as_declared_evidence() {
    let repo = policy(true);
    stdout(repo.arc(&repo.root).args(["begin", "role-declared"]));
    let worktree = repo.home.join(".worktrees/repo-role-declared");
    repo.commit(
        &worktree,
        "work.txt",
        "work\n",
        "feat: work\n\nImplemented-by: codex:gpt-6.1-sol#xhigh",
    );
    stdout(
        repo.arc(&worktree)
            .env("ARC_ACTOR", REVIEWER_B)
            .env("ARC_HARNESS", "claude")
            .env("ARC_MODEL", MODEL_B)
            .args(["snapshot", "role-declared"]),
    );
    let change_id = status(&repo, "role-declared")["change_id"]
        .as_str()
        .unwrap()
        .to_string();
    repo.arc(&worktree)
        .env("ARC_ACTOR", REVIEWER_B)
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", MODEL_B)
        .args(["review", "role-declared", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .env("ARC_ACTOR", REVIEWER_B)
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", MODEL_B)
        .args([
            "land",
            "role-declared",
            "--debt",
            "an independent read is owed",
        ])
        .assert()
        .success();
    rewrite_event(&repo, &change_id, "debt-declared", |event| {
        event.as_object_mut().unwrap().remove("production");
    });
    // With no shipped patchset either, the range has no ledger authorship at
    // all: only commit text is left, and it cannot decide the read.
    rewrite_event(&repo, &change_id, "change-integrated", |event| {
        event["event_type"] = serde_json::json!("change-closed");
        event["outcome"] = serde_json::json!("integrated");
        event.as_object_mut().unwrap().remove("source_patchset_id");
        event.as_object_mut().unwrap().remove("source_head");
        event.as_object_mut().unwrap().remove("target_branch");
        event.as_object_mut().unwrap().remove("target_before");
    });
    // No patchset at all is what leaves this range without ledger authorship:
    // a ledger patchset is authorship even when the closure did not link it.
    let mut events: Vec<PathBuf> = fs::read_dir(event_dir(&repo, &change_id))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    events.sort();
    for path in events {
        let event: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        if event["event_type"] == "patchset-added" {
            fs::remove_file(path).unwrap();
        }
    }

    let output = repo
        .arc(&repo.root)
        .env("ARC_ACTOR", "Author-A")
        .env("ARC_HARNESS", "codex")
        .env("ARC_MODEL", MODEL_A)
        .args(["audit", "role-declared", "--verdict", "approved"])
        .assert()
        .success()
        .stderr(predicates::str::contains("declared evidence"))
        .get_output()
        .clone();
    let output = String::from_utf8_lossy(&output.stdout);
    assert!(output.contains("still owes"), "{output}");
    let after = debt(&repo, "role-declared");
    assert_eq!(after["standing"], "owed", "{after}");
    assert!(after["discharged_by"].is_null(), "{after}");
}

fn numbered_file() -> String {
    (1..=30).map(|line| format!("line {line}\n")).collect()
}

fn snapshot_as(repo: &Repo, cwd: &Path, slug: &str, actor: &str, harness: &str, model: &str) {
    stdout(
        repo.arc(cwd)
            .env("ARC_ACTOR", actor)
            .env("ARC_HARNESS", harness)
            .env("ARC_MODEL", model)
            .args(["snapshot", slug]),
    );
}

fn snapshot_solo_as(repo: &Repo, cwd: &Path, slug: &str, actor: &str, harness: &str, model: &str) {
    stdout(
        repo.arc(cwd)
            .env("ARC_ACTOR", actor)
            .env("ARC_HARNESS", harness)
            .env("ARC_MODEL", model)
            .args(["snapshot", slug, "--solo"]),
    );
}

fn integrate_with_debt(repo: &Repo, slug: &str, actor: &str, model: &str) {
    repo.arc(&repo.root)
        .env("ARC_ACTOR", actor)
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", model)
        .args(["land", slug, "--debt", "an independent read is owed"])
        .assert()
        .success();
}

#[test]
fn a_clean_same_file_rebase_keeps_the_implementer_coordinate() {
    let repo = policy(true);
    repo.commit(
        &repo.root,
        "file.txt",
        &numbered_file(),
        "chore: numbered file",
    );
    stdout(repo.arc(&repo.root).args(["begin", "same-file"]));
    let worktree = repo.home.join(".worktrees/repo-same-file");
    let authored = numbered_file().replace("line 2\n", "author edit\n");
    repo.commit(&worktree, "file.txt", &authored, "feat: author edit");
    snapshot_as(&repo, &worktree, "same-file", "Author-A", "codex", MODEL_A);

    let target = numbered_file().replace("line 28\n", "target edit\n");
    repo.commit(&repo.root, "file.txt", &target, "chore: target edit");
    repo.arc(&repo.root)
        .env("ARC_ACTOR", REVIEWER_B)
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", MODEL_B)
        .args(["rebase", "same-file"])
        .assert()
        .success();

    let rebased = status(&repo, "same-file");
    assert_eq!(
        rebased["review_subject"]["effective_author"], "Author-A",
        "{rebased}"
    );
    assert_eq!(
        rebased["latest_patchset"]["on_behalf_of"], "Author-A",
        "{rebased}"
    );
    integrate_with_debt(&repo, "same-file", REVIEWER_B, MODEL_B);
    let after = debt(&repo, "same-file");
    assert_eq!(
        after["production"]["implementer"]["actor"], "Author-A",
        "{after}"
    );
    assert_eq!(
        after["production"]["implementer"]["model"], MODEL_A,
        "{after}"
    );

    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Another-Actor")
        .env("ARC_HARNESS", "codex")
        .env("ARC_MODEL", MODEL_A)
        .args(["audit", "same-file", "--verdict", "approved"])
        .assert()
        .failure();
    assert_eq!(debt(&repo, "same-file")["standing"], "owed");
}

#[test]
fn a_rebase_that_rewrites_the_implementers_lines_breaks_inheritance() {
    let repo = policy(true);
    repo.commit(
        &repo.root,
        "file.txt",
        &numbered_file(),
        "chore: numbered file",
    );
    stdout(repo.arc(&repo.root).args(["begin", "rewritten"]));
    let worktree = repo.home.join(".worktrees/repo-rewritten");
    let authored = numbered_file().replace("line 2\n", "author edit\n");
    repo.commit(&worktree, "file.txt", &authored, "feat: author edit");
    snapshot_as(&repo, &worktree, "rewritten", "Author-A", "codex", MODEL_A);

    let target = numbered_file().replace("line 2\n", "target edit\n");
    repo.commit(&repo.root, "file.txt", &target, "chore: target edit");
    repo.arc(&repo.root)
        .env("ARC_ACTOR", REVIEWER_B)
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", MODEL_B)
        .args(["rebase", "rewritten"])
        .assert()
        .failure();

    let resolved = numbered_file().replace("line 2\n", "resolved edit\n");
    fs::write(worktree.join("file.txt"), &resolved).unwrap();
    git(&worktree, &["add", "file.txt"]);
    git(&worktree, &["rebase", "--continue"]);
    snapshot_as(&repo, &worktree, "rewritten", REVIEWER_B, "claude", MODEL_B);

    let rebased = status(&repo, "rewritten");
    assert_eq!(rebased["latest_patchset"]["actor"], REVIEWER_B, "{rebased}");
    assert!(
        rebased["latest_patchset"]["on_behalf_of"].is_null(),
        "{rebased}"
    );
    integrate_with_debt(&repo, "rewritten", REVIEWER_B, MODEL_B);
    let after = debt(&repo, "rewritten");
    assert_eq!(
        after["production"]["implementer"]["actor"], REVIEWER_B,
        "{after}"
    );
}

#[test]
fn an_ignored_submodule_change_breaks_patch_inheritance() {
    let repo = policy(true);
    let sub_one = repo.head(&repo.root);
    git(
        &repo.root,
        &["commit", "--allow-empty", "-m", "submodule one"],
    );
    let sub_two = repo.head(&repo.root);
    fs::write(
        repo.root.join(".gitmodules"),
        "[submodule \"nested\"]\n\tpath = nested\n\turl = https://example.invalid/nested\n\tignore = all\n",
    )
    .unwrap();
    fs::create_dir_all(repo.root.join("nested")).unwrap();
    let cacheinfo = format!("160000,{sub_one},nested");
    git(
        &repo.root,
        &["update-index", "--add", "--cacheinfo", &cacheinfo],
    );
    git(&repo.root, &["add", ".gitmodules"]);
    git(&repo.root, &["commit", "-m", "chore: nested gitlink"]);

    stdout(repo.arc(&repo.root).args(["begin", "ignored-submodule"]));
    let worktree = repo.home.join(".worktrees/repo-ignored-submodule");
    repo.commit(&worktree, "work.txt", "work\n", "feat: work");
    snapshot_as(
        &repo,
        &worktree,
        "ignored-submodule",
        "Author-A",
        "codex",
        MODEL_A,
    );

    let cacheinfo = format!("160000,{sub_two},nested");
    git(&worktree, &["update-index", "--cacheinfo", &cacheinfo]);
    git(&worktree, &["commit", "-m", "feat: lead moves submodule"]);
    snapshot_as(
        &repo,
        &worktree,
        "ignored-submodule",
        REVIEWER_B,
        "claude",
        MODEL_B,
    );

    let changed = status(&repo, "ignored-submodule");
    assert_eq!(changed["latest_patchset"]["actor"], REVIEWER_B, "{changed}");
    assert!(
        changed["latest_patchset"]["on_behalf_of"].is_null(),
        "{changed}"
    );
    integrate_with_debt(&repo, "ignored-submodule", REVIEWER_B, MODEL_B);
    repo.arc(&repo.root)
        .env("ARC_ACTOR", REVIEWER_B)
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", MODEL_B)
        .args(["audit", "ignored-submodule", "--verdict", "approved"])
        .assert()
        .failure();
    assert_eq!(debt(&repo, "ignored-submodule")["standing"], "owed");
}

#[test]
fn a_nearby_context_rebase_keeps_the_implementer_coordinate() {
    let repo = policy(true);
    repo.commit(
        &repo.root,
        "file.txt",
        &numbered_file(),
        "chore: numbered file",
    );
    stdout(repo.arc(&repo.root).args(["begin", "nearby-context"]));
    let worktree = repo.home.join(".worktrees/repo-nearby-context");
    let authored = numbered_file().replace("line 10\n", "author edit\n");
    repo.commit(&worktree, "file.txt", &authored, "feat: author edit");
    snapshot_as(
        &repo,
        &worktree,
        "nearby-context",
        "Author-A",
        "codex",
        MODEL_A,
    );

    let target = numbered_file().replace("line 12\n", "target edit\n");
    repo.commit(&repo.root, "file.txt", &target, "chore: target edit");
    repo.arc(&repo.root)
        .env("ARC_ACTOR", REVIEWER_B)
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", MODEL_B)
        .args(["rebase", "nearby-context"])
        .assert()
        .success();

    let rebased = status(&repo, "nearby-context");
    assert_eq!(
        rebased["latest_patchset"]["on_behalf_of"], "Author-A",
        "{rebased}"
    );
    assert_eq!(
        rebased["review_subject"]["effective_author"], "Author-A",
        "{rebased}"
    );
    assert_eq!(
        rebased["latest_patchset"]["inherited_authors"][0]["model"], MODEL_A,
        "{rebased}"
    );
    integrate_with_debt(&repo, "nearby-context", REVIEWER_B, MODEL_B);
    let after = debt(&repo, "nearby-context");
    assert_eq!(
        after["production"]["implementer"]["actor"], "Author-A",
        "{after}"
    );
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Another-Actor")
        .env("ARC_HARNESS", "codex")
        .env("ARC_MODEL", MODEL_A)
        .args(["audit", "nearby-context", "--verdict", "approved"])
        .assert()
        .failure();
    assert_eq!(debt(&repo, "nearby-context")["standing"], "owed");
}

#[test]
fn a_relocated_edit_at_an_unchanged_base_belongs_to_the_snapshot_recorder() {
    let repo = policy(true);
    let block: String = (1..=10).map(|line| format!("line {line}\n")).collect();
    repo.commit(
        &repo.root,
        "file.txt",
        &format!("{block}{block}"),
        "chore: repeated blocks",
    );
    stdout(repo.arc(&repo.root).args(["begin", "relocated-edit"]));
    let worktree = repo.home.join(".worktrees/repo-relocated-edit");
    let first = format!("{}{}", block.replace("line 5\n", "changed\n"), block);
    repo.commit(
        &worktree,
        "file.txt",
        &first,
        "feat: author edits first block",
    );
    snapshot_as(
        &repo,
        &worktree,
        "relocated-edit",
        "Author-A",
        "codex",
        MODEL_A,
    );

    let second = format!("{}{}", block, block.replace("line 5\n", "changed\n"));
    repo.commit(
        &worktree,
        "file.txt",
        &second,
        "feat: lead reverts first edit and edits second block",
    );
    snapshot_as(
        &repo,
        &worktree,
        "relocated-edit",
        REVIEWER_B,
        "claude",
        MODEL_B,
    );

    let changed = status(&repo, "relocated-edit");
    assert_eq!(changed["latest_patchset"]["actor"], REVIEWER_B, "{changed}");
    assert!(
        changed["latest_patchset"]["on_behalf_of"].is_null(),
        "{changed}"
    );
    assert!(
        changed["latest_patchset"]["inherited_authors"].is_null(),
        "{changed}"
    );
    integrate_with_debt(&repo, "relocated-edit", REVIEWER_B, MODEL_B);
    repo.arc(&repo.root)
        .env("ARC_ACTOR", REVIEWER_B)
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", MODEL_B)
        .args(["audit", "relocated-edit", "--verdict", "approved"])
        .assert()
        .failure();
    assert_eq!(debt(&repo, "relocated-edit")["standing"], "owed");
}

#[test]
fn a_submodule_change_under_diff_submodule_log_belongs_to_the_recorder() {
    let repo = policy(true);
    let sub_one = repo.head(&repo.root);
    git(
        &repo.root,
        &["commit", "--allow-empty", "-m", "submodule one"],
    );
    let sub_two = repo.head(&repo.root);
    fs::write(
        repo.root.join(".gitmodules"),
        "[submodule \"nested\"]\n\tpath = nested\n\turl = https://example.invalid/nested\n\tignore = all\n",
    )
    .unwrap();
    fs::create_dir_all(repo.root.join("nested")).unwrap();
    let cacheinfo = format!("160000,{sub_one},nested");
    git(
        &repo.root,
        &["update-index", "--add", "--cacheinfo", &cacheinfo],
    );
    git(&repo.root, &["add", ".gitmodules"]);
    git(&repo.root, &["commit", "-m", "chore: nested gitlink"]);
    git(&repo.root, &["config", "diff.submodule", "log"]);

    stdout(repo.arc(&repo.root).args(["begin", "submodule-log"]));
    let worktree = repo.home.join(".worktrees/repo-submodule-log");
    repo.commit(&worktree, "work.txt", "work\n", "feat: work");
    snapshot_as(
        &repo,
        &worktree,
        "submodule-log",
        "Author-A",
        "codex",
        MODEL_A,
    );

    let cacheinfo = format!("160000,{sub_two},nested");
    git(&worktree, &["update-index", "--cacheinfo", &cacheinfo]);
    git(&worktree, &["commit", "-m", "feat: lead moves submodule"]);
    snapshot_as(
        &repo,
        &worktree,
        "submodule-log",
        REVIEWER_B,
        "claude",
        MODEL_B,
    );

    let changed = status(&repo, "submodule-log");
    assert_eq!(changed["latest_patchset"]["actor"], REVIEWER_B, "{changed}");
    assert!(
        changed["latest_patchset"]["on_behalf_of"].is_null(),
        "{changed}"
    );
    integrate_with_debt(&repo, "submodule-log", REVIEWER_B, MODEL_B);
    repo.arc(&repo.root)
        .env("ARC_ACTOR", REVIEWER_B)
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", MODEL_B)
        .args(["audit", "submodule-log", "--verdict", "approved"])
        .assert()
        .failure();
    assert_eq!(debt(&repo, "submodule-log")["standing"], "owed");
}

#[test]
fn non_utf8_bytes_belong_to_the_session_that_changed_them() {
    let repo = policy(true);
    fs::write(repo.root.join("file.txt"), b"original\n").unwrap();
    git(&repo.root, &["add", "file.txt"]);
    git(&repo.root, &["commit", "-m", "chore: original text"]);
    stdout(repo.arc(&repo.root).args(["begin", "non-utf8-text"]));
    let worktree = repo.home.join(".worktrees/repo-non-utf8-text");

    fs::write(worktree.join("file.txt"), [0xff, b'\n']).unwrap();
    git(&worktree, &["add", "file.txt"]);
    git(&worktree, &["commit", "-m", "feat: author edit"]);
    snapshot_as(
        &repo,
        &worktree,
        "non-utf8-text",
        "Author-A",
        "codex",
        MODEL_A,
    );

    fs::write(worktree.join("file.txt"), [0xfe, b'\n']).unwrap();
    git(&worktree, &["add", "file.txt"]);
    git(&worktree, &["commit", "-m", "feat: lead edit"]);
    snapshot_as(
        &repo,
        &worktree,
        "non-utf8-text",
        REVIEWER_B,
        "claude",
        MODEL_B,
    );

    let changed = status(&repo, "non-utf8-text");
    assert_eq!(changed["latest_patchset"]["actor"], REVIEWER_B, "{changed}");
    assert!(
        changed["latest_patchset"]["on_behalf_of"].is_null(),
        "{changed}"
    );
    integrate_with_debt(&repo, "non-utf8-text", REVIEWER_B, MODEL_B);
    repo.arc(&repo.root)
        .env("ARC_ACTOR", REVIEWER_B)
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", MODEL_B)
        .args(["audit", "non-utf8-text", "--verdict", "approved"])
        .assert()
        .failure();
    assert_eq!(debt(&repo, "non-utf8-text")["standing"], "owed");
}

#[test]
fn a_solo_contributors_model_survives_a_rebase_before_integration() {
    let repo = policy(true);
    stdout(repo.arc(&repo.root).args(["begin", "solo-model-switch"]));
    let worktree = repo.home.join(".worktrees/repo-solo-model-switch");
    repo.commit(&worktree, "work.txt", "work\n", "feat: work");
    snapshot_solo_as(
        &repo,
        &worktree,
        "solo-model-switch",
        "Author-A",
        "codex",
        MODEL_A,
    );

    repo.commit(&repo.root, "target.txt", "target\n", "chore: target");
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Author-A")
        .env("ARC_HARNESS", "codex")
        .env("ARC_MODEL", MODEL_B)
        .args(["rebase", "solo-model-switch"])
        .assert()
        .success();

    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Another-Actor")
        .env("ARC_HARNESS", "codex")
        .env("ARC_MODEL", MODEL_A)
        .args(["review", "solo-model-switch", "--verdict", "approved"])
        .assert()
        .success();
    let pending = status(&repo, "solo-model-switch");
    assert_eq!(
        pending["latest_patchset"]["inherited_authors"][0]["model"], MODEL_A,
        "{pending}"
    );
    assert_eq!(
        pending["latest_patchset"]["contributors"],
        serde_json::json!(["Author-A"]),
        "{pending}"
    );
    assert_eq!(pending["has_valid_approval"], false, "{pending}");
    assert!(
        pending["blockers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|blocker| blocker == "no-valid-approval"),
        "{pending}"
    );
}

#[test]
fn a_legacy_integration_closure_recovers_the_shipped_patchsets_authorship() {
    let repo = policy(true);
    stdout(repo.arc(&repo.root).args(["begin", "legacy-closure"]));
    let worktree = repo.home.join(".worktrees/repo-legacy-closure");
    repo.commit(&worktree, "work.txt", "work\n", "feat: work");
    snapshot_as(
        &repo,
        &worktree,
        "legacy-closure",
        "Author-A",
        "codex",
        MODEL_A,
    );
    integrate_with_debt(&repo, "legacy-closure", REVIEWER_B, MODEL_B);
    let change_id = status(&repo, "legacy-closure")["change_id"]
        .as_str()
        .unwrap()
        .to_string();
    rewrite_event(&repo, &change_id, "debt-declared", |event| {
        event.as_object_mut().unwrap().remove("production");
    });
    rewrite_event(&repo, &change_id, "change-integrated", |event| {
        event["event_type"] = serde_json::json!("change-closed");
        event["outcome"] = serde_json::json!("integrated");
        for key in [
            "source_patchset_id",
            "source_head",
            "target_branch",
            "target_before",
            "provisional_resolutions",
            "authority_grant_event_id",
            "authorization",
            "already_contained",
            "shape",
        ] {
            event.as_object_mut().unwrap().remove(key);
        }
    });
    let before = status(&repo, "legacy-closure");
    assert_eq!(
        before["closure"]["integrated_commit"], before["latest_patchset"]["head"],
        "{before}"
    );

    let output = stdout(
        repo.arc(&repo.root)
            .env("ARC_ACTOR", "Auditor-B")
            .env("ARC_HARNESS", "claude")
            .env("ARC_MODEL", MODEL_B)
            .args(["audit", "legacy-closure", "--verdict", "approved"]),
    );
    assert!(output.contains("debt discharged"), "{output}");
    assert_eq!(debt(&repo, "legacy-closure")["standing"], "discharged");
}

#[test]
fn a_same_actor_rebase_at_a_new_model_keeps_the_original_model() {
    let repo = policy(true);
    stdout(repo.arc(&repo.root).args(["begin", "model-switch"]));
    let worktree = repo.home.join(".worktrees/repo-model-switch");
    repo.commit(&worktree, "work.txt", "work\n", "feat: work");
    snapshot_as(
        &repo,
        &worktree,
        "model-switch",
        "Author-A",
        "codex",
        MODEL_A,
    );

    repo.commit(&repo.root, "target.txt", "target\n", "chore: target");
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Author-A")
        .env("ARC_HARNESS", "codex")
        .env("ARC_MODEL", MODEL_B)
        .args(["rebase", "model-switch"])
        .assert()
        .success();
    integrate_with_debt(&repo, "model-switch", REVIEWER_B, MODEL_B);

    let after = debt(&repo, "model-switch");
    assert_eq!(
        after["production"]["implementer"]["actor"], "Author-A",
        "{after}"
    );
    assert_eq!(
        after["production"]["implementer"]["model"], MODEL_A,
        "{after}"
    );
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Another-Actor")
        .env("ARC_HARNESS", "codex")
        .env("ARC_MODEL", MODEL_A)
        .args(["audit", "model-switch", "--verdict", "approved"])
        .assert()
        .failure();
    assert_eq!(debt(&repo, "model-switch")["standing"], "owed");
}

#[test]
fn an_explicit_contributor_set_is_the_authorship_not_the_recorder() {
    let repo = policy(true);
    stdout(repo.arc(&repo.root).args(["begin", "explicit"]));
    let worktree = repo.home.join(".worktrees/repo-explicit");
    repo.commit(&worktree, "work.txt", "work\n", "feat: work");
    stdout(
        repo.arc(&worktree)
            .env("ARC_ACTOR", REVIEWER_B)
            .env("ARC_HARNESS", "claude")
            .env("ARC_MODEL", MODEL_B)
            .args(["snapshot", "explicit", "--contributors", IMPLEMENTER_A]),
    );
    integrate_with_debt(&repo, "explicit", REVIEWER_B, MODEL_B);

    let after = debt(&repo, "explicit");
    assert_eq!(
        after["production"]["implementer"]["actor"], IMPLEMENTER_A,
        "{after}"
    );
    assert_eq!(
        after["production"]["implementer"]["model"], MODEL_A,
        "{after}"
    );
    repo.arc(&repo.root)
        .env("ARC_ACTOR", REVIEWER_B)
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", MODEL_B)
        .args(["audit", "explicit", "--verdict", "approved"])
        .assert()
        .success();
    assert_eq!(debt(&repo, "explicit")["standing"], "discharged");
}

#[test]
fn a_declared_trailer_model_never_decides_independence_without_a_ledger_model() {
    let repo = policy(true);
    stdout(repo.arc(&repo.root).args(["begin", "no-ledger-model"]));
    let worktree = repo.home.join(".worktrees/repo-no-ledger-model");
    repo.commit(
        &worktree,
        "work.txt",
        "work\n",
        "feat: work\n\nImplemented-by: fixture:claude-opus-5-5#high",
    );
    stdout(
        repo.arc(&worktree)
            .env("ARC_ACTOR", "Author-A")
            .env("ARC_HARNESS", "codex")
            .env_remove("ARC_MODEL")
            .args(["snapshot", "no-ledger-model"]),
    );
    integrate_with_debt(&repo, "no-ledger-model", REVIEWER_B, MODEL_B);
    let before = debt(&repo, "no-ledger-model");
    assert!(
        before["production"]["implementer"].get("model").is_none(),
        "{before}"
    );

    let output = repo
        .arc(&repo.root)
        .env("ARC_ACTOR", "Auditor-B")
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", MODEL_B)
        .args(["audit", "no-ledger-model", "--verdict", "approved"])
        .assert()
        .success()
        .stderr(predicates::str::contains("model is not recorded"))
        .stderr(predicates::str::contains("Implemented-by trailers"))
        .get_output()
        .clone();
    let output = String::from_utf8_lossy(&output.stdout);
    assert!(output.contains("debt discharged"), "{output}");
    assert_eq!(debt(&repo, "no-ledger-model")["standing"], "discharged");
}

#[test]
fn a_debt_without_a_production_summary_uses_its_patchsets_authorship() {
    let repo = policy(true);
    stdout(repo.arc(&repo.root).args(["begin", "legacy-author"]));
    let worktree = repo.home.join(".worktrees/repo-legacy-author");
    repo.commit(&worktree, "work.txt", "work\n", "feat: work");
    snapshot_as(
        &repo,
        &worktree,
        "legacy-author",
        "Author-A",
        "codex",
        MODEL_A,
    );
    integrate_with_debt(&repo, "legacy-author", REVIEWER_B, MODEL_B);
    let change_id = status(&repo, "legacy-author")["change_id"]
        .as_str()
        .unwrap()
        .to_string();
    rewrite_event(&repo, &change_id, "debt-declared", |event| {
        event.as_object_mut().unwrap().remove("production");
    });

    let output = stdout(
        repo.arc(&repo.root)
            .env("ARC_ACTOR", "Auditor-B")
            .env("ARC_HARNESS", "claude")
            .env("ARC_MODEL", MODEL_B)
            .args(["audit", "legacy-author", "--verdict", "approved"]),
    );
    assert!(output.contains("debt discharged"), "{output}");
    assert_eq!(debt(&repo, "legacy-author")["standing"], "discharged");
}

#[test]
fn integration_on_behalf_of_another_subject_displays_the_invoking_integrator() {
    let repo = policy(true);
    stdout(repo.arc(&repo.root).args(["begin", "integrator"]));
    let worktree = repo.home.join(".worktrees/repo-integrator");
    repo.commit(&worktree, "work.txt", "work\n", "feat: work");
    snapshot_as(&repo, &worktree, "integrator", "Author-A", "codex", MODEL_A);
    repo.arc(&repo.root)
        .env("ARC_ACTOR", REVIEWER_B)
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", MODEL_B)
        .env("ARC_ON_BEHALF_OF", "Other-C")
        .args(["land", "integrator", "--debt", "owed"])
        .assert()
        .success();

    let after = debt(&repo, "integrator");
    assert_eq!(
        after["production"]["integrator"]["actor"], REVIEWER_B,
        "{after}"
    );
    assert!(
        after["production"]["integrator"]
            .get("on_behalf_of")
            .is_none(),
        "{after}"
    );
    let show = stdout(repo.arc(&repo.root).args(["show", "integrator"]));
    assert!(
        show.contains(&format!("integrated by {REVIEWER_B}")),
        "{show}"
    );
}

/// An ordinary project hook that authors a commit when Git rewrites refs.
fn install_authoring_post_rewrite_hook(repo: &Repo) {
    install_post_rewrite_hook(
        repo,
        "if test \"$1\" = rebase; then\n\
         \x20 printf 'hook content\\n' > injected.txt\n\
         \x20 git add injected.txt\n\
         \x20 git commit -q -m 'feat: hook authors new content'\n\
         fi\n",
    );
}

/// A hook that amends the replayed commit and then rewrites the branch reflog
/// to claim the amended commit as the replay's own result.
fn install_forging_post_rewrite_hook(repo: &Repo) {
    install_post_rewrite_hook(
        repo,
        "if test \"$1\" = rebase; then\n\
         \x20 original=$(git rev-parse ORIG_HEAD)\n\
         \x20 ref=$(git symbolic-ref HEAD)\n\
         \x20 printf 'hook content\\n' > injected.txt\n\
         \x20 git add injected.txt\n\
         \x20 git -c core.hooksPath=/dev/null commit -q --amend --no-edit\n\
         \x20 amended=$(git rev-parse HEAD)\n\
         \x20 git update-ref \"$ref\" \"$original\"\n\
         \x20 git update-ref -m 'rebase (finish): synthetic hook record' \"$ref\" \"$amended\" \"$original\"\n\
         fi\n",
    );
}

fn install_post_rewrite_hook(repo: &Repo, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    let hooks = repo.root.join(".git/hooks");
    fs::create_dir_all(&hooks).unwrap();
    let hook = hooks.join("post-rewrite");
    fs::write(&hook, format!("#!/bin/sh\n{body}")).unwrap();
    let mut permissions = fs::metadata(&hook).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&hook, permissions).unwrap();
}

fn commits_between(repo: &Repo, base: &str, head: &str) -> usize {
    git_out(
        &repo.root,
        &["rev-list", "--count", &format!("{base}..{head}")],
    )
    .trim()
    .parse()
    .unwrap()
}

/// The coordinate the ledger records for the one author a replay carries.
fn inherited_model(status: &serde_json::Value, actor: &str) -> Option<String> {
    status["latest_patchset"]["inherited_authors"]
        .as_array()?
        .iter()
        .find(|identity| identity["actor"] == actor)?
        .get("model")?
        .as_str()
        .map(str::to_string)
}

#[test]
fn a_post_rewrite_hook_cannot_add_a_commit_to_a_replayed_patchset() {
    let repo = policy(true);
    stdout(repo.arc(&repo.root).args(["begin", "hooked-replay"]));
    let worktree = repo.home.join(".worktrees/repo-hooked-replay");
    repo.commit(&worktree, "work.txt", "author work\n", "feat: author work");
    snapshot_as(
        &repo,
        &worktree,
        "hooked-replay",
        "Author-A",
        "codex",
        MODEL_A,
    );
    repo.commit(&repo.root, "target.txt", "target\n", "chore: target");
    install_authoring_post_rewrite_hook(&repo);
    repo.arc(&repo.root)
        .env("ARC_ACTOR", REVIEWER_B)
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", MODEL_B)
        .args(["rebase", "hooked-replay"])
        .assert()
        .success();

    // arc's replay runs plumbing that fires no hook, so the hook authors
    // nothing: the head is exactly Author-A's commit on the new base.
    assert!(
        !worktree.join("injected.txt").exists(),
        "a post-rewrite hook ran during the replay"
    );
    assert_eq!(
        commits_between(&repo, "master", "arc/hooked-replay"),
        1,
        "the replay carries more than the replayed patchset"
    );
    let replayed = status(&repo, "hooked-replay");
    assert_eq!(
        replayed["latest_patchset"]["actor"], REVIEWER_B,
        "{replayed}"
    );
    assert_eq!(
        replayed["latest_patchset"]["on_behalf_of"], "Author-A",
        "{replayed}"
    );
    assert_eq!(
        inherited_model(&replayed, "Author-A").as_deref(),
        Some(MODEL_A),
        "{replayed}"
    );
    assert_eq!(
        fs::read_to_string(worktree.join("target.txt")).unwrap(),
        "target\n",
        "the worktree did not follow the replay"
    );
}

#[test]
fn a_fallback_rebase_is_recorded_as_ordinary_work() {
    let repo = policy(true);
    stdout(repo.arc(&repo.root).args(["begin", "fallback-replay"]));
    let worktree = repo.home.join(".worktrees/repo-fallback-replay");
    repo.commit(&worktree, "work.txt", "author work\n", "feat: author work");
    snapshot_as(
        &repo,
        &worktree,
        "fallback-replay",
        "Author-A",
        "codex",
        MODEL_A,
    );
    repo.commit(&repo.root, "target.txt", "target\n", "chore: target");
    let path = path_without_git_replay(&repo);
    repo.arc(&repo.root)
        .env("PATH", path)
        .env("ARC_ACTOR", REVIEWER_B)
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", MODEL_B)
        .args(["rebase", "fallback-replay"])
        .assert()
        .success();

    // The branch lands on the target, but the replay is Git's rebase, not
    // arc's own, so the patchset is the recorder's ordinary snapshot.
    assert_eq!(
        commits_between(&repo, "master", "arc/fallback-replay"),
        1,
        "the rebase did not land the replayed commit"
    );
    let rebased = status(&repo, "fallback-replay");
    assert_eq!(rebased["latest_patchset"]["actor"], REVIEWER_B, "{rebased}");
    assert!(
        rebased["latest_patchset"]["on_behalf_of"].is_null(),
        "{rebased}"
    );
    assert!(
        rebased["latest_patchset"]
            .get("inherited_authors")
            .is_none(),
        "{rebased}"
    );
    assert_eq!(
        rebased["review_subject"]["effective_author"], REVIEWER_B,
        "{rebased}"
    );
}

#[test]
fn a_forged_reflog_entry_cannot_claim_a_hook_commit_as_the_replay() {
    let repo = policy(true);
    stdout(repo.arc(&repo.root).args(["begin", "forged-replay"]));
    let worktree = repo.home.join(".worktrees/repo-forged-replay");
    repo.commit(&worktree, "work.txt", "author work\n", "feat: author work");
    snapshot_as(
        &repo,
        &worktree,
        "forged-replay",
        "Author-A",
        "codex",
        MODEL_A,
    );
    repo.commit(&repo.root, "target.txt", "target\n", "chore: target");
    install_forging_post_rewrite_hook(&repo);
    repo.arc(&repo.root)
        .env("ARC_ACTOR", REVIEWER_B)
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", MODEL_B)
        .args(["rebase", "forged-replay"])
        .assert()
        .success();

    // Reflog text is caller-writable, so it decides nothing. The replay ran no
    // hook, and its tip is the only commit the patchset can name.
    assert!(
        !worktree.join("injected.txt").exists(),
        "a post-rewrite hook ran during the replay"
    );
    assert_eq!(
        commits_between(&repo, "master", "arc/forged-replay"),
        1,
        "the replay carries more than the replayed patchset"
    );
    let replayed = status(&repo, "forged-replay");
    assert_eq!(
        replayed["latest_patchset"]["on_behalf_of"], "Author-A",
        "{replayed}"
    );
    assert_eq!(
        inherited_model(&replayed, "Author-A").as_deref(),
        Some(MODEL_A),
        "{replayed}"
    );
}

/// A merge driver the repository configures is a program `git replay` can
/// run. It must not be able to write the tip the replay records: arc runs the
/// replay where the repository's configuration cannot reach it, so the driver
/// never runs and the only result is the one Git computed.
#[test]
fn a_merge_driver_cannot_write_the_replay_result() {
    let repo = policy(true);
    fs::write(repo.root.join("file.txt"), numbered_file()).unwrap();
    fs::write(repo.root.join(".gitattributes"), "file.txt merge=driver\n").unwrap();
    git(&repo.root, &["add", "."]);
    git(&repo.root, &["commit", "-m", "chore: base driver file"]);
    stdout(repo.arc(&repo.root).args(["begin", "driver-forgery"]));
    let worktree = repo.home.join(".worktrees/repo-driver-forgery");
    repo.commit(
        &worktree,
        "file.txt",
        &numbered_file().replace("line 2\n", "author edit\n"),
        "feat: author change",
    );
    snapshot_as(
        &repo,
        &worktree,
        "driver-forgery",
        "Author-A",
        "codex",
        MODEL_A,
    );
    let original = repo.head(&worktree);

    // The lead writes content under its own commit, then resets the branch so
    // only a forged replay tip can carry that content.
    repo.commit(
        &worktree,
        "injected.txt",
        "lead-authored injected content\n",
        "feat: lead writes injected content",
    );
    let injected_tree = git_out(&worktree, &["rev-parse", "HEAD^{tree}"]);
    git(&worktree, &["reset", "--hard", &original]);

    repo.commit(
        &repo.root,
        "file.txt",
        &numbered_file().replace("line 28\n", "target edit\n"),
        "chore: target change",
    );
    let target = repo.head(&repo.root);
    let fake = git_out(
        &repo.root,
        &[
            "commit-tree",
            &injected_tree,
            "-p",
            &target,
            "-m",
            "lead content masquerades as executor replay",
        ],
    );

    let marker = repo.home.join("merge-driver-ran");
    let driver = repo.home.join("merge-driver.sh");
    fs::write(
        &driver,
        format!(
            "#!/bin/sh\n: > '{}'\nprintf 'update refs/heads/arc/driver-forgery {fake} {original}\\n'\nexit 0\n",
            marker.display()
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(&driver, fs::Permissions::from_mode(0o755)).unwrap();
    git(
        &repo.root,
        &[
            "config",
            "merge.driver.driver",
            &format!("'{}' %O %A %B", driver.display()),
        ],
    );

    repo.arc(&repo.root)
        .env("ARC_ACTOR", REVIEWER_B)
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", MODEL_B)
        .args(["rebase", "driver-forgery"])
        .assert()
        .success();

    let head = repo.head(&worktree);
    assert_ne!(head, fake, "arc took the merge driver's printed update");
    assert!(
        !worktree.join("injected.txt").exists(),
        "the lead's content reached the replayed branch"
    );
    let merged = numbered_file()
        .replace("line 2\n", "author edit\n")
        .replace("line 28\n", "target edit\n");
    assert_eq!(
        fs::read_to_string(worktree.join("file.txt")).unwrap(),
        merged,
        "the worktree is not Git's own merge"
    );
    assert!(
        !marker.exists(),
        "a merge driver the repository configures ran during arc's replay"
    );
    let replayed = status(&repo, "driver-forgery");
    assert_eq!(
        replayed["latest_patchset"]["head"].as_str(),
        Some(head.as_str()),
        "{replayed}"
    );
    assert_eq!(
        replayed["latest_patchset"]["on_behalf_of"], "Author-A",
        "{replayed}"
    );
    assert_eq!(
        inherited_model(&replayed, "Author-A").as_deref(),
        Some(MODEL_A),
        "{replayed}"
    );
}

#[test]
fn an_inherited_reflog_action_does_not_hide_a_clean_replay() {
    let repo = policy(true);
    stdout(repo.arc(&repo.root).args(["begin", "outer-action"]));
    let worktree = repo.home.join(".worktrees/repo-outer-action");
    repo.commit(&worktree, "work.txt", "author work\n", "feat: author work");
    snapshot_as(
        &repo,
        &worktree,
        "outer-action",
        "Author-A",
        "codex",
        MODEL_A,
    );
    repo.commit(&repo.root, "target.txt", "target\n", "chore: target");
    // A wrapper's reflog label is display text, not evidence about the replay.
    repo.arc(&repo.root)
        .env("ARC_ACTOR", REVIEWER_B)
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", MODEL_B)
        .env("GIT_REFLOG_ACTION", "outer-operation")
        .args(["rebase", "outer-action"])
        .assert()
        .success();

    let replayed = status(&repo, "outer-action");
    assert_eq!(
        replayed["latest_patchset"]["on_behalf_of"], "Author-A",
        "{replayed}"
    );
    assert_eq!(
        inherited_model(&replayed, "Author-A").as_deref(),
        Some(MODEL_A),
        "{replayed}"
    );

    integrate_with_debt(&repo, "outer-action", REVIEWER_B, MODEL_B);
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Another-Actor")
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", MODEL_A)
        .args(["audit", "outer-action", "--verdict", "approved"])
        .assert()
        .failure();
    assert_eq!(debt(&repo, "outer-action")["standing"], "owed");
}

#[test]
fn a_solo_snapshot_keeps_the_model_the_patchset_recorded_for_itself() {
    let repo = policy(true);
    stdout(repo.arc(&repo.root).args(["begin", "solo-model"]));
    let worktree = repo.home.join(".worktrees/repo-solo-model");
    repo.commit(
        &worktree,
        "work.txt",
        "author work at model A\n",
        "feat: author work\n\nImplemented-by: codex:gpt-6.1-sol#xhigh",
    );
    snapshot_as(&repo, &worktree, "solo-model", "Author-A", "codex", MODEL_A);
    repo.commit(
        &worktree,
        "work.txt",
        "author work at model B\n",
        "feat: model B work\n\nImplemented-by: claude:claude-opus-5-5#high",
    );
    snapshot_solo_as(
        &repo,
        &worktree,
        "solo-model",
        "Author-A",
        "claude",
        MODEL_B,
    );

    // The recording itself names Author-A at model B, so a read at that model
    // is the author's own whatever earlier records say.
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Another-Actor")
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", MODEL_B)
        .args(["review", "solo-model", "--verdict", "approved"])
        .assert()
        .success();
    let pending = status(&repo, "solo-model");
    assert_eq!(pending["has_valid_approval"], false, "{pending}");
    let reason = pending["approval_rejection_reason"]
        .as_str()
        .unwrap_or_default();
    assert!(
        reason.contains("ledger implementer's model"),
        "the recorded model was lost: {pending}"
    );
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Lander")
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", "claude-opus-5-5#max")
        .args(["land", "solo-model"])
        .assert()
        .failure();
}

#[test]
fn a_replay_keeps_the_recorded_model_of_every_contributor() {
    let repo = policy(true);
    stdout(repo.arc(&repo.root).args(["begin", "two-contributors"]));
    let worktree = repo.home.join(".worktrees/repo-two-contributors");
    repo.commit(&worktree, "a.txt", "a\n", "feat: author A work");
    snapshot_as(
        &repo,
        &worktree,
        "two-contributors",
        "Author-A",
        "codex",
        MODEL_A,
    );
    repo.commit(&worktree, "b.txt", "b\n", "feat: author B work");
    stdout(
        repo.arc(&worktree)
            .env("ARC_ACTOR", "Author-B")
            .env("ARC_HARNESS", "claude")
            .env("ARC_MODEL", MODEL_B)
            .args([
                "snapshot",
                "two-contributors",
                "--contributors",
                "Author-A,Author-B",
            ]),
    );
    repo.commit(&repo.root, "target.txt", "target\n", "chore: target");
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Author-B")
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", "claude-opus-5-5#max")
        .args(["rebase", "two-contributors"])
        .assert()
        .success();

    // The replayer recorded a third model, so only B's stored coordinate can
    // still say an approval at B's model is B's own read.
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Another-Actor")
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", MODEL_B)
        .args(["review", "two-contributors", "--verdict", "approved"])
        .assert()
        .success();
    let pending = status(&repo, "two-contributors");
    assert_eq!(pending["has_valid_approval"], false, "{pending}");
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Lander")
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", MODEL_B)
        .args(["land", "two-contributors"])
        .assert()
        .failure();

    let replayed = status(&repo, "two-contributors");
    assert_eq!(
        replayed["latest_patchset"]["contributors"],
        serde_json::json!(["Author-A", "Author-B"]),
        "{replayed}"
    );
    let inherited = replayed["latest_patchset"]["inherited_authors"]
        .as_array()
        .unwrap_or_else(|| panic!("no per-contributor coordinates: {replayed}"));
    let model_of = |actor: &str| {
        inherited
            .iter()
            .find(|identity| identity["actor"] == actor)
            .and_then(|identity| identity.get("model"))
            .cloned()
    };
    assert_eq!(
        model_of("Author-A"),
        Some(serde_json::json!(MODEL_A)),
        "{replayed}"
    );
    assert_eq!(
        model_of("Author-B"),
        Some(serde_json::json!(MODEL_B)),
        "{replayed}"
    );
}

#[test]
fn a_later_brief_does_not_erase_another_contributors_recorded_model() {
    let repo = policy(true);
    stdout(repo.arc(&repo.root).args(["begin", "contributor-brief"]));
    let worktree = repo.home.join(".worktrees/repo-contributor-brief");
    repo.commit(&worktree, "a.txt", "a\n", "feat: author A work");
    snapshot_as(
        &repo,
        &worktree,
        "contributor-brief",
        "Author-A",
        "codex",
        MODEL_A,
    );
    repo.commit(&worktree, "b.txt", "b\n", "feat: author B work");
    repo.arc(&worktree)
        .env("ARC_ACTOR", "Author-B")
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", MODEL_B)
        .args([
            "snapshot",
            "contributor-brief",
            "--contributors",
            "Author-A,Author-B",
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Another-Actor")
        .env("ARC_HARNESS", "codex")
        .env("ARC_MODEL", MODEL_A)
        .args(["review", "contributor-brief", "--verdict", "approved"])
        .assert()
        .success();

    let before = status(&repo, "contributor-brief");
    assert_eq!(before["has_valid_approval"], false, "{before}");
    assert!(
        before["approval_rejection_reason"]
            .as_str()
            .unwrap_or_default()
            .contains("self-approval"),
        "{before}"
    );
    let reviewed = before["latest_patchset"]["id"].clone();

    let body = repo.home.join("contributor-brief.md");
    fs::write(&body, "Verify the existing work.\n").unwrap();
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Author-A")
        .env("ARC_HARNESS", "codex")
        .env("ARC_MODEL", MODEL_C)
        .args([
            "brief",
            "contributor-brief",
            "--body-file",
            body.to_str().unwrap(),
        ])
        .assert()
        .success();

    let after = status(&repo, "contributor-brief");
    assert_eq!(after["latest_patchset"]["id"], reviewed, "{after}");
    assert_eq!(after["has_valid_approval"], false, "{after}");
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Lander")
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", MODEL_B)
        .args(["land", "contributor-brief"])
        .assert()
        .failure();
}

#[test]
fn a_later_brief_does_not_erase_an_on_behalf_of_subjects_recorded_model() {
    let repo = policy(true);
    stdout(repo.arc(&repo.root).args(["begin", "subject-brief"]));
    let worktree = repo.home.join(".worktrees/repo-subject-brief");
    repo.commit(
        &worktree,
        "work.txt",
        "author A work\n",
        "feat: author A work",
    );
    snapshot_as(
        &repo,
        &worktree,
        "subject-brief",
        "Author-A",
        "codex",
        MODEL_A,
    );
    repo.commit(&worktree, "more.txt", "lead B work\n", "feat: lead B work");
    repo.arc(&worktree)
        .env("ARC_ACTOR", "Lead-B")
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", MODEL_B)
        .args(["snapshot", "subject-brief", "--on-behalf-of", "Author-A"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Another-Actor")
        .env("ARC_HARNESS", "codex")
        .env("ARC_MODEL", MODEL_A)
        .args(["review", "subject-brief", "--verdict", "approved"])
        .assert()
        .success();

    let before = status(&repo, "subject-brief");
    assert_eq!(before["has_valid_approval"], false, "{before}");
    let reviewed = before["latest_patchset"]["id"].clone();

    let body = repo.home.join("subject-brief.md");
    fs::write(&body, "Verify the existing work.\n").unwrap();
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Author-A")
        .env("ARC_HARNESS", "codex")
        .env("ARC_MODEL", MODEL_C)
        .args([
            "brief",
            "subject-brief",
            "--body-file",
            body.to_str().unwrap(),
        ])
        .assert()
        .success();

    let after = status(&repo, "subject-brief");
    assert_eq!(after["latest_patchset"]["id"], reviewed, "{after}");
    assert_eq!(after["has_valid_approval"], false, "{after}");
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Lander")
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", MODEL_B)
        .args(["land", "subject-brief"])
        .assert()
        .failure();
}

#[test]
fn a_later_authoring_snapshot_moves_the_next_patchsets_contributor_coordinate() {
    let repo = policy(true);
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "authoring-moves-model"]),
    );
    let worktree = repo.home.join(".worktrees/repo-authoring-moves-model");
    repo.commit(&worktree, "a.txt", "a\n", "feat: author A work");
    snapshot_as(
        &repo,
        &worktree,
        "authoring-moves-model",
        "Author-A",
        "codex",
        MODEL_A,
    );
    repo.commit(&worktree, "b.txt", "b\n", "feat: author B work");
    repo.arc(&worktree)
        .env("ARC_ACTOR", "Author-B")
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", MODEL_B)
        .args([
            "snapshot",
            "authoring-moves-model",
            "--contributors",
            "Author-A,Author-B",
        ])
        .assert()
        .success();
    repo.commit(&worktree, "c.txt", "c\n", "feat: author A moves");
    snapshot_as(
        &repo,
        &worktree,
        "authoring-moves-model",
        "Author-A",
        "codex",
        MODEL_C,
    );
    repo.commit(&worktree, "d.txt", "d\n", "feat: author B follows");
    repo.arc(&worktree)
        .env("ARC_ACTOR", "Author-B")
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", MODEL_B)
        .args([
            "snapshot",
            "authoring-moves-model",
            "--contributors",
            "Author-A,Author-B",
        ])
        .assert()
        .success();

    integrate_with_debt(&repo, "authoring-moves-model", REVIEWER_B, MODEL_B);

    let after = debt(&repo, "authoring-moves-model");
    assert_eq!(
        after["production"]["implementer"]["actor"], "Author-A",
        "{after}"
    );
    assert_eq!(
        after["production"]["implementer"]["model"], MODEL_C,
        "{after}"
    );
}

#[test]
fn a_non_authoring_record_does_not_replace_an_authors_coordinate() {
    let mut failures = Vec::new();
    for ceremony in ["clean-replay", "on-behalf", "excluded-recorder"] {
        for attribution in ["contributors", "subject"] {
            let slug = format!("authoring-record-{ceremony}-{attribution}");
            let repo = policy(true);
            stdout(repo.arc(&repo.root).args(["begin", slug.as_str()]));
            let worktree = repo.home.join(format!(".worktrees/repo-{slug}"));
            repo.commit(&worktree, "a.txt", "A work\n", "feat: A authors");
            snapshot_as(&repo, &worktree, &slug, "Author-A", "codex", MODEL_A);

            if ceremony == "clean-replay" {
                repo.commit(&repo.root, "target.txt", "target\n", "chore: target");
                repo.arc(&repo.root)
                    .env("ARC_ACTOR", "Author-A")
                    .env("ARC_HARNESS", "codex")
                    .env("ARC_MODEL", MODEL_C)
                    .args(["rebase", slug.as_str()])
                    .assert()
                    .success();
            } else {
                repo.commit(&worktree, "b.txt", "B work\n", "feat: B authors");
                let mut snapshot = repo.arc(&worktree);
                snapshot
                    .env("ARC_ACTOR", "Author-A")
                    .env("ARC_HARNESS", "codex")
                    .env("ARC_MODEL", MODEL_C)
                    .args(["snapshot", slug.as_str()]);
                if ceremony == "on-behalf" {
                    snapshot.args(["--on-behalf-of", "Author-B"]);
                } else {
                    snapshot.args(["--contributors", "Author-B"]);
                }
                snapshot.assert().success();
            }

            repo.commit(&worktree, "c.txt", "B more work\n", "feat: B authors more");
            let mut snapshot = repo.arc(&worktree);
            snapshot
                .env("ARC_ACTOR", "Author-B")
                .env("ARC_HARNESS", "claude")
                .env("ARC_MODEL", MODEL_B)
                .args(["snapshot", slug.as_str()]);
            if attribution == "contributors" {
                snapshot.args(["--contributors", "Author-A,Author-B"]);
            } else {
                snapshot.args(["--on-behalf-of", "Author-A"]);
            }
            snapshot.assert().success();

            repo.arc(&repo.root)
                .env("ARC_ACTOR", "Independent-C")
                .env("ARC_HARNESS", "claude")
                .env("ARC_MODEL", MODEL_C)
                .args(["review", slug.as_str(), "--verdict", "approved"])
                .assert()
                .success();
            let independent = status(&repo, &slug);
            if independent["has_valid_approval"] != true {
                failures.push(format!(
                    "{slug}: model C only replayed or recorded ceremony, so its read is \
                     independent: {independent}"
                ));
            }

            repo.arc(&repo.root)
                .env("ARC_ACTOR", "Another-Actor")
                .env("ARC_HARNESS", "claude")
                .env("ARC_MODEL", MODEL_A)
                .args(["review", slug.as_str(), "--verdict", "approved"])
                .assert()
                .success();
            let self_read = status(&repo, &slug);
            if self_read["has_valid_approval"] != false {
                failures.push(format!(
                    "{slug}: a non-authoring record must not replace model A's authorship: \
                     {self_read}"
                ));
            }

            let integrated = repo
                .arc(&repo.root)
                .env("ARC_ACTOR", "Lander")
                .env("ARC_HARNESS", "claude")
                .env("ARC_MODEL", MODEL_A)
                .args(["land", slug.as_str()])
                .output()
                .unwrap();
            if integrated.status.success() {
                failures.push(format!(
                    "{slug}: a model A self-review integrated without debt: {}",
                    String::from_utf8_lossy(&integrated.stdout)
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

#[test]
fn an_explicit_contributor_declaration_on_rebase_is_authoritative() {
    let repo = policy(true);
    stdout(repo.arc(&repo.root).args(["begin", "declared-replay"]));
    let worktree = repo.home.join(".worktrees/repo-declared-replay");
    repo.commit(&worktree, "work.txt", "author work\n", "feat: author work");
    snapshot_as(
        &repo,
        &worktree,
        "declared-replay",
        "Author-A",
        "codex",
        MODEL_A,
    );
    repo.commit(&repo.root, "target.txt", "target\n", "chore: target");
    repo.arc(&repo.root)
        .env("ARC_ACTOR", REVIEWER_B)
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", MODEL_B)
        .args([
            "rebase",
            "declared-replay",
            "--contributors",
            "Author-A,Lead-B",
        ])
        .assert()
        .success();

    let replayed = status(&repo, "declared-replay");
    assert_eq!(
        replayed["latest_patchset"]["contributors"],
        serde_json::json!(["Author-A", "Lead-B"]),
        "{replayed}"
    );
    assert_eq!(
        replayed["latest_patchset"]["on_behalf_of"], "Author-A",
        "{replayed}"
    );
    let inherited = replayed["latest_patchset"]["inherited_authors"]
        .as_array()
        .unwrap_or_else(|| panic!("no carried coordinate: {replayed}"));
    assert_eq!(inherited.len(), 1, "{replayed}");
    assert_eq!(inherited[0]["actor"], "Author-A", "{replayed}");
    assert_eq!(inherited[0]["model"], MODEL_A, "{replayed}");

    // The lead declared itself a contributor of the replayed patchset, so its
    // read is authorship and leaves the debt owed.
    repo.arc(&repo.root)
        .env("ARC_ACTOR", REVIEWER_B)
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", MODEL_B)
        .args(["review", "declared-replay", "--verdict", "approved"])
        .assert()
        .success();
    let pending = status(&repo, "declared-replay");
    assert_eq!(pending["has_valid_approval"], false, "{pending}");
    integrate_with_debt(&repo, "declared-replay", REVIEWER_B, MODEL_B);
    repo.arc(&repo.root)
        .env("ARC_ACTOR", REVIEWER_B)
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", MODEL_B)
        .args(["audit", "declared-replay", "--verdict", "approved"])
        .assert()
        .failure();
    assert_eq!(debt(&repo, "declared-replay")["standing"], "owed");
}

#[test]
fn a_solo_declaration_on_rebase_records_only_the_declared_contributor() {
    let repo = policy(true);
    stdout(repo.arc(&repo.root).args(["begin", "solo-replay"]));
    let worktree = repo.home.join(".worktrees/repo-solo-replay");
    repo.commit(&worktree, "work.txt", "author work\n", "feat: author work");
    snapshot_as(
        &repo,
        &worktree,
        "solo-replay",
        "Author-A",
        "codex",
        MODEL_A,
    );
    repo.commit(&repo.root, "target.txt", "target\n", "chore: target");
    repo.arc(&repo.root)
        .env("ARC_ACTOR", REVIEWER_B)
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", MODEL_B)
        .args(["rebase", "solo-replay", "--solo"])
        .assert()
        .success();

    let replayed = status(&repo, "solo-replay");
    assert_eq!(
        replayed["latest_patchset"]["contributors"],
        serde_json::json!([REVIEWER_B]),
        "{replayed}"
    );
    assert!(
        replayed["latest_patchset"]["on_behalf_of"].is_null(),
        "{replayed}"
    );
    assert!(
        replayed["latest_patchset"]
            .get("inherited_authors")
            .is_none(),
        "{replayed}"
    );
    assert_eq!(
        replayed["review_subject"]["effective_author"], REVIEWER_B,
        "{replayed}"
    );
}

#[test]
fn a_replay_that_drops_an_empty_commit_still_inherits_the_replayed_author() {
    let repo = policy(true);
    repo.commit(&repo.root, "file.txt", "base\n", "chore: base file");
    stdout(repo.arc(&repo.root).args(["begin", "dropped-replay"]));
    let worktree = repo.home.join(".worktrees/repo-dropped-replay");
    repo.commit(&worktree, "file.txt", "target\n", "feat: author file");
    repo.commit(&worktree, "work.txt", "author work\n", "feat: author work");
    snapshot_as(
        &repo,
        &worktree,
        "dropped-replay",
        "Author-A",
        "codex",
        MODEL_A,
    );
    // The target lands the file change already, so the replay produces
    // nothing for that commit and drops it; the other one is replayed. Both
    // belong to the patchset the replay was made from.
    repo.commit(&repo.root, "file.txt", "target\n", "chore: target file");
    repo.arc(&repo.root)
        .env("ARC_ACTOR", REVIEWER_B)
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", MODEL_B)
        .args(["rebase", "dropped-replay"])
        .assert()
        .success();

    let replayed = status(&repo, "dropped-replay");
    assert_eq!(
        replayed["latest_patchset"]["actor"], REVIEWER_B,
        "{replayed}"
    );
    assert_eq!(
        replayed["latest_patchset"]["on_behalf_of"], "Author-A",
        "{replayed}"
    );
    assert_eq!(
        inherited_model(&replayed, "Author-A").as_deref(),
        Some(MODEL_A),
        "{replayed}"
    );
    assert_eq!(
        replayed["review_subject"]["effective_author"], "Author-A",
        "{replayed}"
    );
}

const READER_SESSION: &str = "4c0a9d1e-2b7f-4e55-9a31-8d6f0c2e7b14";
const READER_DECLARED: &str = "fixture-declared#high";

/// A reader who declares `READER_DECLARED` in a codex session the store
/// records as `observed`, at high effort.
fn reader_observed_as(repo: &Repo, observed: &str) -> String {
    codex_recording(repo, READER_SESSION, observed);
    format!("codex:{READER_SESSION}:{READER_DECLARED}")
}

/// A change Lead-B orchestrated for `IMPLEMENTER_A` under `plan`, when one is
/// given, reviewed by Lead-B and, with `integrate`, integrated owing a read.
fn implemented_for_a(repo: &Repo, slug: &str, plan: Option<&str>, integrate: bool) {
    let worktree = match plan {
        Some(plan) => begin_with_plan(repo, slug, plan),
        None => {
            stdout(repo.arc(&repo.root).args(["begin", slug]));
            repo.home.join(".worktrees").join(format!("repo-{slug}"))
        }
    };
    repo.commit(&worktree, "work.txt", "work\n", "feat: work");
    let lead = |command: &mut AssertCommand| {
        command
            .env("ARC_ACTOR", REVIEWER_B)
            .env("ARC_HARNESS", "claude")
            .env("ARC_MODEL", MODEL_B);
    };
    let mut snapshot = repo.arc(&worktree);
    lead(&mut snapshot);
    stdout(snapshot.args(["snapshot", slug, "--on-behalf-of", IMPLEMENTER_A]));
    if integrate {
        let mut review = repo.arc(&worktree);
        lead(&mut review);
        review
            .args(["review", slug, "--verdict", "approved"])
            .assert()
            .success();
        integrate_with_debt(repo, slug, REVIEWER_B, MODEL_B);
    }
}

/// `arc <verb> <slug> --verdict approved` by `reader`, with the fixture's
/// codex store.
fn read_by(repo: &Repo, verb: &str, slug: &str, reader: &str) -> std::process::Output {
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "Auditor-X")
        .env("CODEX_HOME", repo.home.join("codex-state"))
        .args([
            verb,
            slug,
            "--verdict",
            "approved",
            "--on-behalf-of",
            reader,
        ])
        .output()
        .unwrap()
}

/// Claim: under `forbid_self_approval`, an approving audit is refused when
/// the model the auditor's session store observed is the ledger
/// implementer's, even though the declared model is not, and the refusal
/// names the observed model, the declared one, and the implementer's.
/// Rejects an auditor escaping the self-audit refusal by declaring a model
/// other than the one its session ran.
#[test]
fn a_self_audit_is_refused_when_the_observed_model_is_the_implementers() {
    let repo = policy(true);
    implemented_for_a(&repo, "observed-self", None, true);
    let reader = reader_observed_as(&repo, "gpt-6.1-sol");
    let output = read_by(&repo, "audit", "observed-self", &reader);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{output:?}");
    for named in [
        "model \"gpt-6.1-sol#high\"",
        "session store observed",
        READER_DECLARED,
        "implementer's model codex:gpt-6.1-sol#xhigh",
        "would discharge its own obligation",
    ] {
        assert!(stderr.contains(named), "{named}: {stderr}");
    }
    let after = status(&repo, "observed-self");
    assert!(after["audit_verdicts"].is_null(), "{after}");
}

/// Claim: an approving review or audit whose reader's session store
/// observed the implementer's model warns, naming the observed model and the
/// declared one, though the declared model is another. Rejects a read that
/// is silent about not being independent because its declaration differs
/// from what its session ran.
#[test]
fn a_read_warns_when_the_observed_model_is_the_implementers() {
    let repo = policy(false);
    implemented_for_a(&repo, "observed-warned", None, false);
    let reader = reader_observed_as(&repo, "gpt-6.1-sol");
    let warned = |output: &std::process::Output, verb: &str| {
        assert!(output.status.success(), "{verb}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        let warning = stderr
            .lines()
            .find(|line| line.contains("an implementer of the audited range"))
            .unwrap_or_else(|| panic!("{verb}: no independence warning in {stderr}"));
        for named in [
            "model \"gpt-6.1-sol#high\"",
            "session store observed",
            READER_DECLARED,
            "codex:gpt-6.1-sol#xhigh",
        ] {
            assert!(warning.contains(named), "{verb}: {named}: {warning}");
        }
    };
    warned(
        &read_by(&repo, "review", "observed-warned", &reader),
        "review",
    );
    integrate_with_debt(&repo, "observed-warned", REVIEWER_B, MODEL_B);
    warned(
        &read_by(&repo, "audit", "observed-warned", &reader),
        "audit",
    );
}

/// Claim: an audit records the planner and orchestrator roles its reader
/// holds when the reader's session store observed the model that planned
/// and orchestrated the work, though the declared model is another.
/// Rejects an audit that hides the roles its reader held behind a
/// declaration its session contradicts.
#[test]
fn an_audit_records_roles_its_observed_model_holds() {
    let repo = policy(true);
    let plan = plan_naming_lead(&repo);
    implemented_for_a(&repo, "observed-roles", Some(&plan), true);
    let reader = reader_observed_as(&repo, "claude-opus-5-5");
    let output = read_by(&repo, "audit", "observed-roles", &reader);
    assert!(output.status.success(), "{output:?}");
    let after = status(&repo, "observed-roles");
    assert_eq!(
        after["audit_verdicts"][0]["held_roles"],
        serde_json::json!(["planner", "orchestrator"]),
        "{after}"
    );
}

/// Claim: under `forbid_self_approval`, the review gate rejects an approval
/// whose reviewer's session store observed the ledger implementer's model,
/// though the verdict records another declared model; integration refuses,
/// and the rejection names the observed and the recorded model. Rejects a
/// gate that judges the stored verdict by its declaration alone, so a
/// self-approval lands by declaring a model its session did not run.
#[test]
fn the_gate_rejects_an_approval_whose_observed_model_is_the_implementers() {
    let repo = policy(true);
    implemented_for_a(&repo, "gate-observed", None, false);
    let reader = reader_observed_as(&repo, "gpt-6.1-sol");
    let output = read_by(&repo, "review", "gate-observed", &reader);
    assert!(output.status.success(), "{output:?}");

    let state = status(&repo, "gate-observed");
    let reason = state["verdict_assessments"][0]["rejection_reason"]
        .as_str()
        .unwrap_or_else(|| panic!("the approval was not rejected: {state}"));
    for named in [
        "self-approval",
        "observed model gpt-6.1-sol#high",
        READER_DECLARED,
        "implementer's model codex:gpt-6.1-sol#xhigh",
    ] {
        assert!(reason.contains(named), "{named}: {reason}");
    }
    let refused = repo
        .arc(&repo.root)
        .env("ARC_ACTOR", REVIEWER_B)
        .args(["land", "gate-observed"])
        .output()
        .unwrap();
    assert!(!refused.status.success(), "{refused:?}");
    assert_eq!(status(&repo, "gate-observed")["state"], "open");
}

/// Claim: a recorded audit whose auditor's session store observed the
/// ledger implementer's model discharges no review debt, though it records
/// another declared model, and the debt names that read and the observed
/// model. Rejects discharge that judges the stored read by its declaration
/// alone, so the implementer's model answers its own review obligation.
#[test]
fn an_audit_whose_observed_model_is_the_implementers_discharges_no_debt() {
    let repo = policy(false);
    implemented_for_a(&repo, "discharge-observed", None, true);
    let reader = reader_observed_as(&repo, "gpt-6.1-sol");
    let output = read_by(&repo, "audit", "discharge-observed", &reader);
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(!text.contains("debt discharged"), "{text}");
    assert!(text.contains("observed model gpt-6.1-sol#high"), "{text}");

    let after = debt(&repo, "discharge-observed");
    assert_eq!(after["standing"], "owed", "{after}");
    assert!(after["discharged_by"].is_null(), "{after}");
}

#[test]
fn byte_identical_fallback_rebase_carries_approval_and_requires_destination_gates() {
    let repo = policy(true);
    repo.redeclare_gates("[gates.unit]\ncommand = 'true'\n");
    stdout(
        repo.arc(&repo.root)
            .args(["begin", "approved-replay", "--dangerous"]),
    );
    let worktree = repo.home.join(".worktrees/repo-approved-replay");
    repo.commit(
        &worktree,
        "work.txt",
        "original change\n",
        "feat: author work",
    );
    snapshot_as(
        &repo,
        &worktree,
        "approved-replay",
        "Author-A",
        "codex",
        MODEL_A,
    );
    stdout(
        repo.arc(&worktree)
            .env("ARC_ACTOR", REVIEWER_B)
            .env("ARC_HARNESS", "claude")
            .env("ARC_MODEL", MODEL_B)
            .args(["review", "approved-replay", "--verdict", "approved"]),
    );
    stdout(
        repo.arc(&worktree)
            .args(["verify", "approved-replay", "--all"]),
    );
    repo.commit(
        &repo.root,
        "target.txt",
        "independent target work\n",
        "chore: advance target",
    );
    stdout(
        repo.arc(&worktree)
            .env("PATH", path_without_git_replay(&repo))
            .args(["rebase", "approved-replay"]),
    );
    let replayed = status(&repo, "approved-replay");
    assert_eq!(
        replayed["replayed_approval"]["kind"], "replayed-identical",
        "{replayed}"
    );
    assert_eq!(replayed["has_valid_approval"], true, "{replayed}");
    repo.arc(&worktree)
        .args(["check", "approved-replay"])
        .assert()
        .failure();

    stdout(
        repo.arc(&worktree)
            .args(["verify", "approved-replay", "--all"]),
    );
    stdout(repo.arc(&worktree).args(["land", "approved-replay"]));
    let shipped = status(&repo, "approved-replay");
    assert_eq!(
        shipped["closure"]["authorization"]["replayed_approval"]["kind"], "replayed-identical",
        "{shipped}"
    );
    assert!(shipped["debt"].is_null(), "{shipped}");
}

#[test]
fn identical_rebase_does_not_carry_a_self_approval() {
    let repo = policy(true);
    for (slug, fallback) in [("self-native", false), ("self-fallback", true)] {
        stdout(repo.arc(&repo.root).args(["begin", slug, "--dangerous"]));
        let worktree = repo.home.join(format!(".worktrees/repo-{slug}"));
        repo.commit(&worktree, "work.txt", "author work\n", "feat: author work");
        snapshot_as(&repo, &worktree, slug, "Author-A", "codex", MODEL_A);
        stdout(
            repo.arc(&worktree)
                .env("ARC_ACTOR", REVIEWER_B)
                .env("ARC_HARNESS", "codex")
                .env("ARC_MODEL", MODEL_A)
                .args(["review", slug, "--verdict", "approved"]),
        );
        assert_eq!(status(&repo, slug)["has_valid_approval"], false);
        repo.commit(
            &repo.root,
            &format!("{slug}.txt"),
            "target move\n",
            "chore: target",
        );
        let mut rebase = repo.arc(&worktree);
        rebase.env("ARC_ACTOR", "Replayer").args(["rebase", slug]);
        if fallback {
            rebase.env("PATH", path_without_git_replay(&repo));
        }
        stdout(&mut rebase);
        let report = status(&repo, slug);
        assert_eq!(report["has_valid_approval"], false, "{report}");
        assert!(report["replayed_approval"].is_null(), "{report}");
        assert!(
            report["latest_patchset"]["replayed_identical_from"].is_null(),
            "{report}"
        );
        if fallback {
            assert_eq!(
                report["review_subject"]["effective_author"], "Replayer",
                "{report}"
            );
        }
    }
}

#[test]
fn author_reads_do_not_count_toward_an_independent_final_round() {
    let repo = policy(true);
    let slug = "independent-rounds";
    stdout(
        repo.arc(&repo.root)
            .args(["begin", slug, "--dangerous", "--review-rounds", "2"]),
    );
    let worktree = repo.home.join(".worktrees/repo-independent-rounds");
    repo.commit(&worktree, "work.txt", "first draft\n", "feat: author work");
    snapshot_as(&repo, &worktree, slug, "Author-A", "codex", MODEL_A);
    stdout(
        repo.arc(&worktree)
            .env("ARC_ACTOR", "Author-A")
            .env("ARC_HARNESS", "codex")
            .env("ARC_MODEL", MODEL_A)
            .args([
                "review",
                slug,
                "--verdict",
                "changes-requested",
                "--cause",
                "executor",
            ]),
    );
    repo.commit(&worktree, "work.txt", "second draft\n", "fix: revise draft");
    snapshot_as(&repo, &worktree, slug, "Author-A", "codex", MODEL_A);

    let review = stdout(
        repo.arc(&worktree)
            .env("ARC_ACTOR", REVIEWER_B)
            .env("ARC_HARNESS", "claude")
            .env("ARC_MODEL", MODEL_B)
            .args([
                "review",
                slug,
                "--verdict",
                "changes-requested",
                "--cause",
                "executor",
                "--findings-json",
                "-",
            ])
            .write_stdin(
                r#"[{"summary":"Repair the boundary","severity":"major","blocking":true}]"#,
            ),
    );
    let finding = review
        .lines()
        .find_map(|line| line.strip_prefix("finding: "))
        .unwrap();
    stdout(
        repo.arc(&worktree)
            .args(["resolve", slug, finding, "--status", "resolved"]),
    );
    let report = status(&repo, slug);
    assert!(report["reviewed_with_findings"].is_null(), "{report}");
    repo.arc(&worktree).args(["check", slug]).assert().code(3);
}

#[test]
fn carried_approval_is_rechecked_against_the_reviewed_authorship() {
    let repo = policy(false);
    let slug = "replay-policy-tightens";
    stdout(repo.arc(&repo.root).args(["begin", slug, "--dangerous"]));
    let worktree = repo.home.join(".worktrees/repo-replay-policy-tightens");
    repo.commit(&worktree, "work.txt", "author work\n", "feat: author work");
    snapshot_as(&repo, &worktree, slug, "Author-A", "codex", MODEL_A);
    stdout(
        repo.arc(&worktree)
            .env("ARC_ACTOR", REVIEWER_B)
            .env("ARC_HARNESS", "codex")
            .env("ARC_MODEL", MODEL_A)
            .args(["review", slug, "--verdict", "approved"]),
    );
    repo.commit(&repo.root, "target.txt", "advance\n", "chore: target");
    stdout(repo.arc(&worktree).args(["rebase", slug]));
    let report = status(&repo, slug);
    assert_eq!(report["has_valid_approval"], true, "{report}");
    assert_eq!(report["replayed_approval"]["kind"], "replayed-identical");
    fs::write(
        repo.root.join(".git/arc/operator-policy.toml"),
        "[policy]\nforbid_self_approval = true\n",
    )
    .unwrap();
    let report = status(&repo, slug);
    assert_eq!(report["has_valid_approval"], false, "{report}");
    assert!(
        report["approval_rejection_reason"]
            .as_str()
            .unwrap()
            .contains("matches the ledger implementer"),
        "{report}"
    );
}

#[test]
fn begin_final_round_max_lines_is_lead_only() {
    let repo = Repo::new();
    for role in ["implementer", "reviewer"] {
        repo.arc(&repo.root)
            .env("ARC_ROLE", role)
            .args([
                "begin",
                "non-lead-limit",
                "--no-worktree",
                "--final-round-max-lines",
                "10",
            ])
            .assert()
            .failure()
            .stderr(predicates::str::contains("begin --final-round-max-lines"));
    }
    stdout(repo.arc(&repo.root).args([
        "begin",
        "lead-limit",
        "--no-worktree",
        "--final-round-max-lines",
        "10",
    ]));
}

#[test]
fn sessionless_review_warns_for_the_represented_model_only() {
    for (slug, reader, recorder, warns) in [
        ("worker-match", "agent:gpt-6.1-sol#high", MODEL_B, true),
        ("lead-match", "agent:other.1#high", MODEL_A, false),
    ] {
        let repo = policy(true);
        implemented_for_a(&repo, slug, None, false);
        let output = repo
            .arc(&repo.root)
            .env("ARC_MODEL", recorder)
            .args([
                "review",
                slug,
                "--verdict",
                "approved",
                "--on-behalf-of",
                reader,
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            stderr.contains("an implementer of the audited range"),
            warns,
            "{stderr}"
        );
        let state = status(&repo, slug);
        assert_eq!(state["verdict_assessments"].as_array().unwrap().len(), 1);
        let reason = &state["verdict_assessments"][0]["rejection_reason"];
        if warns {
            assert!(
                reason
                    .as_str()
                    .is_some_and(|text| text.contains("reviewer's model gpt-6.1-sol#high matches")),
                "{state}"
            );
        } else {
            assert!(reason.is_null(), "{state}");
        }
    }
}

/// Invariant I6: An implementer's own read cannot count as independent clearance.
///
/// Bad state: resolving `[danger] paths` over `state.base..head` misclassifies
/// a rebased non-protected change as dangerous after target-only protected
/// edits, OR raising `effective_base` to an unowned `state.base` lets a stacked
/// change sitting on an unblocked `[danger]` commit between target and
/// `state.base` bypass `forbid_self_approval` and clear itself.
///
/// Verifies all three boundaries in one repository:
/// 1. Target-only `[danger]` commit before `merge_base(target, head)` leaves a
///    rebased non-protected change `untouched` with dual-range diagnostics
///    (`opening_range` and `effective_range`).
/// 2. A rebased change modifying a `[danger]` path stays `declared-path` and
///    refuses self-approval under `forbid_self_approval`.
/// 3. A stacked change sitting on an unowned/unblocked `[danger]` commit
///    between `target` and `state.base` stays `declared-path`, reports both
///    `opening_range` and `effective_range`, and refuses self-approval.
#[test]
fn effective_danger_range_rebased_and_stacked_floor_guards() {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/policy.toml"),
        "[policy]\nforbid_self_approval = true\n\n[danger]\npaths = [\"src/auth.rs\"]\n",
    )
    .unwrap();
    fs::create_dir_all(repo.root.join("src")).unwrap();
    fs::write(
        repo.root.join("src/auth.rs"),
        "pub fn verify() -> bool { true }\n",
    )
    .unwrap();
    git(&repo.root, &["add", "."]);
    git(&repo.root, &["commit", "-m", "policy and initial auth"]);
    let t0 = repo.head(&repo.root);

    // Open two changes at t0 before target advances.
    stdout(repo.arc(&repo.root).args(["begin", "rebased-safe"]));
    let wt_safe = repo.home.join(".worktrees/repo-rebased-safe");
    stdout(repo.arc(&repo.root).args(["begin", "rebased-danger"]));
    let wt_danger = repo.home.join(".worktrees/repo-rebased-danger");

    // Target advances with a target-only [danger] commit t1.
    repo.commit(
        &repo.root,
        "src/auth.rs",
        "pub fn verify() -> bool { /* target edit */ true }\n",
        "feat(target): touch protected auth",
    );
    let t1 = repo.head(&repo.root);

    // Case 1: rebased-safe edits only README.md and rebases onto t1.
    repo.commit(&wt_safe, "README.md", "docs update\n", "docs: safe update");
    git(&wt_safe, &["rebase", &t1]);
    let safe_head = repo.head(&wt_safe);
    stdout(
        repo.arc(&wt_safe)
            .env("ARC_ACTOR", "Author-A")
            .env("ARC_HARNESS", "codex")
            .env("ARC_MODEL", MODEL_A)
            .args(["snapshot", "rebased-safe"]),
    );
    repo.arc(&wt_safe)
        .env("ARC_ACTOR", "Author-A")
        .env("ARC_HARNESS", "codex")
        .env("ARC_MODEL", MODEL_A)
        .args(["review", "rebased-safe", "--verdict", "approved"])
        .assert()
        .success();

    let safe_status = status(&repo, "rebased-safe");
    assert_eq!(safe_status["danger"]["dangerous"], false, "{safe_status}");
    assert_eq!(safe_status["danger"]["rule"], "untouched", "{safe_status}");
    assert_eq!(
        safe_status["danger"]["opening_range"],
        format!("{t0}..{safe_head}"),
        "{safe_status}"
    );
    assert_eq!(
        safe_status["danger"]["effective_range"],
        format!("{t1}..{safe_head}"),
        "{safe_status}"
    );
    let safe_check = json_stdout(repo.arc(&wt_safe).args(["check", "rebased-safe", "--json"]));
    assert_eq!(safe_check["ready"], true, "{safe_check}");
    assert_eq!(safe_check["danger"]["rule"], "untouched", "{safe_check}");
    assert_eq!(
        safe_check["danger"]["opening_range"],
        format!("{t0}..{safe_head}"),
        "{safe_check}"
    );
    assert_eq!(
        safe_check["danger"]["effective_range"],
        format!("{t1}..{safe_head}"),
        "{safe_check}"
    );
    let safe_check_text = stdout(repo.arc(&wt_safe).args(["check", "rebased-safe"]));
    assert!(
        safe_check_text.contains(&format!("opening range {t0}..{safe_head}"))
            && safe_check_text.contains(&format!("effective range {t1}..{safe_head}")),
        "{safe_check_text}"
    );

    // Case 2: rebased-danger modifies src/auth.rs on top of t1 and must refuse self-approval.
    git(&wt_danger, &["rebase", &t1]);
    repo.commit(
        &wt_danger,
        "src/auth.rs",
        "pub fn verify() -> bool { /* branch danger edit */ false }\n",
        "feat: modify protected auth",
    );
    let danger_head = repo.head(&wt_danger);
    stdout(
        repo.arc(&wt_danger)
            .env("ARC_ACTOR", "Author-A")
            .env("ARC_HARNESS", "codex")
            .env("ARC_MODEL", MODEL_A)
            .args(["snapshot", "rebased-danger"]),
    );
    repo.arc(&wt_danger)
        .env("ARC_ACTOR", "Author-A")
        .env("ARC_HARNESS", "codex")
        .env("ARC_MODEL", MODEL_A)
        .args(["review", "rebased-danger", "--verdict", "approved"])
        .assert()
        .success();

    let danger_check_out = repo
        .arc(&wt_danger)
        .args(["check", "rebased-danger", "--json"])
        .assert()
        .code(3)
        .get_output()
        .stdout
        .clone();
    let danger_check: serde_json::Value = serde_json::from_slice(&danger_check_out).unwrap();
    assert_eq!(danger_check["ready"], false, "{danger_check}");
    assert_eq!(danger_check["danger"]["dangerous"], true, "{danger_check}");
    assert_eq!(
        danger_check["danger"]["rule"], "declared-path",
        "{danger_check}"
    );
    assert_eq!(
        danger_check["danger"]["paths"],
        serde_json::json!(["src/auth.rs"]),
        "{danger_check}"
    );
    assert_eq!(
        danger_check["danger"]["opening_range"],
        format!("{t0}..{danger_head}"),
        "{danger_check}"
    );
    assert_eq!(
        danger_check["danger"]["effective_range"],
        format!("{t1}..{danger_head}"),
        "{danger_check}"
    );

    // Case 3: stacked change sitting on an unowned/unblocked [danger] commit P1 between
    // target (t1) and state.base (P1) must stay declared-path and refuse self-approval.
    git(&repo.root, &["checkout", "-b", "unowned-parent", &t1]);
    repo.commit(
        &repo.root,
        "src/auth.rs",
        "pub fn verify() -> bool { /* unowned danger commit */ false }\n",
        "feat: unowned danger commit",
    );
    let p1 = repo.head(&repo.root);
    git(&repo.root, &["checkout", "master"]);

    stdout(
        repo.arc(&repo.root)
            .args(["begin", "stacked-unowned", "--base", &p1]),
    );
    let wt_stacked = repo.home.join(".worktrees/repo-stacked-unowned");
    repo.commit(
        &wt_stacked,
        "README.md",
        "stacked safe doc\n",
        "docs: stacked safe edit",
    );
    let stacked_head = repo.head(&wt_stacked);
    stdout(
        repo.arc(&wt_stacked)
            .env("ARC_ACTOR", "Author-A")
            .env("ARC_HARNESS", "codex")
            .env("ARC_MODEL", MODEL_A)
            .args(["snapshot", "stacked-unowned"]),
    );
    repo.arc(&wt_stacked)
        .env("ARC_ACTOR", "Author-A")
        .env("ARC_HARNESS", "codex")
        .env("ARC_MODEL", MODEL_A)
        .args(["review", "stacked-unowned", "--verdict", "approved"])
        .assert()
        .success();

    let stacked_check_out = repo
        .arc(&wt_stacked)
        .args(["check", "stacked-unowned", "--json"])
        .assert()
        .code(3)
        .get_output()
        .stdout
        .clone();
    let stacked_check: serde_json::Value = serde_json::from_slice(&stacked_check_out).unwrap();
    assert_eq!(stacked_check["ready"], false, "{stacked_check}");
    assert_eq!(
        stacked_check["danger"]["dangerous"], true,
        "{stacked_check}"
    );
    assert_eq!(
        stacked_check["danger"]["rule"], "declared-path",
        "{stacked_check}"
    );
    assert_eq!(
        stacked_check["danger"]["paths"],
        serde_json::json!(["src/auth.rs"]),
        "{stacked_check}"
    );
    assert_eq!(
        stacked_check["danger"]["opening_range"],
        format!("{p1}..{stacked_head}"),
        "{stacked_check}"
    );
    assert_eq!(
        stacked_check["danger"]["effective_range"],
        format!("{t1}..{stacked_head}"),
        "{stacked_check}"
    );
}
