//! Preview must leave even unreachable objects and linked indexes untouched.
use super::*;
mod diagnosis;
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;

fn inventory(repo: &Repo) -> BTreeMap<PathBuf, String> {
    fn collect(dir: &Path, files: &mut BTreeMap<PathBuf, String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                collect(&path, files);
            } else if kind.is_file() {
                files.insert(
                    path.clone(),
                    hex::encode(Sha256::digest(fs::read(path).unwrap())),
                );
            } else {
                files.insert(path.clone(), format!("{:?}", fs::read_link(path).unwrap()));
            }
        }
    }
    let mut files = BTreeMap::new();
    collect(&repo.root, &mut files);
    collect(&repo.home, &mut files);
    files
}

fn unchanged(repo: &Repo, before: &BTreeMap<PathBuf, String>) {
    let after = inventory(repo);
    let changed = before
        .keys()
        .chain(after.keys())
        .filter(|path| before.get(*path) != after.get(*path))
        .collect::<Vec<_>>();
    assert!(changed.is_empty(), "preview changed {changed:?}");
    let scratch = repo.home.join("cache/arc");
    if scratch.exists() {
        assert!(fs::read_dir(scratch).unwrap().all(|entry| !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with("composition-")));
    }
}

fn projected(repo: &Repo, slug: &str, base: Option<&str>) -> String {
    let mut begin = repo.arc(&repo.root);
    begin.args(["begin", slug]);
    if let Some(base) = base {
        begin.args(["--base", base]);
    }
    let id = opened_change_id(&stdout(&mut begin));
    let wt = repo.home.join(format!(".worktrees/repo-{slug}"));
    repo.commit(&wt, &format!("{slug}.txt"), slug, "feat: add file");
    stdout(
        repo.arc(&wt)
            .args(["snapshot", &id, "--solo", "--model", "worker#medium"])
            .env("ARC_HARNESS", "codex"),
    );
    stdout(
        repo.arc(&wt)
            .args([
                "review",
                &id,
                "--verdict",
                "approved",
                "--model",
                "reader#high",
            ])
            .env("ARC_HARNESS", "claude")
            .env("ARC_ACTOR", "reader"),
    );
    id
}

#[test]
fn projected_stack_and_replay_match_disposable_install_layer_for_layer() {
    let repo = gated_repo();
    let a = projected(&repo, "first", None);
    let first = repo.head(&repo.home.join(".worktrees/repo-first"));
    let b = projected(&repo, "second", Some(&first));
    let c = projected(&repo, "third", None);
    stdout(
        repo.arc(&repo.root)
            .args(["metadata", &b, "--blocked-by", &a]),
    );
    relate(&repo, &b, &c);
    let before = inventory(&repo);
    let now = Instant::now();
    let report = json_stdout(repo.arc(&repo.root).args([
        "integrate",
        "--together",
        &b,
        &a,
        &c,
        "--preview",
        "--json",
    ]));
    assert_eq!(report["schema"], "arc-composition-preview/1");
    assert_eq!(report["diagnostic_only"], true);
    let view = &report["repositories"][0];
    eprintln!(
        "composition wall={:?} replay_ms={} scratch_bytes={}",
        now.elapsed(),
        view["replay_ms"],
        view["scratch_bytes"]
    );
    assert!(view["scratch_bytes"].as_u64().unwrap() > 0);
    assert_eq!(view["plan"]["shape"], "composed");
    assert_eq!(view["layers"][0]["head_changed"], true);
    assert_eq!(view["layers"][1]["parent_changed"], true);
    assert_eq!(view["plan"]["members"][1]["replayed"], false);
    assert_eq!(
        view["plan"]["gates"]["smoke"]["required_by"],
        json!([a, b, c])
    );
    assert_eq!(view["obligations"][0]["required_by"], json!([a, b, c]));
    assert_eq!(
        view["plan"]["members"][1]["prerequisites"][0]["change_id"],
        a
    );
    assert_eq!(view["plan"]["members"][2]["replayed"], true);
    assert_eq!(
        view["plan"]["members"][2]["auto_trailers"],
        json!(["Implemented-by: codex:worker#medium"])
    );
    let plain =
        stdout(
            repo.arc(&repo.root)
                .args(["integrate", "--together", &b, &a, &c, "--preview"]),
        );
    assert!(plain.contains("Diagnostic only") && plain.contains(view["tree"].as_str().unwrap()));
    unchanged(&repo, &before);
    stdout(
        repo.arc(&repo.root)
            .args(["integrate", "--together", &b, &a, &c]),
    );
    assert_ne!(git_out(&repo.root, &["rev-parse", "master~2"]), first);
    for (i, id) in [&a, &b, &c].into_iter().enumerate() {
        let layer = &view["layers"][i];
        let commit = format!("master~{}", 2 - i);
        assert_eq!(layer["change_id"], *id);
        assert_eq!(
            layer["before_tree"],
            git_out(&repo.root, &["rev-parse", &format!("{commit}^1^{{tree}}")])
        );
        assert_eq!(
            layer["after_tree"],
            git_out(&repo.root, &["rev-parse", &format!("{commit}^{{tree}}")])
        );
        assert_eq!(layer["identical_edit"], true);
        let message = git_out(&repo.root, &["log", "-1", "--format=%B", &commit]);
        assert!(
            message.contains("Implemented-by: codex:worker#medium"),
            "{message}"
        );
        assert_eq!(message.contains("Reviewed-by: claude:reader#high"), i < 2);
    }
    assert_eq!(
        view["tree"],
        git_out(&repo.root, &["rev-parse", "master^{tree}"])
    );
}

#[test]
fn conflicting_prefix_cannot_be_installed_or_split() {
    let repo = gated_repo();
    let mut ids = Vec::new();
    for slug in ["left", "right"] {
        let id = opened_change_id(&stdout(repo.arc(&repo.root).args(["begin", slug])));
        let wt = repo.home.join(format!(".worktrees/repo-{slug}"));
        repo.commit(&wt, "shared", slug, "test: write both sides");
        stdout(repo.arc(&wt).args(["snapshot", &id]));
        stdout(repo.arc(&wt).args(["review", &id, "--verdict", "approved"]));
        ids.push(id);
    }
    let before = inventory(&repo);
    let args = [
        "integrate",
        "--together",
        &ids[0],
        &ids[1],
        "--preview",
        "--json",
    ];
    let out = repo.arc(&repo.root).args(args).output().unwrap();
    assert_eq!(out.status.code(), Some(11), "{}", stderr_of(&out));
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    let view = &report["repositories"][0];
    assert_eq!(view["failure"]["successful_prefix"], json!([ids[0]]));
    assert_eq!(view["failure"]["change_id"], ids[1]);
    assert!(view["failure"]["message"]
        .as_str()
        .unwrap()
        .contains("conflicts"));
    assert!(view["tree"].is_null());
    assert_eq!(view["layers"].as_array().unwrap().len(), 1);
    for flags in [
        vec!["--dry-run"],
        vec!["--max-attempts", "1"],
        vec!["--max-attempts", "2"],
        vec!["--recover", "attempt"],
        vec!["--abandon", "attempt", "--reason", "why"],
    ] {
        repo.arc(&repo.root).args(args).args(flags).assert().code(2);
    }
    unchanged(&repo, &before);
}

#[test]
fn no_hooks_signing_gates_probes_or_repair_and_no_missing_object_fallback() {
    let repo = Repo::new();
    repo.redeclare_gates("[gates.smoke]\ncommand='touch \"$HOME/gate\"'\nenvironment='touch \"$HOME/probe\" && echo ok'\n");
    let a = projected(&repo, "first", None);
    let b = projected(&repo, "second", None);
    stdout(
        repo.arc(&repo.home.join(".worktrees/repo-first"))
            .args(["verify", &a, "--all"]),
    );
    for name in ["probe", "gate"] {
        fs::remove_file(repo.home.join(name)).unwrap();
    }
    let hook = repo.root.join(".git/hooks/reference-transaction");
    fs::create_dir_all(hook.parent().unwrap()).unwrap();
    fs::write(&hook, "#!/bin/sh\ntouch \"$HOME/invoked\"\nexit 1\n").unwrap();
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    git(&repo.root, &["config", "commit.gpgsign", "true"]);
    for key in ["core.fsmonitor", "gpg.program", "credential.helper"] {
        git(&repo.root, &["config", key, hook.to_str().unwrap()]);
    }
    let args = ["integrate", "--together", &a, &b, "--preview", "--json"];
    let before = inventory(&repo);
    let report = json_stdout(repo.arc(&repo.root).args(args));
    assert_eq!(
        report["repositories"][0]["obligations"][0]["environment_probe_required"],
        true
    );
    unchanged(&repo, &before);
    git(
        &repo.root,
        &["config", "filter.test.clean", hook.to_str().unwrap()],
    );
    let before = inventory(&repo);
    repo.arc(&repo.root)
        .args(args)
        .assert()
        .failure()
        .stderr(predicates::str::contains("parity"));
    unchanged(&repo, &before);
    git(&repo.root, &["config", "--unset", "filter.test.clean"]);
    let head = repo.head(&repo.home.join(".worktrees/repo-first"));
    fs::remove_file(
        repo.root
            .join(format!(".git/objects/{}/{}", &head[..2], &head[2..])),
    )
    .unwrap();
    let before = inventory(&repo);
    repo.arc(&repo.root)
        .args(args)
        .assert()
        .failure()
        .stdout("");
    unchanged(&repo, &before);
    let empty = Repo::new();
    let before = inventory(&empty);
    empty
        .arc(&empty.root)
        .args(["integrate", "--together", "missing", "--preview"])
        .assert()
        .failure();
    unchanged(&empty, &before);
}

#[test]
fn target_motion_during_replay_invalidates_every_tree() {
    let repo = gated_repo();
    let ((a, _, first), (b, _, _)) = independent(&repo);
    let target = repo.root.join(".git/refs/heads/master");
    let bin = repo.home.join("bin");
    fs::create_dir(&bin).unwrap();
    let path = std::env::var_os("PATH").unwrap();
    let git = std::env::split_paths(&path)
        .map(|p| p.join("git"))
        .find(|p| p.is_file())
        .unwrap();
    let wrapper = bin.join("git");
    fs::write(
        &wrapper,
        format!(
            r#"#!/bin/sh
for arg do
    if [ "$arg" = replay ]; then
        test "$(stat -c %a "$GIT_OBJECT_DIRECTORY/../..")" = 700 || exit 88
        echo {} > '{}'
    fi
done
exec '{}' "$@"
"#,
            first,
            target.display(),
            git.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    let path =
        std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&path))).unwrap();
    let mut expected = inventory(&repo);
    expected.insert(
        target.clone(),
        hex::encode(Sha256::digest(format!("{first}\n"))),
    );
    let out = repo
        .arc(&repo.root)
        .args(["integrate", "--together", &a, &b, "--preview", "--json"])
        .env("PATH", path)
        .output()
        .unwrap();
    assert!(
        !out.status.success() && out.stdout.is_empty(),
        "{}",
        stderr_of(&out)
    );
    assert!(
        stderr_of(&out).contains("target_before moved"),
        "{}",
        stderr_of(&out)
    );
    assert_eq!(fs::read_to_string(target).unwrap().trim(), first);
    unchanged(&repo, &expected);
}

#[test]
fn cross_project_preview_requires_each_single_member_to_be_ready() {
    let fx = CrossRepoFixture::new();
    let (a, _, _) = fx.open_ready(&fx.host, "host-edit");
    let (b, wt, _) = fx.open_reviewed(&fx.ext, "ext-edit");
    let foreign = format!("ext::{b}");
    stdout(
        fx.arc(&fx.host)
            .args(["metadata", &a, "--lands-with", &foreign]),
    );
    let args = [
        "integrate",
        "--together",
        &foreign,
        &a,
        "--preview",
        "--json",
    ];
    let before = inventory(&fx.base);
    fx.arc(&fx.host).args(args).assert().code(5).stdout("");
    fx.arc(&fx.host)
        .args(["integrate", "--together", &a, "--preview"])
        .assert()
        .code(19);
    unchanged(&fx.base, &before);
    stdout(fx.arc(&wt).args(["verify", &b, "--all"]));
    let before = inventory(&fx.base);
    let report = json_stdout(fx.arc(&fx.host).args(args));
    assert!(report["compatibility_gap"]
        .as_str()
        .unwrap()
        .contains("partially"));
    for (index, (project, tree)) in [
        ("ext", &wt),
        ("host", &fx.base.home.join(".worktrees/host-host-edit")),
    ]
    .into_iter()
    .enumerate()
    {
        let view = &report["repositories"][index];
        assert_eq!(view["project"], project);
        assert_eq!(view["mode"], "integrate");
        assert_eq!(view["tree"], git_out(tree, &["rev-parse", "HEAD^{tree}"]));
    }
    unchanged(&fx.base, &before);
    fx.base.commit(&fx.ext, "new", "different", "test: diverge");
    let before = inventory(&fx.base);
    fx.arc(&fx.host).args(args).assert().code(11).stdout("");
    unchanged(&fx.base, &before);
}

#[test]
fn clean_replay_with_changed_edit_reports_the_unread_obligation() {
    let repo = gated_repo();
    let original = (1..=20).map(|i| format!("line {i}\n")).collect::<String>();
    repo.commit(&repo.root, "shared", &original, "test: seed file");
    let ((a, lower, _), (b, upper, _)) = independent(&repo);
    for (id, wt, old) in [(&a, &lower, "line 1\n"), (&b, &upper, "line 20\n")] {
        repo.commit(
            wt,
            "shared",
            &original.replace(old, "edited\n"),
            "test: clean merge",
        );
        stdout(repo.arc(wt).args(["snapshot", id]));
        stdout(repo.arc(wt).args(["review", id, "--verdict", "approved"]));
    }
    let before = inventory(&repo);
    let args = ["integrate", "--together", &a, &b, "--preview", "--json"];
    let result = repo.arc(&repo.root).args(args).output().unwrap();
    assert_eq!(result.status.code(), Some(3), "{}", stderr_of(&result));
    let refused: Value = serde_json::from_slice(&result.stdout).unwrap();
    let step = &refused["repositories"][0];
    assert!(step["tree"].is_null());
    assert_eq!(step["failure"]["change_id"], b);
    assert_eq!(step["layers"][1]["identical_edit"], false);
    let with_debt = json_stdout(
        repo.arc(&repo.root)
            .args(args)
            .args(["--debt", "unread context"]),
    );
    let step = &with_debt["repositories"][0];
    assert_eq!(
        step["plan"]["members"][1]["planned_debt"]["kind"],
        "replayed-unread"
    );
    assert_eq!(step["tree"], step["layers"][1]["after_tree"]);
    unchanged(&repo, &before);
}

#[test]
fn stale_branches_and_invalid_budgets_refuse_without_repair() {
    let repo = gated_repo();
    let ((a, _, _), (b, wt, _)) = independent(&repo);
    let args = ["integrate", "--together", &a, &b, "--preview", "--json"];
    repo.declare_gates_locally(
        "[budget]\ntotal='9s'\n[gates.smoke]\ncommand='test -f README.md'\nbudget='10s'\n",
    );
    let before = inventory(&repo);
    repo.arc(&repo.root)
        .args(args)
        .assert()
        .code(5)
        .stderr(predicates::str::contains("exceeds total"));
    unchanged(&repo, &before);
    repo.commit(&wt, "stale", "new", "test: advance after snapshot");
    let before = inventory(&repo);
    repo.arc(&repo.root)
        .args(args)
        .assert()
        .code(3)
        .stderr(predicates::str::contains("branch moved"));
    unchanged(&repo, &before);
}

#[test]
fn authority_refusal_precedes_unsupported_equivalence() {
    let repo = gated_repo();
    let (id, _, _) = reviewed_change(&repo, "local", None);
    let peer = Repo::new();
    let peer_id = json_stdout(peer.arc(&peer.root).args(["replica", "id", "--json"]));
    stdout(repo.arc(&repo.root).args(["replica", "init", "origin"]));
    stdout(repo.arc(&repo.root).args([
        "replica",
        "pair",
        "peer",
        "--repository-id",
        peer_id["repository_id"].as_str().unwrap(),
    ]));
    stdout(
        repo.arc(&repo.root)
            .args(["replica", "authority", "offer", "--to", "peer"]),
    );
    git(&repo.root, &["config", "filter.example.clean", "false"]);
    let before = inventory(&repo);
    repo.arc(&repo.root)
        .args([
            "integrate",
            "--together",
            &id,
            "--preview",
            "--debt",
            "cannot grant permission",
        ])
        .assert()
        .code(17)
        .stderr(predicates::str::contains("authority"));
    unchanged(&repo, &before);
}

#[test]
fn an_unapproved_patchset_retains_its_obligation_and_closure() {
    let repo = gated_repo();
    let (a, _, _) = reviewed_change(&repo, "first", None);
    let (b, _, _) = change_with_patchset(&repo, "second");
    let args = ["integrate", "--together", &a, &b, "--preview", "--json"];
    let before = inventory(&repo);
    repo.arc(&repo.root).args(args).assert().code(3);
    let data = json_stdout(
        repo.arc(&repo.root)
            .args(args)
            .args(["--debt", "missing read"]),
    );
    let members = &data["repositories"][0]["plan"]["members"];
    assert_eq!(members[1]["planned_debt"]["kind"], "nothing-read");
    unchanged(&repo, &before);
}

#[test]
fn divergent_target_planning_preserves_claim_and_occupied_pool() {
    let repo = gated_repo();
    repo.commit(
        &repo.root,
        ".arc/worktrees.toml",
        "[slots]\nsize=1\nidentity='touch \"$HOME/identity\" && printf fixed'\n",
        "test: declare pool",
    );
    let ((a, _, _), (b, _, _)) = independent(&repo);
    stdout(repo.arc(&repo.root).args(["claim", &a]));
    stdout(repo.arc(&repo.root).args(["begin", "busy", "--slot"]));
    fs::remove_file(repo.home.join("identity")).unwrap();
    repo.commit(
        &repo.root,
        "target",
        "new",
        "test: change destination alone",
    );
    let before = inventory(&repo);
    let data = json_stdout(repo.arc(&repo.root).args([
        "integrate",
        "--together",
        &a,
        &b,
        "--preview",
        "--json",
        "--no-trailers",
    ]));
    let view = &data["repositories"][0];
    assert_eq!(view["plan"]["target_before"], repo.head(&repo.root));
    assert!(view["plan"]["members"]
        .as_array()
        .unwrap()
        .iter()
        .all(|m| m["replayed"] == true));
    assert_ne!(
        view["layers"][0]["before_tree"],
        view["layers"][0]["after_tree"]
    );
    unchanged(&repo, &before);
}

#[test]
fn missing_blob_is_unknown_even_when_replay_only_needs_the_tree() {
    let repo = gated_repo();
    let (a, wt, _) = reviewed_change(&repo, "missing", None);
    let blob = git_out(&wt, &["rev-parse", "HEAD:missing.txt"]);
    fs::remove_file(
        repo.root
            .join(format!(".git/objects/{}/{}", &blob[..2], &blob[2..])),
    )
    .unwrap();
    let before = inventory(&repo);
    repo.arc(&repo.root)
        .args(["integrate", "--together", &a, "--preview", "--json"])
        .assert()
        .failure()
        .stdout("");
    unchanged(&repo, &before);
}
