//! One prefix for every root arc writes, and the copy of a project made under
//! one.
//!
//! The fixture declares its own prefix, so these tests give arc a *second*
//! prefix and keep the fixture's home as the thing that must stay untouched.
//! That is what makes the containment assertion mean something: the roots arc
//! would otherwise write to are real, populated, and observable.

use super::common::*;

/// The tree under a directory, as path plus content digest, so a changed byte
/// counts as a change and a mere read does not.
fn snapshot(root: &Path) -> Vec<String> {
    let mut entries = Vec::new();
    walk(root, root, &mut entries);
    entries.sort();
    entries
}

fn walk(root: &Path, at: &Path, entries: &mut Vec<String>) {
    let Ok(dir) = fs::read_dir(at) else {
        return;
    };
    for entry in dir.filter_map(|entry| entry.ok()) {
        let path = entry.path();
        let relative = path.strip_prefix(root).unwrap().display().to_string();
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => {
                entries.push(format!("{relative}/"));
                walk(root, &path, entries);
            }
            Ok(_) => {
                let digest = fs::read(&path)
                    .map(|bytes| hex::encode(Sha256::digest(&bytes)))
                    .unwrap_or_else(|error| error.to_string());
                entries.push(format!("{relative} {digest}"));
            }
            Err(_) => entries.push(relative),
        }
    }
}

/// A prefix has to be absolute: every root is derived by joining onto it, and a
/// relative one would mean a different set of roots per working directory.
#[test]
fn a_relative_prefix_is_refused() {
    let repo = Repo::new();
    repo.arc(&repo.root)
        .env("ARC_SANDBOX", "relative/prefix")
        .args(["config"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("must be an absolute path"));
}

/// The prefix moves the roots together, and `doctor` says where they are.
#[test]
fn the_prefix_relocates_every_root_and_doctor_reports_them() {
    let repo = Repo::new();
    let prefix = repo.home.join("boxed");

    let out = stdout(repo.arc(&repo.root).env("ARC_SANDBOX", &prefix).args([
        "begin",
        "boxed-change",
        "--worktree",
    ]));
    assert!(out.contains("change: boxed-change-"), "{out}");
    assert!(prefix.join(".worktrees/repo-boxed-change").is_dir());

    let roots: serde_json::Value = json_stdout(
        repo.arc(&repo.root)
            .env("ARC_SANDBOX", &prefix)
            .args(["doctor", "--json"]),
    );
    let roots = &roots["roots"];
    assert_eq!(roots["sandbox"], prefix.display().to_string());
    assert_eq!(
        roots["ai_home"],
        prefix.join(".local/ai").display().to_string()
    );
    assert_eq!(
        roots["worktrees_dir"],
        prefix.join(".worktrees").display().to_string()
    );
    assert_eq!(
        roots["journal_dir"],
        prefix
            .join(".local/ai/journals")
            .join(config_path_slug(&repo.root))
            .display()
            .to_string()
    );
    // The ledger lives in the repository's own Git dir, which is the one place
    // a sandbox does not move: it is the repository arc was pointed at.
    assert_eq!(
        roots["ledger"],
        repo.root.join(".git/arc").display().to_string()
    );

    // Absent a prefix, the roots are the caller's own and nothing claims a
    // sandbox is in force.
    let plain: serde_json::Value = json_stdout(
        repo.arc(&repo.root)
            .env_remove("ARC_SANDBOX")
            .args(["doctor", "--json"]),
    );
    assert_eq!(plain["roots"]["sandbox"], serde_json::Value::Null);
    assert_eq!(
        plain["roots"]["worktrees_dir"],
        repo.home.join(".worktrees").display().to_string()
    );
}

/// A variable naming one exact directory keeps naming it: the prefix replaces
/// defaults, not statements.
#[test]
fn an_exact_root_override_wins_over_the_prefix() {
    let repo = Repo::new();
    let prefix = repo.home.join("boxed");
    let worktrees = repo.home.join("elsewhere");

    stdout(
        repo.arc(&repo.root)
            .env("ARC_SANDBOX", &prefix)
            .env("ARC_WORKTREES_DIR", &worktrees)
            .args(["begin", "stated", "--worktree"]),
    );
    assert!(worktrees.join("repo-stated").is_dir());
    assert!(!prefix.join(".worktrees/repo-stated").exists());
}

/// A configured `~/…` path follows the prefix the way a default does, so a
/// sandbox cannot be escaped by a config the source project happened to hold.
#[test]
fn a_tilde_path_in_the_configuration_expands_under_the_prefix() {
    let repo = Repo::new();
    let prefix = repo.home.join("boxed");
    fs::create_dir_all(prefix.join(".local/ai/arc")).unwrap();
    fs::write(
        prefix.join(".local/ai/arc/config.toml"),
        "worktrees_dir = \"~/trees\"\n",
    )
    .unwrap();

    stdout(repo.arc(&repo.root).env("ARC_SANDBOX", &prefix).args([
        "begin",
        "tilded",
        "--worktree",
    ]));
    assert!(prefix.join("trees/repo-tilded").is_dir());
    assert!(!repo.home.join("trees").exists());
}

/// The ledger is the one root that stays in the repository by default, so the
/// prefix has to reach it wherever a data root moves it out.
#[test]
fn a_data_root_under_the_prefix_takes_the_ledger_with_it() {
    let repo = Repo::new();
    let prefix = repo.home.join("boxed");
    fs::create_dir_all(prefix.join(".local/ai/arc")).unwrap();
    fs::write(
        prefix.join(".local/ai/arc/config.toml"),
        "data_root = \"~/ledgers\"\n",
    )
    .unwrap();

    let arc = || {
        let mut command = repo.arc(&repo.root);
        command.env("ARC_SANDBOX", &prefix);
        command
    };
    stdout(arc().args(["begin", "rooted", "--no-worktree"]));
    let ledger = prefix
        .join("ledgers")
        .join(config_path_slug(&repo.root))
        .join("config.json");
    assert!(ledger.is_file(), "ledger should be at {}", ledger.display());
    assert!(!repo.root.join(".git/arc").exists());
    assert_eq!(
        json_stdout(arc().args(["doctor", "--json"]))["roots"]["ledger"],
        prefix
            .join("ledgers")
            .join(config_path_slug(&repo.root))
            .display()
            .to_string()
    );
}

/// The acceptance test for containment: every write verb, run under a prefix,
/// against a home that holds a real project's roots — and nothing there moves.
#[test]
fn no_write_verb_under_a_prefix_touches_anything_outside_it() {
    let repo = Repo::new();
    // Populate the roots that must stay untouched: a change, a journal
    // artifact, a worktree, and the registry entry that comes with them.
    let (_, worktree, _) = change_with_patchset(&repo, "outside");
    journal_artifact(&repo, "outside-topic", "todo", "# Outside\n\nbody\n");
    assert!(worktree.is_dir());

    let prefix = repo.home.join("boxed");
    fs::create_dir_all(&prefix).unwrap();
    let arc = |cwd: &Path| {
        let mut command = repo.arc(cwd);
        command.env("ARC_SANDBOX", &prefix);
        command
    };
    // The prefix sits inside the fixture's home, so it is excluded from the
    // snapshot by taking it before the prefix holds anything and comparing
    // only what is outside it.
    let before = snapshot(&repo.home)
        .into_iter()
        .filter(|entry| !entry.starts_with("boxed"))
        .collect::<Vec<_>>();

    stdout(arc(&repo.root).args(["begin", "inside", "--worktree"]));
    let inside = prefix.join(".worktrees/repo-inside");
    repo.commit(&inside, "inside.txt", "inside\n", "feat: inside");
    stdout(arc(&inside).args(["snapshot", "inside"]));
    arc(&inside)
        .args(["review", "inside", "--verdict", "approved"])
        .assert()
        .success();
    arc(&inside)
        .args(["keep", "--kind", "verified", "--body", "held up"])
        .assert()
        .success();
    let body = prefix.join("note.md");
    fs::write(&body, "# Inside\n\nbody\n").unwrap();
    arc(&repo.root)
        .env("ARC_SANDBOX", &prefix)
        .args([
            "journal",
            "note",
            "inside-topic",
            "--kind",
            "todo",
            "--body-file",
            body.to_str().unwrap(),
        ])
        .assert()
        .success();
    arc(&repo.root).args(["doctor"]).assert().success();
    arc(&repo.root).args(["catchup"]).assert().success();
    arc(&repo.root)
        .args(["config", "--check-writable"])
        .assert()
        .success();

    let after = snapshot(&repo.home)
        .into_iter()
        .filter(|entry| !entry.starts_with("boxed"))
        .collect::<Vec<_>>();
    assert_eq!(
        before,
        after,
        "a sandboxed run wrote outside its prefix; \
         entries only after: {:?}; entries only before: {:?}",
        after
            .iter()
            .filter(|entry| !before.contains(entry))
            .collect::<Vec<_>>(),
        before
            .iter()
            .filter(|entry| !after.contains(entry))
            .collect::<Vec<_>>(),
    );
    // The ledger of the repository arc was pointed at is the one root a
    // sandbox does not move, so the change landed there rather than nowhere.
    let out = stdout(arc(&repo.root).args(["list"]));
    assert!(out.contains("inside"), "{out}");
}

/// A clone answers the way the source does, from state that is entirely its own.
#[test]
fn a_clone_answers_catchup_the_way_the_source_does() {
    let repo = Repo::new();
    begin_change(&repo, "cloned-change", None);
    journal_artifact(&repo, "cloned-topic", "todo", "# Cloned\n\nbody\n");
    let prefix = repo.home.join("boxed");

    let report = json_stdout(repo.arc(&repo.root).args([
        "sandbox",
        "clone",
        prefix.to_str().unwrap(),
        "--json",
    ]));
    let clone = PathBuf::from(report["repository"].as_str().unwrap());
    assert_eq!(clone, prefix.join("repo"));
    assert!(clone.join(".git/arc/config.json").is_file());
    assert!(clone.join("README.md").is_file());

    // The copy holds the change and the artifact, keyed to its own paths.
    let queues = stdout(
        repo.arc(&clone)
            .env("ARC_SANDBOX", &prefix)
            .args(["list", "--open"]),
    );
    assert!(queues.contains("cloned-change"), "{queues}");
    let journal = PathBuf::from(report["journal"].as_str().unwrap());
    assert_eq!(
        journal,
        prefix
            .join(".local/ai/journals")
            .join(config_path_slug(&clone))
    );
    assert!(journal_event_log(&journal)
        .iter()
        .any(|event| event["topic"] == "cloned-topic"));
    // A journal states which project it belongs to; the copy's says the copy.
    let bindings = fs::read_to_string(journal.join("bindings.jsonl")).unwrap();
    let last: serde_json::Value = serde_json::from_str(bindings.lines().last().unwrap()).unwrap();
    assert_eq!(last["anchor"], clone.display().to_string());
    assert_eq!(last["previous_anchor"], repo.root.display().to_string());

    // Every ref the source has, under its own name rather than a
    // remote-tracking one, and no remote to push back through.
    assert_eq!(
        git_out(&clone, &["for-each-ref", "--format=%(refname)"]),
        git_out(&repo.root, &["for-each-ref", "--format=%(refname)"])
    );
    assert!(git_out(&clone, &["remote"]).is_empty());

    // Nothing in the copy's configuration points at the source's paths.
    let config = fs::read_to_string(prefix.join(".local/ai/arc/config.toml")).unwrap();
    assert!(
        !config.contains(repo.root.to_str().unwrap()),
        "the copy inherited a path from the source: {config}"
    );
}

/// A prefix that already holds something is refused, so a clone never merges
/// two projects' copies into one set of roots.
#[test]
fn cloning_refuses_an_occupied_prefix() {
    let repo = Repo::new();
    let prefix = repo.home.join("boxed");
    repo.arc(&repo.root)
        .args(["sandbox", "clone", prefix.to_str().unwrap()])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["sandbox", "clone", prefix.to_str().unwrap()])
        .assert()
        .failure()
        .stderr(predicates::str::contains("already holds a sandbox"));

    let occupied = repo.home.join("occupied");
    fs::create_dir_all(occupied.join("something")).unwrap();
    repo.arc(&repo.root)
        .args(["sandbox", "clone", occupied.to_str().unwrap()])
        .assert()
        .failure()
        .stderr(predicates::str::contains("is not empty"));
}

/// What the sandbox gained, in both directions, across all three stores.
#[test]
fn diff_reports_what_the_sandbox_gained() {
    let repo = Repo::new();
    let prefix = repo.home.join("boxed");
    let report = json_stdout(repo.arc(&repo.root).args([
        "sandbox",
        "clone",
        prefix.to_str().unwrap(),
        "--json",
    ]));
    let clone = PathBuf::from(report["repository"].as_str().unwrap());

    let fresh = stdout(
        repo.arc(&repo.root)
            .args(["sandbox", "diff", prefix.to_str().unwrap()]),
    );
    assert!(fresh.contains("identical"), "{fresh}");

    stdout(
        repo.arc(&clone)
            .env("ARC_SANDBOX", &prefix)
            .args(["begin", "only-inside"]),
    );
    let body = prefix.join("note.md");
    fs::write(&body, "# Inside\n\nbody\n").unwrap();
    repo.arc(&clone)
        .env("ARC_SANDBOX", &prefix)
        .args([
            "journal",
            "note",
            "inside-topic",
            "--kind",
            "todo",
            "--body-file",
            body.to_str().unwrap(),
        ])
        .assert()
        .success();

    let diff = json_stdout(repo.arc(&repo.root).args([
        "sandbox",
        "diff",
        prefix.to_str().unwrap(),
        "--json",
    ]));
    let gained = |field: &str| -> Vec<String> {
        diff[field]["only_in_sandbox"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap().to_string())
            .collect()
    };
    assert!(
        gained("ledger_events")
            .iter()
            .any(|event| event.starts_with("only-inside-")),
        "{diff}"
    );
    assert!(
        gained("journal_events")
            .iter()
            .any(|event| event.contains("inside-topic")),
        "{diff}"
    );
    assert!(
        gained("refs")
            .iter()
            .any(|line| line.contains("refs/heads/arc/only-inside")),
        "{diff}"
    );
    for field in ["ledger_events", "journal_events", "refs"] {
        assert_eq!(
            diff[field]["only_in_source"].as_array().unwrap().len(),
            0,
            "the source gained nothing: {diff}"
        );
    }
}

/// Discard removes a prefix arc recorded as a sandbox, and refuses anything
/// else — it deletes a whole tree, so it acts only where the record says what
/// the tree is.
#[test]
fn discard_removes_only_a_sandbox_arc_made() {
    let repo = Repo::new();
    begin_change(&repo, "source-change", None);
    let prefix = repo.home.join("boxed");
    repo.arc(&repo.root)
        .args(["sandbox", "clone", prefix.to_str().unwrap()])
        .assert()
        .success();

    let bystander = repo.home.join("not-a-sandbox");
    fs::create_dir_all(&bystander).unwrap();
    fs::write(bystander.join("keepme"), "precious\n").unwrap();
    repo.arc(&repo.root)
        .args(["sandbox", "discard", bystander.to_str().unwrap()])
        .assert()
        .failure()
        .stderr(predicates::str::contains("is not a sandbox arc made"));
    assert!(bystander.join("keepme").is_file());

    // Removing the tree the caller is standing in would leave them nowhere.
    repo.arc(&prefix)
        .args(["sandbox", "discard", prefix.to_str().unwrap()])
        .assert()
        .failure()
        .stderr(predicates::str::contains("from inside it"));
    assert!(prefix.is_dir());

    repo.arc(&repo.root)
        .args(["sandbox", "discard", prefix.to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicates::str::contains("discarded"));
    assert!(!prefix.exists());
    // The source keeps its own ledger and its answers through all of it.
    assert!(repo.root.join(".git/arc").is_dir());
    assert!(stdout(repo.arc(&repo.root).args(["list", "--open"])).contains("source-change"));
}

/// A gate to ask for, committed before the copy so both trees declare it.
fn commit_gates(repo: &Repo) {
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/gates.toml"),
        "[gates.alpha]\ncommand = \"true\"\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/gates.toml"]);
    git(&repo.root, &["commit", "-m", "test: add gates"]);
}

/// A clone, and the source paths its copied ledger states. Everything a
/// sandboxed command must refuse to follow is here: an open change whose
/// recorded checkout is the source's, and the two trees that must not move.
struct Cloned {
    prefix: PathBuf,
    clone: PathBuf,
    worktree: PathBuf,
}

fn cloned_with_an_open_change(repo: &Repo, slug: &str) -> Cloned {
    commit_gates(repo);
    let (_, worktree, _) = change_with_patchset(repo, slug);
    let prefix = repo.home.join("boxed");
    repo.arc(&repo.root)
        .args(["sandbox", "clone", prefix.to_str().unwrap()])
        .assert()
        .success();
    Cloned {
        clone: prefix.join("repo"),
        prefix,
        worktree,
    }
}

/// The copied ledger states the source's absolute checkout path, so a gate run
/// that trusted it would run in the source tree. The prefix bounds recorded
/// paths as well as derived ones: the path is named, and nothing outside moves.
#[test]
fn a_sandboxed_gate_run_refuses_the_recorded_checkout_outside_the_prefix() {
    let repo = Repo::new();
    let boxed = cloned_with_an_open_change(&repo, "outside-gate");

    let before = (snapshot(&repo.root), snapshot(&boxed.worktree));
    let refusal = repo
        .arc(&boxed.clone)
        .env("ARC_SANDBOX", &boxed.prefix)
        .args(["verify", "outside-gate", "--gate", "alpha"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&refusal.get_output().stderr).into_owned();
    assert!(
        stderr.contains(boxed.worktree.to_str().unwrap()),
        "the refusal should name the outside path: {stderr}"
    );
    assert!(stderr.contains("lies outside the sandbox"), "{stderr}");
    assert!(
        stderr.contains(&format!("git worktree add {}/", boxed.prefix.display())),
        "the tip should name a checkout inside the prefix: {stderr}"
    );
    assert_eq!(
        before,
        (snapshot(&repo.root), snapshot(&boxed.worktree)),
        "a sandboxed gate run touched the source"
    );
}

/// A replay rewrites the tree it runs in, and the recorded path is the only
/// thing that names one once Git has no answer. The same bound applies.
#[test]
fn a_sandboxed_rebase_refuses_the_recorded_checkout_outside_the_prefix() {
    let repo = Repo::new();
    let boxed = cloned_with_an_open_change(&repo, "outside-replay");
    // Something to replay, in the copy's own target branch.
    git(&boxed.clone, &["config", "user.name", "Tester"]);
    git(
        &boxed.clone,
        &["config", "user.email", "tester@example.invalid"],
    );
    git(&boxed.clone, &["config", "commit.gpgsign", "false"]);
    repo.commit(&boxed.clone, "moved.txt", "moved\n", "feat: move target");

    let before = (snapshot(&repo.root), snapshot(&boxed.worktree));
    let refusal = repo
        .arc(&boxed.clone)
        .env("ARC_SANDBOX", &boxed.prefix)
        .args(["rebase", "outside-replay"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&refusal.get_output().stderr).into_owned();
    assert!(
        stderr.contains(boxed.worktree.to_str().unwrap()),
        "the refusal should name the outside path: {stderr}"
    );
    assert!(stderr.contains("lies outside the sandbox"), "{stderr}");
    assert_eq!(
        before,
        (snapshot(&repo.root), snapshot(&boxed.worktree)),
        "a sandboxed rebase touched the source"
    );
}

/// `catchup` lists what a session can act on, and filing a spool is refused
/// from a worktree the sandbox does not admit. A row naming one would send the
/// reader to a directory arc will not write, so the display holds the same
/// boundary the promotion does.
#[test]
fn a_sandboxed_catchup_omits_a_spool_outside_the_prefix() {
    let repo = Repo::new();
    let boxed = cloned_with_an_open_change(&repo, "outside-spool");
    stdout(repo.arc(&boxed.worktree).args([
        "journal",
        "log",
        "sandboxed",
        "--spool",
        "waiting to be filed",
    ]));
    let outbox = boxed.worktree.join(".arc").join("outbox");

    let sandboxed = stdout(
        repo.arc(&boxed.clone)
            .env("ARC_SANDBOX", &boxed.prefix)
            .args(["catchup"]),
    );
    assert!(!sandboxed.contains("waiting spools"), "{sandboxed}");
    assert!(
        !sandboxed.contains(&outbox.display().to_string()),
        "{sandboxed}"
    );

    // The source admits its own worktree, so the same spool is still waiting.
    let source = stdout(repo.arc(&repo.root).args(["catchup"]));
    assert!(source.contains("waiting spools (1)"), "{source}");
    assert!(source.contains(&outbox.display().to_string()), "{source}");
}

/// A marker is a file anyone can write, and being parseable is not evidence
/// that arc built the tree around it. Discard removes a directory only where
/// the marker and the directory agree about what is there.
#[test]
fn discard_refuses_a_marker_that_does_not_describe_its_directory() {
    let repo = Repo::new();
    let prefix = repo.home.join("boxed");
    repo.arc(&repo.root)
        .args(["sandbox", "clone", prefix.to_str().unwrap()])
        .assert()
        .success();
    let genuine: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(prefix.join(".arc-sandbox.json")).unwrap())
            .unwrap();

    // A fabricated marker over a directory arc never built: every path it
    // claims is real, and none of it is in the directory it sits in.
    let forged = repo.home.join("precious");
    fs::create_dir_all(&forged).unwrap();
    fs::write(forged.join("keepme"), "precious\n").unwrap();
    fs::write(
        forged.join(".arc-sandbox.json"),
        serde_json::to_vec_pretty(&genuine).unwrap(),
    )
    .unwrap();
    repo.arc(&repo.root)
        .args(["sandbox", "discard", forged.to_str().unwrap()])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "does not describe this directory",
        ));
    assert!(forged.join("keepme").is_file());

    // Corrected to name this directory, the marker still describes a sandbox
    // that is not here: the repository it claims lies outside the prefix.
    let mut relabelled = genuine.clone();
    relabelled["prefix"] = serde_json::Value::String(forged.display().to_string());
    fs::write(
        forged.join(".arc-sandbox.json"),
        serde_json::to_vec_pretty(&relabelled).unwrap(),
    )
    .unwrap();
    repo.arc(&repo.root)
        .args(["sandbox", "discard", forged.to_str().unwrap()])
        .assert()
        .failure()
        .stderr(predicates::str::contains("outside the prefix"));
    assert!(forged.join("keepme").is_file());

    // A marker claiming the home directory is refused before its own contents
    // are weighed: no sandbox is the home directory.
    let mut at_home = genuine.clone();
    at_home["prefix"] = serde_json::Value::String(repo.home.display().to_string());
    fs::write(
        repo.home.join(".arc-sandbox.json"),
        serde_json::to_vec_pretty(&at_home).unwrap(),
    )
    .unwrap();
    repo.arc(&repo.root)
        .args(["sandbox", "discard", repo.home.to_str().unwrap()])
        .assert()
        .failure()
        .stderr(predicates::str::contains("is the home directory"));
    assert!(repo.home.is_dir());

    // The sandbox arc did build still discards.
    repo.arc(&repo.root)
        .args(["sandbox", "discard", prefix.to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicates::str::contains("discarded"));
    assert!(!prefix.exists());
}

/// The same slug function the journal keys projects by, so a test names the
/// directory arc will choose rather than restating the rule.
fn config_path_slug(path: &Path) -> String {
    path.to_string_lossy()
        .chars()
        .map(|c| if c == '/' || c == '.' { '-' } else { c })
        .collect()
}

/// A host that exports a session-store override must not steer a fixture's
/// lookup: the fixture reads only the stores a test names itself.
#[test]
fn the_fixture_clears_every_session_store_override() {
    let repo = Repo::new();
    for variable in [
        "CODEX_HOME",
        "CLAUDE_CONFIG_DIR",
        "PI_CODING_AGENT_SESSION_DIR",
        "PI_CODING_AGENT_DIR",
    ] {
        let mut shell = AssertCommand::new("sh");
        shell
            .args(["-c", &format!("printf '%s' \"${{{variable}-unset}}\"")])
            .env(variable, "/host/store");
        let seen = stdout(&mut repo.fixture_env(shell, &repo.root));
        assert_eq!(seen, "unset", "{variable} reached the fixture");
    }
}

/// A source with one workbench holding a nested file, a link and a loose
/// file beside it under `workbench/`. Returns the workbench's name.
fn source_with_a_workbench(repo: &Repo) -> String {
    let opened = stdout(repo.arc(&repo.root).args([
        "journal",
        "workbench",
        "sweep",
        "--purpose",
        "raw sweep output",
    ]));
    let path = PathBuf::from(opened.lines().last().unwrap());
    fs::create_dir(path.join("raw")).unwrap();
    fs::write(path.join("raw/run.csv"), vec![b'x'; 4096]).unwrap();
    std::os::unix::fs::symlink("raw/run.csv", path.join("latest")).unwrap();
    path.file_name().unwrap().to_str().unwrap().to_string()
}

/// Claim: a clone makes each workbench's directory with arc's index and
/// leaves its content in the source, reporting what it left; with
/// `--workbench-content` it copies the content whole, a link as the same
/// link. Rejects a clone that silently copies a journal's working material,
/// which can be gigabytes, and one that leaves records naming directories
/// the copy lacks.
#[test]
fn a_clone_copies_workbench_content_only_when_asked() {
    let repo = Repo::new();
    let name = source_with_a_workbench(&repo);

    let prefix = repo.home.join("boxed");
    let report = json_stdout(repo.arc(&repo.root).args([
        "sandbox",
        "clone",
        prefix.to_str().unwrap(),
        "--json",
    ]));
    let journal = PathBuf::from(report["journal"].as_str().unwrap());
    let copied = journal.join("workbench").join(&name);
    assert!(copied.join("WORKBENCH.md").is_file());
    assert!(!copied.join("raw").exists(), "content was copied");
    assert!(fs::symlink_metadata(copied.join("latest")).is_err());
    assert_eq!(report["schema"], "arc-sandbox-clone/2");
    assert_eq!(report["workbenches"]["directories"], 1, "{report}");
    assert_eq!(report["workbenches"]["content"], false, "{report}");
    assert_eq!(report["workbenches"]["files"], 2, "{report}");
    assert_eq!(report["workbenches"]["bytes"], 4096, "{report}");
    let clone = PathBuf::from(report["repository"].as_str().unwrap());
    let doctor = json_stdout(
        repo.arc(&clone)
            .env("ARC_SANDBOX", &prefix)
            .args(["journal", "doctor", "--json"]),
    );
    assert!(
        !doctor.to_string().contains("missing-workbench"),
        "{doctor}"
    );

    let whole = repo.home.join("whole");
    let text = stdout(repo.arc(&repo.root).args([
        "sandbox",
        "clone",
        whole.to_str().unwrap(),
        "--workbench-content",
    ]));
    assert!(
        text.contains("workbenches: 1, copied whole (4K in 2 files)"),
        "{text}"
    );
    let copied = whole
        .join(".local/ai/journals")
        .join(config_path_slug(&whole.join("repo")))
        .join("workbench")
        .join(&name);
    assert_eq!(fs::read(copied.join("raw/run.csv")).unwrap().len(), 4096);
    assert_eq!(
        fs::read_link(copied.join("latest")).unwrap(),
        PathBuf::from("raw/run.csv")
    );
    assert!(copied.join("WORKBENCH.md").is_file());
}

/// Claim: a clone refuses, before writing anything, a journal whose
/// `workbench/` is a link. Rejects copying whatever the link leads to into
/// the sandbox as if it were the journal's.
#[test]
fn a_clone_refuses_a_workbench_directory_that_is_a_link() {
    let repo = Repo::new();
    source_with_a_workbench(&repo);
    let journal = PathBuf::from(stdout(repo.arc(&repo.root).args(["journal", "dir"])).trim());
    let elsewhere = repo.home.join("elsewhere");
    fs::rename(journal.join("workbench"), &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, journal.join("workbench")).unwrap();

    let prefix = repo.home.join("boxed");
    let output = repo
        .arc(&repo.root)
        .args(["sandbox", "clone", prefix.to_str().unwrap()])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&output.get_output().stderr).to_string();
    assert!(stderr.contains("is a link to"), "{stderr}");
    assert!(!prefix.exists(), "the clone wrote {}", prefix.display());
}

fn getfacl(path: &Path) -> String {
    let output = std::process::Command::new("getfacl")
        .args(["-c", "-p"])
        .arg(path)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

fn setfacl(args: &[&str], path: &Path) -> bool {
    std::process::Command::new("setfacl")
        .args(args)
        .arg(path)
        .output()
        .is_ok_and(|output| output.status.success())
}

/// Claim: a file a clone copies ends with exactly the source's mode and
/// access ACL, none when the source has none, even where the copy's
/// directory has a default ACL; and until it has them it is readable by
/// its owner alone, whatever the umask. Rejects a copy readable by a user
/// the source is not, and private content written into a file the umask
/// left open. The ACL half runs where the fixture's filesystem takes one.
#[test]
fn a_clone_copy_keeps_the_source_access_exactly() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let repo = Repo::new();
    let name = source_with_a_workbench(&repo);
    let journal = PathBuf::from(stdout(repo.arc(&repo.root).args(["journal", "dir"])).trim());
    let source = journal.join("workbench").join(&name);
    let private = source.join("private.txt");
    fs::write(&private, "secret\n").unwrap();
    fs::set_permissions(&private, fs::Permissions::from_mode(0o600)).unwrap();

    let early = repo.home.join("early");
    let interrupted = repo
        .arc_under_umask(&repo.root, "022")
        .env("ARC_TEST_WORKBENCH_COPY_INTERRUPT", "private.txt")
        .args([
            "sandbox",
            "clone",
            early.to_str().unwrap(),
            "--workbench-content",
        ])
        .output()
        .unwrap();
    assert_eq!(interrupted.status.code(), Some(9), "{interrupted:?}");
    let caught = early
        .join(".local/ai/journals")
        .join(config_path_slug(&early.join("repo")))
        .join("workbench")
        .join(&name)
        .join("private.txt");
    assert_eq!(fs::read_to_string(&caught).unwrap(), "secret\n");
    let mode = fs::metadata(&caught).unwrap().mode() & 0o777;
    assert_eq!(mode, 0o600, "the copy was {mode:o} before its mode was set");

    if !setfacl(&["-m", "u:nobody:r"], &private) {
        return;
    }
    let shared = getfacl(&private);
    let plain = source.join("raw/run.csv");
    let unshared = getfacl(&plain);
    assert!(setfacl(&["-d", "-m", "u:nobody:rw"], &repo.home));
    let whole = repo.home.join("whole");
    repo.arc(&repo.root)
        .args([
            "sandbox",
            "clone",
            whole.to_str().unwrap(),
            "--workbench-content",
        ])
        .assert()
        .success();
    let copy = whole
        .join(".local/ai/journals")
        .join(config_path_slug(&whole.join("repo")))
        .join("workbench")
        .join(&name);
    assert_eq!(getfacl(&copy.join("private.txt")), shared);
    assert_eq!(getfacl(&copy.join("raw/run.csv")), unshared);
    assert_eq!(
        fs::metadata(copy.join("private.txt")).unwrap().mode(),
        fs::metadata(&private).unwrap().mode()
    );
}

/// Claim: `arc sandbox diff` compares referenced custody objects across the
/// sandbox and its source by presence and availability, distinguishing
/// available, missing, unreadable, and corrupt objects without ever revealing
/// custody payload contents, and returns to equality once restored. Rejects a
/// diff that ignores custody or leaks retained bytes.
#[test]
fn diff_reports_missing_unreadable_and_corrupt_custody_without_leaking_payload() {
    use std::os::unix::fs::PermissionsExt;

    const SECRET: &str = "PRIVATE-FORGE-CUSTODY-SENTINEL-7c9f2a1d";
    const TAMPERED_SAME_LEN: &str = "TAMPERED-FORGE-CUSTODY-PAYLOAD-99999999";
    const TAMPERED_SHORT: &str = "SHORT-TAMPERED-PAYLOAD";
    const PAGE: &str = "{}";
    assert_eq!(SECRET.len(), TAMPERED_SAME_LEN.len());

    let (repo, id) = super::forge_observation::setup();
    let supplied = repo.home.join("supplied");
    super::forge_custody::materialize(&supplied, &[SECRET, PAGE]);
    let observation = super::forge_observation::document("read-1", "g1", SECRET, None);
    fs::write(repo.root.join("frontier.json"), observation.to_string()).unwrap();
    stdout(repo.arc(&repo.root).args([
        "forge",
        "observe",
        &id,
        "--file",
        "frontier.json",
        "--custody-dir",
        supplied.to_str().unwrap(),
        "--json",
    ]));

    let prefix = repo.home.join("boxed");
    let cloned = json_stdout(repo.arc(&repo.root).args([
        "sandbox",
        "clone",
        prefix.to_str().unwrap(),
        "--json",
    ]));
    let sandbox_ledger = PathBuf::from(cloned["ledger"].as_str().unwrap());
    let source_ledger = repo.root.join(".git/arc");
    let secret_digest = super::forge_custody::digest(SECRET);
    let sandbox_object = sandbox_ledger.join("custody/sha256").join(&secret_digest);
    let source_object = source_ledger.join("custody/sha256").join(&secret_digest);
    assert!(sandbox_object.is_file());
    assert!(source_object.is_file());

    let run_diff = || {
        let text = stdout(
            repo.arc(&repo.root)
                .args(["sandbox", "diff", prefix.to_str().unwrap()]),
        );
        let raw_json = stdout(repo.arc(&repo.root).args([
            "sandbox",
            "diff",
            prefix.to_str().unwrap(),
            "--json",
        ]));
        for forbidden in [SECRET, TAMPERED_SAME_LEN, TAMPERED_SHORT] {
            assert!(
                !text.contains(forbidden),
                "text diff leaked custody payload {forbidden:?}:\n{text}"
            );
            assert!(
                !raw_json.contains(forbidden),
                "json diff leaked custody payload {forbidden:?}:\n{raw_json}"
            );
        }
        let parsed: serde_json::Value = serde_json::from_str(&raw_json).unwrap();
        (text, parsed)
    };

    // Equal refs, events, and custody report equality.
    let (text, diff) = run_diff();
    assert!(text.contains("identical"), "{text}");
    assert_eq!(diff["schema"], "arc-sandbox-diff/2", "{diff}");
    assert_eq!(diff["identical"], true, "{diff}");
    assert_eq!(diff["custody"]["referenced"], 2, "{diff}");
    assert_eq!(
        diff["custody"]["differences"],
        serde_json::json!([]),
        "{diff}"
    );

    // Removing a single disposable custody object in the sandbox breaks equality.
    fs::remove_file(&sandbox_object).unwrap();
    let (text, diff) = run_diff();
    assert!(!text.contains("identical"), "{text}");
    assert!(text.contains("custody:"), "{text}");
    assert!(text.contains(&secret_digest), "{text}");
    assert!(text.contains("sandbox=missing"), "{text}");
    assert!(text.contains("source=available"), "{text}");
    assert_eq!(diff["identical"], false, "{diff}");
    for field in ["ledger_events", "journal_events", "refs"] {
        assert_eq!(
            diff[field]["only_in_sandbox"],
            serde_json::json!([]),
            "{diff}"
        );
        assert_eq!(
            diff[field]["only_in_source"],
            serde_json::json!([]),
            "{diff}"
        );
    }
    let differences = diff["custody"]["differences"].as_array().unwrap();
    assert_eq!(differences.len(), 1, "{diff}");
    assert_eq!(differences[0]["sha256"], secret_digest, "{diff}");
    assert_eq!(differences[0]["byte_length"], SECRET.len(), "{diff}");
    assert_eq!(differences[0]["sandbox"]["referenced"], true, "{diff}");
    assert_eq!(differences[0]["sandbox"]["present"], false, "{diff}");
    assert_eq!(differences[0]["sandbox"]["status"], "missing", "{diff}");
    assert_eq!(differences[0]["source"]["referenced"], true, "{diff}");
    assert_eq!(differences[0]["source"]["present"], true, "{diff}");
    assert_eq!(differences[0]["source"]["status"], "available", "{diff}");

    // Restoring the object returns cleanly to equality.
    fs::write(&sandbox_object, SECRET).unwrap();
    fs::set_permissions(&sandbox_object, fs::Permissions::from_mode(0o600)).unwrap();
    let (text, diff) = run_diff();
    assert!(text.contains("identical"), "{text}");
    assert_eq!(diff["identical"], true, "{diff}");
    assert_eq!(
        diff["custody"]["differences"],
        serde_json::json!([]),
        "{diff}"
    );

    // Corrupting the object (same-length digest mismatch) is distinguished from missing.
    fs::write(&sandbox_object, TAMPERED_SAME_LEN).unwrap();
    let (text, diff) = run_diff();
    assert!(!text.contains("identical"), "{text}");
    assert!(text.contains(&secret_digest), "{text}");
    assert!(text.contains("sandbox=corrupt"), "{text}");
    assert!(!text.contains("sandbox=missing"), "{text}");
    assert!(text.contains("source=available"), "{text}");
    assert_eq!(diff["identical"], false, "{diff}");
    let entry = &diff["custody"]["differences"][0];
    assert_eq!(entry["sha256"], secret_digest, "{diff}");
    assert_eq!(entry["sandbox"]["present"], true, "{diff}");
    assert_eq!(entry["sandbox"]["status"], "corrupt", "{diff}");
    assert!(
        entry["sandbox"]["reason"]
            .as_str()
            .unwrap()
            .contains("digest"),
        "{diff}"
    );
    assert_eq!(entry["source"]["status"], "available", "{diff}");

    // Truncating the object reports corrupt with a length reason.
    fs::write(&sandbox_object, TAMPERED_SHORT).unwrap();
    let (text, diff) = run_diff();
    assert!(text.contains("sandbox=corrupt"), "{text}");
    let entry = &diff["custody"]["differences"][0];
    assert_eq!(entry["sandbox"]["status"], "corrupt", "{diff}");
    assert!(
        entry["sandbox"]["reason"]
            .as_str()
            .unwrap()
            .contains("length"),
        "{diff}"
    );

    // Making the object unreadable is distinguished from both missing and corrupt.
    fs::write(&sandbox_object, SECRET).unwrap();
    fs::set_permissions(&sandbox_object, fs::Permissions::from_mode(0o000)).unwrap();
    let (text, diff) = run_diff();
    fs::set_permissions(&sandbox_object, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(!text.contains("identical"), "{text}");
    assert!(text.contains(&secret_digest), "{text}");
    assert!(text.contains("sandbox=unreadable"), "{text}");
    assert!(!text.contains("sandbox=missing"), "{text}");
    assert!(text.contains("source=available"), "{text}");
    assert_eq!(diff["identical"], false, "{diff}");
    let entry = &diff["custody"]["differences"][0];
    assert_eq!(entry["sha256"], secret_digest, "{diff}");
    assert_eq!(entry["sandbox"]["status"], "unreadable", "{diff}");
    assert!(entry["sandbox"]["present"].is_null(), "{diff}");
    assert!(
        entry["sandbox"]["reason"]
            .as_str()
            .is_some_and(|reason| !reason.is_empty()),
        "{diff}"
    );
    assert_eq!(entry["source"]["status"], "available", "{diff}");

    // Restoring permissions returns to equality.
    let (text, diff) = run_diff();
    assert!(text.contains("identical"), "{text}");
    assert_eq!(diff["identical"], true, "{diff}");

    // Replacing a custody object with a symlink is reported as corrupt, not available.
    let outside = repo.home.join("outside-custody");
    fs::write(&outside, SECRET).unwrap();
    fs::remove_file(&sandbox_object).unwrap();
    std::os::unix::fs::symlink(&outside, &sandbox_object).unwrap();
    let (text, diff) = run_diff();
    assert!(text.contains("sandbox=corrupt"), "{text}");
    assert_eq!(
        diff["custody"]["differences"][0]["sandbox"]["status"], "corrupt",
        "{diff}"
    );
    assert_eq!(
        diff["custody"]["differences"][0]["sandbox"]["reason"], "not a regular file",
        "{diff}"
    );
    fs::remove_file(&sandbox_object).unwrap();
    fs::write(&sandbox_object, SECRET).unwrap();
    fs::set_permissions(&sandbox_object, fs::Permissions::from_mode(0o600)).unwrap();

    // Missing custody on the source side reports the affected source side cleanly.
    fs::remove_file(&source_object).unwrap();
    let (text, diff) = run_diff();
    assert!(!text.contains("identical"), "{text}");
    assert!(text.contains(&secret_digest), "{text}");
    assert!(text.contains("sandbox=available"), "{text}");
    assert!(text.contains("source=missing"), "{text}");
    assert_eq!(diff["identical"], false, "{diff}");
    let entry = &diff["custody"]["differences"][0];
    assert_eq!(entry["sandbox"]["status"], "available", "{diff}");
    assert_eq!(entry["source"]["present"], false, "{diff}");
    assert_eq!(entry["source"]["status"], "missing", "{diff}");

    // Restoring on the source side returns to equality.
    fs::write(&source_object, SECRET).unwrap();
    fs::set_permissions(&source_object, fs::Permissions::from_mode(0o600)).unwrap();
    let (text, diff) = run_diff();
    assert!(text.contains("identical"), "{text}");
    assert_eq!(diff["identical"], true, "{diff}");
    assert_eq!(
        diff["custody"]["differences"],
        serde_json::json!([]),
        "{diff}"
    );

    // A symlinked custody directory is reported as unreadable (never followed),
    // even when the link target holds valid bytes.
    let linked_custody = repo.home.join("linked-custody");
    fs::rename(sandbox_ledger.join("custody"), &linked_custody).unwrap();
    std::os::unix::fs::symlink(&linked_custody, sandbox_ledger.join("custody")).unwrap();
    let (text, diff) = run_diff();
    assert!(!text.contains("identical"), "{text}");
    assert!(text.contains("sandbox=unreadable"), "{text}");
    assert!(text.contains("<ledger>/custody is a symlink"), "{text}");
    assert_eq!(diff["identical"], false, "{diff}");
    let differences = diff["custody"]["differences"].as_array().unwrap();
    assert_eq!(differences.len(), 2, "{diff}");
    assert!(differences
        .iter()
        .all(|entry| entry["sandbox"]["status"] == "unreadable"
            && entry["sandbox"]["present"].is_null()
            && entry["source"]["status"] == "available"));

    // Restoring the real custody directory returns to equality.
    fs::remove_file(sandbox_ledger.join("custody")).unwrap();
    fs::rename(&linked_custody, sandbox_ledger.join("custody")).unwrap();
    let (text, diff) = run_diff();
    assert!(text.contains("identical"), "{text}");
    assert_eq!(diff["identical"], true, "{diff}");
}

/// Claim: custody referenced on both sides and absent on both compares equal,
/// while a new observation materialized only in the sandbox reports the source
/// side as unreferenced and missing without leaking retained bytes.
#[test]
fn diff_handles_shared_absence_and_sandbox_only_custody() {
    const ABSENT_BODY: &str = "UNMATERIALIZED-SENTINEL-3a8f10d2";
    const NEW_BODY: &str = "SANDBOX-ONLY-CUSTODY-SENTINEL-6b1e4c9f";
    const PAGE: &str = "{}";

    let (repo, id) = super::forge_observation::setup();
    let first = super::forge_observation::document("read-1", "g1", ABSENT_BODY, None);
    fs::write(repo.root.join("frontier.json"), first.to_string()).unwrap();
    stdout(repo.arc(&repo.root).args([
        "forge",
        "observe",
        &id,
        "--file",
        "frontier.json",
        "--json",
    ]));

    let prefix = repo.home.join("boxed");
    let cloned = json_stdout(repo.arc(&repo.root).args([
        "sandbox",
        "clone",
        prefix.to_str().unwrap(),
        "--json",
    ]));
    let clone = PathBuf::from(cloned["repository"].as_str().unwrap());

    // Both sides lack the unmaterialized bytes, so custody compares equal.
    let diff = json_stdout(repo.arc(&repo.root).args([
        "sandbox",
        "diff",
        prefix.to_str().unwrap(),
        "--json",
    ]));
    assert_eq!(diff["identical"], true, "{diff}");
    assert_eq!(diff["custody"]["referenced"], 2, "{diff}");
    assert_eq!(
        diff["custody"]["differences"],
        serde_json::json!([]),
        "{diff}"
    );

    // Record a second observation with materialized custody only in the sandbox.
    let supplied = prefix.join("supplied");
    super::forge_custody::materialize(&supplied, &[NEW_BODY, PAGE]);
    let mut second = super::forge_observation::document("read-2", "g2", NEW_BODY, Some("g1"));
    second["previous_observation"] = serde_json::json!("read-1");
    let second_file = prefix.join("second.json");
    fs::write(&second_file, second.to_string()).unwrap();
    stdout(repo.arc(&clone).env("ARC_SANDBOX", &prefix).args([
        "forge",
        "observe",
        &id,
        "--file",
        second_file.to_str().unwrap(),
        "--custody-dir",
        supplied.to_str().unwrap(),
        "--json",
    ]));

    let text = stdout(
        repo.arc(&repo.root)
            .args(["sandbox", "diff", prefix.to_str().unwrap()]),
    );
    let raw_json =
        stdout(
            repo.arc(&repo.root)
                .args(["sandbox", "diff", prefix.to_str().unwrap(), "--json"]),
        );
    for forbidden in [ABSENT_BODY, NEW_BODY] {
        assert!(!text.contains(forbidden), "{text}");
        assert!(!raw_json.contains(forbidden), "{raw_json}");
    }
    let diff: serde_json::Value = serde_json::from_str(&raw_json).unwrap();
    let new_digest = super::forge_custody::digest(NEW_BODY);
    assert_eq!(diff["identical"], false, "{diff}");
    assert!(text.contains(&new_digest), "{text}");
    assert!(text.contains("source=missing (unreferenced)"), "{text}");
    let entry = diff["custody"]["differences"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["sha256"] == new_digest)
        .unwrap_or_else(|| panic!("missing diff entry for {new_digest}: {diff}"));
    assert_eq!(entry["sandbox"]["referenced"], true, "{diff}");
    assert_eq!(entry["sandbox"]["present"], true, "{diff}");
    assert_eq!(entry["sandbox"]["status"], "available", "{diff}");
    assert_eq!(entry["source"]["referenced"], false, "{diff}");
    assert_eq!(entry["source"]["present"], false, "{diff}");
    assert_eq!(entry["source"]["status"], "missing", "{diff}");
}
