use super::common::*;

fn journal_slug(path: &Path) -> String {
    path.to_string_lossy()
        .chars()
        .map(|c| if c == '/' || c == '.' { '-' } else { c })
        .collect()
}

fn journal_dir(repo: &Repo) -> PathBuf {
    let out = stdout(repo.arc(&repo.root).args(["journal", "dir"]));
    PathBuf::from(out.trim())
}

fn recorded_journal(repo: &Repo, slug: &str, anchor: &Path) -> PathBuf {
    let dir = repo.home.join(".local/ai/journals").join(slug);
    fs::create_dir_all(&dir).unwrap();
    let binding = serde_json::json!({
        "schema": "journal-binding/1",
        "ts": "2026-01-01T00:00:00Z",
        "event": "bound",
        "anchor": anchor.display().to_string(),
    });
    fs::write(dir.join("bindings.jsonl"), format!("{binding}\n")).unwrap();
    fs::write(
        dir.join(format!("20260101T000000Z-{slug}-todo.md")),
        "# Queued work\n",
    )
    .unwrap();
    dir
}

fn journal_events(dir: &Path) -> Vec<serde_json::Value> {
    fs::read_to_string(dir.join("events.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn storage_round_trip_keeps_typed_operation_identity() {
    let repo = Repo::new();
    let path = stdout(repo.arc(&repo.root).args([
        "journal",
        "note",
        "storage-probe",
        "--title",
        "Storage",
    ]));
    let file = Path::new(path.trim())
        .file_name()
        .unwrap()
        .to_str()
        .unwrap();
    repo.arc(&repo.root)
        .args(["journal", "archive", file])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["journal", "unarchive", file])
        .assert()
        .success();
    let rows = stdout(repo.arc(&repo.root).args(["journal", "events"]));
    assert!(rows.contains("storage-intent"), "{rows}");
    assert!(rows.contains("storage-completed"), "{rows}");
    assert!(rows.contains("storage_id"), "{rows}");
    assert!(rows.contains("unarchived"), "{rows}");
}

#[test]
fn inventory_preserves_unreadable_ledger_and_open_parity() {
    let repo = Repo::new();
    let path =
        stdout(
            repo.arc(&repo.root)
                .args(["journal", "plan", "inventory-plan", "--title", "Plan"]),
        );
    let file = Path::new(path.trim())
        .file_name()
        .unwrap()
        .to_str()
        .unwrap();
    begin_change(&repo, "first-slice", None);
    repo.arc(&repo.root)
        .args([
            "brief",
            "first-slice",
            "--plan-ref",
            file,
            "--plan-slice",
            "one",
            "--body-file",
            "-",
        ])
        .write_stdin("# Slice\n")
        .assert()
        .success();
    let inventory = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "list",
        "--inventory",
        "--file",
        file,
        "--json",
    ]));
    assert_eq!(
        inventory["items"][0]["promotions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(inventory["items"][0]["promotions"][0]["plan_source"].is_object());
    let open = json_stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    let mut a = inventory["items"][0].clone();
    let mut b = open["open"][0].clone();
    a.as_object_mut().unwrap().remove("age_seconds");
    b.as_object_mut().unwrap().remove("age_seconds");
    assert_eq!(a, b);
    let change = json_stdout(
        repo.arc(&repo.root)
            .args(["status", "first-slice", "--json"]),
    );
    let dir = event_dir(&repo, change["change_id"].as_str().unwrap());
    let event = fs::read_dir(dir).unwrap().next().unwrap().unwrap().path();
    fs::write(event, "invalid event").unwrap();
    let broken = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "list",
        "--inventory",
        "--file",
        file,
        "--json",
    ]));
    assert_eq!(broken["ledger"]["state"], "unreadable");
    assert!(broken["items"][0]["promotions"].is_null());
}

#[test]
fn inventory_retains_answered_and_retracted_questions_without_active_counts() {
    let repo = Repo::new();
    let path = stdout(repo.arc(&repo.root).args([
        "journal",
        "note",
        "question-inventory",
        "--kind",
        "discussion",
        "--title",
        "Question",
        "--no-scaffold",
    ]));
    let file = Path::new(path.trim())
        .file_name()
        .unwrap()
        .to_str()
        .unwrap();
    repo.arc(&repo.root)
        .args([
            "journal",
            "question",
            file,
            "--placement",
            "opening",
            "--option",
            "a",
            "--option",
            "b",
            "--settle-by",
            "anyone",
            "--body-file",
            "-",
        ])
        .write_stdin("Choose a branch\n")
        .assert()
        .success();
    let id = question_id(&repo, file);
    repo.arc(&repo.root)
        .args([
            "journal",
            "answer",
            file,
            "--question",
            &id,
            "--option",
            "a",
            "--body-file",
            "-",
        ])
        .write_stdin("Choose a\n")
        .assert()
        .success();
    let inventory = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "list",
        "--inventory",
        "--file",
        file,
        "--json",
    ]));
    assert_eq!(
        inventory["items"][0]["question_history"][0]["state"],
        "answered"
    );
    assert!(inventory["items"][0].get("questions").is_none());
    repo.arc(&repo.root)
        .args([
            "journal",
            "retract",
            file,
            "--target",
            &format!("answer:{id}"),
            "--body-file",
            "-",
        ])
        .write_stdin("Reconsider choice\n")
        .assert()
        .success();
    let inventory = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "list",
        "--inventory",
        "--file",
        file,
        "--json",
    ]));
    assert_eq!(
        inventory["items"][0]["question_history"][0]["state"],
        "retracted"
    );
    assert_eq!(
        inventory["items"][0]["questions"].as_array().unwrap().len(),
        1
    );
}

#[test]
fn cold_legacy_requires_classification_and_inventory_refuses_duplicates() {
    let repo = Repo::new();
    let hot = journal_dir(&repo);
    let cold = PathBuf::from(format!("{}-archive", hot.display()));
    fs::create_dir_all(&cold).unwrap();
    let file = "20260101T000000Z-legacy-discussion.md";
    fs::write(cold.join(file), "# Legacy\n").unwrap();
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            file,
            "--archived",
            "--body-file",
            "-",
        ])
        .write_stdin("Position: for\nArgument\n")
        .assert()
        .failure();
    repo.arc(&repo.root)
        .args([
            "journal",
            "archive",
            file,
            "--unresolved",
            "--note",
            "adopt legacy discussion",
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            file,
            "--archived",
            "--body-file",
            "-",
        ])
        .write_stdin("Position: for\nArgument\n")
        .assert()
        .success();
    fs::write(hot.join(file), "# Conflicting copy\n").unwrap();
    repo.arc(&repo.root)
        .args(["journal", "list", "--inventory", "--file", file, "--json"])
        .assert()
        .failure();
}

#[test]
fn storage_interruptions_retry_only_matching_bodies_and_operations() {
    for phase in ["intent", "linked", "moved"] {
        let repo = Repo::new();
        let hot = journal_dir(&repo);
        let path = stdout(repo.arc(&repo.root).args([
            "journal",
            "note",
            "interrupted",
            "--title",
            "Keep",
        ]));
        let source = PathBuf::from(path.trim());
        let file = source.file_name().unwrap().to_str().unwrap();
        let bytes = fs::read(&source).unwrap();
        repo.arc(&repo.root)
            .args(["journal", "archive", file])
            .assert()
            .success();
        let cold = PathBuf::from(format!("{}-archive", hot.display()));
        let rows = journal_events(&hot);
        let intent = rows
            .iter()
            .find(|e| e["event"] == "storage-intent")
            .unwrap();
        let mut log = rows
            .iter()
            .filter(|e| e["event"] == "note" || e["event"] == "storage-intent")
            .map(|e| format!("{e}\n"))
            .collect::<String>();
        let mut unrelated = rows
            .iter()
            .find(|e| e["event"] == "storage-completed")
            .unwrap()
            .clone();
        unrelated["file"] = serde_json::json!("20260101T000000Z-unrelated-note.md");
        unrelated["storage_id"] = serde_json::json!("storage-other");
        log.push_str(&format!("{unrelated}\n"));
        fs::write(hot.join("events.jsonl"), log).unwrap();
        if phase != "moved" {
            fs::rename(cold.join(file), &source).unwrap();
            if phase == "intent" {
                fs::write(&source, "modified body").unwrap();
                repo.arc(&repo.root)
                    .args(["journal", "archive", file])
                    .assert()
                    .failure()
                    .stderr(predicates::str::contains("digest mismatch"));
                assert_eq!(fs::read(&source).unwrap(), b"modified body");
                fs::write(&source, &bytes).unwrap();
            }
            if phase == "linked" {
                fs::hard_link(&source, cold.join(file)).unwrap();
            }
        }
        let diagnostic = repo
            .arc(&repo.root)
            .args(["journal", "doctor", "--json"])
            .output()
            .unwrap();
        assert!(String::from_utf8_lossy(&diagnostic.stdout).contains("pending-storage-operation"));
        repo.arc(&repo.root)
            .args(["journal", "unarchive", file])
            .assert()
            .failure();
        repo.arc(&repo.root)
            .args(["journal", "archive", file])
            .assert()
            .success();
        assert!(!source.exists());
        assert_eq!(fs::read(cold.join(file)).unwrap(), bytes);
        let rows = journal_events(&hot);
        assert_eq!(
            rows.iter()
                .filter(|e| e["event"] == "storage-completed"
                    && e["storage_id"] == intent["storage_id"])
                .count(),
            1
        );
    }
}

#[test]
fn journal_log_writes_typed_jsonl_events() {
    let repo = Repo::new();
    let body = repo.home.join("body.md");
    fs::write(&body, "work\n").unwrap();
    let output = stdout(repo.arc(&repo.root).args([
        "journal",
        "note",
        "typed",
        "--kind",
        "todo",
        "--body-file",
        body.to_str().unwrap(),
    ]));
    let file = PathBuf::from(output.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    repo.arc(&repo.root)
        .args(["journal", "log", "typed", "progress"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "journal",
            "consume",
            &file,
            "--outcome",
            "done",
            "--note",
            "finished",
        ])
        .assert()
        .success();
    let dir = journal_dir(&repo);
    let events = journal_events(&dir);
    assert_eq!(events.len(), 3);
    for event in &events {
        assert_eq!(event["schema"], "journal-events/2");
        assert_eq!(event["harness"], "test");
        assert_eq!(event["session"], "session-a");
        assert_eq!(event["topic"], "typed");
        assert!(event["ts"].as_str().unwrap().ends_with('Z'));
    }
    assert_eq!(events[0]["event"], "note");
    assert_eq!(events[0]["file"], file);
    assert_eq!(events[1]["event"], "log");
    assert_eq!(events[1]["message"], "progress");
    assert_eq!(events[2]["event"], "consumed");
    assert_eq!(events[2]["outcome"], "done");
    assert_eq!(events[2]["note"], "finished");
}

#[test]
fn journal_events_emits_ndjson() {
    let repo = Repo::new();
    repo.arc(&repo.root)
        .args(["journal", "log", "topic-a", "old message"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["journal", "log", "topic-a", "new message"])
        .assert()
        .success();
    let output = stdout(repo.arc(&repo.root).args(["journal", "events"]));
    let events: Vec<serde_json::Value> = output
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0]["message"], "old message");
    assert_eq!(events[1]["message"], "new message");
}

#[test]
fn journal_catchup_renders_events_as_human_lines() {
    let repo = Repo::new();
    repo.arc(&repo.root)
        .args(["journal", "log", "topic-a", "human message"])
        .assert()
        .success();
    let output = stdout(repo.arc(&repo.root).args(["catchup", "--journal"]));
    assert!(
        output.contains("- 20") && output.contains(" test session-a topic-a: human message"),
        "{output}"
    );
}

#[test]
fn journal_dir_precedence_env_over_config_over_default() {
    let repo = Repo::new();
    let canon = fs::canonicalize(&repo.root).unwrap();

    // Default: <ai_home>/journals/<repo-root-slug>.
    let expected_default = repo
        .home
        .join(".local/ai/journals")
        .join(journal_slug(&canon));
    let got_default = journal_dir(&repo);
    assert_eq!(got_default, expected_default);

    // Config override keyed by the repository-root path.
    let cfg_dir = repo.home.join(".local/ai/arc");
    fs::create_dir_all(&cfg_dir).unwrap();
    let override_dir = repo.home.join("custom-journal-dir");
    fs::write(
        cfg_dir.join("config.toml"),
        format!(
            "[journals]\ndirs = {{ \"{}\" = \"{}\" }}\n",
            canon.display(),
            override_dir.display()
        ),
    )
    .unwrap();
    let got_config = journal_dir(&repo);
    assert_eq!(got_config, override_dir);

    // Env wins over both config and default.
    let env_dir = repo.home.join("env-journal-dir");
    let out = stdout(
        repo.arc(&repo.root)
            .env("ARC_JOURNAL_DIR", &env_dir)
            .args(["journal", "dir"]),
    );
    assert_eq!(PathBuf::from(out.trim()), env_dir);

    // dir prints but never creates the directory.
    assert!(!got_default.exists());
    assert!(!override_dir.exists());
}

pub(crate) fn journal_dir_longest_prefix_and_git_identity_preserve_existing_slugs() {
    let repo = Repo::new();
    let scope_root = repo.home.join("non-git");
    let project = scope_root.join("project");
    let nested = project.join("nested/deeper");
    let sibling = project.join("other");
    let unmanaged = repo.home.join("unmanaged");
    for path in [&scope_root, &project, &nested, &sibling, &unmanaged] {
        fs::create_dir_all(path).unwrap();
    }
    let scope_root = fs::canonicalize(scope_root).unwrap();
    let project = fs::canonicalize(project).unwrap();
    let nested = fs::canonicalize(nested).unwrap();
    let sibling = fs::canonicalize(sibling).unwrap();
    let unmanaged = fs::canonicalize(unmanaged).unwrap();
    let broad_journal = repo.home.join("journals/broad");
    let project_journal = repo.home.join("journals/project");
    let cfg_dir = repo.home.join(".local/ai/arc");
    fs::create_dir_all(&cfg_dir).unwrap();
    let config_path = cfg_dir.join("config.toml");
    fs::write(
        &config_path,
        format!(
            "[journals.dirs]\n\"{}\" = \"{}\"\n\"{}\" = \"{}\"\n",
            scope_root.display(),
            broad_journal.display(),
            project.display(),
            project_journal.display()
        ),
    )
    .unwrap();

    for cwd in [&nested, &sibling] {
        let output = stdout(repo.arc(cwd).args(["journal", "dir"]));
        assert_eq!(PathBuf::from(output.trim()), project_journal);
    }
    let explain = stdout(repo.arc(&nested).args(["journal", "dir", "--explain"]));
    assert_eq!(
        explain,
        format!(
            "source: config-prefix\nanchor: {}\ndirectory: {}\n",
            project.display(),
            project_journal.display()
        )
    );

    repo.arc(&unmanaged)
        .args(["journal", "dir"])
        .assert()
        .failure()
        .stderr(predicates::str::contains(format!(
            "cannot resolve a stable journal anchor from {}",
            unmanaged.display()
        )))
        .stderr(predicates::str::contains("set ARC_JOURNAL_DIR"))
        .stderr(predicates::str::contains(config_path.display().to_string()));

    let main_root = fs::canonicalize(&repo.root).unwrap();
    let expected_git_journal = repo
        .home
        .join(".local/ai/journals")
        .join(journal_slug(&main_root));
    assert_eq!(journal_dir(&repo), expected_git_journal);
    let linked = repo.home.join("linked-journal-worktree");
    git(&repo.root, &["branch", "linked-journal"]);
    git(
        &repo.root,
        &[
            "worktree",
            "add",
            linked.to_str().unwrap(),
            "linked-journal",
        ],
    );
    let linked_output = stdout(repo.arc(&linked).args(["journal", "dir"]));
    assert_eq!(PathBuf::from(linked_output.trim()), expected_git_journal);
    let git_explain = stdout(repo.arc(&linked).args(["journal", "dir", "--explain"]));
    assert_eq!(
        git_explain,
        format!(
            "source: git\nanchor: {}\ndirectory: {}\n",
            main_root.display(),
            expected_git_journal.display()
        )
    );

    let env_journal = repo.home.join("journals/env");
    let env_explain = stdout(
        repo.arc(&unmanaged)
            .env("ARC_JOURNAL_DIR", &env_journal)
            .args(["journal", "dir", "--explain"]),
    );
    assert_eq!(
        env_explain,
        format!(
            "source: env\nanchor: none\ndirectory: {}\n",
            env_journal.display()
        )
    );
}

#[test]
fn journal_open_resolves_a_non_repository_recorded_anchor() {
    let repo = Repo::new();
    let cwd = repo.home.join("non-repository");
    fs::create_dir_all(&cwd).unwrap();
    let anchor = fs::canonicalize(&cwd).unwrap();
    let journal = recorded_journal(&repo, "recorded-non-repo", &anchor);

    let mut command = repo.arc(&cwd);
    command.args(["workspace", "backlog", "--json"]);
    let backlog = json_stdout(&mut command);
    let anchor_text = anchor.display().to_string();
    let project = backlog["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["anchor"].as_str() == Some(anchor_text.as_str()))
        .unwrap_or_else(|| panic!("project missing from backlog: {backlog}"));
    assert_eq!(project["open_items"], 1);

    let mut command = repo.arc(&cwd);
    command.args(["journal", "open", "--json"]);
    let open = json_stdout(&mut command);
    assert_eq!(open["dir"], journal.display().to_string());
    assert_eq!(open["open"][0]["topic"], "recorded-non-repo");

    let explain = stdout(repo.arc(&cwd).args(["journal", "dir", "--explain"]));
    assert_eq!(
        explain,
        format!(
            "source: recorded-anchor\nanchor: {}\ndirectory: {}\n",
            anchor.display(),
            journal.display()
        )
    );
}

#[test]
fn journal_open_resolves_a_binding_less_journal_by_its_slugged_path() {
    // A journal without a binding states nothing about who owns it. The
    // directory this path slugs to is the journal arc would create here.
    let repo = Repo::new();
    let cwd = repo.home.join("binding-less");
    fs::create_dir_all(&cwd).unwrap();
    let anchor = fs::canonicalize(&cwd).unwrap();
    let journal = repo
        .home
        .join(".local/ai/journals")
        .join(journal_slug(&anchor));
    fs::create_dir_all(&journal).unwrap();
    fs::write(
        journal.join("20260101T000000Z-binding-less-todo.md"),
        "# Queued work\n",
    )
    .unwrap();

    let explain = stdout(repo.arc(&cwd).args(["journal", "dir", "--explain"]));
    assert_eq!(
        explain,
        format!(
            "source: slugged-path\nanchor: {}\ndirectory: {}\n",
            anchor.display(),
            journal.display()
        )
    );

    let open = json_stdout(repo.arc(&cwd).args(["journal", "open", "--json"]));
    assert_eq!(open["open"][0]["topic"], "binding-less");
}

#[test]
fn journal_slugged_path_yields_to_a_journal_that_names_another_anchor() {
    // A journal carrying a binding has already answered who owns it. That the
    // answer names somebody else is exactly why the slug must not override it.
    let repo = Repo::new();
    let cwd = repo.home.join("collides");
    fs::create_dir_all(&cwd).unwrap();
    let anchor = fs::canonicalize(&cwd).unwrap();
    let elsewhere = repo.home.join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    let journal = repo
        .home
        .join(".local/ai/journals")
        .join(journal_slug(&anchor));
    fs::create_dir_all(&journal).unwrap();
    let binding = serde_json::json!({
        "schema": "journal-binding/1",
        "ts": "2026-01-01T00:00:00Z",
        "event": "bound",
        "anchor": fs::canonicalize(&elsewhere).unwrap().display().to_string(),
    });
    fs::write(journal.join("bindings.jsonl"), format!("{binding}\n")).unwrap();

    repo.arc(&cwd)
        .args(["journal", "dir", "--explain"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("no source matched"));
}

#[test]
fn journal_git_discovery_wins_over_a_recorded_anchor() {
    let repo = Repo::new();
    let anchor = fs::canonicalize(&repo.root).unwrap();
    let competing = recorded_journal(&repo, "recorded-git-project", &anchor);
    let expected = repo
        .home
        .join(".local/ai/journals")
        .join(journal_slug(&anchor));

    let explain = stdout(repo.arc(&repo.root).args(["journal", "dir", "--explain"]));
    assert_eq!(
        explain,
        format!(
            "source: git\nanchor: {}\ndirectory: {}\n",
            anchor.display(),
            expected.display()
        )
    );
    assert_ne!(competing, expected);
}

#[test]
fn journal_config_prefix_wins_over_a_recorded_anchor() {
    let repo = Repo::new();
    let cwd = repo.home.join("configured/non-repository");
    fs::create_dir_all(&cwd).unwrap();
    let anchor = fs::canonicalize(&cwd).unwrap();
    let recorded = recorded_journal(&repo, "recorded-config-project", &anchor);
    let configured = repo.home.join("configured-journal");
    let config_dir = repo.home.join(".local/ai/arc");
    fs::create_dir_all(&config_dir).unwrap();
    fs::write(
        config_dir.join("config.toml"),
        format!(
            "[journals.dirs]\n\"{}\" = \"{}\"\n",
            anchor.display(),
            configured.display()
        ),
    )
    .unwrap();

    let explain = stdout(repo.arc(&cwd).args(["journal", "dir", "--explain"]));
    assert_eq!(
        explain,
        format!(
            "source: config-prefix\nanchor: {}\ndirectory: {}\n",
            anchor.display(),
            configured.display()
        )
    );
    assert_ne!(recorded, configured);
}

#[test]
fn journal_recorded_anchor_ambiguity_names_both_journals() {
    let repo = Repo::new();
    let cwd = repo.home.join("ambiguous/non-repository");
    fs::create_dir_all(&cwd).unwrap();
    let anchor = fs::canonicalize(&cwd).unwrap();
    let first = recorded_journal(&repo, "first-recorded", &anchor);
    let second = recorded_journal(&repo, "second-recorded", &anchor);

    repo.arc(&cwd)
        .args(["journal", "dir"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("multiple journals record"))
        .stderr(predicates::str::contains(first.display().to_string()))
        .stderr(predicates::str::contains(second.display().to_string()));
}

#[test]
fn journal_resolution_failure_names_every_checked_source() {
    let repo = Repo::new();
    let cwd = repo.home.join("unresolved/non-repository");
    fs::create_dir_all(&cwd).unwrap();

    repo.arc(&cwd)
        .args(["journal", "dir"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("checked ARC_JOURNAL_DIR"))
        .stderr(predicates::str::contains("[journals.dirs] path prefixes"))
        .stderr(predicates::str::contains("Git discovery"))
        .stderr(predicates::str::contains("recorded anchors"))
        .stderr(predicates::str::contains(
            "a path-prefix entry covering a directory with repositories beneath it will shadow their Git discovery",
        ));
}

#[test]
fn journal_dir_archive_prints_cold_sibling_and_respects_env() {
    let repo = Repo::new();
    let hot = journal_dir(&repo);
    let cold = stdout(repo.arc(&repo.root).args(["journal", "dir", "--archive"]));
    assert_eq!(
        PathBuf::from(cold.trim()),
        PathBuf::from(format!("{}-archive", hot.display()))
    );

    let env_hot = repo.home.join("custom-hot");
    let env_cold = stdout(repo.arc(&repo.root).env("ARC_JOURNAL_DIR", &env_hot).args([
        "journal",
        "dir",
        "--archive",
    ]));
    assert_eq!(
        PathBuf::from(env_cold.trim()),
        repo.home.join("custom-hot-archive")
    );
    assert!(!PathBuf::from(env_cold.trim()).exists());
}

#[test]
fn journal_reads_answer_from_inside_the_journal_directory() {
    let repo = Repo::new();
    let (dir, discussion) = journal_artifact(&repo, "inside", "discussion", "# Debate\n");
    let (_, todo) = journal_artifact(&repo, "inside-todo", "todo", "# Queued\n");

    let commands: Vec<Vec<&str>> = vec![
        vec!["journal", "dir", "--explain"],
        vec!["journal", "discussion", &discussion],
        vec!["journal", "show", &todo],
        vec!["journal", "show", "--latest", "inside", "--json"],
        vec!["journal", "list", "--json"],
        vec!["journal", "open", "--json"],
        vec!["journal", "questions", "--json"],
        vec!["journal", "list", "--kind", "memory", "--active", "--json"],
        vec!["journal", "events"],
    ];
    for args in commands {
        let from_checkout = without_clock(&stdout(repo.arc(&repo.root).args(&args)));
        let from_journal = without_clock(&stdout(repo.arc(&dir).args(&args)));
        assert_eq!(from_checkout, from_journal, "{args:?}");
    }

    let mut from_checkout =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "list", "--inventory", "--json"]),
        );
    let mut from_journal =
        json_stdout(
            repo.arc(&dir)
                .args(["journal", "list", "--inventory", "--json"]),
        );
    strip_clock_fields(&mut from_checkout);
    strip_clock_fields(&mut from_journal);
    assert_eq!(from_checkout, from_journal);
}

#[test]
fn journal_reads_from_an_unrecorded_journal_refuse_with_instructions() {
    let repo = Repo::new();
    let dir = repo.home.join(".local/ai/journals/unrecorded");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("20260101T000000Z-x-todo.md"), "# Queued\n").unwrap();

    repo.arc(&dir)
        .args(["journal", "list"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("records no project checkout"))
        .stderr(predicates::str::contains(
            "run this command from the project checkout",
        ))
        .stderr(predicates::str::contains("checked ARC_JOURNAL_DIR").not());
}

#[test]
fn journal_writes_from_the_journal_directory_name_the_checkout() {
    let repo = Repo::new();
    let (dir, _) = journal_artifact(&repo, "write-scope", "todo", "# Queued\n");
    let body = repo.home.join("body.md");
    fs::write(&body, "# More\n").unwrap();
    let checkout = fs::canonicalize(&repo.root).unwrap();

    repo.arc(&dir)
        .args([
            "journal",
            "note",
            "second",
            "--body-file",
            body.to_str().unwrap(),
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "journal writes run from the project checkout",
        ))
        .stderr(predicates::str::contains(checkout.display().to_string()));
}

#[test]
fn sibling_journals_do_not_cross_resolve() {
    let repo = Repo::new();
    let (first_dir, _) = journal_artifact(&repo, "first", "todo", "# First\n");
    let second_anchor = repo.home.join("second-project");
    fs::create_dir_all(&second_anchor).unwrap();
    let second_dir = recorded_journal(&repo, "second-project", &second_anchor);
    let second_file = "20260101T000000Z-second-project-todo.md";

    repo.arc(&first_dir)
        .args(["journal", "show", second_file])
        .assert()
        .failure()
        .stderr(predicates::str::contains("no such artifact"));
    let listed = stdout(repo.arc(&first_dir).args(["journal", "list", "--json"]));
    assert!(!listed.contains(second_file), "{listed}");

    let shown = stdout(repo.arc(&second_dir).args(["journal", "show", second_file]));
    assert_eq!(shown, "# Queued work\n");
}

#[test]
fn journal_note_writes_file_and_journal_line() {
    let repo = Repo::new();
    let body_path = repo.home.join("body.md");
    let body = "# My Heading\n\nverbatim body\n";
    fs::write(&body_path, body).unwrap();

    let out = stdout(repo.arc(&repo.root).args([
        "journal",
        "note",
        "delegation-blocker-ux",
        "--kind",
        "handoff",
        "--body-file",
        body_path.to_str().unwrap(),
    ]));
    let file = PathBuf::from(out.trim());
    let name = file.file_name().unwrap().to_string_lossy().to_string();

    // Filename shape: <UTC yyyymmddTHHMMSSZ>-<topic>-<kind>.md
    assert!(
        name.ends_with("-delegation-blocker-ux-handoff.md"),
        "{name}"
    );
    let ts = name.split('-').next().unwrap();
    assert_eq!(ts.len(), 16, "timestamp {ts}");
    assert!(ts.ends_with('Z'));
    assert!(ts.contains('T'));

    // Body is written verbatim.
    assert_eq!(fs::read_to_string(&file).unwrap(), body);

    let event = &journal_events(file.parent().unwrap())[0];
    assert_eq!(event["event"], "note");
    assert_eq!(event["harness"], "test");
    assert_eq!(event["session"], "session-a");
    assert_eq!(event["topic"], "delegation-blocker-ux");
    assert_eq!(event["file"], name);
}

#[test]
fn journal_note_title_prepends_heading() {
    let repo = Repo::new();
    let out = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "topic-a",
                "--kind",
                "plan",
                "--body-file",
                "-",
                "--title",
                "The Plan",
            ])
            .write_stdin("plan contents\n"),
    );
    let file = PathBuf::from(out.trim());
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "# The Plan\n\nplanned-by: {\"actor\":\"tester\",\"harness\":\"test\",\"session\":\"session-a\"}\n\nplan contents\n"
    );
    assert_eq!(
        journal_events(file.parent().unwrap())[0]["title"],
        "The Plan"
    );
}

#[test]
fn journal_note_rejects_invalid_kind_and_topic_without_writing() {
    let repo = Repo::new();
    let dir = journal_dir(&repo);
    let body_path = repo.home.join("body.md");
    fs::write(&body_path, "body\n").unwrap();

    // Invalid kind is a clap usage error (exit 2).
    repo.arc(&repo.root)
        .args([
            "journal",
            "note",
            "topic-a",
            "--kind",
            "bogus",
            "--body-file",
            body_path.to_str().unwrap(),
        ])
        .assert()
        .code(2);

    // Non-kebab topic is a usage error (exit 1).
    repo.arc(&repo.root)
        .args([
            "journal",
            "note",
            "Bad_Topic",
            "--kind",
            "note",
            "--body-file",
            body_path.to_str().unwrap(),
        ])
        .assert()
        .failure();

    // Nothing was written.
    assert!(!dir.exists());
}

#[test]
fn journal_note_refuses_retired_kinds() {
    let repo = Repo::new();
    let body_path = repo.home.join("body.md");
    fs::write(&body_path, "body\n").unwrap();

    for kind in ["done", "inbox", "spec"] {
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "retired-kind",
                "--kind",
                kind,
                "--body-file",
                body_path.to_str().unwrap(),
            ])
            .assert()
            .code(2);
    }

    assert!(!journal_dir(&repo).exists());
}

#[test]
fn journal_note_records_each_active_kind() {
    let repo = Repo::new();
    let body_path = repo.home.join("body.md");
    fs::write(&body_path, "body\n").unwrap();
    let kinds = [
        "note",
        "memory",
        "plan",
        "handoff",
        "review",
        "conclusion",
        "todo",
        "later",
        "discussion",
        "feature-request",
    ];

    for kind in kinds {
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                &format!("active-{kind}"),
                "--kind",
                kind,
                "--body-file",
                body_path.to_str().unwrap(),
            ])
            .assert()
            .success();
    }

    assert_eq!(journal_events(&journal_dir(&repo)).len(), kinds.len());
}

#[test]
fn journal_list_parses_historical_spec_artifact() {
    let repo = Repo::new();
    let dir = journal_dir(&repo);
    fs::create_dir_all(&dir).unwrap();
    let filename = "20260101T000000Z-historical-api-spec.md";
    fs::write(dir.join(filename), "# Historical API\n").unwrap();

    let value: serde_json::Value = serde_json::from_str(&stdout(
        repo.arc(&repo.root).args(["journal", "list", "--json"]),
    ))
    .unwrap();
    let artifact = &value["artifacts"][0];
    assert_eq!(artifact["file"], filename);
    assert_eq!(artifact["topic"], "historical-api");
    assert_eq!(artifact["kind"], "spec");

    let filtered = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "list", "--kind", "spec", "--json"]),
    );
    assert_eq!(filtered["artifacts"][0]["file"], filename);
}

#[test]
fn journal_open_filters_historical_unconsumed_inbox_artifact() {
    let repo = Repo::new();
    let dir = journal_dir(&repo);
    fs::create_dir_all(&dir).unwrap();
    let filename = "20260101T000000Z-historical-task-inbox.md";
    fs::write(dir.join(filename), "# Historical task\n").unwrap();

    let filtered = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "open", "--kind", "inbox", "--json"]),
    );
    assert_eq!(filtered["open"][0]["file"], filename);
}

#[test]
fn journal_read_kind_filter_rejects_unknown_value_helpfully() {
    let repo = Repo::new();

    repo.arc(&repo.root)
        .args(["journal", "list", "--kind", "never-existed"])
        .assert()
        .code(2)
        .stderr(predicates::str::contains("unknown journal kind"))
        .stderr(predicates::str::contains("accepted values"))
        .stderr(predicates::str::contains("spec"));
}

#[test]
fn journal_doctor_reports_retired_kind_as_advice() {
    let repo = Repo::new();
    let dir = journal_dir(&repo);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("20260101T000000Z-historical-api-spec.md"),
        "# Historical API\n",
    )
    .unwrap();
    fs::write(
        dir.join("20260102T000000Z-historical-cli-spec.md"),
        "# Historical CLI\n",
    )
    .unwrap();

    let value: serde_json::Value = serde_json::from_str(&stdout(
        repo.arc(&repo.root).args(["journal", "doctor", "--json"]),
    ))
    .unwrap();
    assert!(value["problems"].as_array().unwrap().is_empty());
    assert_eq!(
        value["advice"],
        serde_json::json!([{
            "code": "retired-artifact-kind",
            "detail": "spec: 2 hot artifacts",
        }])
    );
}

#[test]
fn journal_doctor_keeps_unknown_kind_as_problem() {
    let repo = Repo::new();
    let dir = journal_dir(&repo);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("20260101T000000Z-mystery-future-kind.md"),
        "# Mystery\n",
    )
    .unwrap();

    let assert = repo
        .arc(&repo.root)
        .args(["journal", "doctor", "--json"])
        .assert()
        .code(1);
    let value: serde_json::Value = serde_json::from_slice(&assert.get_output().stdout).unwrap();
    assert_eq!(value["problems"][0]["code"], "unknown-artifact-kind");
    assert!(value["advice"].as_array().unwrap().is_empty());
}

#[test]
fn journal_log_appends_without_creating_artifact_file() {
    let repo = Repo::new();
    repo.arc(&repo.root)
        .args(["journal", "log", "topic-a", "consumed inbox X"])
        .assert()
        .success();
    let dir = journal_dir(&repo);
    let mut entries: Vec<String> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    entries.sort();
    // The binding names the project this journal belongs to; no artifact.
    assert_eq!(
        entries,
        vec![
            ".locks".to_string(),
            "bindings.jsonl".to_string(),
            "events.jsonl".to_string(),
            "exchange".to_string()
        ]
    );
    let event = &journal_events(&dir)[0];
    assert_eq!(event["event"], "log");
    assert_eq!(event["message"], "consumed inbox X");
}

#[test]
fn journal_catchup_lists_newest_first_and_json_parses() {
    let repo = Repo::new();
    let dir = journal_dir(&repo);
    fs::create_dir_all(&dir).unwrap();
    // Two crafted artifacts with distinct, deterministic timestamps.
    fs::write(
        dir.join("20260101T000000Z-alpha-note.md"),
        "# Alpha heading\nold\n",
    )
    .unwrap();
    fs::write(
        dir.join("20260202T000000Z-beta-plan.md"),
        "# Beta heading\nnew\n",
    )
    .unwrap();
    repo.arc(&repo.root)
        .args(["journal", "log", "topic-a", "prior journal line"])
        .assert()
        .success();

    // Text form is newest-first.
    let text = stdout(repo.arc(&repo.root).args(["catchup", "--journal"]));
    let beta = text.find("beta").unwrap();
    let alpha = text.find("alpha").unwrap();
    assert!(beta < alpha, "beta (newer) must list before alpha:\n{text}");

    // JSON form parses and preserves order + parsed fields.
    let json = stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--journal", "--json"]),
    );
    let v: serde_json::Value = serde_json::from_str(json.trim()).unwrap();
    let files = v["files"].as_array().unwrap();
    assert_eq!(files.len(), 2);
    assert_eq!(files[0]["topic"], "beta");
    assert_eq!(files[0]["kind"], "plan");
    assert_eq!(files[0]["timestamp"], "20260202T000000Z");
    assert_eq!(files[0]["heading"], "# Beta heading");
    assert_eq!(files[1]["topic"], "alpha");
    assert_eq!(v["journal_tail"].as_array().unwrap().len(), 1);

    // --limit caps the artifact list.
    let limited =
        stdout(
            repo.arc(&repo.root)
                .args(["catchup", "--journal", "--limit", "1", "--json"]),
        );
    let lv: serde_json::Value = serde_json::from_str(limited.trim()).unwrap();
    assert_eq!(lv["files"].as_array().unwrap().len(), 1);
    assert_eq!(lv["files"][0]["topic"], "beta");
}

#[test]
fn journal_memory_note_lists_and_catchup_leads() {
    let repo = Repo::new();
    let body = repo.home.join("memory.md");
    fs::write(&body, "A durable fact.\n").unwrap();
    let body = body.to_str().unwrap();
    stdout(repo.arc(&repo.root).args([
        "journal",
        "note",
        "older-fact",
        "--kind",
        "memory",
        "--body-file",
        body,
        "--title",
        "Older fact",
    ]));
    std::thread::sleep(std::time::Duration::from_secs(1));
    stdout(repo.arc(&repo.root).args([
        "journal",
        "note",
        "newer-fact",
        "--kind",
        "memory",
        "--body-file",
        body,
        "--title",
        "Newer fact",
    ]));

    let text = stdout(
        repo.arc(&repo.root)
            .args(["journal", "list", "--kind", "memory", "--active"]),
    );
    assert!(text.find("# Newer fact").unwrap() < text.find("# Older fact").unwrap());
    let value: serde_json::Value = serde_json::from_str(&stdout(
        repo.arc(&repo.root)
            .args(["journal", "list", "--kind", "memory", "--active", "--json"]),
    ))
    .unwrap();
    assert_eq!(value["artifacts"].as_array().unwrap().len(), 2);
    assert_eq!(value["artifacts"][0]["topic"], "newer-fact");
    assert_eq!(value["artifacts"][0]["heading"], "# Newer fact");
    assert_eq!(value["artifacts"][0]["kind"], "memory");
    assert!(value["artifacts"][0].get("lane").is_none());

    let catchup = stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--journal", "--limit", "1"]),
    );
    assert!(catchup.contains("# Newer fact"));
    assert!(catchup.contains("# Older fact"));
    assert!(catchup.find("lanes:").unwrap() < catchup.find("memory:").unwrap());
    assert!(catchup.find("memory:").unwrap() < catchup.find("artifacts (newest first):").unwrap());
    let catchup: serde_json::Value = serde_json::from_str(&stdout(repo.arc(&repo.root).args([
        "catchup",
        "--journal",
        "--limit",
        "1",
        "--json",
    ])))
    .unwrap();
    assert_eq!(catchup["memories"].as_array().unwrap().len(), 2);
}

#[test]
fn journal_memory_retire_via_consume() {
    let repo = Repo::new();
    let body = repo.home.join("memory.md");
    fs::write(&body, "A durable fact.\n").unwrap();
    let body = body.to_str().unwrap();
    let retired = stdout(repo.arc(&repo.root).args([
        "journal",
        "note",
        "retired",
        "--kind",
        "memory",
        "--body-file",
        body,
        "--title",
        "Retired fact",
    ]));
    let retired = PathBuf::from(retired.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    let live = stdout(repo.arc(&repo.root).args([
        "journal",
        "note",
        "live",
        "--kind",
        "memory",
        "--body-file",
        body,
        "--title",
        "Live fact",
    ]));
    let live = PathBuf::from(live.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();

    repo.arc(&repo.root)
        .args(["journal", "consume", &retired, "--outcome", "superseded"])
        .assert()
        .success();
    let memories = stdout(
        repo.arc(&repo.root)
            .args(["journal", "list", "--kind", "memory", "--active"]),
    );
    assert!(!memories.contains("Retired fact"), "{memories}");
    assert!(memories.contains("Live fact"), "{memories}");
    let catchup = stdout(repo.arc(&repo.root).args(["catchup", "--journal"]));
    let memory_block = catchup
        .split_once("memory:\n")
        .unwrap()
        .1
        .split_once("dir:")
        .unwrap()
        .0;
    assert!(!memory_block.contains("Retired fact"), "{memory_block}");
    assert!(memory_block.contains("Live fact"), "{memory_block}");

    let swept = stdout(
        repo.arc(&repo.root)
            .args(["journal", "archive", "--consumed"]),
    );
    assert!(swept.contains(&retired), "{swept}");
    assert!(!swept.contains(&live), "{swept}");
    repo.arc(&repo.root)
        .args(["journal", "archive", &live])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "must be consumed before it can be archived",
        ));
}

#[test]
fn journal_memory_never_actionable() {
    let repo = Repo::new();
    let body = repo.home.join("memory.md");
    fs::write(&body, "A durable fact.\n").unwrap();
    stdout(repo.arc(&repo.root).args([
        "journal",
        "note",
        "project-fact",
        "--kind",
        "memory",
        "--body-file",
        body.to_str().unwrap(),
        "--title",
        "Project fact",
    ]));

    let text = stdout(repo.arc(&repo.root).args(["journal", "open"]));
    assert!(!text.contains("Project fact"), "{text}");
    let value: serde_json::Value = serde_json::from_str(&stdout(
        repo.arc(&repo.root).args(["journal", "open", "--json"]),
    ))
    .unwrap();
    assert!(value["open"].as_array().unwrap().is_empty());
    assert!(value["later"].as_array().unwrap().is_empty());
    repo.arc(&repo.root)
        .args(["journal", "open", "--kind", "memory"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("--kind memory is not actionable"));
}

#[test]
fn incident_is_not_actionable() {
    let repo = Repo::new();
    let out = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "--kind",
                "incident",
                "quota-exhaustion",
                "--body-file",
                "-",
            ])
            .write_stdin("The executor hit a quota.\n"),
    );
    let file = PathBuf::from(out.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    assert!(file.ends_with("-incident.md"), "{file}");

    let listed = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "list", "--kind", "incident", "--json"]),
    );
    assert!(
        listed["artifacts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|artifact| artifact["file"] == file),
        "{listed}"
    );

    let open = json_stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    for tier in ["open", "later", "feature_requests"] {
        assert!(
            open[tier]
                .as_array()
                .unwrap()
                .iter()
                .all(|artifact| artifact["file"] != file),
            "{open}"
        );
    }
}

#[test]
fn journal_log_is_append_only() {
    let repo = Repo::new();
    repo.arc(&repo.root)
        .args(["journal", "log", "topic-a", "first message"])
        .assert()
        .success();
    let dir = journal_dir(&repo);
    let after_first = fs::read(dir.join("events.jsonl")).unwrap();

    repo.arc(&repo.root)
        .args(["journal", "log", "topic-b", "second message"])
        .assert()
        .success();
    let after_second = fs::read(dir.join("events.jsonl")).unwrap();

    // The earlier bytes are preserved verbatim; only new bytes are appended.
    assert!(after_second.starts_with(&after_first[..]));
    assert!(after_second.len() > after_first.len());
    let text = String::from_utf8(after_second).unwrap();
    assert!(
        text.contains("\"topic\":\"topic-a\"") && text.contains("\"message\":\"first message\"")
    );
    assert!(
        text.contains("\"topic\":\"topic-b\"") && text.contains("\"message\":\"second message\"")
    );
}

/// `journal open` lists unconsumed primary actionable kinds (todo/handoff/
/// inbox/plan) before lower-priority later items; `journal consume` retires
/// either through a machine-readable journal line and refuses double consumption.
#[test]
fn journal_open_and_consume_track_actionable_items() {
    let repo = Repo::new();
    let body_path = repo.home.join("body.md");
    fs::write(&body_path, "# Item\n\nbody\n").unwrap();
    let body = body_path.to_str().unwrap();

    let mut names = std::collections::HashMap::new();
    for (topic, kind) in [
        ("next-work", "todo"),
        ("pickup", "handoff"),
        ("deferred", "later"),
        ("memo", "note"),
    ] {
        let out = stdout(repo.arc(&repo.root).args([
            "journal",
            "note",
            topic,
            "--kind",
            kind,
            "--body-file",
            body,
        ]));
        let file = PathBuf::from(out.trim());
        names.insert(
            kind,
            file.file_name().unwrap().to_string_lossy().to_string(),
        );
    }

    // The todo kind produces the expected filename shape.
    assert!(
        names["todo"].ends_with("-next-work-todo.md"),
        "{:?}",
        names["todo"]
    );

    // Open renders the primary queue before its separate later tier; records
    // (note) do not appear in either section.
    let open = stdout(repo.arc(&repo.root).args(["journal", "open"]));
    assert!(open.contains("next-work"), "{open}");
    assert!(open.contains("pickup"), "{open}");
    assert!(open.contains("deferred"), "{open}");
    assert!(!open.contains("memo"), "{open}");
    assert!(
        open.find("open items (newest first):").unwrap()
            < open.find("later items (newest first):").unwrap(),
        "{open}"
    );

    // Consume the handoff with an outcome and note; it leaves the queue.
    repo.arc(&repo.root)
        .args([
            "journal",
            "consume",
            &names["handoff"],
            "--outcome",
            "superseded",
            "--note",
            "folded",
        ])
        .assert()
        .success();
    let open: serde_json::Value = serde_json::from_str(&stdout(
        repo.arc(&repo.root).args(["journal", "open", "--json"]),
    ))
    .unwrap();
    assert!(open["dir"].as_str().is_some());
    let open_files: Vec<&str> = open["open"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["file"].as_str().unwrap())
        .collect();
    assert_eq!(open_files, vec![names["todo"].as_str()]);
    let later_files: Vec<&str> = open["later"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["file"].as_str().unwrap())
        .collect();
    assert_eq!(later_files, vec![names["later"].as_str()]);

    // --kind filters a primary kind into open and later into its own array.
    let filtered: serde_json::Value = serde_json::from_str(&stdout(
        repo.arc(&repo.root)
            .args(["journal", "open", "--kind", "todo", "--json"]),
    ))
    .unwrap();
    assert_eq!(filtered["open"][0]["file"], names["todo"]);
    assert!(filtered["later"].as_array().unwrap().is_empty());
    let filtered: serde_json::Value = serde_json::from_str(&stdout(
        repo.arc(&repo.root)
            .args(["journal", "open", "--kind", "later", "--json"]),
    ))
    .unwrap();
    assert!(filtered["open"].as_array().unwrap().is_empty());
    assert_eq!(filtered["later"][0]["file"], names["later"]);
    let filtered_text = stdout(
        repo.arc(&repo.root)
            .args(["journal", "open", "--kind", "later"]),
    );
    assert!(
        filtered_text.contains("open items (newest first):\n  (none)\nlater items (newest first):"),
        "{filtered_text}"
    );
    repo.arc(&repo.root)
        .args(["journal", "open", "--kind", "note"])
        .assert()
        .failure();

    // A later item consumes just like an item in the primary queue.
    repo.arc(&repo.root)
        .args(["journal", "consume", &names["later"]])
        .assert()
        .success();
    let after_later = stdout(repo.arc(&repo.root).args(["journal", "open"]));
    assert!(after_later.contains("later items (newest first):\n  (none)"));

    // Prose mentioning a filename near "consumed" is not the machine shape
    // and must not retire the item.
    repo.arc(&repo.root)
        .args([
            "journal",
            "log",
            "next-work",
            &format!("discussed consumed {} in passing", names["todo"]),
        ])
        .assert()
        .success();
    let still_open = stdout(repo.arc(&repo.root).args(["journal", "open"]));
    assert!(still_open.contains("next-work"), "{still_open}");

    // Even the full machine shape quoted mid-sentence must not consume:
    // the marker has to open the journal message field.
    repo.arc(&repo.root)
        .args([
            "journal",
            "log",
            "next-work",
            &format!("reviewed consumed {} [done] but rejected it", names["todo"]),
        ])
        .assert()
        .success();
    let still_open = stdout(repo.arc(&repo.root).args(["journal", "open"]));
    assert!(still_open.contains("next-work"), "{still_open}");

    // Exclusive creation: recreating the same timestamped path fails loudly
    // instead of overwriting a queued artifact.
    let clash = stdout(repo.arc(&repo.root).args([
        "journal",
        "note",
        "clash",
        "--kind",
        "todo",
        "--body-file",
        body,
    ]));
    let clash_name = PathBuf::from(clash.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    let manual = journal_dir(&repo).join(&clash_name);
    assert!(manual.is_file());
    // A direct second create of the identical path (what a same-second
    // duplicate note would attempt) must be refused by exclusive creation.
    assert!(fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&manual)
        .is_err());

    let events = journal_events(&journal_dir(&repo));
    let consumed = events
        .iter()
        .find(|event| event["event"] == "consumed")
        .unwrap();
    assert_eq!(consumed["file"], names["handoff"]);
    assert_eq!(consumed["outcome"], "superseded");
    assert_eq!(consumed["note"], "folded");

    // Guards: double consume, unknown artifact, and paths are refused.
    repo.arc(&repo.root)
        .args(["journal", "consume", &names["handoff"]])
        .assert()
        .failure();
    repo.arc(&repo.root)
        .args(["journal", "consume", "20990101T000000Z-ghost-todo.md"])
        .assert()
        .failure();
    repo.arc(&repo.root)
        .args(["journal", "consume", "sub/dir-file-todo.md"])
        .assert()
        .failure();
}

#[test]
fn journal_feature_requests_have_their_own_open_queue_tier() {
    let repo = Repo::new();
    let body_path = repo.home.join("body.md");
    fs::write(&body_path, "# Requested capability\n\nbody\n").unwrap();
    let body = body_path.to_str().unwrap();

    let mut names = std::collections::HashMap::new();
    for (topic, kind) in [
        ("primary-work", "todo"),
        ("deferred-work", "later"),
        ("requested-capability", "feature-request"),
    ] {
        let out = stdout(repo.arc(&repo.root).args([
            "journal",
            "note",
            topic,
            "--kind",
            kind,
            "--body-file",
            body,
        ]));
        names.insert(
            kind,
            PathBuf::from(out.trim())
                .file_name()
                .unwrap()
                .to_string_lossy()
                .to_string(),
        );
    }

    assert!(
        names["feature-request"].ends_with("-requested-capability-feature-request.md"),
        "{:?}",
        names["feature-request"]
    );
    let event = journal_events(&journal_dir(&repo))
        .into_iter()
        .find(|event| event["file"] == names["feature-request"])
        .unwrap();
    assert_eq!(event["event"], "note");

    let crafted_name = "20260101T000000Z-capability-with-hyphens-feature-request.md";
    fs::write(journal_dir(&repo).join(crafted_name), "# Crafted request\n").unwrap();

    let text = stdout(repo.arc(&repo.root).args(["journal", "open"]));
    let open_section = text.find("open items (newest first):").unwrap();
    let later_section = text.find("later items (newest first):").unwrap();
    let feature_section = text.find("feature requests (newest first):").unwrap();
    assert!(
        open_section < later_section && later_section < feature_section,
        "{text}"
    );
    assert!(text[open_section..later_section].contains("primary-work"));
    assert!(text[later_section..feature_section].contains("deferred-work"));
    assert!(text[feature_section..].contains("requested-capability"));
    assert!(text[feature_section..].contains("capability-with-hyphens"));

    let json: serde_json::Value = serde_json::from_str(&stdout(
        repo.arc(&repo.root).args(["journal", "open", "--json"]),
    ))
    .unwrap();
    assert_eq!(json["open"][0]["file"], names["todo"]);
    assert_eq!(json["later"][0]["file"], names["later"]);
    let feature_requests = json["feature_requests"].as_array().unwrap();
    assert_eq!(feature_requests.len(), 2);
    assert_eq!(feature_requests[0]["file"], names["feature-request"]);
    assert_eq!(feature_requests[1]["file"], crafted_name);
    assert_eq!(feature_requests[1]["topic"], "capability-with-hyphens");

    let filtered: serde_json::Value = serde_json::from_str(&stdout(repo.arc(&repo.root).args([
        "journal",
        "open",
        "--kind",
        "feature-request",
        "--json",
    ])))
    .unwrap();
    assert!(filtered["open"].as_array().unwrap().is_empty());
    assert!(filtered["later"].as_array().unwrap().is_empty());
    assert_eq!(filtered["feature_requests"].as_array().unwrap().len(), 2);
    assert_eq!(
        filtered["feature_requests"][0]["file"],
        names["feature-request"]
    );

    repo.arc(&repo.root)
        .args(["journal", "consume", &names["feature-request"]])
        .assert()
        .success();
    let after = stdout(repo.arc(&repo.root).args(["journal", "open"]));
    assert!(!after.contains("requested-capability"), "{after}");
    assert!(after.contains("capability-with-hyphens"), "{after}");
    let doctor = repo
        .arc(&repo.root)
        .args(["journal", "doctor"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let doctor = String::from_utf8(doctor).unwrap();
    assert!(!doctor.contains("unknown-artifact-kind"), "{doctor}");
}

#[test]
fn journal_archive_moves_records_and_catchup_reads_cold_with_hot_journal() {
    let repo = Repo::new();
    let hot = journal_dir(&repo);
    fs::create_dir_all(&hot).unwrap();
    let name = "20260101T000000Z-history-note.md";
    fs::write(hot.join(name), "# History\n").unwrap();

    repo.arc(&repo.root)
        .args(["journal", "archive", name, "--note", "cold storage"])
        .assert()
        .success();
    let cold = PathBuf::from(format!("{}-archive", hot.display()));
    assert!(!hot.join(name).exists());
    assert!(cold.join(name).is_file());
    assert!(hot.join("events.jsonl").is_file());
    assert!(!cold.join("events.jsonl").exists());

    let hot_catchup = stdout(repo.arc(&repo.root).args(["catchup", "--journal"]));
    let row = format!("  {name}  ");
    assert!(
        !hot_catchup.lines().any(|line| line.starts_with(&row)),
        "{hot_catchup}"
    );
    let cold_catchup = stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--journal", "--archived"]),
    );
    assert!(
        cold_catchup.lines().any(|line| line.starts_with(&row)),
        "{cold_catchup}"
    );
    assert!(cold_catchup.contains("cold storage"), "{cold_catchup}");
    let archived = journal_events(&hot).pop().unwrap();
    assert_eq!(archived["event"], "archived");
    assert_eq!(archived["file"], name);
    assert_eq!(archived["note"], "cold storage");
}

#[test]
fn journal_archive_refuses_unconsumed_later_then_accepts_consumed() {
    let repo = Repo::new();
    let hot = journal_dir(&repo);
    fs::create_dir_all(&hot).unwrap();
    let name = "20260101T000000Z-next-later.md";
    fs::write(hot.join(name), "later\n").unwrap();

    repo.arc(&repo.root)
        .args(["journal", "archive", name])
        .assert()
        .failure();
    assert!(hot.join(name).is_file());
    assert!(!hot.join("events.jsonl").exists());

    repo.arc(&repo.root)
        .args(["journal", "consume", name])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["journal", "archive", name])
        .assert()
        .success();
    assert!(!hot.join(name).exists());
    assert!(PathBuf::from(format!("{}-archive", hot.display()))
        .join(name)
        .is_file());
}

#[test]
fn journal_inventory_shares_storage_and_terminal_facts() {
    let repo = Repo::new();
    let body = repo.home.join("todo.md");
    fs::write(&body, "# Inventory item\n\nwork\n").unwrap();
    let file = stdout(repo.arc(&repo.root).args([
        "journal",
        "todo",
        "inventory-row",
        "--body-file",
        body.to_str().unwrap(),
    ]));
    let file = Path::new(file.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    let hot = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "list", "--inventory", "--json"]),
    );
    assert_eq!(hot["schema"], "arc-journal-inventory/6");
    assert_eq!(hot["items"][0]["storage"], "hot");
    repo.arc(&repo.root)
        .args(["journal", "consume", &file])
        .assert()
        .success();
    let active =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "list", "--inventory", "--json"]),
        );
    assert!(active["items"].as_array().unwrap().is_empty());
    let exact = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "list",
        "--inventory",
        "--file",
        &file,
        "--json",
    ]));
    assert_eq!(exact["items"][0]["availability"], "terminal");
    repo.arc(&repo.root)
        .args(["journal", "archive", &file])
        .assert()
        .success();
    let cold = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "list",
        "--inventory",
        "--archived",
        "--json",
    ]));
    assert_eq!(cold["items"][0]["storage"], "archived");
    assert_eq!(cold["items"][0]["resolution"], "done");
}

#[test]
fn unresolved_discussion_can_be_shelved_and_explicitly_amended_in_cold_storage() {
    let repo = Repo::new();
    let hot = journal_dir(&repo);
    let body = repo.home.join("discussion.md");
    fs::write(&body, "A question\n").unwrap();
    let name = stdout(repo.arc(&repo.root).args([
        "journal",
        "note",
        "shelved",
        "--kind",
        "discussion",
        "--body-file",
        body.to_str().unwrap(),
    ]));
    let name = Path::new(name.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    repo.arc(&repo.root)
        .args([
            "journal",
            "question",
            &name,
            "--placement",
            "closing",
            "--option",
            "keep",
            "--option",
            "drop",
            "--body-file",
            body.to_str().unwrap(),
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "journal",
            "archive",
            &name,
            "--unresolved",
            "--note",
            "awaiting design owner",
        ])
        .assert()
        .success();
    let cold = PathBuf::from(format!("{}-archive", hot.display()));
    assert!(cold.join(&name).is_file());
    let archived =
        json_stdout(
            repo.arc(&repo.root)
                .args(["catchup", "--journal", "--archived", "--json"]),
        );
    let row = archived["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["file"] == name)
        .unwrap();
    assert_eq!(row["storage"], "archived");
    assert_eq!(row["resolution"], "unresolved");
    let position = repo
        .arc(&repo.root)
        .args([
            "journal",
            "position",
            &name,
            "--archived",
            "--body-file",
            "-",
        ])
        .write_stdin("Position: for\nThe shelf remains the right boundary.\n")
        .assert();
    position.success();
    let event = journal_events(&hot)
        .into_iter()
        .find(|event| event["event"] == "position")
        .unwrap();
    assert_eq!(event["storage_at_write"], "archived");
    repo.arc(&repo.root)
        .args(["journal", "unarchive", &name])
        .assert()
        .success();
    assert!(hot.join(&name).is_file());
    let open = stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    assert!(open.contains(&name));
}

#[test]
fn journal_archive_consumed_bulk_filters_age_and_rejects_flag_misuse() {
    let repo = Repo::new();
    let hot = journal_dir(&repo);
    fs::create_dir_all(&hot).unwrap();
    let old = "20200101T000000Z-old-todo.md";
    let old_later = "20200101T000000Z-old-later.md";
    let new = "29990101T000000Z-new-plan.md";
    let open = "20200101T000000Z-open-inbox.md";
    let record = "20200101T000000Z-record-note.md";
    for name in [old, old_later, new, open, record] {
        fs::write(hot.join(name), name).unwrap();
    }
    for name in [old, old_later, new] {
        repo.arc(&repo.root)
            .args(["journal", "consume", name])
            .assert()
            .success();
    }

    let output = stdout(repo.arc(&repo.root).args([
        "journal",
        "archive",
        "--consumed",
        "--older-than-days",
        "30",
    ]));
    assert_eq!(output.lines().collect::<Vec<_>>(), vec![old_later, old]);
    let cold = PathBuf::from(format!("{}-archive", hot.display()));
    assert!(cold.join(old).is_file());
    assert!(cold.join(old_later).is_file());
    assert!(hot.join(new).is_file());
    assert!(hot.join(open).is_file());
    assert!(hot.join(record).is_file());

    repo.arc(&repo.root)
        .args(["journal", "archive", "--older-than-days", "30"])
        .assert()
        .code(2);
    repo.arc(&repo.root)
        .args(["journal", "archive", new, "--consumed"])
        .assert()
        .code(2);
}

#[test]
fn journal_archive_refuses_cold_name_collision_without_moving_source() {
    let repo = Repo::new();
    let hot = journal_dir(&repo);
    let cold = PathBuf::from(format!("{}-archive", hot.display()));
    fs::create_dir_all(&hot).unwrap();
    fs::create_dir_all(&cold).unwrap();
    let name = "20200101T000000Z-history-note.md";
    fs::write(hot.join(name), "hot\n").unwrap();
    fs::write(cold.join(name), "cold\n").unwrap();

    repo.arc(&repo.root)
        .args(["journal", "archive", name])
        .assert()
        .failure();
    assert_eq!(fs::read_to_string(hot.join(name)).unwrap(), "hot\n");
    assert_eq!(fs::read_to_string(cold.join(name)).unwrap(), "cold\n");
}

#[test]
fn journal_lane_open_writes_marker_and_list_shows_live() {
    let repo = Repo::new();
    repo.arc(&repo.root)
        .args([
            "journal",
            "lane",
            "open",
            "work-a",
            "--scope",
            "topic-a,topic-b",
            "--ttl",
            "30m",
            "--status",
            "implementing",
        ])
        .assert()
        .success();
    let event = journal_events(&journal_dir(&repo)).pop().unwrap();
    assert_eq!(event["event"], "lane-opened");
    assert_eq!(event["ttl_seconds"], 1800);
    assert_eq!(event["scope"], serde_json::json!(["topic-a", "topic-b"]));
    assert_eq!(event["status"], "implementing");

    let text = stdout(repo.arc(&repo.root).args(["journal", "lane", "list"]));
    assert!(text.contains("work-a  test session-a  live"), "{text}");
    assert!(text.contains("+scope: topic-a, topic-b"), "{text}");
    assert!(text.contains("implementing"), "{text}");

    let value: serde_json::Value = serde_json::from_str(&stdout(
        repo.arc(&repo.root)
            .args(["journal", "lane", "list", "--json"]),
    ))
    .unwrap();
    assert_eq!(value["lanes"][0]["topic"], "work-a");
    assert_eq!(value["lanes"][0]["owner_harness"], "test");
    assert_eq!(value["lanes"][0]["owner_session"], "session-a");
    assert_eq!(value["lanes"][0]["state"], "live");
    assert_eq!(value["lanes"][0]["ttl_seconds"], 1800);
    assert_eq!(
        value["lanes"][0]["scope"],
        serde_json::json!(["topic-a", "topic-b"])
    );
    assert_eq!(value["lanes"][0]["status"], "implementing");
}

#[test]
fn journal_lane_requires_session_identity() {
    let repo = Repo::new();
    let dir = journal_dir(&repo);
    repo.arc(&repo.root)
        .env_remove("ARC_SESSION")
        .args(["journal", "lane", "open", "work-a"])
        .assert()
        .failure();
    assert!(!dir.exists());
}

#[test]
fn journal_lane_rule_of_one_implicit_close() {
    let repo = Repo::new();
    for topic in ["lane-a", "lane-b"] {
        repo.arc(&repo.root)
            .args(["journal", "lane", "open", topic])
            .assert()
            .success();
    }
    let value: serde_json::Value = serde_json::from_str(&stdout(
        repo.arc(&repo.root)
            .args(["journal", "lane", "list", "--json"]),
    ))
    .unwrap();
    assert_eq!(value["lanes"].as_array().unwrap().len(), 1);
    assert_eq!(value["lanes"][0]["topic"], "lane-b");
}

#[test]
fn journal_lane_renew_owner_only_and_updates_ttl() {
    let repo = Repo::new();
    repo.arc(&repo.root)
        .args(["journal", "lane", "open", "work-a"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["journal", "lane", "renew", "work-a", "--ttl", "45m"])
        .assert()
        .success();
    let value: serde_json::Value = serde_json::from_str(&stdout(
        repo.arc(&repo.root)
            .args(["journal", "lane", "list", "--json"]),
    ))
    .unwrap();
    assert_eq!(value["lanes"][0]["ttl_seconds"], 2700);
    repo.arc(&repo.root)
        .env("ARC_SESSION", "session-b")
        .args(["journal", "lane", "renew", "work-a"])
        .assert()
        .failure();
    repo.arc(&repo.root)
        .args(["journal", "lane", "renew", "unknown"])
        .assert()
        .failure();
}

#[test]
fn journal_lane_close_owner_and_takeover_semantics() {
    let repo = Repo::new();
    repo.arc(&repo.root)
        .args(["journal", "lane", "open", "done-lane"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["journal", "lane", "close", "done-lane"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["journal", "lane", "close", "done-lane"])
        .assert()
        .failure();

    repo.arc(&repo.root)
        .args(["journal", "lane", "open", "takeover", "--ttl", "1m"])
        .assert()
        .success();
    let live_conflict = repo
        .arc(&repo.root)
        .env("ARC_SESSION", "session-b")
        .args([
            "journal",
            "lane",
            "close",
            "takeover",
            "--outcome",
            "expired",
        ])
        .output()
        .unwrap();
    assert!(!live_conflict.status.success());
    let stderr = String::from_utf8_lossy(&live_conflict.stderr);
    assert!(stderr.contains("owner test session-a"), "{stderr}");
    assert!(stderr.contains("idle"), "{stderr}");
    assert!(stderr.contains("ttl 1m"), "{stderr}");

    // Age the fixture directly instead of sleeping across the one-minute
    // boundary. Parallel test execution must not decide whether this branch
    // exercises a live or stale lane.
    assert!(journal_events(&journal_dir(&repo))
        .iter()
        .any(|event| event["event"] == "lane-opened" && event["topic"] == "takeover"));
    backdate_journal_events(&repo, chrono::Duration::minutes(2));

    repo.arc(&repo.root)
        .env("ARC_SESSION", "session-b")
        .args([
            "journal",
            "lane",
            "close",
            "takeover",
            "--outcome",
            "expired",
        ])
        .assert()
        .success();
}

#[test]
fn journal_lane_liveness_refreshes_from_any_owner_journal_line() {
    let repo = Repo::new();
    repo.arc(&repo.root)
        .args(["journal", "lane", "open", "work-a", "--ttl", "1m"])
        .assert()
        .success();

    // Age the recorded lane past its TTL instead of sleeping through it. A
    // sleep makes a scheduler delay indistinguishable from the staleness the
    // assertion is about, so under load the test would report on how promptly
    // the process was scheduled rather than on how liveness is derived.
    backdate_journal_events(&repo, chrono::Duration::minutes(2));

    let stale = stdout(repo.arc(&repo.root).args(["journal", "lane", "list"]));
    assert!(stale.contains("work-a  test session-a  stale"), "{stale}");

    // A line on an unrelated topic, from the same session, is the refresh.
    repo.arc(&repo.root)
        .args(["journal", "log", "other-topic", "still active"])
        .assert()
        .success();
    let text = stdout(repo.arc(&repo.root).args(["journal", "lane", "list"]));
    assert!(text.contains("work-a  test session-a  live"), "{text}");
}

/// Rewrite every recorded journal event to sit `age` in the past, preserving
/// append order so replay is unchanged and only the age differs.
fn backdate_journal_events(repo: &Repo, age: chrono::Duration) {
    let dir = journal_dir(repo);
    let mut events = journal_events(&dir);
    let stale_at = chrono::Utc::now() - age;
    let count = events.len();
    for (index, event) in events.iter_mut().enumerate() {
        let offset = chrono::Duration::seconds((count - index) as i64);
        event["ts"] = (stale_at - offset).to_rfc3339().into();
    }
    let contents = events
        .into_iter()
        .map(|event| event.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(dir.join("events.jsonl"), format!("{contents}\n")).unwrap();
}

/// A lane belongs to a harness and a session together. Harnesses mint session
/// strings independently, so the same string under two harnesses is two owners
/// with their own activity clocks and their own lanes.
#[test]
fn journal_lane_owners_with_one_session_string_are_independent_per_harness() {
    let repo = Repo::new();
    repo.arc(&repo.root)
        .env("ARC_HARNESS", "harness-a")
        .env("ARC_SESSION", "shared")
        .args(["journal", "lane", "open", "work-a", "--ttl", "1m"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .env("ARC_HARNESS", "harness-b")
        .env("ARC_SESSION", "shared")
        .args(["journal", "lane", "open", "work-b", "--ttl", "1m"])
        .assert()
        .success();

    // Opening replaces only the opener's own lane, so both owners hold one.
    let value: serde_json::Value = serde_json::from_str(&stdout(
        repo.arc(&repo.root)
            .args(["journal", "lane", "list", "--json"]),
    ))
    .unwrap();
    let lanes = value["lanes"].as_array().unwrap();
    assert_eq!(lanes.len(), 2, "{value}");
    let owner_of = |topic: &str| {
        let lane = lanes
            .iter()
            .find(|lane| lane["topic"] == topic)
            .unwrap_or_else(|| panic!("{topic} missing from {value}"));
        (
            lane["owner_harness"].as_str().unwrap().to_string(),
            lane["owner_session"].as_str().unwrap().to_string(),
        )
    };
    assert_eq!(
        owner_of("work-a"),
        ("harness-a".to_string(), "shared".to_string())
    );
    assert_eq!(
        owner_of("work-b"),
        ("harness-b".to_string(), "shared".to_string())
    );

    // Age both lanes past their ttl, then let one owner log. Only its own
    // lane refreshes; the other harness's lane stays stale.
    backdate_journal_events(&repo, chrono::Duration::minutes(2));
    repo.arc(&repo.root)
        .env("ARC_HARNESS", "harness-a")
        .env("ARC_SESSION", "shared")
        .args(["journal", "log", "other-topic", "still active"])
        .assert()
        .success();
    let text = stdout(repo.arc(&repo.root).args(["journal", "lane", "list"]));
    assert!(text.contains("work-a  harness-a shared  live"), "{text}");
    assert!(text.contains("work-b  harness-b shared  stale"), "{text}");
}

#[test]
fn journal_lane_renew_and_close_reject_a_matching_session_under_another_harness() {
    let repo = Repo::new();
    repo.arc(&repo.root)
        .env("ARC_HARNESS", "harness-a")
        .env("ARC_SESSION", "shared")
        .args(["journal", "lane", "open", "work-a", "--ttl", "1h"])
        .assert()
        .success();

    let renewal = repo
        .arc(&repo.root)
        .env("ARC_HARNESS", "harness-b")
        .env("ARC_SESSION", "shared")
        .args(["journal", "lane", "renew", "work-a"])
        .output()
        .unwrap();
    assert!(!renewal.status.success());
    let stderr = String::from_utf8_lossy(&renewal.stderr);
    assert!(stderr.contains("owned by harness-a shared"), "{stderr}");

    let closure = repo
        .arc(&repo.root)
        .env("ARC_HARNESS", "harness-b")
        .env("ARC_SESSION", "shared")
        .args(["journal", "lane", "close", "work-a"])
        .output()
        .unwrap();
    assert!(!closure.status.success());
    let stderr = String::from_utf8_lossy(&closure.stderr);
    assert!(stderr.contains("owner harness-a shared"), "{stderr}");

    // The refusals left the lane untouched, and its owner still commands it.
    repo.arc(&repo.root)
        .env("ARC_HARNESS", "harness-a")
        .env("ARC_SESSION", "shared")
        .args(["journal", "lane", "renew", "work-a", "--ttl", "45m"])
        .assert()
        .success();
    let value: serde_json::Value = serde_json::from_str(&stdout(
        repo.arc(&repo.root)
            .args(["journal", "lane", "list", "--json"]),
    ))
    .unwrap();
    assert_eq!(value["lanes"][0]["ttl_seconds"], 2700);
    repo.arc(&repo.root)
        .env("ARC_HARNESS", "harness-a")
        .env("ARC_SESSION", "shared")
        .args(["journal", "lane", "close", "work-a"])
        .assert()
        .success();
}

/// Staleness, not the session string, is what lets somebody else close a lane.
#[test]
fn journal_lane_takeover_of_a_stale_lane_crosses_harnesses() {
    let repo = Repo::new();
    repo.arc(&repo.root)
        .env("ARC_HARNESS", "harness-a")
        .env("ARC_SESSION", "shared")
        .args(["journal", "lane", "open", "takeover", "--ttl", "1m"])
        .assert()
        .success();
    backdate_journal_events(&repo, chrono::Duration::minutes(2));
    repo.arc(&repo.root)
        .env("ARC_HARNESS", "harness-b")
        .env("ARC_SESSION", "shared")
        .args([
            "journal",
            "lane",
            "close",
            "takeover",
            "--outcome",
            "expired",
        ])
        .assert()
        .success();
    let value: serde_json::Value = serde_json::from_str(&stdout(
        repo.arc(&repo.root)
            .args(["journal", "lane", "list", "--json"]),
    ))
    .unwrap();
    assert!(value["lanes"].as_array().unwrap().is_empty(), "{value}");
}

/// Matching a lane on a session string alone would let an undeclared harness
/// impersonate one, so lane writes require both halves of the owner.
#[test]
fn journal_lane_requires_harness_identity() {
    let repo = Repo::new();
    let dir = journal_dir(&repo);
    repo.arc(&repo.root)
        .env_remove("ARC_HARNESS")
        .args(["journal", "lane", "open", "work-a"])
        .assert()
        .failure();
    assert!(!dir.exists());
}

#[test]
fn journal_open_annotates_items_covered_by_live_lanes() {
    let repo = Repo::new();
    let dir = journal_dir(&repo);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("20260101T000000Z-covered-todo.md"), "# Covered\n").unwrap();
    fs::write(dir.join("20260101T000001Z-free-todo.md"), "# Free\n").unwrap();
    // A generous TTL keeps the lane comfortably live across the several CLI
    // round-trips these assertions make; the staleness path is exercised
    // separately so this test never races the liveness clock under load.
    repo.arc(&repo.root)
        .env("ARC_SESSION", "external-session")
        .args([
            "journal",
            "lane",
            "open",
            "external-lane",
            "--scope",
            "covered",
            "--ttl",
            "1h",
        ])
        .assert()
        .success();

    let text = stdout(repo.arc(&repo.root).args(["journal", "open"]));
    assert!(
        text.lines().any(|row| row.contains("-covered-todo.md (")
            && row.ends_with("  # Covered [lane: external-lane — test external, external]")),
        "{text}"
    );
    assert!(!text.contains("# Free [lane:"), "{text}");
    let value: serde_json::Value = serde_json::from_str(&stdout(
        repo.arc(&repo.root).args(["journal", "open", "--json"]),
    ))
    .unwrap();
    let covered = value["open"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["topic"] == "covered")
        .unwrap();
    assert_eq!(covered["lane"]["topic"], "external-lane");
    assert_eq!(covered["lane"]["owner_session"], "external-session");
    assert_eq!(covered["lane"]["this_session"], false);
}

/// `this session` means the same harness and the same session. A reader whose
/// session string happens to match under a different harness is external.
#[test]
fn journal_open_marks_this_session_only_for_the_owning_harness_and_session() {
    let repo = Repo::new();
    let dir = journal_dir(&repo);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("20260101T000000Z-covered-todo.md"), "# Covered\n").unwrap();
    repo.arc(&repo.root)
        .env("ARC_HARNESS", "harness-a")
        .env("ARC_SESSION", "shared")
        .args([
            "journal", "lane", "open", "held", "--scope", "covered", "--ttl", "1h",
        ])
        .assert()
        .success();

    let owner = stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "harness-a")
            .env("ARC_SESSION", "shared")
            .args(["journal", "open"]),
    );
    assert!(
        owner.contains("[lane: held \u{2014} this session]"),
        "{owner}"
    );

    let impostor = stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "harness-b")
            .env("ARC_SESSION", "shared")
            .args(["journal", "open"]),
    );
    assert!(
        impostor.contains("[lane: held \u{2014} harness-a shared, external]"),
        "{impostor}"
    );
}

#[test]
fn journal_open_drops_annotation_once_a_lane_goes_stale() {
    let repo = Repo::new();
    let dir = journal_dir(&repo);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("20260101T000000Z-covered-todo.md"), "# Covered\n").unwrap();
    repo.arc(&repo.root)
        .env("ARC_SESSION", "external-session")
        .args([
            "journal",
            "lane",
            "open",
            "external-lane",
            "--scope",
            "covered",
            "--ttl",
            "30m",
        ])
        .assert()
        .success();

    age_journal_events(&dir, 3_600);
    let stale = stdout(repo.arc(&repo.root).args(["journal", "open"]));
    assert!(!stale.contains("[lane:"), "{stale}");
}

#[test]
fn journal_catchup_shows_lanes_block() {
    let repo = Repo::new();
    repo.arc(&repo.root)
        .args(["journal", "lane", "open", "work-a"])
        .assert()
        .success();
    let text = stdout(repo.arc(&repo.root).args(["catchup", "--journal"]));
    assert!(text.starts_with("lanes:\n"), "{text}");
    assert!(text.find("lanes:").unwrap() < text.find("artifacts (newest first):").unwrap());
    let value: serde_json::Value = serde_json::from_str(&stdout(repo.arc(&repo.root).args([
        "catchup",
        "--journal",
        "--json",
    ])))
    .unwrap();
    assert_eq!(value["lanes"][0]["topic"], "work-a");
}

#[test]
fn journal_doctor_clean_archive_exits_zero() {
    let repo = Repo::new();
    let body = repo.home.join("body.md");
    fs::write(&body, "content\n").unwrap();
    for (topic, kind) in [("clean-note", "note"), ("shared-fact", "memory")] {
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                topic,
                "--kind",
                kind,
                "--body-file",
                body.to_str().unwrap(),
            ])
            .assert()
            .success();
    }
    repo.arc(&repo.root)
        .args(["journal", "lane", "open", "active-work"])
        .assert()
        .success();

    let text = stdout(repo.arc(&repo.root).args(["journal", "doctor"]));
    assert_eq!(text, "problems:\n  (none)\nadvice:\n  (none)\n");
    repo.arc(&repo.root)
        .args(["journal", "doctor"])
        .assert()
        .success();

    let value: serde_json::Value = serde_json::from_str(&stdout(
        repo.arc(&repo.root).args(["journal", "doctor", "--json"]),
    ))
    .unwrap();
    assert!(value["problems"].as_array().unwrap().is_empty());
    assert!(value["advice"].as_array().unwrap().is_empty());
}

#[test]
fn journal_doctor_reports_problems_and_exits_one() {
    let repo = Repo::new();
    let body = repo.home.join("body.md");
    fs::write(&body, "work\n").unwrap();
    let artifact = stdout(repo.arc(&repo.root).args([
        "journal",
        "note",
        "missing-work",
        "--kind",
        "todo",
        "--body-file",
        body.to_str().unwrap(),
    ]));
    let artifact = PathBuf::from(artifact.trim());
    let filename = artifact.file_name().unwrap().to_str().unwrap().to_string();
    repo.arc(&repo.root)
        .args(["journal", "consume", &filename])
        .assert()
        .success();
    fs::remove_file(artifact).unwrap();

    let dir = journal_dir(&repo);
    let journal = dir.join("events.jsonl");
    let mut contents = fs::read_to_string(&journal).unwrap();
    contents.push_str("not json\n");
    contents.push_str(
        r#"{"schema":"journal-events/1","ts":"2026-07-18T00:00:00Z","harness":"test","session":"session-a","topic":"unknown","event":"bogus"}"#,
    );
    contents.push('\n');
    fs::write(journal, contents).unwrap();
    fs::write(dir.join("bad.md"), "bad\n").unwrap();
    fs::write(dir.join("foo-topic-bogus.md"), "bad kind\n").unwrap();

    let assert = repo
        .arc(&repo.root)
        .args(["journal", "doctor"])
        .assert()
        .code(1);
    let text = String::from_utf8(assert.get_output().stdout.clone()).unwrap();
    for code in [
        "malformed-jsonl",
        "unknown-jsonl-event",
        "malformed-artifact-name",
        "unknown-artifact-kind",
        "dangling-artifact-reference",
    ] {
        assert!(text.contains(code), "missing {code}: {text}");
    }
}

#[test]
fn journal_doctor_advice_only_exits_zero() {
    let repo = Repo::new();
    let body = repo.home.join("body.md");
    fs::write(&body, "work\n").unwrap();
    let artifact = stdout(repo.arc(&repo.root).args([
        "journal",
        "note",
        "finished-work",
        "--kind",
        "todo",
        "--body-file",
        body.to_str().unwrap(),
    ]));
    let filename = PathBuf::from(artifact.trim())
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    repo.arc(&repo.root)
        .args(["journal", "consume", &filename])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["journal", "lane", "open", "idle-work", "--ttl", "30m"])
        .assert()
        .success();
    age_journal_events(&journal_dir(&repo), 3_600);

    let assert = repo
        .arc(&repo.root)
        .args(["journal", "doctor"])
        .assert()
        .success();
    let text = String::from_utf8(assert.get_output().stdout.clone()).unwrap();
    assert!(text.contains("archivable-artifacts"), "{text}");
    assert!(text.contains("stale-lane"), "{text}");
    assert!(text.contains("problems:\n  (none)"), "{text}");
}

#[test]
fn journal_log_free_text_is_never_promoted_to_typed_events() {
    let repo = Repo::new();
    repo.arc(&repo.root)
        .args([
            "journal",
            "log",
            "tidy",
            "archived old files by hand: details",
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "journal",
            "log",
            "tidy",
            "consumed nothing [done] just prose",
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "journal",
            "log",
            "tidy",
            "lane opened [30m] scope=foo: prose",
        ])
        .assert()
        .success();
    let dir = journal_dir(&repo);
    let events = journal_events(&dir);
    assert_eq!(events.len(), 3);
    for event in &events {
        assert_eq!(event["event"], "log", "{event}");
        assert!(event["message"].as_str().unwrap().len() > 10, "{event}");
    }
    let doctor = stdout(repo.arc(&repo.root).args(["journal", "doctor"]));
    assert!(!doctor.contains("dangling-artifact-reference"), "{doctor}");
}

#[test]
fn journal_doctor_ignores_non_artifact_file_references() {
    let repo = Repo::new();
    let dir = journal_dir(&repo);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("events.jsonl"),
        "{\"schema\":\"journal-events/1\",\"ts\":\"2026-01-01T00:00:00Z\",\"harness\":\"h\",\"session\":\"s\",\"topic\":\"tidy\",\"event\":\"archived\",\"file\":\"prose with spaces\"}\n",
    )
    .unwrap();
    repo.arc(&repo.root)
        .args(["journal", "doctor"])
        .assert()
        .success()
        .stdout(predicates::str::contains("problems:\n  (none)"));
}

/// The thread spellings are gone: no `arc thread` subcommand and no
/// nested `journal` alias for the log-only append.
#[test]
fn journal_thread_spellings_are_rejected() {
    let repo = Repo::new();
    repo.arc(&repo.root)
        .args(["thread", "dir"])
        .assert()
        .code(2)
        .stderr(predicates::str::contains("unrecognized subcommand"));
    repo.arc(&repo.root)
        .args(["journal", "journal", "compat", "old spelling"])
        .assert()
        .code(2)
        .stderr(predicates::str::contains("unrecognized subcommand"));
}

/// A stray legacy `journal.md` is inert: events ignores it and doctor
/// reports it as a malformed artifact name instead of reading it.
#[test]
fn journal_stray_legacy_file_is_inert() {
    let repo = Repo::new();
    let dir = journal_dir(&repo);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("journal.md"),
        "- 2026-01-01T00:00:00Z old legacy topic-a: old message\n",
    )
    .unwrap();
    repo.arc(&repo.root)
        .args(["journal", "log", "topic-a", "live message"])
        .assert()
        .success();
    let output = stdout(repo.arc(&repo.root).args(["journal", "events"]));
    assert!(!output.contains("old message"), "{output}");
    let doctor = repo
        .arc(&repo.root)
        .args(["journal", "doctor"])
        .assert()
        .failure();
    let text = String::from_utf8_lossy(&doctor.get_output().stdout).to_string();
    assert!(
        text.contains("malformed-artifact-name: journal.md"),
        "{text}"
    );
}

#[test]
fn begin_from_journal_todo_consumes_and_seeds_brief() {
    let repo = Repo::new();
    let out = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "widget",
                "--kind",
                "todo",
                "--body-file",
                "-",
            ])
            .write_stdin("do the widget\n"),
    );
    let file = PathBuf::from(out.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();

    repo.arc(&repo.root)
        .args(["begin", "widget", "--no-worktree", "--from-journal", &file])
        .assert()
        .success();

    // The change records where it came from.
    let show = json_stdout(repo.arc(&repo.root).args(["show", "widget", "--json"]));
    assert_eq!(show["journal_ref"], file);
    repo.arc(&repo.root)
        .args(["brief", "widget"])
        .assert()
        .success()
        .stdout(predicates::str::contains("Seeded from journal artifact"))
        .stdout(predicates::str::contains("do the widget"));

    // The source item is consumed as superseded and leaves the open queue.
    let events = journal_events(&journal_dir(&repo));
    assert!(
        events.iter().any(|event| event["event"] == "consumed"
            && event["outcome"] == "superseded"
            && event["file"] == file),
        "{events:?}"
    );
    let open = stdout(repo.arc(&repo.root).args(["journal", "open"]));
    assert!(!open.contains(&file), "consumed item still open:\n{open}");
}

#[test]
fn begin_from_journal_plan_opens_multiple_changes_with_ref() {
    let repo = Repo::new();
    let out = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "roadmap",
                "--kind",
                "plan",
                "--body-file",
                "-",
            ])
            .write_stdin("split this plan\n"),
    );
    let file = PathBuf::from(out.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();

    for slug in ["roadmap-one", "roadmap-two"] {
        begin_without_checkout(&repo, slug, &["--from-journal", &file]);
        let show = json_stdout(repo.arc(&repo.root).args(["show", slug, "--json"]));
        assert_eq!(show["journal_ref"], file);
    }
}

#[test]
fn begin_from_journal_plan_leaves_item_unconsumed() {
    let repo = Repo::new();
    let out = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "roadmap",
                "--kind",
                "plan",
                "--body-file",
                "-",
            ])
            .write_stdin("keep this plan open\n"),
    );
    let file = PathBuf::from(out.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();

    repo.arc(&repo.root)
        .args([
            "begin",
            "roadmap-member",
            "--no-worktree",
            "--from-journal",
            &file,
        ])
        .assert()
        .success();

    let events = journal_events(&journal_dir(&repo));
    assert!(
        !events
            .iter()
            .any(|event| event["event"] == "consumed" && event["file"] == file),
        "{events:?}"
    );
    let open = json_stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    assert!(
        open["open"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["file"] == file),
        "{open}"
    );
}

#[test]
fn begin_from_journal_rejects_explicitly_consumed_plan() {
    let repo = Repo::new();
    let out = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "roadmap",
                "--kind",
                "plan",
                "--body-file",
                "-",
            ])
            .write_stdin("finished plan\n"),
    );
    let file = PathBuf::from(out.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    repo.arc(&repo.root)
        .args(["journal", "consume", &file])
        .assert()
        .success();

    repo.arc(&repo.root)
        .args([
            "begin",
            "roadmap-member",
            "--no-worktree",
            "--from-journal",
            &file,
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("already consumed"));
    repo.arc(&repo.root)
        .args(["show", "roadmap-member"])
        .assert()
        .failure();
}

#[test]
fn begin_from_journal_rejects_a_missing_item() {
    let repo = Repo::new();
    repo.arc(&repo.root)
        .args([
            "begin",
            "widget",
            "--no-worktree",
            "--from-journal",
            "nope.md",
        ])
        .assert()
        .failure();
    // No change was created by the rejected begin.
    repo.arc(&repo.root)
        .args(["show", "widget"])
        .assert()
        .failure();
}

#[test]
fn auto_log_narrates_integrate_when_enabled() {
    let repo = Repo::new();
    let cfg = repo.home.join(".local/ai/arc");
    fs::create_dir_all(&cfg).unwrap();
    fs::write(
        cfg.join("config.toml"),
        "[change]\ncheckout='worktree'\n[journal]\nauto_log = true\n",
    )
    .unwrap();

    let (change_id, worktree, _head) = change_with_patchset(&repo, "feat-x");
    repo.arc(&worktree)
        .args(["review", "feat-x", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["land", "feat-x"])
        .assert()
        .success();

    let events = journal_events(&journal_dir(&repo));
    assert!(
        events.iter().any(|event| event["event"] == "log"
            && event["message"]
                .as_str()
                .is_some_and(|m| m.starts_with(&format!("integrated {change_id}")))),
        "{events:?}"
    );
}

#[test]
fn journal_open_annotates_a_matching_change() {
    let repo = Repo::new();
    stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "feat-x",
                "--kind",
                "todo",
                "--body-file",
                "-",
            ])
            .write_stdin("x\n"),
    );
    repo.arc(&repo.root)
        .args(["begin", "feat-x", "--no-worktree"])
        .assert()
        .success();

    let open = stdout(repo.arc(&repo.root).args(["journal", "open"]));
    assert!(open.contains("[change feat-x-"), "{open}");
}

#[test]
fn auto_log_write_failure_is_a_warning_not_a_command_failure() {
    use std::os::unix::fs::PermissionsExt;
    let repo = Repo::new();
    let cfg = repo.home.join(".local/ai/arc");
    fs::create_dir_all(&cfg).unwrap();
    fs::write(cfg.join("config.toml"), "[journal]\nauto_log = true\n").unwrap();

    // Pre-create the journal dir read-only so the advisory append fails.
    let jd = journal_dir(&repo);
    fs::create_dir_all(&jd).unwrap();
    fs::set_permissions(&jd, fs::Permissions::from_mode(0o500)).unwrap();

    let assert = repo
        .arc(&repo.root)
        .args(["begin", "feat-x", "--no-worktree"])
        .assert()
        .success();
    let stderr = String::from_utf8_lossy(&assert.get_output().stderr).into_owned();

    // Restore permissions so the tempdir can be cleaned up.
    fs::set_permissions(&jd, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(stderr.contains("auto-log failed"), "stderr was: {stderr}");
}

#[test]
fn journal_list_enumerates_all_kinds_newest_first() {
    let repo = Repo::new();
    let dir = journal_dir(&repo);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("20260101T000000Z-alpha-note.md"),
        "# Alpha heading\nold\n",
    )
    .unwrap();
    fs::write(
        dir.join("20260202T000000Z-beta-conclusion.md"),
        "# Beta heading\nmid\n",
    )
    .unwrap();
    fs::write(
        dir.join("20260303T000000Z-gamma-plan.md"),
        "# Gamma heading\nnew\n",
    )
    .unwrap();
    // Non-artifact files never list.
    fs::write(dir.join("README.md"), "not an artifact\n").unwrap();

    let text = stdout(repo.arc(&repo.root).args(["journal", "list"]));
    let gamma = text.find("gamma").unwrap();
    let beta = text.find("beta").unwrap();
    let alpha = text.find("alpha").unwrap();
    assert!(gamma < beta && beta < alpha, "newest first:\n{text}");
    assert!(text.contains("# Alpha heading"), "{text}");
    assert!(!text.contains("not an artifact"), "{text}");

    // Non-actionable kinds are listed too — the gap `open`/`memories` leave.
    let notes = stdout(
        repo.arc(&repo.root)
            .args(["journal", "list", "--kind", "note"]),
    );
    assert!(notes.contains("alpha"), "{notes}");
    assert!(!notes.contains("gamma"), "{notes}");
    let conclusions =
        stdout(
            repo.arc(&repo.root)
                .args(["journal", "list", "--kind", "conclusion"]),
        );
    assert!(conclusions.contains("beta"), "{conclusions}");

    // A kind with no matches lists nothing, successfully.
    let reviews = stdout(
        repo.arc(&repo.root)
            .args(["journal", "list", "--kind", "review"]),
    );
    assert!(reviews.contains("(none)"), "{reviews}");

    // JSON form parses and carries the full field set.
    let json = stdout(repo.arc(&repo.root).args(["journal", "list", "--json"]));
    let v: serde_json::Value = serde_json::from_str(json.trim()).unwrap();
    let artifacts = v["artifacts"].as_array().unwrap();
    assert_eq!(artifacts.len(), 3);
    assert_eq!(artifacts[0]["topic"], "gamma");
    assert_eq!(artifacts[0]["kind"], "plan");
    assert_eq!(artifacts[0]["timestamp"], "20260303T000000Z");
    assert_eq!(artifacts[0]["heading"], "# Gamma heading");
    assert_eq!(artifacts[0]["file"], "20260303T000000Z-gamma-plan.md");
    assert!(artifacts[0]["consumed"].is_null());
    assert_eq!(artifacts[2]["topic"], "alpha");
}

#[test]
fn journal_list_marks_consumed_without_hiding() {
    let repo = Repo::new();
    let dir = journal_dir(&repo);
    fs::create_dir_all(&dir).unwrap();
    let name = "20260101T000000Z-duty-todo.md";
    fs::write(dir.join(name), "# Duty\n").unwrap();
    repo.arc(&repo.root)
        .args(["journal", "consume", name, "--outcome", "discarded"])
        .assert()
        .success();

    let text = stdout(repo.arc(&repo.root).args(["journal", "list"]));
    assert!(text.contains("duty"), "{text}");
    assert!(text.contains("[consumed: discarded]"), "{text}");

    let json = stdout(repo.arc(&repo.root).args(["journal", "list", "--json"]));
    let v: serde_json::Value = serde_json::from_str(json.trim()).unwrap();
    let artifacts = v["artifacts"].as_array().unwrap();
    assert_eq!(artifacts.len(), 1);
    assert_eq!(artifacts[0]["consumed"], "discarded");

    // An empty journal lists nothing and still succeeds.
    let repo = Repo::new();
    let text = stdout(repo.arc(&repo.root).args(["journal", "list"]));
    assert!(text.contains("(none)"), "{text}");
}

#[test]
fn journal_list_fails_open_on_malformed_and_unknown_outcomes() {
    let repo = Repo::new();
    let dir = journal_dir(&repo);
    fs::create_dir_all(&dir).unwrap();
    let name = "20260101T000000Z-duty-todo.md";
    fs::write(dir.join(name), "# Duty\n").unwrap();
    // A malformed line and a consumed event with an unrecognized outcome:
    // both must be skipped, leaving the item unmarked.
    fs::write(
        dir.join("events.jsonl"),
        concat!(
            "not json at all\n",
            "{\"schema\":\"journal-events/1\",\"ts\":\"2026-01-01T00:00:01Z\",",
            "\"harness\":\"test\",\"session\":\"test\",\"topic\":\"duty\",",
            "\"event\":\"consumed\",\"file\":\"20260101T000000Z-duty-todo.md\",",
            "\"outcome\":\"maybe\"}\n",
        ),
    )
    .unwrap();

    let text = stdout(repo.arc(&repo.root).args(["journal", "list"]));
    assert!(text.contains("duty"), "{text}");
    assert!(!text.contains("[consumed:"), "{text}");
}

#[test]
fn journal_show_prints_body_and_resolves_cold_archive() {
    let repo = Repo::new();
    let body = repo.home.join("body.md");
    fs::write(&body, "# Show me\n\nexact body, verbatim\n").unwrap();
    let out = stdout(repo.arc(&repo.root).args([
        "journal",
        "note",
        "printable",
        "--kind",
        "note",
        "--body-file",
        body.to_str().unwrap(),
    ]));
    let file = PathBuf::from(out.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();

    let shown = stdout(repo.arc(&repo.root).args(["journal", "show", &file]));
    assert_eq!(shown, "# Show me\n\nexact body, verbatim\n");

    // After archiving, show falls back to the cold sibling.
    repo.arc(&repo.root)
        .args(["journal", "archive", &file])
        .assert()
        .success();
    let hot = journal_dir(&repo);
    assert!(!hot.join(&file).exists());
    let shown = stdout(repo.arc(&repo.root).args(["journal", "show", &file]));
    assert_eq!(shown, "# Show me\n\nexact body, verbatim\n");

    // Two stores claiming the same filename require reconciliation.
    fs::write(hot.join(&file), "# Hotter\n").unwrap();
    repo.arc(&repo.root)
        .args(["journal", "show", &file])
        .assert()
        .failure()
        .stderr(predicates::str::contains("conflicting hot and cold bodies"));
}

#[test]
fn journal_show_rejects_paths_and_unknown_names() {
    let repo = Repo::new();
    let dir = journal_dir(&repo);
    fs::create_dir_all(&dir).unwrap();

    for bad in ["../escape-note.md", "sub/dir-note.md"] {
        repo.arc(&repo.root)
            .args(["journal", "show", bad])
            .assert()
            .failure();
    }
    // Well-formed artifact name that does not exist: clean failure.
    repo.arc(&repo.root)
        .args(["journal", "show", "20260101T000000Z-ghost-note.md"])
        .assert()
        .failure();
    // Not an artifact name at all: clean failure, no panic.
    repo.arc(&repo.root)
        .args(["journal", "show", "events.jsonl"])
        .assert()
        .failure();
}

#[test]
fn journal_stamp_prints_house_format_matching_event_ts() {
    let repo = Repo::new();

    let before = stdout(repo.arc(&repo.root).args(["journal", "stamp"]));
    let before = before.trim();
    // House format: RFC 3339 seconds, Z suffix, no fractional part.
    assert!(before.ends_with('Z'), "{before}");
    assert!(!before.contains('.'), "{before}");
    let parsed = chrono::DateTime::parse_from_rfc3339(before).unwrap();
    // Within a small tolerance of the test's own clock.
    let skew = (chrono::Utc::now() - parsed.with_timezone(&chrono::Utc))
        .num_seconds()
        .abs();
    assert!(skew < 60, "stamp off by {skew}s: {before}");

    // An event written between two stamps carries a ts lexically between
    // them — the exact same spelling, so prose and log cross-grep.
    let body = repo.home.join("body.md");
    fs::write(&body, "x\n").unwrap();
    stdout(repo.arc(&repo.root).args([
        "journal",
        "note",
        "stamped",
        "--kind",
        "note",
        "--body-file",
        body.to_str().unwrap(),
    ]));
    let after = stdout(repo.arc(&repo.root).args(["journal", "stamp"]));
    let after = after.trim();
    assert!(before <= after, "{before} !<= {after}");

    let dir = journal_dir(&repo);
    let events = journal_events(&dir);
    let ts = events[0]["ts"].as_str().unwrap();
    assert!(before <= ts && ts <= after, "{before} <= {ts} <= {after}");
    assert!(!ts.contains('.'), "{ts}");
}

#[test]
fn discussion_kind_rides_the_open_queue_and_promotes() {
    let repo = Repo::new();
    let out = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "naming",
                "--kind",
                "discussion",
                "--body-file",
                "-",
            ])
            .write_stdin("# What do we call it?\n"),
    );
    let file = PathBuf::from(out.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();

    // Open queue: primary section, not later.
    let open = json_stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    let open_files: Vec<&str> = open["open"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["file"].as_str().unwrap())
        .collect();
    assert!(open_files.contains(&file.as_str()), "{open}");
    assert_eq!(open["later"].as_array().unwrap().len(), 0, "{open}");

    // Enumerated by list --kind discussion.
    let listed = stdout(
        repo.arc(&repo.root)
            .args(["journal", "list", "--kind", "discussion"]),
    );
    assert!(listed.contains("naming"), "{listed}");

    // Promote: begin --from-journal accepts an open discussion and
    // consumes it superseded; a second begin is refused as consumed.
    repo.arc(&repo.root)
        .args(["begin", "naming", "--no-worktree", "--from-journal", &file])
        .assert()
        .success();
    let show = json_stdout(repo.arc(&repo.root).args(["show", "naming", "--json"]));
    assert_eq!(show["journal_ref"], file);
    let events = journal_events(&journal_dir(&repo));
    assert!(
        events.iter().any(|event| event["event"] == "consumed"
            && event["outcome"] == "superseded"
            && event["file"] == file),
        "{events:?}"
    );
    repo.arc(&repo.root)
        .args([
            "begin",
            "naming-again",
            "--no-worktree",
            "--from-journal",
            &file,
        ])
        .assert()
        .failure();
}

#[test]
fn journal_note_scaffold_records_template_and_places_the_body() {
    let repo = Repo::new();

    // Scaffold alone records the built-in template.
    let out = stdout(repo.arc(&repo.root).args([
        "journal",
        "note",
        "debate",
        "--kind",
        "discussion",
        "--scaffold",
        "discussion",
    ]));
    let path = PathBuf::from(out.trim());
    let body = fs::read_to_string(&path).unwrap();
    assert!(
        body.ends_with("## The question\n\n## Positions\n"),
        "{body}"
    );
    assert!(!body.contains("{{body}}"), "{body}");
    assert!(body.contains("### Position pos-<ulid> (<who>"), "{body}");
    assert!(body.contains("<model[#effort]> via <harness>"), "{body}");
    for command in [
        "arc journal question <this-file> --placement opening|closing --option A --option B --body-file -",
        "arc journal position <this-file> --body-file - --question <id> --option <opt>",
        "arc journal answer <this-file> --question <id> --option <chosen> --body-file -",
        "arc begin <slug> --from-journal <file>",
        "never both",
    ] {
        assert!(body.contains(command), "scaffold missing {command:?}:\n{body}");
    }

    // With a body, the body is the question and the file ends on Positions.
    let src = repo.home.join("position.md");
    fs::write(&src, "my own opening take\n").unwrap();
    let out = stdout(repo.arc(&repo.root).args([
        "journal",
        "note",
        "debate-two",
        "--kind",
        "discussion",
        "--scaffold",
        "discussion",
        "--body-file",
        src.to_str().unwrap(),
    ]));
    let body = fs::read_to_string(out.trim()).unwrap();
    assert!(
        body.ends_with("## The question\n\nmy own opening take\n\n## Positions\n"),
        "{body}"
    );
}

#[test]
fn journal_note_scaffold_repo_override_wins_and_unknown_bails() {
    let repo = Repo::new();
    let templates = repo.root.join(".arc/templates");
    fs::create_dir_all(&templates).unwrap();
    fs::write(templates.join("discussion.md"), "HOUSE STYLE\n").unwrap();

    let out = stdout(repo.arc(&repo.root).args([
        "journal",
        "note",
        "house",
        "--kind",
        "discussion",
        "--scaffold",
        "discussion",
    ]));
    let body = fs::read_to_string(out.trim()).unwrap();
    // No `--title` and a template that opens on prose: the heading is the slug.
    assert_eq!(body, "# House\n\nHOUSE STYLE\n");

    // Unknown scaffold: fails cleanly and writes nothing.
    let before = stdout(repo.arc(&repo.root).args(["journal", "list", "--json"]));
    repo.arc(&repo.root)
        .args([
            "journal",
            "note",
            "nope",
            "--kind",
            "note",
            "--scaffold",
            "no-such-scaffold",
        ])
        .assert()
        .failure();
    let after = stdout(repo.arc(&repo.root).args(["journal", "list", "--json"]));
    assert_eq!(before, after);
}

#[test]
fn journal_note_requires_a_body_source() {
    let repo = Repo::new();
    // A kind with no default scaffold and no body has no content to record.
    repo.arc(&repo.root)
        .args(["journal", "note", "empty", "--kind", "note"])
        .assert()
        .failure();
    let listed = stdout(repo.arc(&repo.root).args(["journal", "list"]));
    assert!(listed.contains("(none)"), "{listed}");
}

/// A discussion states its own conventions without the author having to know
/// the scaffold exists; every other kind is unaffected, and --no-scaffold opts
/// out.
#[test]
fn journal_note_discussion_carries_its_conventions_by_default() {
    let repo = Repo::new();
    let src = repo.home.join("body.md");
    fs::write(&src, "my own opening take\n").unwrap();

    let out = stdout(repo.arc(&repo.root).args([
        "journal",
        "note",
        "defaulted",
        "--kind",
        "discussion",
        "--body-file",
        src.to_str().unwrap(),
    ]));
    let body = fs::read_to_string(out.trim()).unwrap();
    assert!(body.contains("Position: for | against | amend"), "{body}");
    let take_at = body.find("my own opening take").unwrap();
    assert!(body.find("## The question").unwrap() < take_at, "{body}");
    assert!(take_at < body.find("## Positions").unwrap(), "{body}");

    // --no-scaffold drops the convention block; the body stands alone under
    // the heading its slug supplies.
    let out = stdout(repo.arc(&repo.root).args([
        "journal",
        "note",
        "bare",
        "--kind",
        "discussion",
        "--no-scaffold",
        "--body-file",
        src.to_str().unwrap(),
    ]));
    assert_eq!(
        fs::read_to_string(out.trim()).unwrap(),
        "# Bare\n\nmy own opening take\n"
    );

    // Kinds with no convention block of their own are untouched.
    let out = stdout(repo.arc(&repo.root).args([
        "journal",
        "note",
        "plain",
        "--kind",
        "note",
        "--body-file",
        src.to_str().unwrap(),
    ]));
    assert_eq!(
        fs::read_to_string(out.trim()).unwrap(),
        "# Plain\n\nmy own opening take\n"
    );

    // A discussion with neither body nor opt-out records the template alone.
    let out =
        stdout(
            repo.arc(&repo.root)
                .args(["journal", "note", "template", "--kind", "discussion"]),
        );
    assert!(fs::read_to_string(out.trim())
        .unwrap()
        .contains("## Positions"));
}

/// The opening body is the question, not a position: it sits above
/// `## Positions`, every appended position follows that heading, and the tally
/// counts the appended positions alone.
#[test]
fn a_discussion_body_sits_above_the_positions_it_draws() {
    let repo = Repo::new();
    let src = repo.home.join("question.md");
    fs::write(&src, "Should the cache be shared?\n").unwrap();
    let path = stdout(repo.arc(&repo.root).args([
        "journal",
        "note",
        "shared-cache",
        "--kind",
        "discussion",
        "--body-file",
        src.to_str().unwrap(),
    ]));
    let path = PathBuf::from(path.trim());
    let name = path.file_name().unwrap().to_string_lossy().to_string();
    for stance in ["for", "against"] {
        repo.arc(&repo.root)
            .args([
                "journal",
                "position",
                &name,
                "--stance",
                stance,
                "--body-file",
                "-",
            ])
            .write_stdin(format!("argued {stance}\n"))
            .assert()
            .success();
    }

    let body = fs::read_to_string(&path).unwrap();
    let (opening, positions) = body.split_once("\n## Positions\n").unwrap();
    assert!(
        opening.ends_with("## The question\n\nShould the cache be shared?\n"),
        "{body}"
    );
    assert!(!positions.contains("Should the cache be shared?"), "{body}");
    assert_eq!(
        positions.matches("\n### Position pos-").count(),
        2,
        "{body}"
    );
    assert!(positions.contains("Position: for\nargued for"), "{body}");
    assert!(
        positions.contains("Position: against\nargued against"),
        "{body}"
    );

    let json = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "discussion", &name, "--json"]),
    );
    assert_eq!(json["stances"]["for"], 1, "{json}");
    assert_eq!(json["stances"]["against"], 1, "{json}");
    assert_eq!(json["stances"]["unstated"], 0, "{json}");
}

/// An undercounting tally is shaped like a settled one, so a position block
/// stating no stance has to announce itself.
#[test]
fn journal_discussion_flags_positions_that_state_no_stance() {
    let repo = Repo::new();
    let src = repo.home.join("open.md");
    fs::write(&src, "the question\n").unwrap();
    let file = stdout(repo.arc(&repo.root).args([
        "journal",
        "note",
        "tally",
        "--kind",
        "discussion",
        "--no-scaffold",
        "--body-file",
        src.to_str().unwrap(),
    ]));
    let name = PathBuf::from(file.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();

    let stated = repo.home.join("stated.md");
    fs::write(&stated, "Position: for\n\nbecause it is right\n").unwrap();
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &name,
            "--body-file",
            stated.to_str().unwrap(),
        ])
        .assert()
        .success();

    let silent = repo.home.join("silent.md");
    fs::write(&silent, "I have opinions but state no stance\n").unwrap();
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &name,
            "--body-file",
            silent.to_str().unwrap(),
        ])
        .assert()
        .success();

    let text = stdout(repo.arc(&repo.root).args(["journal", "discussion", &name]));
    assert!(text.contains("positions: 2 — for 1"), "{text}");
    assert!(text.contains("unstated: 1 position block"), "{text}");

    let json: serde_json::Value = serde_json::from_str(&stdout(repo.arc(&repo.root).args([
        "journal",
        "discussion",
        &name,
        "--json",
    ])))
    .unwrap();
    assert_eq!(json["stances"]["unstated"], 1);
    assert_eq!(json["stances"]["for"], 1);
}

/// The document that teaches the stance line quotes it, and a rule below a
/// section break belongs to that section. Neither is a vote.
#[test]
fn journal_discussion_tally_ignores_quoted_and_out_of_block_stances() {
    let repo = Repo::new();
    let src = repo.home.join("open.md");
    fs::write(
        &src,
        "how to argue\n\n```markdown\n### Position\n\nPosition: for\n```\n",
    )
    .unwrap();
    let file = stdout(repo.arc(&repo.root).args([
        "journal",
        "note",
        "quoted",
        "--kind",
        "discussion",
        "--no-scaffold",
        "--body-file",
        src.to_str().unwrap(),
    ]));
    let name = PathBuf::from(file.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();

    let json: serde_json::Value = serde_json::from_str(&stdout(repo.arc(&repo.root).args([
        "journal",
        "discussion",
        &name,
        "--json",
    ])))
    .unwrap();
    assert_eq!(json["positions"], 0, "{json}");
    assert_eq!(json["stances"]["for"], 0, "{json}");
    assert_eq!(json["stances"]["unstated"], 0, "{json}");

    // A stance under a section break belongs to the section, not to the
    // position block above it.
    let after = repo.home.join("after.md");
    fs::write(&after, "no stance in this block\n\n---\n\nPosition: for\n").unwrap();
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &name,
            "--body-file",
            after.to_str().unwrap(),
        ])
        .assert()
        .success();
    let json: serde_json::Value = serde_json::from_str(&stdout(repo.arc(&repo.root).args([
        "journal",
        "discussion",
        &name,
        "--json",
    ])))
    .unwrap();
    assert_eq!(json["positions"], 1, "{json}");
    assert_eq!(json["stances"]["for"], 0, "{json}");
    assert_eq!(json["stances"]["unstated"], 1, "{json}");
}

/// The stance is the block's first line, which is what every surface
/// documents. A block that opens by arguing has not voted, whatever it says
/// further down.
#[test]
fn journal_discussion_reads_the_stance_from_the_first_line() {
    let repo = Repo::new();
    let src = repo.home.join("open.md");
    fs::write(&src, "the question\n").unwrap();
    let file = stdout(repo.arc(&repo.root).args([
        "journal",
        "note",
        "firstline",
        "--kind",
        "discussion",
        "--no-scaffold",
        "--body-file",
        src.to_str().unwrap(),
    ]));
    let name = PathBuf::from(file.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();

    let buried = repo.home.join("buried.md");
    fs::write(&buried, "I argue at length first.\nPosition: for\n").unwrap();
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &name,
            "--body-file",
            buried.to_str().unwrap(),
        ])
        .assert()
        .success();

    let json: serde_json::Value = serde_json::from_str(&stdout(repo.arc(&repo.root).args([
        "journal",
        "discussion",
        &name,
        "--json",
    ])))
    .unwrap();
    assert_eq!(json["stances"]["for"], 0, "{json}");
    assert_eq!(json["stances"]["unstated"], 1, "{json}");
}

/// A fence closes on its own marker, so a different marker inside it is
/// content; and Markdown allows a thematic break to be spaced.
#[test]
fn journal_discussion_handles_mixed_fences_and_spaced_rules() {
    let repo = Repo::new();
    let src = repo.home.join("open.md");
    fs::write(
        &src,
        "### Position pos-a\n\n```markdown\n~~~\nPosition: for\n```\n\n   ### Position pos-b\n\nno stance here\n\n* * *\n\nPosition: against\n",
    )
    .unwrap();
    let file = stdout(repo.arc(&repo.root).args([
        "journal",
        "note",
        "fences",
        "--kind",
        "discussion",
        "--no-scaffold",
        "--body-file",
        src.to_str().unwrap(),
    ]));
    let name = PathBuf::from(file.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();

    let json: serde_json::Value = serde_json::from_str(&stdout(repo.arc(&repo.root).args([
        "journal",
        "discussion",
        &name,
        "--json",
    ])))
    .unwrap();
    assert_eq!(json["positions"], 2, "{json}");
    assert_eq!(json["stances"]["for"], 0, "{json}");
    assert_eq!(json["stances"]["against"], 0, "{json}");
    assert_eq!(json["stances"]["unstated"], 2, "{json}");
}

/// A block that opens with a quotation has not opened with a stance, and a
/// fence closes only on a run at least as long as the one that opened it.
#[test]
fn journal_discussion_does_not_read_a_stance_out_of_a_quotation() {
    let repo = Repo::new();
    let src = repo.home.join("open.md");
    fs::write(
        &src,
        "### Position pos-a\n\n```text\nquoted\n```\nPosition: for\n\n   ````markdown\n```\n### Position fake\n\nPosition: against\n````\n",
    )
    .unwrap();
    let file = stdout(repo.arc(&repo.root).args([
        "journal",
        "note",
        "quotation",
        "--kind",
        "discussion",
        "--no-scaffold",
        "--body-file",
        src.to_str().unwrap(),
    ]));
    let name = PathBuf::from(file.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();

    let json: serde_json::Value = serde_json::from_str(&stdout(repo.arc(&repo.root).args([
        "journal",
        "discussion",
        &name,
        "--json",
    ])))
    .unwrap();
    // One real block, which opened with a quotation; the heading inside the
    // longer fence is not a position at all.
    assert_eq!(json["positions"], 1, "{json}");
    assert_eq!(json["stances"]["for"], 0, "{json}");
    assert_eq!(json["stances"]["for"], 0, "{json}");
    assert_eq!(json["stances"]["against"], 0, "{json}");
    assert_eq!(json["stances"]["unstated"], 1, "{json}");
}

/// A repo-local template may be empty, and the default scaffold must not turn
/// that into a silently recorded empty artifact.
#[test]
fn journal_note_refuses_an_empty_body_and_empty_scaffold() {
    let repo = Repo::new();
    let templates = repo.root.join(".arc/templates");
    fs::create_dir_all(&templates).unwrap();
    fs::write(templates.join("discussion.md"), "").unwrap();

    repo.arc(&repo.root)
        .args(["journal", "note", "hollow", "--kind", "discussion"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("nothing to record"));
    let listed = stdout(repo.arc(&repo.root).args(["journal", "list"]));
    assert!(listed.contains("(none)"), "{listed}");

    // A title is content, so it is enough on its own.
    let out = stdout(repo.arc(&repo.root).args([
        "journal",
        "note",
        "titled",
        "--kind",
        "note",
        "--title",
        "Just a title",
    ]));
    assert_eq!(
        fs::read_to_string(out.trim()).unwrap().trim(),
        "# Just a title"
    );
}

#[test]
fn decision_records_without_joining_journal_open() {
    let repo = Repo::new();
    let out = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "chosen-name",
                "--kind",
                "decision",
                "--body-file",
                "-",
            ])
            .write_stdin("# Use arc\n"),
    );
    let file = PathBuf::from(out.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();

    let open = json_stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    assert!(
        !open["open"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["file"] == file),
        "{open}"
    );
}

#[test]
fn begin_from_journal_refuses_decision() {
    let repo = Repo::new();
    let out = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "chosen-name",
                "--kind",
                "decision",
                "--body-file",
                "-",
            ])
            .write_stdin("# Use arc\n"),
    );
    let file = PathBuf::from(out.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();

    repo.arc(&repo.root)
        .args([
            "begin",
            "chosen-name",
            "--no-worktree",
            "--from-journal",
            &file,
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("not an actionable item"));
}

#[test]
fn concurrent_begin_from_journal_promotes_an_artifact_once() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "promotion-race", "# Promote once?\n");
    let mut children = Vec::new();
    for index in 0..12 {
        let slug = format!("promotion-race-{index}");
        children.push(spawn_arc(
            &repo,
            &repo.root,
            &["begin", &slug, "--no-worktree", "--from-journal", &file],
        ));
    }
    let successes = children
        .into_iter()
        .map(|child| child.wait_with_output().unwrap().status.success())
        .filter(|success| *success)
        .count();
    assert_eq!(successes, 1);

    let consumed = journal_events(&journal_dir(&repo))
        .into_iter()
        .filter(|event| event["event"] == "consumed" && event["file"] == file)
        .count();
    assert_eq!(consumed, 1);
}

#[test]
fn consume_done_links_decision_in_discussion_resolution() {
    let repo = Repo::new();
    let decision = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "colors",
                "--kind",
                "decision",
                "--body-file",
                "-",
            ])
            .write_stdin("# Blue\n"),
    );
    let decision = PathBuf::from(decision.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    let discussion = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "colors",
                "--kind",
                "discussion",
                "--body-file",
                "-",
            ])
            .write_stdin("# Which color?\n"),
    );
    let discussion = PathBuf::from(discussion.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();

    repo.arc(&repo.root)
        .args([
            "journal",
            "consume",
            &discussion,
            "--outcome",
            "done",
            "--decision",
            &decision,
        ])
        .assert()
        .success();
    let summary =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &discussion, "--json"]),
        );
    assert_eq!(summary["resolution"]["decision"], decision);
}

#[test]
fn invalid_decision_targets_leave_discussion_open() {
    let repo = Repo::new();
    let non_decision = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "background",
                "--kind",
                "note",
                "--body-file",
                "-",
            ])
            .write_stdin("# Context\n"),
    );
    let non_decision = PathBuf::from(non_decision.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    let discussion = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "colors",
                "--kind",
                "discussion",
                "--body-file",
                "-",
            ])
            .write_stdin("# Which color?\n"),
    );
    let discussion = PathBuf::from(discussion.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();

    for target in [
        "20260101T000000Z-missing-decision.md",
        non_decision.as_str(),
        "nested/20260101T000000Z-colors-decision.md",
    ] {
        repo.arc(&repo.root)
            .args([
                "journal",
                "consume",
                &discussion,
                "--outcome",
                "done",
                "--decision",
                target,
            ])
            .assert()
            .failure();
        let summary = json_stdout(repo.arc(&repo.root).args([
            "journal",
            "discussion",
            &discussion,
            "--json",
        ]));
        assert!(summary.get("resolution").is_none(), "{summary}");
    }
}

#[test]
fn decision_can_resolve_discussion_with_different_topic() {
    let repo = Repo::new();
    let decision = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "shared-policy",
                "--kind",
                "decision",
                "--body-file",
                "-",
            ])
            .write_stdin("# Use blue everywhere\n"),
    );
    let decision = PathBuf::from(decision.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    let discussion = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "button-color",
                "--kind",
                "discussion",
                "--body-file",
                "-",
            ])
            .write_stdin("# Which button color?\n"),
    );
    let discussion = PathBuf::from(discussion.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();

    repo.arc(&repo.root)
        .args([
            "journal",
            "consume",
            &discussion,
            "--outcome",
            "done",
            "--decision",
            &decision,
        ])
        .assert()
        .success();
}

#[test]
fn consume_cites_another_projects_conclusion() {
    let repo = Repo::new();
    let project_b = repo.home.join("project-b");
    fs::create_dir_all(&project_b).unwrap();
    git(&project_b, &["init", "-b", "master"]);
    git(&project_b, &["config", "user.name", "Tester"]);
    git(
        &project_b,
        &["config", "user.email", "tester@example.invalid"],
    );
    git(&project_b, &["config", "commit.gpgsign", "false"]);
    fs::write(project_b.join("README.md"), "project b\n").unwrap();
    git(&project_b, &["add", "."]);
    git(&project_b, &["commit", "-m", "init"]);

    let project_label = project_b.file_name().unwrap().to_string_lossy().to_string();
    let conclusion = stdout(
        repo.arc(&project_b)
            .args([
                "journal",
                "note",
                "finished-work",
                "--kind",
                "conclusion",
                "--body-file",
                "-",
            ])
            .write_stdin("# Finished\n"),
    );
    let conclusion = PathBuf::from(conclusion.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    let project_slug = PathBuf::from(stdout(repo.arc(&project_b).args(["journal", "dir"])).trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    let handoff = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "cross-work",
                "--kind",
                "handoff",
                "--body-file",
                "-",
            ])
            .write_stdin("# Continue\n"),
    );
    let handoff = PathBuf::from(handoff.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    let reference = format!("{project_label}::{conclusion}");

    repo.arc(&repo.root)
        .args([
            "journal",
            "consume",
            &handoff,
            "--outcome",
            "done",
            "--decision",
            &reference,
        ])
        .assert()
        .success()
        .stdout(predicates::str::contains(format!(
            "resolved by: {project_label}::{conclusion}   (conclusion)"
        )));

    let event = journal_events(&journal_dir(&repo))
        .into_iter()
        .find(|event| event["event"] == "consumed" && event["file"] == handoff)
        .unwrap();
    assert_eq!(event["decision"], conclusion);
    assert_eq!(event["decision_project"], project_slug);
    assert_eq!(event["decision_kind"], "conclusion");
    let digest = event["decision_digest"].as_str().unwrap();
    assert!(digest.starts_with("sha256:"), "{event}");

    let unknown = format!("unknown-project::{conclusion}");
    repo.arc(&repo.root)
        .args([
            "journal",
            "consume",
            &handoff,
            "--outcome",
            "done",
            "--decision",
            &unknown,
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("unknown-project"));

    let discussion = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "still-question",
                "--kind",
                "discussion",
                "--body-file",
                "-",
            ])
            .write_stdin("# Which way?\n"),
    );
    let discussion = PathBuf::from(discussion.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    repo.arc(&repo.root)
        .args([
            "journal",
            "consume",
            &discussion,
            "--outcome",
            "done",
            "--decision",
            &reference,
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("not a decision"));
}

#[test]
fn discussion_consumed_without_decision_still_reads() {
    let repo = Repo::new();
    let discussion = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "colors",
                "--kind",
                "discussion",
                "--body-file",
                "-",
            ])
            .write_stdin("# Which color?\n"),
    );
    let discussion = PathBuf::from(discussion.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();

    repo.arc(&repo.root)
        .args(["journal", "consume", &discussion, "--outcome", "done"])
        .assert()
        .success();
    let summary =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &discussion, "--json"]),
        );
    assert_eq!(summary["resolution"]["outcome"], "done");
    assert!(summary["resolution"].get("decision").is_none(), "{summary}");
}

#[test]
fn discussion_consume_done_records_decision_with_note() {
    let repo = Repo::new();
    let out = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "naming",
                "--kind",
                "discussion",
                "--scaffold",
                "discussion",
            ])
            .write_stdin("unused"),
    );
    let file = PathBuf::from(out.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();

    // Decided, no code: consume done with a pointer to the conclusion.
    repo.arc(&repo.root)
        .args([
            "journal",
            "consume",
            &file,
            "--outcome",
            "done",
            "--note",
            "settled: change over slice",
        ])
        .assert()
        .success();
    let open = json_stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    assert_eq!(open["open"].as_array().unwrap().len(), 0, "{open}");
    let events = journal_events(&journal_dir(&repo));
    let consumed = events
        .iter()
        .find(|event| event["event"] == "consumed" && event["file"] == file)
        .unwrap();
    assert_eq!(consumed["outcome"], "done");
    assert_eq!(consumed["note"], "settled: change over slice");
    // The decision stays visible in list with its outcome marker.
    let listed = stdout(repo.arc(&repo.root).args(["journal", "list"]));
    assert!(listed.contains("[consumed: done]"), "{listed}");
}

#[test]
fn journal_events_stamp_model_only_when_set() {
    let repo = Repo::new();
    let body = repo.home.join("body.md");
    fs::write(&body, "stamped\n").unwrap();

    // Via the flag.
    stdout(repo.arc(&repo.root).args([
        "journal",
        "note",
        "stamped",
        "--kind",
        "note",
        "--body-file",
        body.to_str().unwrap(),
        "--model",
        "kimi-k3#high",
    ]));
    // Via the env var.
    stdout(
        repo.arc(&repo.root)
            .args(["journal", "log", "stamped", "env path"])
            .env("ARC_MODEL", "gpt-5.6-sol#low"),
    );
    // Unset and empty both omit the field.
    stdout(
        repo.arc(&repo.root)
            .args(["journal", "log", "stamped", "unset path"]),
    );
    stdout(
        repo.arc(&repo.root)
            .args(["journal", "log", "stamped", "empty path", "--model", ""]),
    );

    let dir = journal_dir(&repo);
    let events = journal_events(&dir);
    assert_eq!(events.len(), 4);
    assert_eq!(events[0]["model"], "kimi-k3#high");
    assert_eq!(events[1]["model"], "gpt-5.6-sol#low");
    assert!(events[2].get("model").is_none());
    assert!(events[3].get("model").is_none());
    // Harness/session keep their existing behavior alongside.
    assert_eq!(events[0]["harness"], "test");
    assert_eq!(events[0]["session"], "session-a");
}

#[test]
fn journal_position_writes_position_block_and_typed_event() {
    let repo = Repo::new();
    // Seed a discussion to argue in.
    let seed = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "debate",
                "--kind",
                "discussion",
                "--body-file",
                "-",
            ])
            .write_stdin("# Debate\n\n## Positions\n"),
    );
    let file = PathBuf::from(seed.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();

    // First position: model known, answering another position via --ref.
    let p1 = repo.home.join("p1.md");
    fs::write(&p1, "Position: for\nBecause reasons.\n").unwrap();
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &file,
            "--ref",
            "2026-01-01T00:00:00Z",
            "--body-file",
            p1.to_str().unwrap(),
        ])
        .env("ARC_HARNESS", "opencode")
        .env("ARC_MODEL", "kimi-k3#high")
        .assert()
        .success();

    // Second position: no model, no ref.
    repo.arc(&repo.root)
        .args(["journal", "position", &file, "--body-file", "-"])
        .env("ARC_HARNESS", "codex")
        .write_stdin("Position: against\nCounter.\n")
        .assert()
        .success();

    let dir = journal_dir(&repo);
    let body = fs::read_to_string(dir.join(&file)).unwrap();
    // Headings are tool-computed: every position gets a stable ULID-backed
    // reply target, plus model via harness when the model is known.
    assert!(
        body.contains("### Position pos-")
            && body.contains("(kimi-k3#high via opencode, 20")
            && body.contains("Because reasons."),
        "{body}"
    );
    // Without a model on a store-backed harness, keep the declared actor,
    // harness/session, and bounded unavailable cause visible in the heading.
    assert!(
        body.contains("(tester via codex/session-a [model unavailable: no-recording:"),
        "{body}"
    );

    // The typed events are the machine-readable half; ref and model are
    // recorded only when present.
    let events = journal_events(&dir);
    let positions: Vec<&serde_json::Value> =
        events.iter().filter(|e| e["event"] == "position").collect();
    assert_eq!(positions.len(), 2);
    assert_eq!(positions[0]["topic"], "debate");
    assert_eq!(positions[0]["file"], file);
    assert_eq!(positions[0]["model"], "kimi-k3#high");
    assert_eq!(positions[0]["ref"], "2026-01-01T00:00:00Z");
    let first_id = positions[0]["position_id"].as_str().unwrap();
    let second_id = positions[1]["position_id"].as_str().unwrap();
    assert!(first_id.starts_with("pos-") && first_id.len() == 30);
    assert!(second_id.starts_with("pos-") && second_id.len() == 30);
    assert_ne!(first_id, second_id);
    assert!(body.contains(first_id) && body.contains(second_id));
    assert!(positions[1].get("model").is_none());
    assert!(positions[1].get("ref").is_none());

    // A position event is a known event: doctor must not flag it.
    repo.arc(&repo.root)
        .args(["journal", "doctor"])
        .assert()
        .success()
        .stdout(predicates::str::contains("unknown-jsonl-event").not());
}

#[test]
fn journal_position_stance_flag_writes_tallies_and_records_the_stance() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "flagged", "# Debate\n");

    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &file,
            "--stance",
            "for",
            "--body-file",
            "-",
        ])
        .write_stdin("The option is simpler.\n")
        .assert()
        .success();

    let dir = journal_dir(&repo);
    let body = fs::read_to_string(dir.join(&file)).unwrap();
    let position = &body[body.rfind("### Position pos-").unwrap()..];
    assert!(
        position.contains("\n\nPosition: for\nThe option is simpler.\n"),
        "{body}"
    );

    let summary =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &file, "--json"]),
        );
    assert_eq!(summary["stances"]["for"], 1, "{summary}");
    assert_eq!(summary["stances"]["unstated"], 0, "{summary}");

    let event = journal_events(&dir)
        .into_iter()
        .find(|event| event["event"] == "position")
        .unwrap();
    assert_eq!(event["stance"], "for");
}

#[test]
fn journal_position_without_stance_preserves_a_handwritten_stance() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "handwritten", "# Debate\n");
    let body_file = repo.home.join("position.md");
    fs::write(&body_file, "Position: against\n\nHandwritten stance.\n").unwrap();

    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &file,
            "--body-file",
            body_file.to_str().unwrap(),
        ])
        .assert()
        .success();

    let dir = journal_dir(&repo);
    let body = fs::read_to_string(dir.join(&file)).unwrap();
    let position = &body[body.rfind("### Position pos-").unwrap()..];
    assert!(
        position.contains("\n\nPosition: against\n\nHandwritten stance.\n"),
        "{body}"
    );
    assert_eq!(position.matches("Position: against").count(), 1, "{body}");

    let summary =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &file, "--json"]),
        );
    assert_eq!(summary["stances"]["against"], 1, "{summary}");
    assert_eq!(summary["stances"]["unstated"], 0, "{summary}");
    let event = journal_events(&dir)
        .into_iter()
        .find(|event| event["event"] == "position")
        .unwrap();
    assert!(event.get("stance").is_none(), "{event}");
}

#[test]
fn journal_position_without_stance_keeps_an_unstated_block() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "unstated", "# Debate\n");

    repo.arc(&repo.root)
        .args(["journal", "position", &file, "--body-file", "-"])
        .write_stdin("No stance was supplied.\n")
        .assert()
        .success();

    let summary =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &file, "--json"]),
        );
    assert_eq!(summary["stances"]["for"], 0, "{summary}");
    assert_eq!(summary["stances"]["against"], 0, "{summary}");
    assert_eq!(summary["stances"]["unstated"], 1, "{summary}");
}

#[test]
fn journal_position_stance_refuses_a_duplicate_body_stance_before_writing() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "conflict", "# Debate\n");
    let dir = journal_dir(&repo);
    let artifact = fs::read_to_string(dir.join(&file)).unwrap();
    let events = fs::read(dir.join("events.jsonl")).unwrap();

    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &file,
            "--stance",
            "for",
            "--body-file",
            "-",
        ])
        .write_stdin("Position: against\n\nA conflicting argument.\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains("for").and(predicates::str::contains("against")));

    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &file,
            "--stance",
            "against",
            "--body-file",
            "-",
        ])
        .write_stdin("Position: against\n\nA duplicate argument.\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains("duplicate stance line"));

    assert_eq!(fs::read_to_string(dir.join(&file)).unwrap(), artifact);
    assert_eq!(fs::read(dir.join("events.jsonl")).unwrap(), events);
}

#[test]
fn journal_events_accept_a_position_without_the_optional_stance_field() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "legacy-event", "# Debate\n");
    let dir = journal_dir(&repo);
    let event = serde_json::json!({
        "schema": "journal-events/1",
        "ts": "2026-01-01T00:00:00Z",
        "harness": "test",
        "session": "session-a",
        "topic": "legacy-event",
        "event": "position",
        "file": file,
        "position_id": "pos-legacy"
    });
    fs::write(dir.join("events.jsonl"), format!("{event}\n")).unwrap();

    let events: Vec<serde_json::Value> = stdout(repo.arc(&repo.root).args(["journal", "events"]))
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["event"], "position");
    assert!(events[0].get("stance").is_none(), "{}", events[0]);
}

/// A question posed as waiting on a person is settled by a person, and the
/// record has to be able to say so. Attribution derived from model and harness
/// alone rendered a person's answer as `unknown` and dropped the actor from the
/// event, leaving an answer nobody is recorded as having given.
#[test]
fn a_declared_actor_authors_a_position_and_an_answer() {
    let repo = Repo::new();
    let seed = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "debate",
                "--kind",
                "discussion",
                "--body-file",
                "-",
            ])
            .write_stdin("# Debate\n\n## Positions\n"),
    );
    let file = PathBuf::from(seed.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();

    // A person acting directly: an actor, and no model to speak for them.
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &file,
            "--actor",
            "A Person",
            "--body-file",
            "-",
        ])
        .env_remove("ARC_MODEL")
        .env_remove("ARC_HARNESS")
        .write_stdin("Position: for\nBecause a person says so.\n")
        .assert()
        .success();

    let dir = journal_dir(&repo);
    let body = fs::read_to_string(dir.join(&file)).unwrap();
    assert!(body.contains("(A Person, 20"), "{body}");
    assert!(!body.contains("(unknown,"), "{body}");

    // A model acting under a named operator still leads with the model, which
    // is the attribution the record exists to carry — but the operator is no
    // longer lost.
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &file,
            "--actor",
            "A Person",
            "--body-file",
            "-",
        ])
        .env("ARC_HARNESS", "codex")
        .env("ARC_MODEL", "kimi-k3#high")
        .write_stdin("Position: against\nBecause a model says so.\n")
        .assert()
        .success();

    let body = fs::read_to_string(dir.join(&file)).unwrap();
    assert!(body.contains("(kimi-k3#high via codex, 20"), "{body}");

    let events = journal_events(&dir);
    let positions: Vec<&serde_json::Value> =
        events.iter().filter(|e| e["event"] == "position").collect();
    assert_eq!(positions[0]["actor"], "A Person");
    assert!(positions[0].get("model").is_none());
    assert_eq!(positions[1]["actor"], "A Person");
    assert_eq!(positions[1]["model"], "kimi-k3#high");

    // And the answer, which is the step a question waiting on a person exists
    // to reach.
    repo.arc(&repo.root)
        .args([
            "journal",
            "question",
            &file,
            "--placement",
            "closing",
            "--option",
            "yes",
            "--option",
            "no",
            "--body-file",
            "-",
        ])
        .write_stdin("Which way?\n")
        .assert()
        .success();
    let question = question_id(&repo, &file);
    for option in ["yes", "no"] {
        repo.arc(&repo.root)
            .args([
                "journal",
                "position",
                &file,
                "--question",
                &question,
                "--option",
                option,
                "--body-file",
                "-",
            ])
            .write_stdin("Position: for\n\nArgued.\n")
            .assert()
            .success();
    }

    repo.arc(&repo.root)
        .args([
            "journal",
            "answer",
            &file,
            "--question",
            &question,
            "--option",
            "yes",
            "--actor",
            "A Person",
            "--body-file",
            "-",
        ])
        .env_remove("ARC_MODEL")
        .env_remove("ARC_HARNESS")
        .write_stdin("Because a person decided.\n")
        .assert()
        .success();

    let body = fs::read_to_string(dir.join(&file)).unwrap();
    assert!(body.contains("(A Person, 20"), "{body}");
    let events = journal_events(&dir);
    let answer = events.iter().find(|e| e["event"] == "answer").unwrap();
    assert_eq!(answer["actor"], "A Person", "{answer}");
}

#[test]
fn journal_position_rejects_paths_missing_files_and_non_artifacts() {
    let repo = Repo::new();
    // A path, not a bare filename.
    repo.arc(&repo.root)
        .args(["journal", "position", "sub/x.md", "--body-file", "-"])
        .write_stdin("x\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains("not a path"));
    // A well-formed name that does not exist.
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            "20260101T000000Z-ghost-discussion.md",
            "--body-file",
            "-",
        ])
        .write_stdin("x\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains("no such artifact"));
    // A name that is not artifact-shaped.
    repo.arc(&repo.root)
        .args(["journal", "position", "notes.md", "--body-file", "-"])
        .write_stdin("x\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains("not a journal artifact name"));
}

#[test]
fn journal_position_refuses_a_branch_on_a_todo_before_reading_stdin() {
    let repo = Repo::new();
    let file = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "branch-on-todo",
                "--kind",
                "todo",
                "--body-file",
                "-",
            ])
            .write_stdin("# Todo\n"),
    );
    let file = PathBuf::from(file.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    let journal = journal_dir(&repo);
    let binary = std::ffi::OsString::from(arc_binary());
    let mut child = Command::new(binary)
        .args([
            "journal",
            "position",
            &file,
            "--question",
            "q",
            "--option",
            "yes",
            "--body-file",
            "-",
        ])
        .current_dir(&repo.root)
        .env("HOME", &repo.home)
        .env("XDG_CONFIG_HOME", repo.home.join(".config"))
        .env("ARC_JOURNAL_DIR", &journal)
        .env("ARC_ACTOR", "tester")
        .env("ARC_HARNESS", "test")
        .env("ARC_SESSION", "session-a")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + HANG_BOUND;
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let output = child.wait_with_output().unwrap();
            panic!(
                "position waited for stdin: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        thread::sleep(Duration::from_millis(10));
    };
    let output = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!status.success(), "{output:?}");
    assert!(stderr.contains("is a todo, not a discussion"), "{stderr}");
    assert!(String::from_utf8_lossy(&output.stdout).is_empty());
}

#[test]
fn journal_position_rejects_consumed_artifact() {
    let repo = Repo::new();
    let seed = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "closed-debate",
                "--kind",
                "discussion",
                "--body-file",
                "-",
            ])
            .write_stdin("# Closed debate\n"),
    );
    let file = PathBuf::from(seed.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    repo.arc(&repo.root)
        .args(["journal", "consume", &file, "--outcome", "done"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["journal", "position", &file, "--body-file", "-"])
        .write_stdin("Position: for\nToo late.\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "cannot append to consumed artifact",
        ));

    let dir = journal_dir(&repo);
    assert!(!fs::read_to_string(dir.join(file))
        .unwrap()
        .contains("Too late"));
    assert_eq!(
        journal_events(&dir)
            .iter()
            .filter(|event| event["event"] == "position")
            .count(),
        0
    );
}

/// An artifact of `kind` filed through the CLI, named by the file it reports.
fn evidence_artifact(repo: &Repo, kind: &str, topic: &str, body: &str) -> String {
    let seed = stdout(
        repo.arc(&repo.root)
            .args(["journal", "note", topic, "--kind", kind, "--body-file", "-"])
            .write_stdin(body.to_string()),
    );
    PathBuf::from(seed.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string()
}

#[test]
fn journal_evidence_appends_a_block_to_a_todo_and_a_feature_request() {
    let repo = Repo::new();
    let todo = evidence_artifact(&repo, "todo", "evidence-todo", "# Fix the loader\n");
    let request = evidence_artifact(
        &repo,
        "feature-request",
        "evidence-request",
        "# Bulk submit\n\nOptions: A.\n",
    );

    for (file, text) in [
        (&todo, "Reproduced on a cold cache."),
        (&request, "Option B: a fallback submitter."),
    ] {
        repo.arc(&repo.root)
            .args(["journal", "evidence", file, "--body-file", "-"])
            .env("ARC_HARNESS", "opencode")
            .env("ARC_MODEL", "kimi-k3#high")
            .write_stdin(format!("{text}\n"))
            .assert()
            .success()
            .stdout(predicates::str::contains(file.as_str()));

        let shown = stdout(repo.arc(&repo.root).args(["journal", "show", file]));
        assert!(
            shown.contains("### Evidence evd-")
                && shown.contains("(kimi-k3#high via opencode, 20")
                && shown.contains(text),
            "{shown}"
        );
        // The block follows the original body and leaves it untouched.
        assert!(shown.starts_with("# "), "{shown}");
        let heading = shown
            .lines()
            .find(|line| line.starts_with("### Evidence "))
            .unwrap();
        assert!(heading.ends_with("Z)"), "{heading}");
    }

    // Without a model, the declared actor is who acted.
    repo.arc(&repo.root)
        .args(["journal", "evidence", &todo, "--body-file", "-"])
        .env_remove("ARC_MODEL")
        .write_stdin("A second finding.\n")
        .assert()
        .success();
    let shown = stdout(repo.arc(&repo.root).args(["journal", "show", &todo]));
    assert_eq!(shown.matches("### Evidence evd-").count(), 2, "{shown}");
    assert!(shown.contains("(tester, 20"), "{shown}");
    assert!(
        shown.find("Reproduced on a cold cache.").unwrap()
            < shown.find("A second finding.").unwrap(),
        "{shown}"
    );

    repo.arc(&repo.root)
        .args(["journal", "doctor"])
        .assert()
        .success()
        .stdout(predicates::str::contains("unknown-jsonl-event").not());
}

#[test]
fn journal_evidence_records_a_typed_event_with_its_identity() {
    let repo = Repo::new();
    let file = evidence_artifact(&repo, "todo", "evidence-event", "# Loader\n");
    repo.arc(&repo.root)
        .args(["journal", "evidence", &file, "--body-file", "-"])
        .env("ARC_HARNESS", "opencode")
        .env("ARC_MODEL", "kimi-k3#high")
        .write_stdin("Measured twice.\n")
        .assert()
        .success();

    let dir = journal_dir(&repo);
    let body = fs::read_to_string(dir.join(&file)).unwrap();
    let events = journal_events(&dir);
    let evidence: Vec<&serde_json::Value> = events
        .iter()
        .filter(|event| event["event"] == "evidence")
        .collect();
    assert_eq!(evidence.len(), 1, "{events:?}");
    let event = evidence[0];
    assert_eq!(event["schema"], "journal-events/2");
    assert_eq!(event["topic"], "evidence-event");
    assert_eq!(event["file"], file);
    assert_eq!(event["harness"], "opencode");
    assert_eq!(event["model"], "kimi-k3#high");
    assert_eq!(event["actor"], "tester");
    assert_eq!(event["storage_at_write"], "hot");
    let id = event["evidence_id"].as_str().unwrap();
    assert!(id.starts_with("evd-") && id.len() == 30, "{id}");
    assert!(body.contains(&format!("### Evidence {id} (")), "{body}");
    // Evidence argues nothing: no stance, reply edge or branch.
    for field in ["stance", "ref", "question_id", "option", "position_id"] {
        assert!(event.get(field).is_none(), "{field}: {event}");
    }
    // The activity time is the heading's.
    let ts = event["ts"].as_str().unwrap();
    assert!(body.contains(&format!(", {ts})")), "{ts}: {body}");

    // The event kind is listed by `journal events` like any other.
    let listed = stdout(repo.arc(&repo.root).args(["journal", "events"]));
    assert!(listed.contains("\"event\":\"evidence\""), "{listed}");
}

#[test]
fn journal_evidence_counts_in_filed_and_keeps_the_item_open() {
    let repo = Repo::new();
    let quiet = evidence_artifact(&repo, "todo", "evidence-quiet", "# Quiet\n");
    let argued = evidence_artifact(&repo, "feature-request", "evidence-argued", "# Argued\n");
    for text in ["First.\n", "Second.\n"] {
        repo.arc(&repo.root)
            .args(["journal", "evidence", &argued, "--body-file", "-"])
            .write_stdin(text)
            .assert()
            .success();
    }

    let report = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "list", "--filed", "--json"]),
    );
    assert_eq!(report["schema"], "arc-journal-filed/1");
    let items: Vec<&serde_json::Value> = report["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|group| group["items"].as_array().unwrap())
        .collect();
    let item = |file: &str| *items.iter().find(|item| item["file"] == file).unwrap();
    assert_eq!(item(&argued)["evidence"], 2, "{report}");
    assert_eq!(item(&quiet)["evidence"], 0, "{report}");
    // Evidence does not move an item out of the open fate.
    assert_eq!(item(&argued)["fate"], "open", "{report}");
    assert_eq!(report["counts"]["open"], 2, "{report}");

    let text = stdout(repo.arc(&repo.root).args(["journal", "list", "--filed"]));
    let argued_line = text.lines().find(|line| line.contains(&argued)).unwrap();
    assert!(argued_line.contains("evidence 2"), "{text}");
    let quiet_line = text.lines().find(|line| line.contains(&quiet)).unwrap();
    assert!(!quiet_line.contains(", evidence"), "{text}");
}

#[test]
fn journal_evidence_refreshes_the_activity_staleness_measures() {
    let repo = Repo::new();
    let file = evidence_artifact(&repo, "todo", "evidence-stale", "# Stale\n");
    let dir = journal_dir(&repo);
    let old = (chrono::Utc::now() - chrono::Duration::days(20)).to_rfc3339();
    let mut events = journal_events(&dir);
    for event in &mut events {
        event["ts"] = old.clone().into();
    }
    fs::write(
        dir.join("events.jsonl"),
        events
            .iter()
            .map(|event| format!("{event}\n"))
            .collect::<String>(),
    )
    .unwrap();
    let stale = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "list", "--filed", "--json"]),
    );
    assert_eq!(stale["stale_count"], 1, "{stale}");

    repo.arc(&repo.root)
        .args(["journal", "evidence", &file, "--body-file", "-"])
        .write_stdin("Still wanted.\n")
        .assert()
        .success();
    let touched = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "list", "--filed", "--json"]),
    );
    assert_eq!(touched["stale_count"], 0, "{touched}");
}

#[test]
fn journal_evidence_refuses_a_consumed_artifact_and_names_the_successor() {
    let repo = Repo::new();
    let file = evidence_artifact(&repo, "feature-request", "evidence-closed", "# Closed\n");
    repo.arc(&repo.root)
        .args(["journal", "consume", &file, "--outcome", "done"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["journal", "evidence", &file, "--body-file", "-"])
        .write_stdin("Too late.\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains("consumed artifact"))
        .stderr(predicates::str::contains("successor"));

    let dir = journal_dir(&repo);
    assert!(!fs::read_to_string(dir.join(&file))
        .unwrap()
        .contains("Too late"));
    assert!(journal_events(&dir)
        .iter()
        .all(|event| event["event"] != "evidence"));
}

#[test]
fn journal_evidence_rejects_paths_missing_files_and_non_artifacts_before_reading_stdin() {
    let repo = Repo::new();
    let todo = evidence_artifact(&repo, "todo", "evidence-names", "# Names\n");
    // `--body-file -` would block on stdin; the refusal must precede the read.
    for target in ["../escape-todo.md", "not-an-artifact.md"] {
        repo.arc(&repo.root)
            .args(["journal", "evidence", target, "--body-file", "-"])
            .timeout(std::time::Duration::from_secs(20))
            .write_stdin("")
            .assert()
            .failure();
    }
    repo.arc(&repo.root)
        .args([
            "journal",
            "evidence",
            "20200101T000000Z-missing-todo.md",
            "--body-file",
            "-",
        ])
        .write_stdin("Nothing to attach to.\n")
        .assert()
        .failure();
    repo.arc(&repo.root)
        .args(["journal", "evidence", &todo, "--body-file", "/no/such/body"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("cannot read body file"));
    repo.arc(&repo.root)
        .args(["journal", "evidence", &todo, "--body-file", "-"])
        .write_stdin("  \n\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains("evidence needs a body"));

    let dir = journal_dir(&repo);
    assert_eq!(fs::read_to_string(dir.join(&todo)).unwrap(), "# Names\n");
    assert!(journal_events(&dir)
        .iter()
        .all(|event| event["event"] != "evidence"));
}

#[test]
fn journal_evidence_never_enters_a_discussions_stance_tally() {
    let repo = Repo::new();
    let file = discussion_fixture(&repo, "evidence-tally");
    repo.arc(&repo.root)
        .args(["journal", "position", &file, "--body-file", "-"])
        .write_stdin("Position: for\n\nShip it.\n")
        .assert()
        .success();
    // A stance line inside evidence is prose, whether the block opens with it
    // or follows a position block.
    repo.arc(&repo.root)
        .args(["journal", "evidence", &file, "--body-file", "-"])
        .write_stdin("Position: against\n\nA benchmark that disagrees.\n")
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["journal", "evidence", &file, "--body-file", "-"])
        .write_stdin("A second measurement.\n\nPosition: amend\n")
        .assert()
        .success();

    let summary =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &file, "--json"]),
        );
    assert_eq!(summary["positions"], 1, "{summary}");
    assert_eq!(summary["stances"]["for"], 1, "{summary}");
    assert_eq!(summary["stances"]["against"], 0, "{summary}");
    assert_eq!(summary["stances"]["amend"], 0, "{summary}");
    assert_eq!(summary["stances"]["other"], 0, "{summary}");
    assert_eq!(summary["stances"]["unstated"], 0, "{summary}");
    assert_eq!(summary["participants"].as_array().unwrap().len(), 1);
}

#[test]
fn journal_evidence_after_a_position_does_not_disturb_the_position_block() {
    let repo = Repo::new();
    let file = discussion_fixture(&repo, "evidence-after");
    repo.arc(&repo.root)
        .args(["journal", "position", &file, "--body-file", "-"])
        .write_stdin("Argues without voting.\n")
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["journal", "evidence", &file, "--body-file", "-"])
        .write_stdin("Position: for\n")
        .assert()
        .success();
    let summary =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &file, "--json"]),
        );
    assert_eq!(summary["positions"], 1, "{summary}");
    assert_eq!(summary["stances"]["unstated"], 1, "{summary}");
    assert_eq!(summary["stances"]["for"], 0, "{summary}");
}

#[test]
fn every_journal_event_carries_the_current_version() {
    let repo = Repo::new();
    let file = evidence_artifact(&repo, "todo", "evidence-versions", "# Versions\n");
    repo.arc(&repo.root)
        .args(["journal", "evidence", &file, "--body-file", "-"])
        .write_stdin("Appended beside earlier events.\n")
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["journal", "log", "evidence-versions", "after the evidence"])
        .assert()
        .success();
    let versions: Vec<(String, String)> = journal_events(&journal_dir(&repo))
        .iter()
        .map(|event| {
            (
                event["event"].as_str().unwrap().to_string(),
                event["schema"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(
        versions,
        [
            ("note", "journal-events/2"),
            ("evidence", "journal-events/2"),
            ("log", "journal-events/2"),
        ]
        .map(|(kind, schema)| (kind.to_string(), schema.to_string())),
    );
    repo.arc(&repo.root)
        .args(["journal", "doctor"])
        .assert()
        .success();
}

#[test]
fn journal_filed_ignores_unknown_schema_evidence() {
    let repo = Repo::new();
    let file = evidence_artifact(&repo, "todo", "evidence-future", "# Future\n");
    let dir = journal_dir(&repo);
    let event = serde_json::json!({
        "schema": "journal-events/3",
        "ts": "2026-01-01T00:00:01Z",
        "harness": "future",
        "session": "future",
        "topic": "evidence-future",
        "event": "evidence",
        "file": file,
        "evidence_id": "evd-future"
    });
    use std::io::Write;
    writeln!(
        fs::OpenOptions::new()
            .append(true)
            .open(dir.join("events.jsonl"))
            .unwrap(),
        "{event}"
    )
    .unwrap();
    let report = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "list", "--filed", "--json"]),
    );
    assert_eq!(report["sessions"][0]["items"][0]["evidence"], 0, "{report}");
}

#[test]
fn journal_verified_records_anchor_revision_and_provenance() {
    let repo = Repo::new();
    let seed = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "source-check",
                "--kind",
                "todo",
                "--body-file",
                "-",
            ])
            .write_stdin("# Source check\n"),
    );
    let file = PathBuf::from(seed.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    let revision = repo.head(&repo.root);

    repo.arc(&repo.root)
        .args(["journal", "verified", &file, "--note", "matched source"])
        .assert()
        .success()
        .stdout(predicates::str::contains(format!(
            "verified: {file} at {revision}"
        )));

    let events = journal_events(&journal_dir(&repo));
    let event = events
        .iter()
        .find(|event| event["event"] == "verified")
        .unwrap();
    assert_eq!(event["file"], file);
    assert_eq!(event["verified_revision"], revision);
    assert_eq!(event["note"], "matched source");

    let open = json_stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    let item = open["open"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["file"] == file)
        .unwrap();
    let stamp = &item["verification"];
    assert_eq!(stamp["revision"], revision);
    assert_eq!(stamp["timestamp"], event["ts"]);
    assert_eq!(stamp["actor"], "tester");
    assert_eq!(stamp["harness"], "test");
    assert_eq!(stamp["session"], "session-a");
    assert_eq!(stamp["moved"], false);
}

#[test]
fn journal_verified_marks_current_and_older_stamps() {
    let repo = Repo::new();
    let seed = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "moving-source",
                "--kind",
                "todo",
                "--body-file",
                "-",
            ])
            .write_stdin("# Moving source\n"),
    );
    let file = PathBuf::from(seed.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    assert!(!repo.root.join(".git/arc").exists());
    let initial = repo.head(&repo.root);
    repo.arc(&repo.root)
        .args(["journal", "verified", &file])
        .assert()
        .success();

    let current = json_stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    let current_item = current["open"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["file"] == file)
        .unwrap();
    assert_eq!(current_item["verification"]["revision"], initial);
    assert_eq!(current_item["verification"]["moved"], false);
    let current_text = stdout(repo.arc(&repo.root).args(["journal", "open"]));
    // A current stamp says nothing extra: "verified" already means it holds.
    assert!(
        current_text.contains(&format!("[verified at {}", &initial[..8])),
        "{current_text}"
    );
    assert!(!current_text.contains("anchor moved"), "{current_text}");
    assert!(!repo.root.join(".git/arc").exists());

    repo.commit(
        &repo.root,
        "source-change.txt",
        "changed\n",
        "test: move source head",
    );
    let moved = json_stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    let moved_item = moved["open"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["file"] == file)
        .unwrap();
    assert_eq!(moved_item["verification"]["revision"], initial);
    assert_eq!(moved_item["verification"]["moved"], true);
    let moved_text = stdout(repo.arc(&repo.root).args(["journal", "open"]));
    assert!(moved_text.contains("; anchor moved since]"), "{moved_text}");
    assert!(!repo.root.join(".git/arc").exists());
}

#[test]
fn journal_verified_keeps_comparison_unknown_when_rewrite_events_are_unreadable() {
    let repo = Repo::new();
    repo.arc(&repo.root)
        .args(["begin", "ledger-holder", "--no-worktree"])
        .assert()
        .success();
    let (dir, file) = journal_artifact(&repo, "unreadable-rewrites", "todo", "# Check\n");
    let revision = repo.head(&repo.root);
    repo.arc(&repo.root)
        .args(["journal", "verified", &file])
        .assert()
        .success();

    let repository_events = repo.root.join(".git/arc/repository/events");
    fs::create_dir_all(&repository_events).unwrap();
    fs::write(repository_events.join("malformed.json"), b"not json\n").unwrap();

    let open = json_stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    let stamp = &open["open"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["file"] == file)
        .unwrap()["verification"];
    assert_eq!(stamp["revision"], revision);
    assert!(stamp["moved"].is_null(), "{stamp}");

    let text = stdout(repo.arc(&repo.root).args(["journal", "open"]));
    assert!(text.contains("anchor comparison unknown"), "{text}");
    assert!(dir.join(&file).is_file());
}

#[test]
fn journal_verified_marks_unknown_when_anchor_head_is_unreachable() {
    let repo = Repo::new();
    let file = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "unreachable-anchor",
                "--kind",
                "todo",
                "--body-file",
                "-",
            ])
            .write_stdin("# Unreachable anchor\n"),
    );
    let file = PathBuf::from(file.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    repo.arc(&repo.root)
        .args(["journal", "verified", &file])
        .assert()
        .success();

    fs::rename(repo.root.join(".git"), repo.root.join(".git-unreachable")).unwrap();

    let open = json_stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    let stamp = &open["open"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["file"] == file)
        .unwrap()["verification"];
    assert!(stamp["moved"].is_null(), "{stamp}");
    assert_eq!(stamp["revision"].as_str().unwrap().len(), 40);

    let text = stdout(repo.arc(&repo.root).args(["journal", "open"]));
    assert!(text.contains("anchor comparison unknown"), "{text}");
    assert!(!text.contains("anchor moved since"), "{text}");

    let workspace = stdout(
        repo.arc(&repo.root)
            .args(["workspace", "backlog", "--items"]),
    );
    assert!(
        workspace.contains("anchor comparison unknown"),
        "{workspace}"
    );
}

#[test]
fn journal_open_preserves_legacy_rows_without_verification_events() {
    let repo = Repo::new();
    let dir = journal_dir(&repo);
    fs::create_dir_all(&dir).unwrap();
    let file = "20990101T000000Z-legacy-todo.md";
    fs::write(dir.join(file), "# Legacy\n").unwrap();
    fs::write(
        dir.join("events.jsonl"),
        format!(
            "{}\n",
            serde_json::json!({
                "schema": "journal-events/1",
                "ts": "2026-01-01T00:00:00Z",
                "harness": "test",
                "session": "session-a",
                "topic": "legacy",
                "event": "note",
                "file": file,
            })
        ),
    )
    .unwrap();

    let open = json_stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    let item = &open["open"][0];
    assert_eq!(item["file"], file);
    assert!(!item.as_object().unwrap().contains_key("verification"));

    let text = stdout(repo.arc(&repo.root).args(["journal", "open"]));
    let row = text.lines().find(|line| line.contains("# Legacy")).unwrap();
    assert_eq!(row, format!("  {file} (0s old)  # Legacy"));
}

#[test]
fn journal_verified_refuses_consumed_or_nonexistent_artifacts() {
    let repo = Repo::new();
    let seed = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "closed-check",
                "--kind",
                "todo",
                "--body-file",
                "-",
            ])
            .write_stdin("# Closed check\n"),
    );
    let file = PathBuf::from(seed.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    repo.arc(&repo.root)
        .args(["journal", "consume", &file])
        .assert()
        .success();
    let before = journal_events(&journal_dir(&repo)).len();

    repo.arc(&repo.root)
        .args(["journal", "verified", &file])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "cannot append to consumed artifact",
        ));
    assert_eq!(journal_events(&journal_dir(&repo)).len(), before);

    repo.arc(&repo.root)
        .args(["journal", "verified", "sub/check.md"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("not a path"));
    repo.arc(&repo.root)
        .args(["journal", "verified", "check.md"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("not a journal artifact name"));
    assert_eq!(journal_events(&journal_dir(&repo)).len(), before);

    repo.arc(&repo.root)
        .args(["journal", "verified", "20990101T000000Z-missing-todo.md"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("no such artifact"));
    assert_eq!(journal_events(&journal_dir(&repo)).len(), before);
}

#[test]
fn journal_verified_records_a_stamp_without_revision_for_an_unborn_anchor() {
    let repo = Repo::new();
    let headless = repo.home.join("headless");
    fs::create_dir_all(&headless).unwrap();
    git(&headless, &["init", "-b", "master"]);
    let dir = PathBuf::from(stdout(repo.arc(&headless).args(["journal", "dir"])).trim());
    fs::create_dir_all(&dir).unwrap();
    let file = "20990101T000000Z-headless-todo.md";
    fs::write(dir.join(file), "# Headless\n").unwrap();

    repo.arc(&headless)
        .args(["journal", "verified", file])
        .assert()
        .success()
        .stdout(predicates::str::contains(format!("verified: {file}")));

    let event = journal_events(&dir)
        .into_iter()
        .find(|event| event["event"] == "verified")
        .unwrap();
    assert!(!event.as_object().unwrap().contains_key("verified_revision"));
    let open = json_stdout(repo.arc(&headless).args(["journal", "open", "--json"]));
    let stamp = &open["open"][0]["verification"];
    assert!(!stamp.as_object().unwrap().contains_key("revision"));
    assert!(stamp["moved"].is_null(), "{stamp}");
}

#[test]
fn journal_open_annotates_item_age() {
    let repo = Repo::new();
    repo.arc(&repo.root)
        .args([
            "journal",
            "note",
            "waiting",
            "--kind",
            "todo",
            "--body-file",
            "-",
        ])
        .write_stdin("x\n")
        .assert()
        .success();
    // Text: a fresh item reads "(<n>s old)"; JSON: a numeric age_seconds.
    repo.arc(&repo.root)
        .args(["journal", "open"])
        .assert()
        .success()
        .stdout(predicates::str::contains("s old)"));
    let open = json_stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    assert!(open["open"][0]["age_seconds"].as_u64().is_some(), "{open}");
}

#[test]
fn journal_open_uses_latest_position_activity_for_discussion_age() {
    let repo = Repo::new();
    let dir = journal_dir(&repo);
    fs::create_dir_all(&dir).unwrap();
    let file = "20000101T000000Z-active-debate-discussion.md";
    fs::write(dir.join(file), "# Active debate\n\n## Positions\n").unwrap();

    repo.arc(&repo.root)
        .args(["journal", "position", file, "--body-file", "-"])
        .write_stdin("Position: for\nFresh answer.\n")
        .assert()
        .success();

    let open = json_stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    let item = open["open"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["file"] == file)
        .unwrap();
    assert!(item["age_seconds"].as_u64().unwrap() < 60, "{item}");
    let summary = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "discussion", file, "--json"]),
    );
    assert!(summary["age_seconds"].as_u64().unwrap() < 60, "{summary}");
}

#[test]
fn consume_names_a_discussion_nobody_tested() {
    let repo = Repo::new();
    let seed = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "solo",
                "--kind",
                "discussion",
                "--body-file",
                "-",
            ])
            .write_stdin("# Solo\n\n## Positions\n"),
    );
    let file = PathBuf::from(seed.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &file,
            "--stance",
            "for",
            "--body-file",
            "-",
        ])
        .env("ARC_HARNESS", "codex")
        .env("ARC_SESSION", "s1")
        .env("ARC_MODEL", "kimi-k3#high")
        .write_stdin("One voice, one round.\n")
        .assert()
        .success();

    let out = stdout(repo.arc(&repo.root).args([
        "journal",
        "consume",
        &file,
        "--outcome",
        "discarded",
        "--note",
        "resolved by the only participant",
    ]));
    assert!(
        out.contains("every position came from one participant"),
        "{out}"
    );
    assert!(
        out.contains("no position answered another position"),
        "{out}"
    );
}

#[test]
fn consume_is_quiet_about_a_discussion_that_was_answered_by_someone_else() {
    let repo = Repo::new();
    let seed = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "answered",
                "--kind",
                "discussion",
                "--body-file",
                "-",
            ])
            .write_stdin("# Answered\n\n## Positions\n"),
    );
    let file = PathBuf::from(seed.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    let first = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "position",
                &file,
                "--stance",
                "for",
                "--body-file",
                "-",
            ])
            .env("ARC_HARNESS", "codex")
            .env("ARC_SESSION", "s1")
            .env("ARC_MODEL", "kimi-k3#high")
            .write_stdin("Opening argument.\n"),
    );
    let _ = first;
    let body = fs::read_to_string(journal_dir(&repo).join(&file)).unwrap();
    let first_id = body
        .lines()
        .find_map(position_heading_id_for_test)
        .expect("a position heading with an id");
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &file,
            "--ref",
            &first_id,
            "--stance",
            "against",
            "--body-file",
            "-",
        ])
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", "s2")
        .env("ARC_MODEL", "opus-5#high")
        .write_stdin("Answering it.\n")
        .assert()
        .success();

    let out = stdout(repo.arc(&repo.root).args([
        "journal",
        "consume",
        &file,
        "--outcome",
        "discarded",
        "--note",
        "done",
    ]));
    assert!(
        !out.contains("every position came from one participant"),
        "{out}"
    );
    assert!(
        !out.contains("no position answered another position"),
        "{out}"
    );
}

#[test]
fn consume_warns_when_no_position_answers_another_position() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "no-reply-edge", "# No reply edge\n");
    for ((session, harness), body) in [
        (("s1", "codex"), "First position.\n"),
        (("s2", "claude"), "Second position.\n"),
    ] {
        repo.arc(&repo.root)
            .args(["journal", "position", &file, "--body-file", "-"])
            .env("ARC_SESSION", session)
            .env("ARC_HARNESS", harness)
            .write_stdin(body)
            .assert()
            .success();
    }

    let out = stdout(repo.arc(&repo.root).args([
        "journal",
        "consume",
        &file,
        "--outcome",
        "discarded",
        "--note",
        "no reply was recorded",
    ]));
    assert!(
        out.contains("no position answered another position"),
        "{out}"
    );
}

fn position_heading_id_for_test(line: &str) -> Option<String> {
    let rest = line.strip_prefix("### Position ")?;
    let token = rest.split_whitespace().next()?;
    token.starts_with("pos-").then(|| token.to_string())
}

#[test]
fn journal_discussion_summarizes_stances_participants_and_resolution() {
    let repo = Repo::new();
    let seed = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "colors",
                "--kind",
                "discussion",
                "--body-file",
                "-",
            ])
            .write_stdin("# Colors\n\n## Positions\n"),
    );
    let file = PathBuf::from(seed.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();

    // Two "for" (one with a model, session s1), one "against" (session s2).
    repo.arc(&repo.root)
        .args(["journal", "position", &file, "--body-file", "-"])
        .env("ARC_HARNESS", "opencode")
        .env("ARC_SESSION", "s1")
        .env("ARC_MODEL", "kimi-k3#high")
        .write_stdin("Position: for\nBlue.\n")
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &file,
            "--ref",
            "2026-01-01T00:00:00Z",
            "--body-file",
            "-",
        ])
        .env("ARC_HARNESS", "codex")
        .env("ARC_SESSION", "s2")
        .write_stdin("Position: against\nRed.\n")
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["journal", "position", &file, "--body-file", "-"])
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", "s1")
        .write_stdin("Position: for\nBlue again.\n")
        .assert()
        .success();

    // Resolve from session s1 — which authored a position — so the flag trips.
    repo.arc(&repo.root)
        .args(["journal", "consume", &file, "--outcome", "done"])
        .env("ARC_HARNESS", "opencode")
        .env("ARC_SESSION", "s1")
        .assert()
        .success();

    let summary =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &file, "--json"]),
        );
    assert_eq!(summary["schema"], "journal-discussion/5");
    assert_eq!(summary["positions"], 3);
    assert_eq!(summary["stances"]["for"], 2);
    assert_eq!(summary["stances"]["against"], 1);
    assert_eq!(summary["stances"]["amend"], 0);
    // Three distinct sessions authored via journal position; one named a --ref.
    assert_eq!(summary["participants"].as_array().unwrap().len(), 3);
    assert_eq!(summary["reply_refs"], 1);
    assert_eq!(summary["resolution"]["outcome"], "done");
    assert_eq!(summary["resolution"]["resolver_participated"], true);

    // Text form names the resolver-participation.
    repo.arc(&repo.root)
        .args(["journal", "discussion", &file])
        .assert()
        .success()
        .stdout(predicates::str::contains(
            "resolver also authored a position",
        ));
}

fn discussion_fixture(repo: &Repo, topic: &str) -> String {
    let seed = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                topic,
                "--kind",
                "discussion",
                "--body-file",
                "-",
            ])
            .write_stdin("# Discussion\n\n## Positions\n"),
    );
    PathBuf::from(seed.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string()
}

#[test]
fn journal_discussion_ignores_unknown_schema_positions() {
    let repo = Repo::new();
    let file = discussion_fixture(&repo, "future-position");
    let dir = journal_dir(&repo);
    let event = serde_json::json!({
        "schema": "journal-events/3",
        "ts": "2026-01-01T00:00:01Z",
        "harness": "future",
        "session": "future",
        "topic": "future-position",
        "event": "position",
        "file": file,
        "position_id": "pos-future"
    });
    use std::io::Write;
    writeln!(
        fs::OpenOptions::new()
            .append(true)
            .open(dir.join("events.jsonl"))
            .unwrap(),
        "{event}"
    )
    .unwrap();

    let summary =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &file, "--json"]),
        );
    assert!(summary["participants"].as_array().unwrap().is_empty());
    assert!(summary["rounds"].as_array().unwrap().is_empty());
    assert!(summary["unanswered"].as_array().unwrap().is_empty());
}

#[test]
fn journal_discussion_ignores_consumed_events_with_invalid_outcomes() {
    let repo = Repo::new();
    let file = discussion_fixture(&repo, "invalid-resolution");
    let dir = journal_dir(&repo);
    let event = serde_json::json!({
        "schema": "journal-events/1",
        "ts": "2026-01-01T00:00:01Z",
        "harness": "test",
        "session": "test",
        "topic": "invalid-resolution",
        "event": "consumed",
        "file": file,
        "outcome": "maybe"
    });
    use std::io::Write;
    writeln!(
        fs::OpenOptions::new()
            .append(true)
            .open(dir.join("events.jsonl"))
            .unwrap(),
        "{event}"
    )
    .unwrap();

    let summary =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &file, "--json"]),
        );
    assert!(summary["resolution"].is_null(), "{summary}");
}

fn add_discussion_position(
    repo: &Repo,
    file: &str,
    reference: Option<&str>,
    harness: &str,
) -> String {
    let mut args = vec!["journal", "position", file];
    if let Some(reference) = reference {
        args.extend(["--ref", reference]);
    }
    args.extend(["--body-file", "-"]);
    repo.arc(&repo.root)
        .args(args)
        .env("ARC_HARNESS", harness)
        .write_stdin("Position: for\n")
        .assert()
        .success();
    journal_events(&journal_dir(repo))
        .into_iter()
        .rev()
        .find(|event| event["event"] == "position")
        .unwrap()["position_id"]
        .as_str()
        .unwrap()
        .to_string()
}

#[test]
fn journal_discussion_groups_three_deep_chain_into_rounds() {
    let repo = Repo::new();
    let file = discussion_fixture(&repo, "deep-rounds");
    let first = add_discussion_position(&repo, &file, None, "claude");
    let second = add_discussion_position(&repo, &file, Some(&first), "codex");
    let third = add_discussion_position(&repo, &file, Some(&second), "opencode");

    let summary =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &file, "--json"]),
        );
    assert_eq!(summary["rounds"][0]["depth"], 1);
    assert_eq!(round_position_ids(&summary["rounds"][0]), [first]);
    assert_eq!(summary["rounds"][1]["depth"], 2);
    assert_eq!(round_position_ids(&summary["rounds"][1]), [second]);
    assert_eq!(summary["rounds"][2]["depth"], 3);
    assert_eq!(round_position_ids(&summary["rounds"][2]), [third]);
}

#[test]
fn journal_discussion_groups_sibling_replies_into_one_round() {
    let repo = Repo::new();
    let file = discussion_fixture(&repo, "sibling-round");
    let parent = add_discussion_position(&repo, &file, None, "claude");
    let first = add_discussion_position(&repo, &file, Some(&parent), "codex");
    let second = add_discussion_position(&repo, &file, Some(&parent), "opencode");

    let summary =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &file, "--json"]),
        );
    assert_eq!(round_position_ids(&summary["rounds"][1]), [first, second]);
}

#[test]
fn journal_discussion_reports_participants_per_round() {
    let repo = Repo::new();
    let file = discussion_fixture(&repo, "round-participants");
    let parent = add_discussion_position(&repo, &file, None, "claude");
    add_discussion_position(&repo, &file, Some(&parent), "codex");
    add_discussion_position(&repo, &file, Some(&parent), "opencode");

    let summary =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &file, "--json"]),
        );
    let round0 = summary["rounds"][0]["participants"].as_array().unwrap();
    assert_eq!(round0.len(), 1, "{summary}");
    assert_eq!(
        round0[0].as_str().unwrap(),
        "tester via claude/session-a [model unavailable: no-recording: no recording for this session in the configured store]"
    );
    let round1 = summary["rounds"][1]["participants"].as_array().unwrap();
    assert_eq!(round1.len(), 2, "{summary}");
    assert_eq!(
        round1[0].as_str().unwrap(),
        "tester via codex/session-a [model unavailable: no-recording: no recording for this session in the configured store]"
    );
    assert!(
        round1[1]
            .as_str()
            .unwrap()
            .starts_with("tester via opencode/session-a [model unavailable: "),
        "{summary}"
    );
}

#[test]
fn journal_discussion_lists_exactly_unanswered_leaf_positions() {
    let repo = Repo::new();
    let file = discussion_fixture(&repo, "unanswered-leaves");
    let parent = add_discussion_position(&repo, &file, None, "claude");
    let first_leaf = add_discussion_position(&repo, &file, Some(&parent), "codex");
    let second_leaf = add_discussion_position(&repo, &file, Some(&parent), "opencode");

    let summary =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &file, "--json"]),
        );
    assert_eq!(
        summary["unanswered"],
        serde_json::json!([first_leaf, second_leaf])
    );
}

#[test]
fn journal_discussion_places_positions_without_refs_in_round_one() {
    let repo = Repo::new();
    let file = discussion_fixture(&repo, "root-positions");
    let first = add_discussion_position(&repo, &file, None, "claude");
    let second = add_discussion_position(&repo, &file, None, "codex");

    let summary =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &file, "--json"]),
        );
    assert_eq!(summary["rounds"].as_array().unwrap().len(), 1);
    assert_eq!(summary["rounds"][0]["depth"], 1);
    assert_eq!(round_position_ids(&summary["rounds"][0]), [first, second]);
}

#[test]
fn journal_discussion_bounds_ref_cycles() {
    let repo = Repo::new();
    let file = discussion_fixture(&repo, "cyclic-replies");
    let first = add_discussion_position(&repo, &file, None, "claude");
    let second = add_discussion_position(&repo, &file, Some(&first), "codex");
    let third = add_discussion_position(&repo, &file, Some(&first), "opencode");
    let dir = journal_dir(&repo);
    let events_path = dir.join("events.jsonl");
    let mut events = journal_events(&dir);
    events
        .iter_mut()
        .find(|event| event["position_id"] == first)
        .unwrap()["ref"] = serde_json::json!(second);
    let contents = events
        .iter()
        .map(serde_json::Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(events_path, format!("{contents}\n")).unwrap();

    let summary =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &file, "--json"]),
        );
    assert_eq!(summary["rounds"].as_array().unwrap().len(), 2);
    assert_eq!(summary["rounds"][0]["depth"], 1);
    assert_eq!(round_position_ids(&summary["rounds"][0]), [first, second]);
    assert_eq!(summary["rounds"][1]["depth"], 2);
    assert_eq!(round_position_ids(&summary["rounds"][1]), [third]);
}

#[test]
fn journal_discussion_caps_deep_chains_without_inventing_roots() {
    let repo = Repo::new();
    let dir = journal_dir(&repo);
    fs::create_dir_all(&dir).unwrap();
    let file = "20260101T000000Z-very-deep-discussion.md";
    fs::write(dir.join(file), "# Very deep\n").unwrap();
    let events = (0..257)
        .map(|index| {
            let mut event = serde_json::json!({
                "schema": "journal-events/1",
                "ts": format!("2026-01-01T00:{:02}:{:02}Z", index / 60, index % 60),
                "harness": "test",
                "session": "test",
                "topic": "very-deep",
                "event": "position",
                "file": file,
                "position_id": format!("pos-{index}")
            });
            if index > 0 {
                event["ref"] = serde_json::json!(format!("pos-{}", index - 1));
            }
            event.to_string()
        })
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(dir.join("events.jsonl"), format!("{events}\n")).unwrap();

    let summary = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "discussion", file, "--json"]),
    );
    let deepest_round = summary["rounds"]
        .as_array()
        .unwrap()
        .iter()
        .find(|round| round_position_ids(round).iter().any(|id| id == "pos-256"))
        .unwrap();
    assert_eq!(deepest_round["depth"], 256);
}

#[test]
fn journal_discussion_scopes_stances_to_position_blocks() {
    let repo = Repo::new();
    let seed = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "stance-scope",
                "--kind",
                "discussion",
                "--body-file",
                "-",
            ])
            .write_stdin(
                "# Stance scope\n\nAn example outside a position says Position: for.\n\nPosition: for\n",
            ),
    );
    let file = PathBuf::from(seed.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    repo.arc(&repo.root)
        .args(["journal", "position", &file, "--body-file", "-"])
        .write_stdin("Position: against\nPosition: for is quoted below, not a second vote.\n")
        .assert()
        .success();

    let summary =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &file, "--json"]),
        );
    assert_eq!(summary["positions"], 1);
    assert_eq!(summary["stances"]["for"], 0);
    assert_eq!(summary["stances"]["against"], 1);
    assert_eq!(summary["stances"]["other"], 0);
}

#[test]
fn resolver_participation_requires_matching_harness_and_session() {
    let repo = Repo::new();
    let seed = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "native-identity",
                "--kind",
                "discussion",
                "--body-file",
                "-",
            ])
            .write_stdin("# Native identity\n"),
    );
    let file = PathBuf::from(seed.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    repo.arc(&repo.root)
        .args(["journal", "position", &file, "--body-file", "-"])
        .env("ARC_HARNESS", "opencode")
        .env("ARC_SESSION", "same-native-id")
        .write_stdin("Position: for\nOpenCode position.\n")
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["journal", "consume", &file, "--outcome", "done"])
        .env("ARC_HARNESS", "pi")
        .env("ARC_SESSION", "same-native-id")
        .assert()
        .success();

    let summary =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &file, "--json"]),
        );
    assert_eq!(summary["resolution"]["resolver_participated"], false);
}

/// The discussion view reads what the write allows: a non-discussion
/// artifact opens as a (so far empty) summary, because a feature request
/// that collected stances is legible as what it became rather than a file
/// nobody's tool will read.
#[test]
fn journal_discussion_reads_any_artifact_the_write_side_allows() {
    let repo = Repo::new();
    let seed = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "plain",
                "--kind",
                "todo",
                "--body-file",
                "-",
            ])
            .write_stdin("x\n"),
    );
    let file = PathBuf::from(seed.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    repo.arc(&repo.root)
        .args(["journal", "discussion", &file])
        .assert()
        .success()
        .stdout(predicates::str::contains("positions: 0"));
}

#[test]
fn begin_from_journal_plan_seeds_no_brief() {
    let repo = Repo::new();
    let seed = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "roadmap",
                "--kind",
                "plan",
                "--body-file",
                "-",
            ])
            .write_stdin("# Roadmap\n\nBuild two changes.\n"),
    );
    let file = PathBuf::from(seed.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();

    repo.arc(&repo.root)
        .args([
            "begin",
            "roadmap-member",
            "--no-worktree",
            "--from-journal",
            &file,
        ])
        .assert()
        .success();

    repo.arc(&repo.root)
        .args(["brief", "roadmap-member"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("no brief recorded"));
}

/// The tier vocabulary is a closed set that a reader has no other way to
/// learn, so the queue explains itself and names the command that takes an
/// item up.
#[test]
fn journal_open_explains_its_tiers() {
    let repo = Repo::new();
    let text = stdout(repo.arc(&repo.root).args(["journal", "open"]));
    assert!(
        text.contains("tiers: open = todo|handoff|plan|discussion"),
        "{text}"
    );
    assert!(text.contains("later = parked"), "{text}");
    // The distinction that decides which kind an item is filed under.
    assert!(text.contains("A discussion argues a proposal"), "{text}");
    assert!(text.contains("--from-journal"), "{text}");
}

/// A journal is addressed by the slugged path of its project, so moving the
/// project strands it — silently, because an empty queue looks exactly like a
/// project with no backlog. The binding is what turns "where did this come
/// from" into a lookup.
#[test]
fn a_journal_records_the_project_it_belongs_to() {
    let repo = Repo::new();
    let src = repo.home.join("body.md");
    fs::write(&src, "something to say\n").unwrap();
    repo.arc(&repo.root)
        .args([
            "journal",
            "note",
            "bound",
            "--kind",
            "note",
            "--body-file",
            src.to_str().unwrap(),
        ])
        .assert()
        .success();

    let dir = journal_dir(&repo);
    let bindings = fs::read_to_string(dir.join("bindings.jsonl")).unwrap();
    let binding: serde_json::Value = serde_json::from_str(bindings.trim()).unwrap();
    assert_eq!(binding["schema"], "journal-binding/1");
    assert_eq!(binding["event"], "bound");
    assert_eq!(
        binding["anchor"].as_str().unwrap(),
        fs::canonicalize(&repo.root).unwrap().to_string_lossy()
    );

    // Recorded once, however much is written afterwards.
    repo.arc(&repo.root)
        .args(["journal", "log", "bound", "more"])
        .assert()
        .success();
    assert_eq!(
        fs::read_to_string(dir.join("bindings.jsonl"))
            .unwrap()
            .lines()
            .count(),
        1
    );
}

/// A finding is read by a person, and the rebind command inside it is copied
/// by one. Both fail if the detail arrives with the source's wrapping in it.
#[test]
fn journal_doctor_split_advice_reads_as_one_sentence() {
    let repo = Repo::new();
    let dir = journal_dir(&repo);
    repo.arc(&repo.root)
        .args(["journal", "archive", "not-an-artifact"])
        .assert()
        .failure();
    assert!(dir.join(".locks/transition.lock").is_file());
    // A repair can leave coordination files without ever publishing history.
    fs::write(dir.join(".locks/events.lock"), "").unwrap();

    let orphan = dir.parent().unwrap().join("-old-path-repo");
    fs::create_dir_all(&orphan).unwrap();
    fs::write(orphan.join("20260101T000000Z-alpha-todo.md"), "# Alpha\n").unwrap();
    fs::write(
        orphan.join("bindings.jsonl"),
        "{\"schema\":\"journal-binding/1\",\"ts\":\"2026-01-01T00:00:00Z\",\
         \"event\":\"bound\",\"anchor\":\"/old/path/repo\"}\n",
    )
    .unwrap();

    let report = json_stdout(repo.arc(&repo.root).args(["journal", "doctor", "--json"]));
    let detail = report["advice"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["code"] == "split-journal")
        .map(|item| item["detail"].as_str().unwrap().to_string())
        .unwrap_or_else(|| panic!("no split-journal advice: {report}"));
    // Assert the whole rendered sentence, not a space-run heuristic: the detail
    // interpolates a path this change does not govern, and a temporary directory
    // is free to contain whatever spacing it likes.
    assert_eq!(
        detail,
        format!(
            "{} holds artifacts for a project of this name; if this project moved, \
             `arc journal rebind {}` adopts it",
            orphan.display(),
            orphan.display()
        )
    );
}

/// The failure this exists to catch is a quiet one, so the detector reports it
/// where an operator already looks.
#[test]
fn journal_doctor_reports_an_orphaned_binding() {
    let repo = Repo::new();
    let src = repo.home.join("body.md");
    fs::write(&src, "something to say\n").unwrap();
    repo.arc(&repo.root)
        .args([
            "journal",
            "note",
            "orphan",
            "--kind",
            "note",
            "--body-file",
            src.to_str().unwrap(),
        ])
        .assert()
        .success();
    let dir = journal_dir(&repo);

    // Rewrite the binding to a path that no longer exists, as a move would.
    fs::write(
        dir.join("bindings.jsonl"),
        serde_json::json!({
            "schema": "journal-binding/1",
            "ts": "2026-01-01T00:00:00Z",
            "event": "bound",
            "anchor": "/nowhere/that/exists",
        })
        .to_string()
            + "\n",
    )
    .unwrap();

    let report = json_stdout_any_status(repo.arc(&repo.root).args(["journal", "doctor", "--json"]));
    assert!(
        report["problems"]
            .as_array()
            .unwrap()
            .iter()
            .any(|problem| problem["code"] == "orphaned-journal"),
        "{report}"
    );
}

/// Adopting an orphan is explicit and records the move; a target that already
/// holds history is refused, because two event logs are separable only while
/// they are apart.
#[test]
fn journal_rebind_adopts_an_orphan_and_refuses_a_populated_target() {
    let repo = Repo::new();
    let dir = journal_dir(&repo);
    let orphan = dir.parent().unwrap().join("-old-path-repo");
    fs::create_dir_all(&orphan).unwrap();
    fs::write(orphan.join("20260101T000000Z-alpha-todo.md"), "# Alpha\n").unwrap();
    fs::write(
        orphan.join("bindings.jsonl"),
        "{\"schema\":\"journal-binding/1\",\"ts\":\"2026-01-01T00:00:00Z\",\
         \"event\":\"bound\",\"anchor\":\"/old/path/repo\"}\n",
    )
    .unwrap();

    let out = stdout(
        repo.arc(&repo.root)
            .args(["journal", "rebind", orphan.to_str().unwrap()]),
    );
    assert!(out.contains("rebound: /old/path/repo -> "), "{out}");
    assert!(!orphan.exists());
    assert!(dir.join("20260101T000000Z-alpha-todo.md").is_file());
    let bindings = fs::read_to_string(dir.join("bindings.jsonl")).unwrap();
    let last: serde_json::Value = serde_json::from_str(bindings.lines().last().unwrap()).unwrap();
    assert_eq!(last["event"], "rebound");
    assert_eq!(last["previous_anchor"], "/old/path/repo");

    // The adopted history is now this project's queue.
    let open = stdout(repo.arc(&repo.root).args(["journal", "open"]));
    assert!(open.contains("alpha"), "{open}");

    // A second orphan cannot be merged in on top of it.
    let other = dir.parent().unwrap().join("-another-path-repo");
    fs::create_dir_all(&other).unwrap();
    fs::write(other.join("20260202T000000Z-beta-todo.md"), "# Beta\n").unwrap();
    repo.arc(&repo.root)
        .args(["journal", "rebind", other.to_str().unwrap()])
        .assert()
        .failure()
        .stderr(predicates::str::contains("already holds content"));
}

/// Opening a change registers the project, so a moved project's new journal
/// holds a binding before anyone writes to it. A binding is not history — it
/// states what a rebind is about to restate — so adopting the stranded journal
/// must still work. Refusing here would close the recovery path in exactly the
/// situation it exists for.
#[test]
fn rebind_adopts_over_a_journal_holding_only_its_binding() {
    let repo = Repo::new();
    let dir = journal_dir(&repo);
    // The project registered itself, and nothing else has been written.
    repo.arc(&repo.root)
        .args(["begin", "feat-after-move", "--no-worktree"])
        .assert()
        .success();
    assert!(dir.join("bindings.jsonl").is_file());
    assert!(!dir.join("events.jsonl").exists());
    repo.arc(&repo.root)
        .args(["journal", "archive", "not-an-artifact"])
        .assert()
        .failure();
    assert!(dir.join(".locks/transition.lock").is_file());
    fs::write(dir.join(".locks/events.lock"), "").unwrap();

    let orphan = dir.parent().unwrap().join("-old-path-repo");
    fs::create_dir_all(&orphan).unwrap();
    fs::write(orphan.join("20260101T000000Z-alpha-todo.md"), "# Alpha\n").unwrap();
    fs::write(
        orphan.join("bindings.jsonl"),
        "{\"schema\":\"journal-binding/1\",\"ts\":\"2026-01-01T00:00:00Z\",\
         \"event\":\"bound\",\"anchor\":\"/old/path/repo\"}\n",
    )
    .unwrap();

    let out = stdout(
        repo.arc(&repo.root)
            .args(["journal", "rebind", orphan.to_str().unwrap()]),
    );
    assert!(out.contains("rebound: /old/path/repo -> "), "{out}");
    assert!(dir.join("20260101T000000Z-alpha-todo.md").is_file());
    let open = stdout(repo.arc(&repo.root).args(["journal", "open"]));
    assert!(open.contains("alpha"), "{open}");
}

/// The slug maps `/` and `.` alike, so two different paths can share one
/// journal directory. A dead anchor there is simply wrong about who owns the
/// directory — but restating it is safe only while there is no history to
/// inherit, since arc cannot tell "this project moved" from "a different
/// project of that name was deleted".
#[test]
fn a_dead_anchor_is_restated_only_while_there_is_no_history_to_inherit() {
    let repo = Repo::new();
    let dir = journal_dir(&repo);
    // Registered by opening a change: a binding and nothing else.
    begin_without_checkout(&repo, "feat-collided", &[]);
    fs::write(
        dir.join("bindings.jsonl"),
        "{\"schema\":\"journal-binding/1\",\"ts\":\"2026-01-01T00:00:00Z\",\
         \"event\":\"bound\",\"anchor\":\"/gone/but/same/slug\"}\n",
    )
    .unwrap();
    repo.arc(&repo.root)
        .args(["journal", "archive", "not-an-artifact"])
        .assert()
        .failure();
    assert!(dir.join(".locks/transition.lock").is_file());

    // Opening another change registers the project again, and this time finds
    // a binding that names somewhere gone.
    begin_without_checkout(&repo, "feat-second", &[]);

    let bindings = fs::read_to_string(dir.join("bindings.jsonl")).unwrap();
    let last: serde_json::Value = serde_json::from_str(bindings.lines().last().unwrap()).unwrap();
    assert_eq!(last["anchor"], repo.root.to_str().unwrap());
    assert_eq!(last["previous_anchor"], "/gone/but/same/slug");
    // Appended, never rewritten: what it superseded is still on the record.
    assert_eq!(bindings.lines().count(), 2);
}

/// Once the journal holds artifacts, a dead anchor is left exactly as it is:
/// inheriting another project's history is what `rebind` exists to make
/// explicit, and `workspace backlog` reports the journal as an orphan instead.
#[test]
fn a_dead_anchor_over_real_history_is_left_for_rebind() {
    let repo = Repo::new();
    let dir = journal_dir(&repo);
    let src = repo.home.join("body.md");
    fs::write(&src, "history\n").unwrap();
    repo.arc(&repo.root)
        .args([
            "journal",
            "note",
            "history",
            "--kind",
            "note",
            "--body-file",
            src.to_str().unwrap(),
        ])
        .assert()
        .success();
    fs::write(
        dir.join("bindings.jsonl"),
        "{\"schema\":\"journal-binding/1\",\"ts\":\"2026-01-01T00:00:00Z\",\
         \"event\":\"bound\",\"anchor\":\"/gone/but/same/slug\"}\n",
    )
    .unwrap();

    fs::write(&src, "more\n").unwrap();
    repo.arc(&repo.root)
        .args([
            "journal",
            "note",
            "more",
            "--kind",
            "note",
            "--body-file",
            src.to_str().unwrap(),
        ])
        .assert()
        .success();

    let bindings = fs::read_to_string(dir.join("bindings.jsonl")).unwrap();
    assert_eq!(bindings.lines().count(), 1, "{bindings}");
    assert!(bindings.contains("/gone/but/same/slug"), "{bindings}");
}

/// A live anchor is never restated: only `rebind` moves a journal between
/// projects, and it stays explicit.
#[test]
fn a_live_anchor_is_left_alone() {
    let repo = Repo::new();
    let dir = journal_dir(&repo);
    let other = repo.home.join("other-project");
    fs::create_dir_all(&other).unwrap();
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("bindings.jsonl"),
        format!(
            "{{\"schema\":\"journal-binding/1\",\"ts\":\"2026-01-01T00:00:00Z\",\
             \"event\":\"bound\",\"anchor\":\"{}\"}}\n",
            other.display()
        ),
    )
    .unwrap();

    let src = repo.home.join("body.md");
    fs::write(&src, "written\n").unwrap();
    repo.arc(&repo.root)
        .args([
            "journal",
            "note",
            "written",
            "--kind",
            "note",
            "--body-file",
            src.to_str().unwrap(),
        ])
        .assert()
        .success();

    let bindings = fs::read_to_string(dir.join("bindings.jsonl")).unwrap();
    assert_eq!(bindings.lines().count(), 1, "{bindings}");
}

/// A rebind moves whatever it is given, so what it refuses matters more than
/// what it does. Every refusal lands before anything moves.
#[test]
fn journal_rebind_refuses_before_it_moves_anything() {
    let repo = Repo::new();
    let dir = journal_dir(&repo);
    let root = dir.parent().unwrap().to_path_buf();

    // Not a journal, just a directory.
    let plain = root.join("-not-a-journal");
    fs::create_dir_all(&plain).unwrap();
    fs::write(plain.join("notes.txt"), "loose\n").unwrap();
    repo.arc(&repo.root)
        .args(["journal", "rebind", plain.to_str().unwrap()])
        .assert()
        .failure()
        .stderr(predicates::str::contains("does not look like a journal"));
    assert!(plain.join("notes.txt").is_file());

    // A journal whose project still exists belongs to that project.
    let live = root.join("-live-project");
    fs::create_dir_all(&live).unwrap();
    fs::write(live.join("20260101T000000Z-alpha-todo.md"), "# Alpha\n").unwrap();
    let elsewhere = repo.home.join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    fs::write(
        live.join("bindings.jsonl"),
        format!(
            "{{\"schema\":\"journal-binding/1\",\"ts\":\"2026-01-01T00:00:00Z\",\
             \"event\":\"bound\",\"anchor\":\"{}\"}}\n",
            elsewhere.display()
        ),
    )
    .unwrap();
    repo.arc(&repo.root)
        .args(["journal", "rebind", live.to_str().unwrap()])
        .assert()
        .failure()
        .stderr(predicates::str::contains("which still exists"));
    assert!(live.join("20260101T000000Z-alpha-todo.md").is_file());
    assert!(!dir.join("20260101T000000Z-alpha-todo.md").exists());

    // Nor is a live project's journal offered as a candidate to adopt.
    let report = json_stdout(repo.arc(&repo.root).args(["journal", "doctor", "--json"]));
    assert!(
        !report["advice"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["code"] == "split-journal"),
        "{report}"
    );
}

/// An opening fence may carry an info string and a closing fence may not, so
/// a second tagged fence line is content rather than the end of the quotation.
#[test]
fn journal_discussion_does_not_close_a_fence_on_a_tagged_line() {
    let repo = Repo::new();
    let src = repo.home.join("open.md");
    fs::write(
        &src,
        "`````markdown\n`````rust\n### Position fake\n\nPosition: for\n`````\n`````\n",
    )
    .unwrap();
    let file = stdout(repo.arc(&repo.root).args([
        "journal",
        "note",
        "tagged",
        "--kind",
        "discussion",
        "--no-scaffold",
        "--body-file",
        src.to_str().unwrap(),
    ]));
    let name = PathBuf::from(file.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();

    let json: serde_json::Value = serde_json::from_str(&stdout(repo.arc(&repo.root).args([
        "journal",
        "discussion",
        &name,
        "--json",
    ])))
    .unwrap();
    assert_eq!(json["positions"], 0, "{json}");
    assert_eq!(json["stances"]["for"], 0, "{json}");
}

/// An empty or unparseable bindings file is not a recorded binding, and
/// treating it as one would suppress the record forever.
#[test]
fn an_empty_bindings_file_does_not_count_as_a_binding() {
    let repo = Repo::new();
    let src = repo.home.join("body.md");
    fs::write(&src, "something to say\n").unwrap();
    repo.arc(&repo.root)
        .args([
            "journal",
            "note",
            "hollow",
            "--kind",
            "note",
            "--body-file",
            src.to_str().unwrap(),
        ])
        .assert()
        .success();
    let dir = journal_dir(&repo);
    fs::write(dir.join("bindings.jsonl"), "").unwrap();

    repo.arc(&repo.root)
        .args(["journal", "log", "hollow", "again"])
        .assert()
        .success();
    let bindings = fs::read_to_string(dir.join("bindings.jsonl")).unwrap();
    let binding: serde_json::Value = serde_json::from_str(bindings.trim()).unwrap();
    assert_eq!(binding["event"], "bound", "{binding}");
}

/// A binding line that does not parse is invisible to every derived view, so
/// the one command whose job is to notice says so.
#[test]
fn journal_doctor_reports_a_malformed_binding() {
    let repo = Repo::new();
    let src = repo.home.join("body.md");
    fs::write(&src, "something to say\n").unwrap();
    repo.arc(&repo.root)
        .args([
            "journal",
            "note",
            "broken",
            "--kind",
            "note",
            "--body-file",
            src.to_str().unwrap(),
        ])
        .assert()
        .success();
    let dir = journal_dir(&repo);
    let mut bindings = fs::read_to_string(dir.join("bindings.jsonl")).unwrap();
    bindings.push_str("not json at all\n");
    fs::write(dir.join("bindings.jsonl"), bindings).unwrap();

    let report = json_stdout_any_status(repo.arc(&repo.root).args(["journal", "doctor", "--json"]));
    assert!(
        report["problems"]
            .as_array()
            .unwrap()
            .iter()
            .any(|problem| problem["code"] == "malformed-binding"),
        "{report}"
    );
}

/// A position block with no id is counted by the tally and invisible to the
/// reply graph, because the graph is keyed on `position_id`. That happens to a
/// block written by hand, and it happened to every block an older `journal
/// append` recorded before ids existed. Reporting the difference is what stops
/// `unanswered` reading as the whole answer when it is only the half with ids.
#[test]
fn discussion_reports_positions_the_reply_graph_cannot_see() {
    let repo = Repo::new();
    let out = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "naming",
                "--kind",
                "discussion",
                "--body-file",
                "-",
            ])
            .write_stdin("# What do we call it?\n"),
    );
    let path = PathBuf::from(out.trim());
    let file = path.file_name().unwrap().to_string_lossy().to_string();

    // One position through the tool: it gets an id and an event.
    repo.arc(&repo.root)
        .args(["journal", "position", &file, "--body-file", "-"])
        .write_stdin("Position: for\n\nThe tool wrote this one.\n")
        .assert()
        .success();

    // One appended by hand, exactly as the older convention taught. No id, so
    // nothing can `--ref` it and nothing can answer it.
    let mut body = std::fs::read_to_string(&path).unwrap();
    body.push_str(
        "\n### Position (claude-opus-5#high via claude, 2026-01-01T00:00:00Z)\n\
         \nPosition: against\n\nA hand written block.\n",
    );
    std::fs::write(&path, body).unwrap();

    let summary =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &file, "--json"]),
        );

    // The tally sees both; the graph sees one; the gap is reported rather than
    // left for the reader to notice by subtracting.
    assert_eq!(summary["positions"].as_u64().unwrap(), 2, "{summary}");
    assert_eq!(summary["unplaced"].as_u64().unwrap(), 1, "{summary}");
    assert_eq!(
        summary["unanswered"].as_array().unwrap().len(),
        1,
        "{summary}"
    );

    let text = stdout(repo.arc(&repo.root).args(["journal", "discussion", &file]));
    assert!(
        text.contains("unplaced: 1 position in the file that no event carries"),
        "{text}"
    );
}

/// The file and the event log can disagree in either direction, and each
/// direction is a different fact. Counting was not enough to tell them apart:
/// subtraction clamped one to zero and mislabelled the other as "no id".
#[test]
fn discussion_tells_an_unrecorded_heading_from_a_vanished_one() {
    let repo = Repo::new();
    let out = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "drift",
                "--kind",
                "discussion",
                "--body-file",
                "-",
            ])
            .write_stdin("# Which way?\n"),
    );
    let path = PathBuf::from(out.trim());
    let file = path.file_name().unwrap().to_string_lossy().to_string();

    // A heading that carries an id the log never recorded is still unplaced —
    // the id is not what makes it answerable, the event is.
    let mut body = std::fs::read_to_string(&path).unwrap();
    body.push_str(
        "\n### Position pos-manual (someone via somewhere, 2026-01-01T00:00:00Z)\n\
         \nPosition: for\n\nWritten by hand, id and all.\n",
    );
    std::fs::write(&path, &body).unwrap();

    let summary =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &file, "--json"]),
        );
    assert_eq!(summary["unplaced"].as_u64().unwrap(), 1, "{summary}");
    assert_eq!(summary["detached"].as_u64().unwrap(), 0, "{summary}");
    let text = stdout(repo.arc(&repo.root).args(["journal", "discussion", &file]));
    assert!(text.contains("that no event carries"), "{text}");
    assert!(!text.contains("carries no id"), "{text}");

    // The other direction: the log records a position whose heading is gone.
    repo.arc(&repo.root)
        .args(["journal", "position", &file, "--body-file", "-"])
        .write_stdin("Position: against\n\nRecorded, then edited out.\n")
        .assert()
        .success();
    let recorded = std::fs::read_to_string(&path).unwrap();
    let trimmed: String = recorded
        .lines()
        .filter(|line| !line.starts_with("### Position pos-01"))
        .map(|line| format!("{line}\n"))
        .collect();
    std::fs::write(&path, trimmed).unwrap();

    let summary =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &file, "--json"]),
        );
    assert_eq!(summary["detached"].as_u64().unwrap(), 1, "{summary}");
    let text = stdout(repo.arc(&repo.root).args(["journal", "discussion", &file]));
    assert!(text.contains("no recognized matching heading id"), "{text}");
}

#[test]
fn detached_text_does_not_claim_a_malformed_heading_was_deleted() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "malformed-heading", "# Which way?\n");
    let dir = journal_dir(&repo);
    let path = dir.join(&file);
    let mut body = fs::read_to_string(&path).unwrap();
    body.push_str(
        "\n### Position pos-punct! (someone, 2026-01-01T00:00:00Z)\n\
         \nPosition: for\n\nPresent but malformed.\n",
    );
    fs::write(&path, body).unwrap();

    let mut event = journal_events(&dir).last().unwrap().clone();
    event["event"] = serde_json::json!("position");
    event["position_id"] = serde_json::json!("pos-punct!");
    event.as_object_mut().unwrap().remove("title");
    let events_path = dir.join("events.jsonl");
    let mut events = fs::read_to_string(&events_path).unwrap();
    events.push_str(&serde_json::to_string(&event).unwrap());
    events.push('\n');
    fs::write(events_path, events).unwrap();

    let summary =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &file, "--json"]),
        );
    assert_eq!(summary["positions"], 1, "{summary}");
    assert_eq!(summary["unplaced"], 1, "{summary}");
    assert_eq!(summary["detached"], 1, "{summary}");
    let text = stdout(repo.arc(&repo.root).args(["journal", "discussion", &file]));
    assert!(text.contains("no recognized matching heading id"), "{text}");
    assert!(!text.contains("no longer in the file"), "{text}");
}

/// A wargame is a discussion with more participants, and the thing a discussion
/// could not express is a question only a person can settle. Placement is the
/// design: an opening question settles a premise before anyone argues, a
/// closing question is answered with the argument already in front of it, and
/// there is deliberately no mid-argument placement.
#[test]
fn a_question_carries_its_branches_and_the_answer_picks_one() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "rollout", "# One go, or staged?\n");

    repo.arc(&repo.root)
        .args([
            "journal",
            "question",
            &file,
            "--placement",
            "closing",
            "--option",
            "one-go",
            "--option",
            "staged",
            "--body-file",
            "-",
        ])
        .write_stdin("Only the operator can weigh the rollback appetite.\n")
        .assert()
        .success();
    let question = question_id(&repo, &file);

    // A branch on a question nobody posed is an orphan: it would render under
    // nothing and drop out of every count, so it is refused rather than stored.
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &file,
            "--question",
            "q-nope",
            "--option",
            "one-go",
            "--body-file",
            "-",
        ])
        .write_stdin("Position: for\n\nOrphan.\n")
        .assert()
        .failure();

    // So is an option the question never offered.
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &file,
            "--question",
            &question,
            "--option",
            "sideways",
            "--body-file",
            "-",
        ])
        .write_stdin("Position: for\n\nNot an option.\n")
        .assert()
        .failure();

    for option in ["one-go", "staged"] {
        repo.arc(&repo.root)
            .args([
                "journal",
                "position",
                &file,
                "--question",
                &question,
                "--option",
                option,
                "--body-file",
                "-",
            ])
            .write_stdin("Position: for\n\nArgued on this branch.\n")
            .assert()
            .success();
    }

    // Both branches argued before the answer, which is the point: the choice is
    // made between two explored futures rather than two labels.
    let before = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "discussion", &file, "--json"]),
    );
    let posed = &before["questions"][0];
    assert_eq!(posed["placement"], "closing", "{before}");
    assert!(posed["answered"].is_null(), "{before}");
    for branch in posed["branches"].as_array().unwrap() {
        assert_eq!(branch["positions"].as_u64().unwrap(), 1, "{before}");
    }

    repo.arc(&repo.root)
        .args([
            "journal",
            "answer",
            &file,
            "--question",
            &question,
            "--option",
            "staged",
            "--body-file",
            "-",
        ])
        .write_stdin("Rollback appetite is low.\n")
        .assert()
        .success();

    // The losing branch is not deleted: it is the only record that the
    // alternative was explored rather than never considered.
    let after = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "discussion", &file, "--json"]),
    );
    assert_eq!(
        after["questions"][0]["answered"]["option"], "staged",
        "{after}"
    );
    assert_eq!(
        after["questions"][0]["branches"][0]["positions"]
            .as_u64()
            .unwrap(),
        1,
        "{after}"
    );

    // Answering twice would rewrite a settled decision.
    repo.arc(&repo.root)
        .args([
            "journal",
            "answer",
            &file,
            "--question",
            &question,
            "--option",
            "one-go",
            "--body-file",
            "-",
        ])
        .write_stdin("Changed my mind.\n")
        .assert()
        .failure();

    // Settlement closes every branch, not only the chosen one.
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &file,
            "--question",
            &question,
            "--option",
            "one-go",
            "--body-file",
            "-",
        ])
        .write_stdin("Position: for\n\nToo late.\n")
        .assert()
        .failure();

    let catchup = stdout(repo.arc(&repo.root).args(["catchup", "--journal"]));
    assert!(
        catchup.contains(&format!("asked {question} [closing]")),
        "{catchup}"
    );
    assert!(
        catchup.contains(&format!("answered {question} = staged")),
        "{catchup}"
    );
}

#[test]
fn questions_belong_only_to_discussions() {
    let repo = Repo::new();
    let path = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "plain",
                "--kind",
                "todo",
                "--body-file",
                "-",
            ])
            .write_stdin("# Plain work\n"),
    );
    let file = PathBuf::from(path.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();

    repo.arc(&repo.root)
        .args([
            "journal",
            "question",
            &file,
            "--placement",
            "opening",
            "--option",
            "a",
            "--option",
            "b",
            "--body-file",
            "-",
        ])
        .write_stdin("Not a discussion.\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains("not a discussion"));
}

#[test]
fn a_closing_answer_over_unargued_branches_warns_and_still_counts() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "coverage", "# Which branch?\n");
    repo.arc(&repo.root)
        .args([
            "journal",
            "question",
            &file,
            "--placement",
            "closing",
            "--option",
            "a",
            "--option",
            "b",
            "--body-file",
            "-",
        ])
        .write_stdin("Choose after both branches are explored.\n")
        .assert()
        .success();
    let question = question_id(&repo, &file);

    repo.arc(&repo.root)
        .args([
            "journal",
            "answer",
            &file,
            "--question",
            &question,
            "--option",
            "a",
            "--body-file",
            "-",
        ])
        .write_stdin("Premature.\n")
        .assert()
        .success()
        .stdout(predicates::str::contains(
            "was answered with branches never argued (a, b)",
        ));

    // The answer is real: the reader must not discard it for the same reason
    // the write declined to refuse it. An answer recorded and then dropped on
    // replay is worse than one refused outright, because nothing says so.
    let waiting = stdout(repo.arc(&repo.root).args(["journal", "questions"]));
    assert!(
        waiting.contains("no question is awaiting settlement"),
        "{waiting}"
    );
    let summary = stdout(repo.arc(&repo.root).args(["journal", "discussion", &file]));
    assert!(summary.contains("answered a"), "{summary}");
}

/// A closing question whose branches were all argued is answered without the
/// warning: the advice fires on what was skipped, not on every answer.
#[test]
fn a_closing_answer_over_argued_branches_says_nothing() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "explored", "# Which way?\n");
    repo.arc(&repo.root)
        .args([
            "journal",
            "question",
            &file,
            "--placement",
            "closing",
            "--option",
            "a",
            "--option",
            "b",
            "--body-file",
            "-",
        ])
        .write_stdin("Choose after both branches are explored.\n")
        .assert()
        .success();
    let question = question_id(&repo, &file);
    for option in ["a", "b"] {
        repo.arc(&repo.root)
            .args([
                "journal",
                "position",
                &file,
                "--question",
                &question,
                "--option",
                option,
                "--body-file",
                "-",
            ])
            .write_stdin("Position: for\n\nExplored.\n")
            .assert()
            .success();
    }
    let out = stdout(repo.arc(&repo.root).args([
        "journal",
        "answer",
        &file,
        "--question",
        &question,
        "--option",
        "a",
        "--body-file",
        "-",
    ]));
    assert!(!out.contains("never argued"), "{out}");
}

/// An opening question exists so every participant argues from the same
/// premise. Arguing while it is still open is not refused — the journal is
/// advisory — but it is reported, because nothing else would show it.
#[test]
fn an_opening_question_argued_before_it_is_answered_says_so() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "store", "# Which datastore?\n");
    repo.arc(&repo.root)
        .args([
            "journal",
            "question",
            &file,
            "--placement",
            "opening",
            "--option",
            "postgres",
            "--option",
            "sqlite",
            "--body-file",
            "-",
        ])
        .write_stdin("Settle it before anyone plans against it.\n")
        .assert()
        .success();

    let quiet = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "discussion", &file, "--json"]),
    );
    assert!(
        quiet["questions"][0]["argued_before_answered"].is_null(),
        "{quiet}"
    );

    repo.arc(&repo.root)
        .args(["journal", "position", &file, "--body-file", "-"])
        .write_stdin("Position: for\n\nArgued anyway.\n")
        .assert()
        .success();

    let noisy = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "discussion", &file, "--json"]),
    );
    assert_eq!(
        noisy["questions"][0]["argued_before_answered"], true,
        "{noisy}"
    );
    let text = stdout(repo.arc(&repo.root).args(["journal", "discussion", &file]));
    assert!(text.contains("settle a premise before anyone"), "{text}");
}

#[test]
fn a_handwritten_position_also_marks_an_unanswered_opening_question_as_argued() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "manual-opening", "# Which premise?\n");
    repo.arc(&repo.root)
        .args([
            "journal",
            "question",
            &file,
            "--placement",
            "opening",
            "--option",
            "a",
            "--option",
            "b",
            "--body-file",
            "-",
        ])
        .write_stdin("Settle first.\n")
        .assert()
        .success();

    let path = journal_dir(&repo).join(&file);
    let mut body = fs::read_to_string(&path).unwrap();
    body.push_str("\n### Position (handwritten)\n\nPosition: for\n\nAlready argued.\n");
    fs::write(path, body).unwrap();

    let summary =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &file, "--json"]),
        );
    assert_eq!(
        summary["questions"][0]["argued_before_answered"], true,
        "{summary}"
    );
}

#[test]
fn semantically_invalid_answer_events_are_reported_and_ignored() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "invalid-answer", "# Which option?\n");
    repo.arc(&repo.root)
        .args([
            "journal",
            "question",
            &file,
            "--placement",
            "opening",
            "--option",
            "a",
            "--option",
            "b",
            "--body-file",
            "-",
        ])
        .write_stdin("Choose one.\n")
        .assert()
        .success();
    let question = question_id(&repo, &file);
    let dir = journal_dir(&repo);
    let path = dir.join("events.jsonl");
    let mut lines = fs::read_to_string(&path).unwrap();
    let mut event = journal_events(&dir).last().unwrap().clone();
    event["event"] = serde_json::json!("answer");
    event["option"] = serde_json::json!("sideways");
    event.as_object_mut().unwrap().remove("placement");
    event.as_object_mut().unwrap().remove("options");
    lines.push_str(&serde_json::to_string(&event).unwrap());
    lines.push('\n');
    fs::write(path, lines).unwrap();

    let doctor = stdout_any_status(repo.arc(&repo.root).args(["journal", "doctor"]));
    assert!(doctor.contains("invalid-question-state"), "{doctor}");
    let emitted = stdout(repo.arc(&repo.root).args(["journal", "events"]));
    assert!(!emitted.contains("sideways"), "{emitted}");
    let summary =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &file, "--json"]),
        );
    assert_eq!(summary["questions"][0]["id"], question, "{summary}");
    assert!(summary["questions"][0]["answered"].is_null(), "{summary}");
}

#[test]
fn visible_question_blocks_without_events_are_reported_and_guard_state() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "interrupted-question", "# Interrupted?\n");
    repo.arc(&repo.root)
        .args([
            "journal",
            "question",
            &file,
            "--placement",
            "opening",
            "--option",
            "a",
            "--option",
            "b",
            "--body-file",
            "-",
        ])
        .write_stdin("Choose.\n")
        .assert()
        .success();
    let recorded = question_id(&repo, &file);
    let path = journal_dir(&repo).join(&file);
    let mut artifact = fs::read_to_string(&path).unwrap();
    artifact.push_str(&format!(
        "\n### Question q-interrupted (opening, 2026-01-01T00:00:00Z) — x | y\n\nVisible only.\n\n### Answer {recorded} = a (human, 2026-01-01T00:00:01Z)\n\nVisible only.\n"
    ));
    fs::write(&path, artifact).unwrap();

    let summary =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &file, "--json"]),
        );
    assert_eq!(
        summary["unrecorded_question_blocks"],
        serde_json::json!(["q-interrupted"]),
        "{summary}"
    );
    assert_eq!(
        summary["unrecorded_answer_blocks"],
        serde_json::json!([recorded.clone()]),
        "{summary}"
    );
    repo.arc(&repo.root)
        .args(["journal", "doctor"])
        .assert()
        .failure()
        .stdout(predicates::str::contains("unrecorded-question-block"))
        .stdout(predicates::str::contains("unrecorded-answer-block"));
    repo.arc(&repo.root)
        .args([
            "journal",
            "answer",
            &file,
            "--question",
            &recorded,
            "--option",
            "a",
            "--body-file",
            "-",
        ])
        .write_stdin("Do not duplicate.\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains("visible answer block"));
}

#[test]
fn concurrent_answers_settle_a_question_once() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "answer-race", "# Settle once?\n");
    repo.arc(&repo.root)
        .args([
            "journal",
            "question",
            &file,
            "--placement",
            "opening",
            "--option",
            "a",
            "--option",
            "b",
            "--body-file",
            "-",
        ])
        .write_stdin("One answer only.\n")
        .assert()
        .success();
    let question = question_id(&repo, &file);
    let body = repo.home.join("answer.md");
    fs::write(&body, "Settled.\n").unwrap();
    let body = body.to_string_lossy().to_string();

    let mut children = Vec::new();
    for index in 0..16 {
        let option = if index % 2 == 0 { "a" } else { "b" };
        children.push(spawn_arc(
            &repo,
            &repo.root,
            &[
                "journal",
                "answer",
                &file,
                "--question",
                &question,
                "--option",
                option,
                "--body-file",
                &body,
            ],
        ));
    }
    let successes = children
        .into_iter()
        .map(|child| child.wait_with_output().unwrap().status.success())
        .filter(|success| *success)
        .count();
    assert_eq!(successes, 1);

    let answers = journal_events(&journal_dir(&repo))
        .into_iter()
        .filter(|event| event["event"] == "answer")
        .count();
    assert_eq!(answers, 1);
}

/// A question needs a real choice, and there is no mid-argument placement: a
/// question that blocks in the middle makes the caller monitor a run they
/// delegated.
#[test]
fn a_question_needs_two_options_and_one_of_two_placements() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "shape", "# Which shape?\n");
    for args in [
        vec!["--placement", "opening", "--option", "only"],
        vec!["--placement", "mid", "--option", "a", "--option", "b"],
        vec![
            "--placement",
            "closing",
            "--option",
            "same",
            "--option",
            "same",
        ],
    ] {
        let mut cmd = repo.arc(&repo.root);
        cmd.args(["journal", "question", &file]);
        cmd.args(&args);
        cmd.args(["--body-file", "-"]);
        cmd.write_stdin("Body.\n").assert().failure();
    }
}

fn discussion_named(repo: &Repo, topic: &str, body: &str) -> String {
    let out = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                topic,
                "--kind",
                "discussion",
                "--body-file",
                "-",
            ])
            .write_stdin(body.to_string()),
    );
    PathBuf::from(out.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string()
}

/// The position ids in one `discussion --json` round, in the order the view
/// reports them.
fn round_position_ids(round: &serde_json::Value) -> Vec<String> {
    round["positions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|position| position["id"].as_str().unwrap().to_string())
        .collect()
}

fn question_id(repo: &Repo, file: &str) -> String {
    let summary = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "discussion", file, "--json"]),
    );
    summary["questions"][0]["id"].as_str().unwrap().to_string()
}

#[test]
fn fr_alias_files_the_same_artifact_as_journal_note() {
    let repo = Repo::new();
    repo.arc(&repo.root)
        .args(["fr", "aliased-proposal", "--body-file", "-"])
        .write_stdin("A proposal filed through the alias.\n")
        .assert()
        .success();

    let dir = journal_dir(&repo);
    let filed = fs::read_dir(&dir)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .find(|name| name.contains("aliased-proposal"))
        .expect("the alias writes an artifact");
    assert!(filed.ends_with("-feature-request.md"), "{filed}");

    let open = stdout(repo.arc(&repo.root).args(["journal", "open"]));
    assert!(
        open.contains("-aliased-proposal-feature-request.md ("),
        "{open}"
    );
}

#[test]
fn journal_latest_resolves_newest_by_topic_and_honors_a_kind_filter() {
    let repo = Repo::new();
    let hot = journal_dir(&repo);
    fs::create_dir_all(&hot).unwrap();
    fs::write(
        hot.join("20260101T000000Z-deploy-handoff.md"),
        "# First handoff\n",
    )
    .unwrap();
    fs::write(
        hot.join("20260101T000100Z-deploy-handoff.md"),
        "# Second handoff\n",
    )
    .unwrap();
    fs::write(
        hot.join("20260101T000200Z-deploy-conclusion.md"),
        "# Deploy conclusion\n",
    )
    .unwrap();
    // A neighbouring topic sharing the prefix must never be mistaken for it.
    fs::write(
        hot.join("20260101T000300Z-deploy-rollback-handoff.md"),
        "# Rollback handoff\n",
    )
    .unwrap();

    let newest = stdout(
        repo.arc(&repo.root)
            .args(["journal", "show", "--latest", "deploy"]),
    );
    assert_eq!(newest, "# Deploy conclusion\n");

    let handoff = stdout(
        repo.arc(&repo.root)
            .args(["journal", "show", "--latest", "deploy", "--kind", "handoff"]),
    );
    assert_eq!(handoff, "# Second handoff\n");

    let value: serde_json::Value = serde_json::from_str(&stdout(repo.arc(&repo.root).args([
        "journal", "show", "--latest", "deploy", "--kind", "handoff", "--json",
    ])))
    .unwrap();
    assert_eq!(value["schema"], "arc-journal-latest/1");
    assert_eq!(value["file"], "20260101T000100Z-deploy-handoff.md");
    assert_eq!(value["topic"], "deploy");
    assert_eq!(value["kind"], "handoff");
    assert_eq!(value["timestamp"], "20260101T000100Z");
    assert_eq!(value["storage"], "hot");
    assert_eq!(value["heading"], "# Second handoff");
    assert_eq!(value["body"], "# Second handoff\n");
}

#[test]
fn journal_latest_falls_back_to_cold_storage_and_reports_a_missing_topic() {
    let repo = Repo::new();
    let hot = journal_dir(&repo);
    fs::create_dir_all(&hot).unwrap();
    let name = "20260101T000000Z-retired-note.md";
    fs::write(hot.join(name), "# Retired\n").unwrap();
    repo.arc(&repo.root)
        .args(["journal", "archive", name])
        .assert()
        .success();

    let value: serde_json::Value = serde_json::from_str(&stdout(
        repo.arc(&repo.root)
            .args(["journal", "show", "--latest", "retired", "--json"]),
    ))
    .unwrap();
    assert_eq!(value["storage"], "cold");
    assert_eq!(value["file"], name);

    repo.arc(&repo.root)
        .args(["journal", "show", "--latest", "never-filed"])
        .assert()
        .failure()
        .stderr(predicates::prelude::predicate::str::contains(
            "no artifact under topic \"never-filed\"",
        ));
}

/// File one artifact with one filing event, in the order the tests call them,
/// so a same-second fixture's recording order is the test's own. All events
/// carry one timestamp, which is the tie being tested.
fn record_artifact(dir: &Path, name: &str, body: &str, event: &str, supersedes: Option<&str>) {
    fs::write(dir.join(name), body).unwrap();
    let mut entry = serde_json::json!({
        "schema": "journal-events/1",
        "ts": "2026-01-01T00:00:00Z",
        "harness": "test",
        "session": "session-a",
        "topic": "same-second",
        "event": event,
        "file": name,
    });
    if let Some(source) = supersedes {
        entry["supersedes"] = serde_json::json!(source);
    }
    let path = dir.join("events.jsonl");
    let mut log = fs::read_to_string(&path).unwrap_or_default();
    log.push_str(&format!("{entry}\n"));
    fs::write(path, log).unwrap();
}

#[test]
fn journal_latest_prefers_a_same_second_successor() {
    let repo = Repo::new();
    let hot = journal_dir(&repo);
    fs::create_dir_all(&hot).unwrap();
    let plan = "20260101T000000Z-deploy-plan.md";
    let later = "20260101T000000Z-deploy-later.md";
    let successor = "20260101T000000Z-deploy-plan-2.md";
    record_artifact(&hot, plan, "# Old plan\n", "note", None);
    record_artifact(
        &hot,
        later,
        &format!("supersedes: {plan}\n\n# Parked\n"),
        "transition",
        Some(plan),
    );
    record_artifact(
        &hot,
        successor,
        &format!("supersedes: {later}\n\n# New plan\n"),
        "transition",
        Some(later),
    );

    let value = json_stdout(repo.arc(&repo.root).args([
        "journal", "show", "--latest", "deploy", "--kind", "plan", "--json",
    ]));
    assert_eq!(value["file"], successor);
    assert_eq!(
        value["body"],
        "supersedes: 20260101T000000Z-deploy-later.md\n\n# New plan\n"
    );

    let value = json_stdout(repo.arc(&repo.root).args([
        "journal", "show", "--latest", "deploy", "--kind", "later", "--json",
    ]));
    assert_eq!(value["file"], later);
    assert_eq!(
        value["body"],
        "supersedes: 20260101T000000Z-deploy-plan.md\n\n# Parked\n"
    );

    // Without a kind the terminal successor answers for the topic as well.
    let value = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "show", "--latest", "deploy", "--json"]),
    );
    assert_eq!(value["file"], successor);
}

#[test]
fn journal_latest_same_second_without_a_relation_uses_recording_order() {
    let repo = Repo::new();
    let hot = journal_dir(&repo);
    fs::create_dir_all(&hot).unwrap();
    let first = "20260101T000000Z-notes-todo.md";
    let second = "20260101T000000Z-notes-todo-2.md";
    record_artifact(&hot, first, "# First\n", "note", None);
    record_artifact(&hot, second, "# Second\n", "note", None);

    let value = json_stdout(repo.arc(&repo.root).args([
        "journal", "show", "--latest", "notes", "--kind", "todo", "--json",
    ]));
    assert_eq!(value["file"], second);
    assert_eq!(value["body"], "# Second\n");
}

#[test]
fn journal_latest_does_not_order_by_filename_suffix() {
    let repo = Repo::new();
    let hot = journal_dir(&repo);
    fs::create_dir_all(&hot).unwrap();
    // The suffixed artifact is recorded first; recording order still answers
    // with the bare name recorded after it.
    let suffixed = "20260101T000000Z-notes-todo-2.md";
    let bare = "20260101T000000Z-notes-todo.md";
    record_artifact(&hot, suffixed, "# Suffixed\n", "note", None);
    record_artifact(&hot, bare, "# Bare\n", "note", None);

    let value = json_stdout(repo.arc(&repo.root).args([
        "journal", "show", "--latest", "notes", "--kind", "todo", "--json",
    ]));
    assert_eq!(value["file"], bare);
    assert_eq!(value["body"], "# Bare\n");
}

#[test]
fn journal_latest_hot_beats_cold_when_both_hold_a_match() {
    let repo = Repo::new();
    let hot = journal_dir(&repo);
    let cold = PathBuf::from(format!("{}-archive", hot.display()));
    fs::create_dir_all(&hot).unwrap();
    fs::create_dir_all(&cold).unwrap();
    let hot_file = "20260101T000000Z-both-note.md";
    record_artifact(&hot, hot_file, "# Hot\n", "note", None);
    fs::write(cold.join("20260101T000000Z-both-note-2.md"), "# Cold\n").unwrap();

    let value = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "show", "--latest", "both", "--json"]),
    );
    assert_eq!(value["file"], hot_file);
    assert_eq!(value["storage"], "hot");
    assert_eq!(value["body"], "# Hot\n");
}

#[test]
fn consume_refuses_while_a_question_is_unanswered_and_relents_once_settled() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "shape", "# Which shape?\n");
    repo.arc(&repo.root)
        .args([
            "journal",
            "question",
            &file,
            "--placement",
            "closing",
            "--option",
            "paths",
            "--option",
            "properties",
            "--body-file",
            "-",
        ])
        .write_stdin("Paths or properties?\n")
        .assert()
        .success();
    let question = question_id(&repo, &file);

    repo.arc(&repo.root)
        .args(["journal", "consume", &file, "--outcome", "discarded"])
        .assert()
        .failure()
        .stderr(predicates::prelude::predicate::str::contains(
            "1 unanswered question",
        ))
        .stderr(predicates::prelude::predicate::str::contains(&question));

    // The escape exists, and says so.
    repo.arc(&repo.root)
        .args([
            "journal",
            "consume",
            &file,
            "--outcome",
            "discarded",
            "--drop-questions",
            "--note",
            "re-filed as its own discussion",
        ])
        .assert()
        .success();
}

#[test]
fn consume_is_unaffected_by_a_question_that_was_answered() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "settled", "# Settled?\n");
    repo.arc(&repo.root)
        .args([
            "journal",
            "question",
            &file,
            "--placement",
            "opening",
            "--option",
            "yes",
            "--option",
            "no",
            "--body-file",
            "-",
        ])
        .write_stdin("Well?\n")
        .assert()
        .success();
    let question = question_id(&repo, &file);
    repo.arc(&repo.root)
        .args([
            "journal",
            "answer",
            &file,
            "--question",
            &question,
            "--option",
            "yes",
            "--body-file",
            "-",
        ])
        .write_stdin("Yes.\n")
        .assert()
        .success();

    repo.arc(&repo.root)
        .args(["journal", "consume", &file, "--outcome", "discarded"])
        .assert()
        .success();
}

#[test]
fn begin_from_journal_warns_about_an_unanswered_question_but_opens_the_change() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "promoted", "# Promote me\n");
    repo.arc(&repo.root)
        .args([
            "journal",
            "question",
            &file,
            "--placement",
            "closing",
            "--option",
            "a",
            "--option",
            "b",
            "--body-file",
            "-",
        ])
        .write_stdin("A or B?\n")
        .assert()
        .success();
    let question = question_id(&repo, &file);

    repo.arc(&repo.root)
        .args(["begin", "promoted-work", "--from-journal", &file])
        .assert()
        .success()
        .stderr(predicates::prelude::predicate::str::contains(
            "unanswered question",
        ))
        .stderr(predicates::prelude::predicate::str::contains(&question));
}

/// A stray closing fence — a lone ``` with no opener, which a model emits
/// readily — opened a fence that never closed, so every position heading
/// after it was skipped. The stance tally, which is what a reader uses to
/// judge whether a question has been argued, quietly reported the smaller
/// number. One participant's malformed Markdown must not hide another's.
#[test]
fn an_unclosed_fence_in_one_position_does_not_swallow_the_positions_after_it() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "fencing", "# Fencing\n");
    for (actor, body) in [
        (
            "first",
            "Position: for\n\nAn argument that ends with a stray fence.\n\n```\n",
        ),
        ("second", "Position: against\n\nA plain argument.\n"),
        ("third", "Position: amend\n\nAnother plain argument.\n"),
    ] {
        repo.arc(&repo.root)
            .env("ARC_ACTOR", actor)
            .args(["journal", "position", &file, "--body-file", "-"])
            .write_stdin(body)
            .assert()
            .success();
    }

    let text = stdout(repo.arc(&repo.root).args(["journal", "discussion", &file]));
    assert!(
        text.contains("positions: 3 — for 1, against 1, amend 1"),
        "{text}"
    );
    assert!(!text.contains("detached:"), "{text}");
}

/// The guard is narrow on purpose: a fenced block quoting the conventions is
/// prose, and the scaffold that teaches the stance line is exactly such a
/// quote. Only a heading carrying a recorded id ends a block early.
#[test]
fn a_fenced_example_position_heading_stays_prose() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "quoting", "# Quoting\n");
    repo.arc(&repo.root)
        .args(["journal", "position", &file, "--body-file", "-"])
        .write_stdin(
            "Position: for\n\nHow to file one:\n\n```\n### Position\nPosition: against\n```\n\nThat block is an example.\n",
        )
        .assert()
        .success();

    let text = stdout(repo.arc(&repo.root).args(["journal", "discussion", &file]));
    assert!(text.contains("positions: 1 — for 1, against 0"), "{text}");
    assert!(!text.contains("detached:"), "{text}");
}

/// arc records that a question is waiting; it never asks. The queue is what
/// an agent reads to raise it through its own harness prompt, so it must
/// carry the options and the branches already argued.
#[test]
fn journal_questions_lists_what_is_waiting_on_a_person_with_its_branches() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "shape", "# Which shape?\n");
    repo.arc(&repo.root)
        .args([
            "journal",
            "question",
            &file,
            "--placement",
            "opening",
            "--option",
            "paths",
            "--option",
            "properties",
            "--body-file",
            "-",
        ])
        .write_stdin("Paths or properties?\n")
        .assert()
        .success();
    let question = question_id(&repo, &file);
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &file,
            "--body-file",
            "-",
            "--question",
            &question,
            "--option",
            "paths",
        ])
        .write_stdin("Position: for\n\nPaths are declarable.\n")
        .assert()
        .success();

    let text = stdout(repo.arc(&repo.root).args(["journal", "questions"]));
    assert!(text.contains("questions awaiting settlement (1)"), "{text}");
    assert!(!text.contains("waiting on a person"), "{text}");
    assert!(text.contains("- paths (1 argued)"), "{text}");
    assert!(text.contains("- properties (0 argued)"), "{text}");

    let value = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "questions", "--json"]),
    );
    assert_eq!(value["schema"], "arc-journal-questions/4");
    assert_eq!(value["questions"][0]["question"], question.as_str());
    assert_eq!(value["questions"][0]["placement"], "opening");
    assert_eq!(value["questions"][0]["heading"], "Paths or properties?");
    assert_eq!(value["questions"][0]["options"][1]["option"], "properties");
    assert_eq!(value["questions"][0]["options"][1]["positions"], 0);

    // The one signal that needs a person is reported where a cold session
    // orients, not only where somebody thought to look for it.
    let catchup = stdout(repo.arc(&repo.root).args(["catchup"]));
    assert!(catchup.contains("awaiting settlement (1)"), "{catchup}");
    assert!(catchup.contains(&question), "{catchup}");
}

/// Pose a closing question offering `options` on `file` and return its id.
fn pose_choice(repo: &Repo, file: &str, options: &[&str]) -> String {
    let mut cmd = repo.arc(&repo.root);
    cmd.args(["journal", "question", file, "--placement", "closing"]);
    for option in options {
        cmd.args(["--option", option]);
    }
    cmd.args(["--body-file", "-"])
        .write_stdin(format!("{}?\n", options.join(" or ")))
        .assert()
        .success();
    question_ids(repo, file).pop().unwrap()
}

/// File a suggestion with a declared model, so the identity it records is
/// predictable.
fn suggest_option(
    repo: &Repo,
    file: &str,
    question: &str,
    option: &str,
    reason: &str,
    model: &str,
) {
    let body = repo.home.join(format!("suggestion-{option}.md"));
    fs::write(&body, format!("{reason}\n")).unwrap();
    repo.arc(&repo.root)
        .env("ARC_MODEL", model)
        .args([
            "journal",
            "suggest",
            file,
            "--question",
            question,
            "--option",
            option,
            "--body-file",
            body.to_str().unwrap(),
        ])
        .assert()
        .success();
}

/// A suggestion is input to a decision: it shows beside the question without
/// settling it or moving the tally.
#[test]
fn journal_suggest_leaves_the_question_open_and_moves_no_tally() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "advice", "# Advice?\n");
    let question = pose_choice(&repo, &file, &["paths", "properties"]);
    let before = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "discussion", &file, "--json"]),
    );

    suggest_option(
        &repo,
        &file,
        &question,
        "paths",
        "Paths are declarable.",
        "kimi-k3#high",
    );

    let queue = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "questions", "--json"]),
    );
    assert_eq!(queue["schema"], "arc-journal-questions/4");
    let rows = queue["questions"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "{queue}");
    let suggestions = rows[0]["suggestions"].as_array().unwrap();
    assert_eq!(suggestions.len(), 1, "{queue}");
    assert_eq!(suggestions[0]["option"], "paths");
    assert_eq!(suggestions[0]["model"], "kimi-k3#high");
    assert_eq!(suggestions[0]["by"], "kimi-k3#high via test");
    assert_eq!(suggestions[0]["note"], "Paths are declarable.");
    assert!(suggestions[0]["at"].is_string(), "{queue}");

    let after = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "discussion", &file, "--json"]),
    );
    assert_eq!(after["schema"], "journal-discussion/5");
    assert_eq!(before["positions"], after["positions"]);
    assert_eq!(before["stances"], after["stances"]);
    assert_eq!(after["questions"][0]["suggestions"][0]["option"], "paths");

    let text = stdout(repo.arc(&repo.root).args(["journal", "questions"]));
    assert!(
        text.contains("suggested: paths by kimi-k3#high via test"),
        "{text}"
    );
    let text = stdout(repo.arc(&repo.root).args(["journal", "discussion", &file]));
    assert!(
        text.contains("suggested: paths by kimi-k3#high via test"),
        "{text}"
    );

    let doctor = json_stdout(repo.arc(&repo.root).args(["journal", "doctor", "--json"]));
    assert!(
        doctor["problems"].as_array().unwrap().is_empty(),
        "{doctor}"
    );
}

/// Two suggestions from different identities both show, oldest first.
#[test]
fn two_suggestions_from_different_identities_both_show() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "two-voices", "# Whose advice?\n");
    let question = pose_choice(&repo, &file, &["paths", "properties"]);
    suggest_option(
        &repo,
        &file,
        &question,
        "paths",
        "Paths are declarable.",
        "kimi-k3#high",
    );
    suggest_option(
        &repo,
        &file,
        &question,
        "properties",
        "Properties carry better.",
        "gpt-6#medium",
    );

    let queue = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "questions", "--json"]),
    );
    let suggestions = queue["questions"][0]["suggestions"].as_array().unwrap();
    assert_eq!(suggestions.len(), 2, "{queue}");
    assert_eq!(suggestions[0]["option"], "paths");
    assert_eq!(suggestions[0]["model"], "kimi-k3#high");
    assert_eq!(suggestions[1]["option"], "properties");
    assert_eq!(suggestions[1]["model"], "gpt-6#medium");
}

/// A suggestion must name one of the question's options.
#[test]
fn journal_suggest_refuses_an_option_the_question_never_offered() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "off-menu-advice", "# Off menu?\n");
    let question = pose_choice(&repo, &file, &["paths", "properties"]);
    let body = repo.home.join("reason.md");
    fs::write(&body, "Neither.\n").unwrap();

    repo.arc(&repo.root)
        .args([
            "journal",
            "suggest",
            &file,
            "--question",
            &question,
            "--option",
            "something-else",
            "--body-file",
            body.to_str().unwrap(),
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("is not one of the options"));
}

/// A suggestion on an answered question is refused: it cannot be live input to
/// a decision already made.
#[test]
fn journal_suggest_after_an_answer_is_refused() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "late-advice", "# Too late?\n");
    let question = pose_choice(&repo, &file, &["paths", "properties"]);
    repo.arc(&repo.root)
        .args([
            "journal",
            "answer",
            &file,
            "--question",
            &question,
            "--option",
            "paths",
            "--body-file",
            "-",
        ])
        .write_stdin("Paths win.\n")
        .assert()
        .success();

    let body = repo.home.join("reason.md");
    fs::write(&body, "Properties would too.\n").unwrap();
    repo.arc(&repo.root)
        .args([
            "journal",
            "suggest",
            &file,
            "--question",
            &question,
            "--option",
            "properties",
            "--body-file",
            body.to_str().unwrap(),
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("already answered"));
}

/// An answer that leaves a standing suggestion behind says so; one that
/// follows it says nothing.
#[test]
fn journal_answer_names_a_departure_from_a_standing_suggestion() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "departure", "# Advice or not?\n");
    let first = pose_choice(&repo, &file, &["paths", "properties"]);
    suggest_option(
        &repo,
        &file,
        &first,
        "properties",
        "Properties carry better.",
        "kimi-k3#high",
    );
    let output = repo
        .arc(&repo.root)
        .args([
            "journal",
            "answer",
            &file,
            "--question",
            &first,
            "--option",
            "paths",
            "--body-file",
            "-",
        ])
        .write_stdin("Paths anyway.\n")
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        text.contains("departing from standing suggestions"),
        "{text}"
    );
    assert!(
        text.contains("properties by kimi-k3#high via test"),
        "{text}"
    );

    let second = pose_choice(&repo, &file, &["paths", "properties"]);
    suggest_option(
        &repo,
        &file,
        &second,
        "paths",
        "Paths are declarable.",
        "gpt-6#medium",
    );
    let output = repo
        .arc(&repo.root)
        .args([
            "journal",
            "answer",
            &file,
            "--question",
            &second,
            "--option",
            "paths",
            "--body-file",
            "-",
        ])
        .write_stdin("Paths win.\n")
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        !text.contains("departing from standing suggestions"),
        "{text}"
    );
}

/// Answered questions leave the queue, so it reports what is outstanding
/// rather than what was ever asked.
#[test]
fn an_answered_question_leaves_the_waiting_queue() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "settled", "# Settled?\n");
    repo.arc(&repo.root)
        .args([
            "journal",
            "question",
            &file,
            "--placement",
            "opening",
            "--option",
            "yes",
            "--option",
            "no",
            "--body-file",
            "-",
        ])
        .write_stdin("Well?\n")
        .assert()
        .success();
    let question = question_id(&repo, &file);
    repo.arc(&repo.root)
        .args([
            "journal",
            "answer",
            &file,
            "--question",
            &question,
            "--option",
            "yes",
            "--body-file",
            "-",
        ])
        .write_stdin("Yes.\n")
        .assert()
        .success();

    let text = stdout(repo.arc(&repo.root).args(["journal", "questions"]));
    assert!(
        text.contains("no question is awaiting settlement"),
        "{text}"
    );
    assert!(!stdout(repo.arc(&repo.root).args(["catchup"])).contains("waiting on a person"));
}

/// Every harness prompt offers a free-text path, so an answer none of the
/// options expressed has to be recordable — and recorded as one, because
/// "the answerer rejected the menu" is a different fact from "the answerer
/// chose an option", and it says the question was framed wrong.
#[test]
fn an_answer_outside_the_offered_options_settles_the_question_and_says_so() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "offmenu", "# Which one?\n");
    repo.arc(&repo.root)
        .args([
            "journal",
            "question",
            &file,
            "--placement",
            "opening",
            "--option",
            "a",
            "--option",
            "b",
            "--body-file",
            "-",
        ])
        .write_stdin("A or B?\n")
        .assert()
        .success();
    let question = question_id(&repo, &file);

    // A typo in an option is refused, so it can never look like a decision.
    repo.arc(&repo.root)
        .args([
            "journal",
            "answer",
            &file,
            "--question",
            &question,
            "--option",
            "bb",
            "--body-file",
            "-",
        ])
        .write_stdin("Typo.\n")
        .assert()
        .failure()
        .stderr(predicates::prelude::predicate::str::contains(
            "pass --other to answer outside them",
        ));

    repo.arc(&repo.root)
        .args([
            "journal",
            "answer",
            &file,
            "--question",
            &question,
            "--other",
            "neither: do C instead",
            "--body-file",
            "-",
        ])
        .write_stdin("Both options assume the wrong premise.\n")
        .assert()
        .success();

    let recorded = journal_events(&journal_dir(&repo))
        .into_iter()
        .rfind(|event| event["event"] == "answer")
        .unwrap();
    assert_eq!(recorded["option"], "neither: do C instead");
    assert_eq!(recorded["off_menu"], true);

    let body = stdout(repo.arc(&repo.root).args(["journal", "show", &file]));
    assert!(
        body.contains("(none offered) neither: do C instead"),
        "{body}"
    );
    // It settled the question like any other answer.
    assert!(stdout(repo.arc(&repo.root).args(["journal", "questions"]))
        .contains("no question is awaiting settlement"));
}

/// Exactly one of the two paths, and an off-menu answer has to say something.
#[test]
fn an_answer_needs_exactly_one_of_option_or_other() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "exclusive", "# Which?\n");
    repo.arc(&repo.root)
        .args([
            "journal",
            "question",
            &file,
            "--placement",
            "opening",
            "--option",
            "a",
            "--option",
            "b",
            "--body-file",
            "-",
        ])
        .write_stdin("A or B?\n")
        .assert()
        .success();
    let question = question_id(&repo, &file);
    for (args, expected) in [
        (vec!["--option", "a", "--other", "c"], "cannot be used with"),
        (vec!["--other", "   "], "must say what the answer is"),
        (
            vec!["--other", "first line\nsecond line"],
            "must be a single line",
        ),
        (vec![], "required"),
    ] {
        let mut cmd = repo.arc(&repo.root);
        cmd.args(["journal", "answer", &file, "--question", &question]);
        cmd.args(&args);
        cmd.args(["--body-file", "-"]);
        cmd.write_stdin("Body.\n")
            .assert()
            .failure()
            .stderr(predicates::prelude::predicate::str::contains(expected));
    }
}

/// A kind's own verb and `note --kind` are the same write. The subcommand
/// exists so the closed set is legible from `--help` rather than from a
/// flag's value enum — not so a second code path can drift from the first.
#[test]
fn a_kind_subcommand_and_note_kind_produce_the_same_artifact_and_event() {
    let repo = Repo::new();
    repo.arc(&repo.root)
        .args(["journal", "todo", "by-verb", "--body-file", "-"])
        .write_stdin("# Same heading\n\nSame body.\n")
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "journal",
            "note",
            "by-flag",
            "--kind",
            "todo",
            "--body-file",
            "-",
        ])
        .write_stdin("# Same heading\n\nSame body.\n")
        .assert()
        .success();

    let dir = journal_dir(&repo);
    let read = |topic: &str| {
        let name = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .find(|name| name.contains(topic))
            .unwrap_or_else(|| panic!("no artifact for {topic}"));
        assert!(name.ends_with("-todo.md"), "{name}");
        fs::read_to_string(dir.join(&name)).unwrap()
    };
    assert_eq!(read("by-verb"), read("by-flag"));

    // Both writes emit the same event shape; the kind rides in the filename.
    let events = journal_events(&dir);
    let files: Vec<&str> = events
        .iter()
        .filter(|event| event["event"] == "note")
        .filter_map(|event| event["file"].as_str())
        .collect();
    assert_eq!(files.len(), 2, "{events:?}");
    assert!(
        files.iter().all(|file| file.ends_with("-todo.md")),
        "{files:?}"
    );
}

/// `note` keeps working with no `--kind`, so the canonical form did not
/// become mandatory when the verbs landed.
#[test]
fn note_without_a_kind_still_writes_a_note() {
    let repo = Repo::new();
    repo.arc(&repo.root)
        .args(["journal", "note", "plain", "--body-file", "-"])
        .write_stdin("A note.\n")
        .assert()
        .success();
    let listed = stdout(repo.arc(&repo.root).args(["journal", "list"]));
    assert!(listed.contains("-plain-note.md  "), "{listed}");
}

/// Opening a discussion via `arc journal discussion <topic>` or
/// `arc journal note <topic> --kind discussion` both carry the default
/// `discussion` scaffold.
#[test]
fn discussion_has_no_write_subcommand_and_keeps_its_scaffold() {
    let repo = Repo::new();
    let created = stdout(
        repo.arc(&repo.root)
            .args(["journal", "discussion", "some-topic", "--body-file", "-"])
            .write_stdin("body\n"),
    );
    let created_body = fs::read_to_string(created.trim()).unwrap();
    assert!(
        created_body.contains("Position:"),
        "scaffold missing: {created_body}"
    );

    repo.arc(&repo.root)
        .args([
            "journal",
            "note",
            "argued",
            "--kind",
            "discussion",
            "--body-file",
            "-",
        ])
        .write_stdin("The proposal.\n")
        .assert()
        .success();
    let dir = journal_dir(&repo);
    let name = fs::read_dir(&dir)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .find(|name| name.contains("argued"))
        .unwrap();
    let body = fs::read_to_string(dir.join(name)).unwrap();
    assert!(body.contains("Position:"), "scaffold missing: {body}");
}

/// `arc fr` forwards strictly, so the contract has one owner.
#[test]
fn the_fr_alias_matches_the_feature_request_verb() {
    let repo = Repo::new();
    for (topic, args) in [
        ("via-alias", vec!["fr", "via-alias"]),
        ("via-verb", vec!["journal", "feature-request", "via-verb"]),
    ] {
        let mut cmd = repo.arc(&repo.root);
        cmd.args(&args);
        cmd.args(["--body-file", "-"]);
        cmd.write_stdin("A proposal.\n").assert().success();
        let _ = topic;
    }
    let open = stdout(repo.arc(&repo.root).args(["journal", "open"]));
    assert!(open.contains("-via-alias-feature-request.md ("), "{open}");
    assert!(open.contains("-via-verb-feature-request.md ("), "{open}");
}

/// Somebody holding a topic rather than a filename is one command from the
/// answer, so `show` names it instead of teaching the grammar and stopping.
#[test]
fn journal_show_given_a_topic_points_at_latest() {
    let repo = Repo::new();
    repo.arc(&repo.root)
        .args(["journal", "show", "some-topic"])
        .assert()
        .failure()
        .stderr(predicates::prelude::predicate::str::contains(
            "arc journal show --latest some-topic",
        ));
    // A string that is neither keeps the grammar error, which is the useful
    // one when the argument was meant to be a filename.
    repo.arc(&repo.root)
        .args(["journal", "show", "Not A Topic.md"])
        .assert()
        .failure()
        .stderr(predicates::prelude::predicate::str::contains(
            "<timestamp>-<topic>-<kind>.md",
        ));
}

/// A journal artifact is append-only, so a caller choosing between
/// `--scaffold`, a kind's default, and `--no-scaffold` was guessing at
/// something it could not undo. The listing answers all three questions.
#[test]
fn journal_scaffolds_lists_names_kind_defaults_and_prints_one() {
    let repo = Repo::new();
    let text = stdout(repo.arc(&repo.root).args(["journal", "scaffolds"]));
    for name in ["sol-low", "sol-high", "reviewer", "bounded", "discussion"] {
        assert!(text.contains(name), "missing {name}:\n{text}");
    }
    assert!(text.contains("--kind discussion"), "{text}");
    assert!(
        text.contains("every other kind records the body alone"),
        "{text}"
    );

    let body = stdout(
        repo.arc(&repo.root)
            .args(["journal", "scaffolds", "--show", "discussion"]),
    );
    assert!(body.contains("Position:"), "{body}");
    // What `--show` prints is what a write would add, not a paraphrase: an
    // empty body leaves the template with its slot line dropped.
    repo.arc(&repo.root)
        .args([
            "journal",
            "note",
            "seeded",
            "--kind",
            "discussion",
            "--body-file",
            "-",
        ])
        .write_stdin("")
        .assert()
        .success();
    let dir = journal_dir(&repo);
    let name = fs::read_dir(&dir)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .find(|name| name.contains("seeded"))
        .unwrap();
    let written = fs::read_to_string(dir.join(name)).unwrap();
    assert_eq!(
        written,
        format!("# Seeded\n\n{}", body.replace("{{body}}\n\n", "")),
    );

    let value = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "scaffolds", "--json"]),
    );
    assert_eq!(value["schema"], "arc-journal-scaffolds/2");
    assert_eq!(value["kind_defaults"][0]["kind"], "discussion");

    let bounded_row = value["scaffolds"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "bounded")
        .expect("bounded scaffold listed");
    assert_eq!(
        bounded_row["required"],
        serde_json::json!(["Ledger", "Siblings", "Scope", "Out of scope", "Acceptance"])
    );
    assert_eq!(bounded_row["siblings"], "enforce");

    let sol_row = value["scaffolds"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "sol-low")
        .expect("sol-low scaffold listed");
    assert!(sol_row.get("required").is_none());
    assert!(sol_row.get("siblings").is_none());

    let shown_bounded = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "scaffolds",
        "--show",
        "bounded",
        "--json",
    ]));
    assert_eq!(shown_bounded["schema"], "arc-journal-scaffolds/2");
    assert_eq!(shown_bounded["scaffold"], "bounded");
    assert_eq!(
        shown_bounded["required"],
        serde_json::json!(["Ledger", "Siblings", "Scope", "Out of scope", "Acceptance"])
    );
    assert_eq!(shown_bounded["siblings"], "enforce");
    let bounded_body = shown_bounded["body"].as_str().unwrap();
    assert!(!bounded_body.contains("+++"), "{bounded_body}");
    assert!(bounded_body.contains("{{body}}"), "{bounded_body}");
}

#[test]
fn journal_scaffolds_strips_frontmatter_and_handles_malformed_repo_templates() {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc/templates")).unwrap();
    fs::write(
        repo.root.join(".arc/templates/custom.md"),
        "+++\nrequired = [\"Summary\"]\nsiblings = \"advisory\"\n+++\n\n> Custom note.\n\n{{body}}\n",
    )
    .unwrap();
    fs::write(
        repo.root.join(".arc/templates/broken.md"),
        "+++\nrequired = [\"Unclosed\"\n> Broken\n",
    )
    .unwrap();

    // Listing stays healthy even when a repo template has malformed front-matter.
    let listed = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "scaffolds", "--json"]),
    );
    assert_eq!(listed["schema"], "arc-journal-scaffolds/2");
    let custom = listed["scaffolds"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "custom")
        .expect("custom scaffold listed");
    assert_eq!(custom["required"], serde_json::json!(["Summary"]));
    assert_eq!(custom["siblings"], "advisory");
    assert!(listed["scaffolds"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["name"] == "broken"));

    // `--show` surfaces a clean error for malformed front-matter.
    repo.arc(&repo.root)
        .args(["journal", "scaffolds", "--show", "broken", "--json"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("invalid scaffold"));

    // Rendering a journal write through a front-matter template strips `+++`.
    let path = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "frontmatter-strip",
                "--scaffold",
                "custom",
                "--body-file",
                "-",
            ])
            .write_stdin("# Custom\n\nBody text.\n"),
    );
    let written = fs::read_to_string(path.trim()).unwrap();
    assert!(
        !written.contains("+++"),
        "raw front-matter leaked:\n{written}"
    );
    assert!(written.contains("> Custom note."), "{written}");
    assert!(written.contains("Body text."), "{written}");

    // Text `--show` prints declared requirements/siblings header for metadata-bearing
    // templates, while metadata-free templates remain unchanged.
    let bounded_text =
        stdout(
            repo.arc(&repo.root)
                .args(["journal", "scaffolds", "--show", "bounded"]),
        );
    assert!(
        bounded_text.starts_with(
            "required: Ledger, Siblings, Scope, Out of scope, Acceptance\nsiblings: enforce\n\n> Bounded-plan slice brief."
        ),
        "bounded text --show must display declared metadata:\n{bounded_text}"
    );
    assert!(!bounded_text.contains("+++"), "{bounded_text}");

    fs::write(
        repo.root.join(".arc/templates/caller-only.md"),
        "+++\nrequired = [\"Caller Only\"]\n+++\n\n> Guidance\n\n{{body}}\n",
    )
    .unwrap();
    let caller_only_text =
        stdout(
            repo.arc(&repo.root)
                .args(["journal", "scaffolds", "--show", "caller-only"]),
        );
    assert_eq!(
        caller_only_text,
        "required: Caller Only\n\n> Guidance\n\n{{body}}\n"
    );

    // Metadata-free built-in and repo templates keep byte-for-byte legacy output.
    let sol_low_text =
        stdout(
            repo.arc(&repo.root)
                .args(["journal", "scaffolds", "--show", "sol-low"]),
        );
    assert!(!sol_low_text.starts_with("required:"), "{sol_low_text}");
    assert!(!sol_low_text.starts_with("siblings:"), "{sol_low_text}");

    // A template with valid leading front-matter followed by a literal `+++` body
    // block keeps that body verbatim when rendered into a journal note.
    fs::write(
        repo.root.join(".arc/templates/plus-body.md"),
        "+++\nrequired = [\"Scope\"]\n+++\n\n+++\nRetain this scaffold text.\n+++\n\n{{body}}\n",
    )
    .unwrap();
    let plus_path = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "keep-plus-body",
                "--scaffold",
                "plus-body",
                "--body-file",
                "-",
            ])
            .write_stdin("# Plus Body\n\nAuthored content.\n"),
    );
    let plus_written = fs::read_to_string(plus_path.trim()).unwrap();
    assert!(
        plus_written.contains("+++\nRetain this scaffold text.\n+++\n"),
        "journal scaffold dropped literal +++ body block:\n{plus_written}"
    );
    assert!(plus_written.contains("Authored content."), "{plus_written}");
}

/// A repository template shadows a built-in of the same name, and the listing
/// says so — otherwise the name in the help would describe a body that is no
/// longer the one being prepended.
#[test]
fn a_repository_template_shadows_a_built_in_and_the_listing_says_so() {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc/templates")).unwrap();
    fs::write(
        repo.root.join(".arc/templates/discussion.md"),
        "> House discussion rules.\n",
    )
    .unwrap();
    fs::write(repo.root.join(".arc/templates/house.md"), "> House.\n").unwrap();

    let text = stdout(repo.arc(&repo.root).args(["journal", "scaffolds"]));
    assert!(text.contains("shadows any built-in"), "{text}");
    assert!(text.contains("house"), "{text}");

    let shown = stdout(
        repo.arc(&repo.root)
            .args(["journal", "scaffolds", "--show", "discussion"]),
    );
    assert_eq!(shown, "> House discussion rules.\n");
}

/// A kind transition is the safe manual sequence — successor, back-reference,
/// source retirement — performed as one guarded operation. The queue lists
/// only the successor, the discussion view resolves it, and the source is
/// neither deleted nor left actionable.
#[test]
fn journal_transition_moves_a_feature_request_into_a_discussion() {
    let repo = Repo::new();
    let body = repo.home.join("transition-body.md");
    fs::write(&body, "A proposal body.\n\nSecond paragraph.\n").unwrap();
    let write_out = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "feature-request",
                "transition-me",
                "--title",
                "The proposal",
            ])
            .args(["--body-file", body.to_str().unwrap()]),
    );
    // The write prints the artifact's full path; keep the bare filename.
    let source = Path::new(write_out.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    assert!(source.ends_with("-feature-request.md"), "{source}");

    // Dry run shows the effects and writes nothing.
    let dry = stdout(repo.arc(&repo.root).args([
        "journal",
        "transition",
        &source,
        "--to",
        "discussion",
        "--dry-run",
    ]));
    assert!(dry.contains("effects:"), "{dry}");
    assert!(dry.contains("superseded"), "{dry}");
    assert!(dry.contains(&source), "{dry}");

    let out = stdout(repo.arc(&repo.root).args([
        "journal",
        "transition",
        &source,
        "--to",
        "discussion",
        "--reason",
        "needs positions",
    ]));
    let successor = out
        .lines()
        .find_map(|line| {
            line.strip_prefix("transitioned: ")?
                .split(" → ")
                .nth(1)?
                .split(" (")
                .next()
        })
        .expect("transition output should name the successor")
        .to_string();
    assert_ne!(successor, source);

    // The successor carries the machine-readable back-reference and the
    // inherited body.
    let successor_path = stdout(repo.arc(&repo.root).args(["journal", "dir"]))
        .trim()
        .to_string();
    let text = fs::read_to_string(Path::new(&successor_path).join(&successor)).unwrap();
    assert!(
        text.starts_with(&format!("supersedes: {source}\n")),
        "{text}"
    );
    assert!(text.contains("A proposal body."), "{text}");
    assert!(
        text.contains(&format!("Transitioned from `{source}`")),
        "{text}"
    );

    // Exactly one successor, one typed relation, one source retirement.
    let events = fs::read_to_string(Path::new(&successor_path).join("events.jsonl")).unwrap();
    assert_eq!(
        events
            .lines()
            .filter(|l| l.contains("\"event\":\"transition\""))
            .count(),
        1
    );
    assert_eq!(
        events
            .lines()
            .filter(|l| l.contains("\"outcome\":\"superseded\"") && l.contains(&source))
            .count(),
        1
    );

    // The queue exposes only the successor; the discussion view resolves it.
    // The text view prints columns rather than filenames, so the JSON view
    // carries the comparison.
    let open = json_stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    let listed = open["open"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["file"] == successor.as_str());
    assert!(listed, "{open}");
    assert!(
        !open["feature_requests"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["file"] == source.as_str()),
        "{open}"
    );
    repo.arc(&repo.root)
        .args(["journal", "discussion", &successor])
        .assert()
        .success()
        .stdout(predicates::str::contains("topic transition-me"));

    let tail = stdout(repo.arc(&repo.root).args(["catchup", "--journal"]));
    assert!(
        tail.contains(&format!("transitioned {source} -> {successor}")),
        "{tail}"
    );
    assert!(tail.contains("needs positions"), "{tail}");
}

#[test]
fn journal_transition_refusals_leave_the_journal_untouched() {
    let repo = Repo::new();
    let body = repo.home.join("transition-refusal-body.md");
    fs::write(&body, "Refusal body.\n").unwrap();
    let write_out = stdout(
        repo.arc(&repo.root)
            .args(["journal", "feature-request", "transition-refusal"])
            .args(["--body-file", body.to_str().unwrap()]),
    );
    let dir = Path::new(write_out.trim()).parent().unwrap().to_path_buf();
    // The write prints the artifact's full path; keep the bare filename.
    let source = Path::new(write_out.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    assert!(source.ends_with("-feature-request.md"), "{source}");

    // A decision is how a discussion ends, not what it becomes; promotion to
    // work is `begin --from-journal`, never a kind conversion.
    repo.arc(&repo.root)
        .args(["journal", "transition", &source, "--to", "decision"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("not a transition target"));

    // Same kind, nothing to transition.
    repo.arc(&repo.root)
        .args(["journal", "transition", &source, "--to", "feature-request"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("already a feature-request"));

    // A transition retires its source, so a repeat to any kind, its
    // successor's included, is refused rather than duplicating artifacts.
    repo.arc(&repo.root)
        .args(["journal", "transition", &source, "--to", "plan"])
        .assert()
        .success();
    for kind in ["plan", "todo"] {
        repo.arc(&repo.root)
            .args(["journal", "transition", &source, "--to", kind])
            .assert()
            .failure()
            .stderr(predicates::str::contains("already consumed"));
    }
    let after = {
        let names: Vec<String> = fs::read_dir(Path::new(&dir))
            .unwrap()
            .filter_map(|e| {
                let name = e.as_ref().ok()?.file_name().to_string_lossy().to_string();
                name.contains("transition-refusal").then_some(name)
            })
            .collect();
        names
            .iter()
            .find(|n| n.ends_with("-plan.md"))
            .cloned()
            .expect("plan successor should exist")
    };
    assert_eq!(
        fs::read_dir(Path::new(&dir))
            .unwrap()
            .filter(|e| {
                let name = e.as_ref().unwrap().file_name();
                let name = name.to_string_lossy();
                name.contains("transition-refusal") && name != "events.jsonl"
            })
            .count(),
        2
    );
    assert_ne!(after, source);
    assert!(after.ends_with("-plan.md"), "{after}");

    // Doctor stays clean: the transition event is known state, not garbage.
    repo.arc(&repo.root)
        .arg("journal")
        .arg("doctor")
        .assert()
        .success()
        .stdout(predicates::str::contains("problems:\n  (none)"));
}

/// A transition interrupted after its relation event has a successor and an
/// unretired source. Doctor must name that partial state, and retrying the same
/// command must finish the retirement instead of creating another successor.
#[test]
fn journal_doctor_reports_and_recovers_an_interrupted_transition() {
    let repo = Repo::new();
    let write_out = stdout(
        repo.arc(&repo.root)
            .args(["journal", "feature-request", "interrupted-transition"])
            .args(["--body-file", "-"])
            .write_stdin("A transition can be interrupted.\n"),
    );
    let source = Path::new(write_out.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();

    let transitioned =
        stdout(
            repo.arc(&repo.root)
                .args(["journal", "transition", &source, "--to", "discussion"]),
        );
    let successor = transitioned
        .lines()
        .find_map(|line| {
            line.strip_prefix("transitioned: ")?
                .split(" → ")
                .nth(1)?
                .split(" (")
                .next()
        })
        .expect("transition output should name the successor")
        .to_string();

    // Remove only the retirement event: this is the state left when the
    // process stops between the relation and the final append.
    let events_path = journal_dir(&repo).join("events.jsonl");
    let interrupted = fs::read_to_string(&events_path)
        .unwrap()
        .lines()
        .filter(|line| !(line.contains("\"event\":\"consumed\"") && line.contains(&source)))
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(&events_path, format!("{interrupted}\n")).unwrap();

    repo.arc(&repo.root)
        .args(["journal", "doctor"])
        .assert()
        .failure()
        .stdout(predicates::str::contains("incomplete-transition"))
        .stdout(predicates::str::contains(&source))
        .stdout(predicates::str::contains(&successor));

    repo.arc(&repo.root)
        .args(["journal", "transition", &source, "--to", "discussion"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["journal", "doctor"])
        .assert()
        .success()
        .stdout(predicates::str::contains("problems:\n  (none)"));
}

/// A consumed discussion still carries an unanswered question. The source is
/// closed for new work and its question leaves the default queue, but
/// `--include-closed` lists it and it stays answerable on the source itself.
#[test]
fn a_question_remains_answerable_after_its_source_is_consumed() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "consumed-question", "# Keep the question?\n");
    repo.arc(&repo.root)
        .args([
            "journal",
            "question",
            &file,
            "--placement",
            "opening",
            "--option",
            "keep",
            "--option",
            "drop",
            "--body-file",
            "-",
        ])
        .write_stdin("Which disposition?\n")
        .assert()
        .success();
    let question = question_id(&repo, &file);

    repo.arc(&repo.root)
        .args(["journal", "transition", &file, "--to", "plan"])
        .assert()
        .success();

    let waiting = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "questions",
        "--include-closed",
        "--json",
    ]));
    assert_eq!(waiting["questions"][0]["file"], file.as_str());
    assert_eq!(waiting["questions"][0]["question"], question.as_str());

    repo.arc(&repo.root)
        .args([
            "journal",
            "answer",
            &file,
            "--question",
            &question,
            "--option",
            "keep",
            "--body-file",
            "-",
        ])
        .write_stdin("Keep the question's provenance.\n")
        .assert()
        .success();

    let settled = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "questions",
        "--include-closed",
        "--json",
    ]));
    assert!(
        settled["questions"].as_array().unwrap().is_empty(),
        "{settled}"
    );
}

/// Consumption is what makes an artifact archivable, so the source an open
/// question outlives is exactly the kind that has already moved to the cold
/// archive. `--include-closed` still lists it, so it must stay answerable.
#[test]
fn a_question_remains_answerable_after_its_source_is_archived() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "archived-question", "# Keep the question?\n");
    repo.arc(&repo.root)
        .args([
            "journal",
            "question",
            &file,
            "--placement",
            "opening",
            "--option",
            "keep",
            "--option",
            "drop",
            "--body-file",
            "-",
        ])
        .write_stdin("Which disposition?\n")
        .assert()
        .success();
    let question = question_id(&repo, &file);

    repo.arc(&repo.root)
        .args(["journal", "transition", &file, "--to", "plan"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["journal", "archive", "--consumed"])
        .assert()
        .success();

    let waiting = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "questions",
        "--include-closed",
        "--json",
    ]));
    assert_eq!(waiting["questions"][0]["file"], file.as_str(), "{waiting}");
    // The prose has to survive the move too: a question listed without its
    // own text asks the reader to answer something it cannot show them.
    assert_eq!(
        waiting["questions"][0]["heading"], "Which disposition?",
        "{waiting}"
    );

    repo.arc(&repo.root)
        .args([
            "journal",
            "answer",
            &file,
            "--question",
            &question,
            "--option",
            "keep",
            "--body-file",
            "-",
        ])
        .write_stdin("Answered after the source was archived.\n")
        .assert()
        .success();

    let settled = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "questions",
        "--include-closed",
        "--json",
    ]));
    assert!(
        settled["questions"].as_array().unwrap().is_empty(),
        "{settled}"
    );
}

/// A transition retry must find a successor that has since been consumed and
/// archived. Recreating it in the hot journal would shadow the real record
/// under hot-first resolution, and the reader would lose the archived body.
#[test]
fn a_transition_retry_finds_an_archived_successor_instead_of_recreating_it() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "retry-successor", "# Shape of the work\n");
    repo.arc(&repo.root)
        .args(["journal", "transition", &file, "--to", "plan"])
        .assert()
        .success();
    let dir = journal_dir(&repo);
    let successor = fs::read_dir(&dir)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .find(|name| name.ends_with("-retry-successor-plan.md"))
        .expect("the transition wrote a successor");

    // Reproduce the half-written state the retry path exists for: the relation
    // event and the successor stand, and the source was never retired.
    let events = dir.join("events.jsonl");
    let kept: Vec<String> = fs::read_to_string(&events)
        .unwrap()
        .lines()
        .filter(|line| !(line.contains("\"consumed\"") && line.contains(&file)))
        .map(str::to_string)
        .collect();
    fs::write(&events, format!("{}\n", kept.join("\n"))).unwrap();

    repo.arc(&repo.root)
        .args(["journal", "consume", &successor, "--outcome", "done"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["journal", "archive", "--consumed"])
        .assert()
        .success();
    assert!(!dir.join(&successor).exists(), "the successor was archived");

    repo.arc(&repo.root)
        .args(["journal", "transition", &file, "--to", "plan"])
        .assert()
        .success();
    assert!(
        !dir.join(&successor).exists(),
        "the retry recreated a hot successor that shadows the archived one"
    );
}

/// A question carries who may settle it. A question marks what this session
/// should not settle alone — an operator who delegated the call names the
/// delegate — so `delegate:<name>` and `anyone` are first-class values, and
/// the view carries the fact an agent needs to know whether it may answer.
#[test]
fn a_question_names_who_can_settle_it() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "settle-by", "# Who decides?\n");

    // Delegate spelled through its own flag; the heading records the fact
    // where the prose reads.
    repo.arc(&repo.root)
        .args([
            "journal",
            "question",
            &file,
            "--placement",
            "closing",
            "--option",
            "keep",
            "--option",
            "drop",
            "--settle-by",
            "delegate",
            "--delegate",
            "second-opinion",
            "--body-file",
            "-",
        ])
        .write_stdin("Who reviews the reviewer?\n")
        .assert()
        .success();

    let artifact = stdout(repo.arc(&repo.root).args(["journal", "dir"]));
    let artifact = PathBuf::from(artifact.trim()).join(&file);
    let text = fs::read_to_string(&artifact).unwrap();
    assert!(text.contains("settle by delegate:second-opinion"), "{text}");

    let value = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "questions", "--json"]),
    );
    assert_eq!(
        value["questions"][0]["settle_by"],
        "delegate:second-opinion"
    );
    let waiting = stdout(repo.arc(&repo.root).args(["journal", "questions"]));
    assert!(
        waiting.contains("settle by: delegate:second-opinion"),
        "{waiting}"
    );

    // The delegate's answer settles it like any other: the field records who
    // may answer, it does not gate the write.
    let question = value["questions"][0]["question"].as_str().unwrap();
    repo.arc(&repo.root)
        .args([
            "journal",
            "answer",
            &file,
            "--question",
            question,
            "--option",
            "keep",
            "--body-file",
            "-",
        ])
        .write_stdin("The delegated call.\n")
        .assert()
        .success();

    // `anyone` opens the question to any session; the default stays person.
    repo.arc(&repo.root)
        .args([
            "journal",
            "question",
            &file,
            "--placement",
            "opening",
            "--option",
            "paths",
            "--option",
            "properties",
            "--settle-by",
            "anyone",
            "--body-file",
            "-",
        ])
        .write_stdin("What shape?\n")
        .assert()
        .success();
    // A question posed without the flag stays on the classic default: the
    // field is omitted, which reads as person.
    repo.arc(&repo.root)
        .args([
            "journal",
            "question",
            &file,
            "--placement",
            "opening",
            "--option",
            "ledger",
            "--option",
            "journal",
            "--body-file",
            "-",
        ])
        .write_stdin("Where does it land?\n")
        .assert()
        .success();
    let value = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "questions", "--json"]),
    );
    let settle_bys: Vec<&serde_json::Value> = value["questions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|q| &q["settle_by"])
        .collect();
    assert!(settle_bys.contains(&&serde_json::json!("anyone")));
    assert!(
        settle_bys.iter().any(|v| v.is_null()),
        "default stays unset (person)"
    );
}

/// The settle-by flags refuse the combinations that would record nothing or
/// mislead: a delegate without a name, a name without delegate mode.
#[test]
fn settle_by_flag_combinations_are_guarded() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "settle-guard", "# Who decides?\n");
    let events_path = journal_dir(&repo).join("events.jsonl");

    repo.arc(&repo.root)
        .args([
            "journal",
            "question",
            &file,
            "--placement",
            "closing",
            "--option",
            "a",
            "--option",
            "b",
            "--settle-by",
            "delegate",
            "--body-file",
            "-",
        ])
        .write_stdin("No delegate named.\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains("--delegate <name>"));

    repo.arc(&repo.root)
        .args([
            "journal",
            "question",
            &file,
            "--placement",
            "closing",
            "--option",
            "a",
            "--option",
            "b",
            "--settle-by",
            "person",
            "--delegate",
            "bob",
            "--body-file",
            "-",
        ])
        .write_stdin("Name without delegate mode.\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains("--delegate is valid only with"));

    let before = fs::read_to_string(&events_path).unwrap();
    repo.arc(&repo.root)
        .args([
            "journal",
            "question",
            &file,
            "--placement",
            "closing",
            "--option",
            "a",
            "--option",
            "b",
            "--settle-by",
            "delegate",
            "--delegate",
            "",
            "--body-file",
            "-",
        ])
        .write_stdin("An answerer must be named.\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains("cannot be empty"));
    assert_eq!(fs::read_to_string(events_path).unwrap(), before);
}

/// Every journal write that records who acted, run with `extra` appended to
/// each. Returns the journal's events in log order.
fn identity_bearing_writes(repo: &Repo, extra: &[&str]) -> Vec<serde_json::Value> {
    let seed = {
        let mut command = repo.arc(&repo.root);
        command.args([
            "journal",
            "note",
            "delegated",
            "--kind",
            "discussion",
            "--body-file",
            "-",
        ]);
        command.args(extra);
        stdout(command.write_stdin("# Debate\n\n## Positions\n"))
    };
    let file = PathBuf::from(seed.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    let run = |args: &[&str], stdin: &'static str| {
        let mut command = repo.arc(&repo.root);
        command.args(args);
        command.args(extra);
        command.write_stdin(stdin).assert().success();
    };
    run(
        &["journal", "position", &file, "--body-file", "-"],
        "Position: for\n\nArgued.\n",
    );
    run(
        &[
            "journal",
            "question",
            &file,
            "--placement",
            "closing",
            "--option",
            "yes",
            "--option",
            "no",
            "--body-file",
            "-",
        ],
        "Which way?\n",
    );
    let question = question_id(repo, &file);
    run(
        &[
            "journal",
            "answer",
            &file,
            "--question",
            &question,
            "--option",
            "yes",
            "--body-file",
            "-",
        ],
        "Because.\n",
    );
    run(&["journal", "verified", &file], "");
    run(&["journal", "lane", "open", "delegated-lane"], "");
    run(&["journal", "consume", &file, "--outcome", "done"], "");
    journal_events(&journal_dir(repo))
}

const IDENTITY_BEARING_EVENTS: [&str; 7] = [
    "note",
    "position",
    "question",
    "answer",
    "verified",
    "lane-opened",
    "consumed",
];

/// A lead running ceremony for an executor is two identities, and the log has
/// to hold both: the subject stands beside the invoker and never replaces it.
#[test]
fn journal_writes_record_the_represented_subject() {
    let repo = Repo::new();
    let events = identity_bearing_writes(&repo, &["--on-behalf-of", "executor-x"]);
    for kind in IDENTITY_BEARING_EVENTS {
        let event = events
            .iter()
            .find(|event| event["event"] == kind)
            .unwrap_or_else(|| panic!("{kind} was recorded"));
        assert_eq!(event["on_behalf_of"], "executor-x", "{event}");
        assert_eq!(event["actor"], "tester", "{event}");
    }
}

/// Absent means absent: nothing infers a subject from the prose, the model, or
/// the session that happened to write the event.
#[test]
fn journal_writes_without_a_subject_record_none() {
    let repo = Repo::new();
    let events = identity_bearing_writes(&repo, &[]);
    for kind in IDENTITY_BEARING_EVENTS {
        let event = events
            .iter()
            .find(|event| event["event"] == kind)
            .unwrap_or_else(|| panic!("{kind} was recorded"));
        assert!(event.get("on_behalf_of").is_none(), "{event}");
        assert_eq!(event["actor"], "tester", "{event}");
    }
}

/// An event written before the field existed carries no subject and is still
/// a `journal-events/1` event: it loads, renders, and reports nothing.
#[test]
fn a_journal_event_without_a_subject_loads_and_renders() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "legacy-subject", "# Debate\n\n## Positions\n\n### Position pos-legacy (tester, 2026-01-01T00:00:00Z)\n\nPosition: for\n");
    let dir = journal_dir(&repo);
    let event = serde_json::json!({
        "schema": "journal-events/1",
        "ts": "2026-01-01T00:00:00Z",
        "harness": "test",
        "session": "session-a",
        "actor": "tester",
        "topic": "legacy-subject",
        "event": "position",
        "file": file,
        "position_id": "pos-legacy"
    });
    fs::write(dir.join("events.jsonl"), format!("{event}\n")).unwrap();

    let events: Vec<serde_json::Value> = stdout(repo.arc(&repo.root).args(["journal", "events"]))
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(events.len(), 1);
    assert!(events[0].get("on_behalf_of").is_none(), "{}", events[0]);

    let summary =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &file, "--json"]),
        );
    let position = &summary["rounds"][0]["positions"][0];
    assert_eq!(position["id"], "pos-legacy", "{summary}");
    assert!(position.get("on_behalf_of").is_none(), "{summary}");

    repo.arc(&repo.root)
        .args(["journal", "doctor"])
        .assert()
        .success()
        .stdout(predicates::str::contains("unknown-jsonl-event").not());
}

/// The structured view answers who argued and who it was argued for as two
/// fields. The prose heading answers only the first: substituting the subject
/// there would erase the identity that actually filed the position.
#[test]
fn discussion_json_separates_the_actor_from_the_subject() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "delegated-position", "# Debate\n\n## Positions\n");
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &file,
            "--on-behalf-of",
            "executor-x",
            "--body-file",
            "-",
        ])
        .write_stdin("Position: for\n\nArgued for the executor.\n")
        .assert()
        .success();

    let summary =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &file, "--json"]),
        );
    let position = &summary["rounds"][0]["positions"][0];
    assert_eq!(position["actor"], "tester", "{summary}");
    assert_eq!(position["on_behalf_of"], "executor-x", "{summary}");

    let body = fs::read_to_string(journal_dir(&repo).join(&file)).unwrap();
    let heading = body
        .lines()
        .find(|line| line.starts_with("### Position "))
        .expect("the position wrote a heading");
    assert!(
        heading.contains("executor-x (filed by tester"),
        "heading must show represented subject and filer: {heading}"
    );
}

fn append_journal_event(dir: &Path, event: serde_json::Value) {
    use std::io::Write;
    writeln!(
        fs::OpenOptions::new()
            .append(true)
            .open(dir.join("events.jsonl"))
            .unwrap(),
        "{event}"
    )
    .unwrap();
}

fn amendment_event(
    topic: &str,
    file: &str,
    ts: &str,
    extra: serde_json::Value,
) -> serde_json::Value {
    let mut event = serde_json::json!({
        "schema": "journal-events/1",
        "ts": ts,
        "harness": "test",
        "session": "test",
        "topic": topic,
        "file": file,
    });
    let object = event.as_object_mut().unwrap();
    for (key, value) in extra.as_object().unwrap() {
        object.insert(key.clone(), value.clone());
    }
    event
}

fn doctor_findings(repo: &Repo, bucket: &str) -> Vec<String> {
    let report = json_stdout_any_status(repo.arc(&repo.root).args(["journal", "doctor", "--json"]));
    report[bucket]
        .as_array()
        .unwrap()
        .iter()
        .map(|finding| {
            format!(
                "{}: {}",
                finding["code"].as_str().unwrap(),
                finding["detail"].as_str().unwrap()
            )
        })
        .collect()
}

#[test]
fn journal_doctor_reports_an_amendment_naming_no_recorded_entry() {
    let repo = Repo::new();
    let file = discussion_fixture(&repo, "dangling-amendment");
    let dir = journal_dir(&repo);
    append_journal_event(
        &dir,
        amendment_event(
            "dangling-amendment",
            &file,
            "2026-01-01T00:00:01Z",
            serde_json::json!({
                "event": "correction",
                "target": "pos-absent",
                "field": "stance",
                "value": "against",
            }),
        ),
    );

    let problems = doctor_findings(&repo, "problems");
    assert!(
        problems
            .iter()
            .any(|finding| finding.starts_with("dangling-amendment-target")
                && finding.contains("pos-absent")),
        "{problems:?}"
    );
    repo.arc(&repo.root)
        .args(["journal", "doctor"])
        .assert()
        .failure();
}

#[test]
fn journal_doctor_accepts_same_stamp_corrections_in_append_order() {
    let repo = Repo::new();
    let file = discussion_fixture(&repo, "ambiguous-amendment");
    let position = add_discussion_position(&repo, &file, None, "test");
    let dir = journal_dir(&repo);
    for value in ["against", "amend"] {
        append_journal_event(
            &dir,
            amendment_event(
                "ambiguous-amendment",
                &file,
                "2026-01-01T00:00:01Z",
                serde_json::json!({
                    "event": "correction",
                    "target": position,
                    "field": "stance",
                    "value": value,
                }),
            ),
        );
    }

    let advice = doctor_findings(&repo, "advice");
    assert!(
        !advice
            .iter()
            .any(|finding| finding.starts_with("ambiguous-correction")),
        "{advice:?}"
    );
    let problems = doctor_findings(&repo, "problems");
    assert!(
        !problems
            .iter()
            .any(|finding| finding.starts_with("ambiguous-correction")),
        "{problems:?}"
    );
}

#[test]
fn journal_doctor_rejects_a_correction_of_a_field_its_target_lacks() {
    let repo = Repo::new();
    let file = discussion_fixture(&repo, "mismatched-amendment");
    let dir = journal_dir(&repo);
    append_journal_event(
        &dir,
        amendment_event(
            "mismatched-amendment",
            &file,
            "2026-01-01T00:00:01Z",
            serde_json::json!({
                "event": "correction",
                "target": "artifact",
                "field": "stance",
                "value": "for",
            }),
        ),
    );

    let problems = doctor_findings(&repo, "problems");
    assert!(
        problems
            .iter()
            .any(|finding| finding.starts_with("unknown-jsonl-event")),
        "{problems:?}"
    );
}

fn todo_fixture(repo: &Repo, topic: &str, title: &str) -> String {
    let seed = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "todo",
                topic,
                "--title",
                title,
                "--body-file",
                "-",
            ])
            .write_stdin("Work waiting for a session.\n"),
    );
    PathBuf::from(seed.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string()
}

fn artifact_body(repo: &Repo, file: &str) -> String {
    fs::read_to_string(journal_dir(repo).join(file)).unwrap()
}

#[test]
fn journal_correct_amends_a_consumed_artifact_that_still_refuses_positions() {
    let repo = Repo::new();
    let file = todo_fixture(&repo, "consumed-correction", "Wrong title");
    repo.arc(&repo.root)
        .args(["journal", "consume", &file, "--outcome", "done"])
        .assert()
        .success();
    let before = artifact_body(&repo, &file);

    repo.arc(&repo.root)
        .args([
            "journal",
            "correct",
            &file,
            "--target",
            "artifact",
            "--field",
            "title",
            "--value",
            "Corrected title",
        ])
        .assert()
        .success();

    let after = artifact_body(&repo, &file);
    assert!(
        after.starts_with(&before),
        "correction rewrote the artifact"
    );
    assert!(after.contains("### Correction cor-"), "{after}");
    assert!(after.contains("Value: Corrected title"), "{after}");

    repo.arc(&repo.root)
        .args(["journal", "position", &file, "--body-file", "-"])
        .write_stdin("Position: for\n")
        .assert()
        .failure()
        .stderr(
            predicates::str::contains("consumed artifact")
                .and(predicates::str::contains("journal correct")),
        );
}

#[test]
fn journal_correct_refuses_a_field_the_target_does_not_carry() {
    let repo = Repo::new();
    let file = todo_fixture(&repo, "field-mismatch", "A title");
    repo.arc(&repo.root)
        .args([
            "journal", "correct", &file, "--target", "artifact", "--field", "stance", "--value",
            "for",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "artifact has no stance to correct",
        ));
}

#[test]
fn journal_correct_refuses_a_target_the_artifact_never_recorded() {
    let repo = Repo::new();
    let file = discussion_fixture(&repo, "absent-target");
    repo.arc(&repo.root)
        .args([
            "journal",
            "correct",
            &file,
            "--target",
            "pos-absent",
            "--field",
            "stance",
            "--value",
            "against",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("no pos-absent on"));
}

#[test]
fn journal_retract_requires_a_reason_and_refuses_a_second_one() {
    let repo = Repo::new();
    let file = discussion_fixture(&repo, "retract-guards");
    let position = add_discussion_position(&repo, &file, None, "test");

    repo.arc(&repo.root)
        .args([
            "journal",
            "retract",
            &file,
            "--target",
            &position,
            "--body-file",
            "-",
        ])
        .write_stdin("   \n")
        .assert()
        .failure()
        .stderr(predicates::str::contains("must say why"));

    repo.arc(&repo.root)
        .args([
            "journal",
            "retract",
            &file,
            "--target",
            &position,
            "--body-file",
            "-",
        ])
        .write_stdin("The premise it rests on was checked and is false.\n")
        .assert()
        .success();

    repo.arc(&repo.root)
        .args([
            "journal",
            "retract",
            &file,
            "--target",
            &position,
            "--body-file",
            "-",
        ])
        .write_stdin("Again.\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains("already retracted"));

    let body = artifact_body(&repo, &file);
    assert!(body.contains("### Retraction ret-"), "{body}");
    assert!(body.contains(&format!("Target: {position}")), "{body}");
}

#[test]
fn journal_retract_refuses_an_artifact_target() {
    let repo = Repo::new();
    let file = todo_fixture(&repo, "retract-artifact", "A title");
    repo.arc(&repo.root)
        .args([
            "journal",
            "retract",
            &file,
            "--target",
            "artifact",
            "--body-file",
            "-",
        ])
        .write_stdin("Withdrawn.\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains("is not an entry to retract"));
}

fn discussion_summary_json(repo: &Repo, file: &str) -> serde_json::Value {
    json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "discussion", file, "--json"]),
    )
}

fn stanced_position(repo: &Repo, file: &str, stance: &str) -> String {
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            file,
            "--stance",
            stance,
            "--body-file",
            "-",
        ])
        .write_stdin("An argument.\n")
        .assert()
        .success();
    journal_events(&journal_dir(repo))
        .into_iter()
        .rev()
        .find(|event| event["event"] == "position")
        .unwrap()["position_id"]
        .as_str()
        .unwrap()
        .to_string()
}

fn branched_discussion(repo: &Repo, topic: &str) -> (String, String) {
    let file = discussion_named(repo, topic, "# One go, or staged?\n");
    repo.arc(&repo.root)
        .args([
            "journal",
            "question",
            &file,
            "--placement",
            "closing",
            "--option",
            "one-go",
            "--option",
            "staged",
            "--body-file",
            "-",
        ])
        .write_stdin("Only the operator can weigh the rollback appetite.\n")
        .assert()
        .success();
    let question = question_id(repo, &file);
    (file, question)
}

#[test]
fn journal_correct_moves_a_position_stance_in_the_tally() {
    let repo = Repo::new();
    let file = discussion_fixture(&repo, "corrected-stance");
    let position = stanced_position(&repo, &file, "for");
    assert_eq!(discussion_summary_json(&repo, &file)["stances"]["for"], 1);

    repo.arc(&repo.root)
        .args([
            "journal",
            "correct",
            &file,
            "--target",
            &position,
            "--field",
            "stance",
            "--value",
            "against",
            "--note",
            "The benchmark it cited measured the wrong thing.",
        ])
        .assert()
        .success();

    let summary = discussion_summary_json(&repo, &file);
    assert_eq!(summary["stances"]["for"], 0, "{summary}");
    assert_eq!(summary["stances"]["against"], 1, "{summary}");
    assert_eq!(summary["positions"], 1, "{summary}");
}

#[test]
fn journal_correct_moves_an_answer_to_the_branch_it_chose() {
    let repo = Repo::new();
    let (file, question) = branched_discussion(&repo, "corrected-answer");
    repo.arc(&repo.root)
        .args([
            "journal",
            "answer",
            &file,
            "--question",
            &question,
            "--option",
            "one-go",
            "--body-file",
            "-",
        ])
        .write_stdin("Chosen.\n")
        .assert()
        .success();
    assert_eq!(
        discussion_summary_json(&repo, &file)["questions"][0]["answered"]["option"],
        "one-go"
    );

    repo.arc(&repo.root)
        .args([
            "journal",
            "correct",
            &file,
            "--target",
            &format!("answer:{question}"),
            "--field",
            "option",
            "--value",
            "staged",
        ])
        .assert()
        .success();

    let summary = discussion_summary_json(&repo, &file);
    assert_eq!(
        summary["questions"][0]["answered"]["option"], "staged",
        "{summary}"
    );
    // The question stays settled: a correction says what was chosen, not that
    // nothing was.
    let open = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "questions", "--json"]),
    );
    assert!(open["questions"].as_array().unwrap().is_empty(), "{open}");
}

fn answer_with(repo: &Repo, file: &str, question: &str, option: &str) {
    repo.arc(&repo.root)
        .args([
            "journal",
            "answer",
            file,
            "--question",
            question,
            "--option",
            option,
            "--body-file",
            "-",
        ])
        .write_stdin("Settled.\n")
        .assert()
        .success();
}

fn open_question_ids(repo: &Repo) -> Vec<String> {
    let open = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "questions", "--json"]),
    );
    open["questions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|question| question["question"].as_str().unwrap().to_string())
        .collect()
}

/// An amendment belongs to the settlement it was made against: a question
/// answered again after a retraction is settled by its new answer.
#[test]
fn a_reanswered_question_is_settled_by_its_latest_answer_alone() {
    let repo = Repo::new();
    let (file, question) = branched_discussion(&repo, "reanswered");
    let target = format!("answer:{question}");
    answer_with(&repo, &file, &question, "one-go");
    repo.arc(&repo.root)
        .args([
            "journal", "correct", &file, "--target", &target, "--field", "option", "--value",
            "staged",
        ])
        .assert()
        .success();
    assert_eq!(
        discussion_summary_json(&repo, &file)["questions"][0]["answered"]["option"],
        "staged"
    );
    repo.arc(&repo.root)
        .args([
            "journal",
            "retract",
            &file,
            "--target",
            &target,
            "--body-file",
            "-",
        ])
        .write_stdin("Wrong call.\n")
        .assert()
        .success();
    assert_eq!(open_question_ids(&repo), vec![question.clone()]);

    answer_with(&repo, &file, &question, "one-go");
    assert!(open_question_ids(&repo).is_empty());
    let summary = discussion_summary_json(&repo, &file);
    assert_eq!(
        summary["questions"][0]["answered"]["option"], "one-go",
        "the earlier correction does not carry over: {summary}"
    );
    let listed = stdout(repo.arc(&repo.root).args(["journal", "discussion", &file]));
    assert!(!listed.contains("open question"), "{listed}");

    // The new settlement can itself be retracted, and reopens the question.
    repo.arc(&repo.root)
        .args([
            "journal",
            "retract",
            &file,
            "--target",
            &target,
            "--body-file",
            "-",
        ])
        .write_stdin("Wrong again.\n")
        .assert()
        .success();
    assert_eq!(open_question_ids(&repo), vec![question.clone()]);
    repo.arc(&repo.root)
        .args([
            "journal",
            "retract",
            &file,
            "--target",
            &target,
            "--body-file",
            "-",
        ])
        .write_stdin("Nothing left to withdraw.\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains("already retracted"));
    answer_with(&repo, &file, &question, "staged");
    assert!(open_question_ids(&repo).is_empty());
    assert_eq!(
        discussion_summary_json(&repo, &file)["questions"][0]["answered"]["option"],
        "staged"
    );
    repo.arc(&repo.root)
        .args(["journal", "doctor"])
        .assert()
        .success();
}

/// A retraction recorded without a settlement binding applies to the answer
/// standing when it was appended.
#[test]
fn an_unbound_retraction_applies_to_the_answer_standing_when_it_was_recorded() {
    let repo = Repo::new();
    let (file, question) = branched_discussion(&repo, "unbound-retraction");
    let target = format!("answer:{question}");
    answer_with(&repo, &file, &question, "one-go");
    repo.arc(&repo.root)
        .args([
            "journal",
            "retract",
            &file,
            "--target",
            &target,
            "--body-file",
            "-",
        ])
        .write_stdin("Wrong call.\n")
        .assert()
        .success();
    answer_with(&repo, &file, &question, "staged");
    let dir = journal_dir(&repo);
    let log = fs::read_to_string(dir.join("events.jsonl")).unwrap();
    let stripped: String = log
        .lines()
        .map(|line| {
            let mut event: serde_json::Value = serde_json::from_str(line).unwrap();
            event.as_object_mut().unwrap().remove("settlement");
            format!("{event}\n")
        })
        .collect();
    fs::write(dir.join("events.jsonl"), stripped).unwrap();
    assert!(open_question_ids(&repo).is_empty());
    assert_eq!(
        discussion_summary_json(&repo, &file)["questions"][0]["answered"]["option"],
        "staged"
    );
}

#[test]
fn journal_retract_removes_a_position_from_the_tally_and_its_branch() {
    let repo = Repo::new();
    let (file, question) = branched_discussion(&repo, "retracted-position");
    for option in ["one-go", "staged"] {
        repo.arc(&repo.root)
            .args([
                "journal",
                "position",
                &file,
                "--question",
                &question,
                "--option",
                option,
                "--stance",
                "for",
                "--body-file",
                "-",
            ])
            .write_stdin("An argument.\n")
            .assert()
            .success();
    }
    let withdrawn = journal_events(&journal_dir(&repo))
        .into_iter()
        .rev()
        .find(|event| event["event"] == "position")
        .unwrap()["position_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(discussion_summary_json(&repo, &file)["stances"]["for"], 2);

    repo.arc(&repo.root)
        .args([
            "journal",
            "retract",
            &file,
            "--target",
            &withdrawn,
            "--body-file",
            "-",
        ])
        .write_stdin("The premise it rests on was checked and is false.\n")
        .assert()
        .success();

    let summary = discussion_summary_json(&repo, &file);
    assert_eq!(summary["stances"]["for"], 1, "{summary}");
    assert_eq!(summary["positions"], 1, "{summary}");
    assert_eq!(summary["retracted"][0]["target"], withdrawn, "{summary}");
    assert!(
        summary["retracted"][0]["note"]
            .as_str()
            .unwrap()
            .contains("checked and is false"),
        "{summary}"
    );
    let staged = summary["questions"][0]["branches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|branch| branch["option"] == "staged")
        .unwrap()["positions"]
        .clone();
    assert_eq!(staged, 0, "{summary}");
    // The block itself stays: an argument withdrawn and an argument never made
    // are different records.
    assert!(artifact_body(&repo, &file).contains(&format!("### Position {withdrawn}")));
}

#[test]
fn journal_retract_of_an_answer_reopens_its_question() {
    let repo = Repo::new();
    let (file, question) = branched_discussion(&repo, "retracted-answer");
    repo.arc(&repo.root)
        .args([
            "journal",
            "answer",
            &file,
            "--question",
            &question,
            "--option",
            "one-go",
            "--body-file",
            "-",
        ])
        .write_stdin("Chosen.\n")
        .assert()
        .success();
    let open = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "questions", "--json"]),
    );
    assert!(open["questions"].as_array().unwrap().is_empty(), "{open}");

    repo.arc(&repo.root)
        .args([
            "journal",
            "retract",
            &file,
            "--target",
            &format!("answer:{question}"),
            "--body-file",
            "-",
        ])
        .write_stdin("Settled on a reading of the benchmark that did not hold.\n")
        .assert()
        .success();

    let open = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "questions", "--json"]),
    );
    assert_eq!(open["questions"][0]["question"], question, "{open}");
    assert!(
        discussion_summary_json(&repo, &file)["questions"][0]["answered"].is_null(),
        "a retracted answer leaves its question open"
    );
    // Reopened means answerable again, and the journal stays clean.
    repo.arc(&repo.root)
        .args([
            "journal",
            "answer",
            &file,
            "--question",
            &question,
            "--option",
            "staged",
            "--body-file",
            "-",
        ])
        .write_stdin("Chosen with the benchmark read correctly.\n")
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["journal", "doctor"])
        .assert()
        .success();
}

#[test]
fn journal_views_ignore_a_correction_naming_no_recorded_entry() {
    let repo = Repo::new();
    let file = discussion_fixture(&repo, "ignored-correction");
    stanced_position(&repo, &file, "for");
    let before = discussion_summary_json(&repo, &file);
    append_journal_event(
        &journal_dir(&repo),
        amendment_event(
            "ignored-correction",
            &file,
            "2026-01-01T00:00:01Z",
            serde_json::json!({
                "event": "correction",
                "target": "pos-absent",
                "field": "stance",
                "value": "against",
            }),
        ),
    );

    let after = discussion_summary_json(&repo, &file);
    assert_eq!(before["stances"], after["stances"], "{after}");
    assert_eq!(before["positions"], after["positions"], "{after}");
    assert!(after["retracted"].is_null(), "{after}");
}

#[test]
fn journal_open_and_catchup_show_a_corrected_title() {
    let repo = Repo::new();
    let file = todo_fixture(&repo, "corrected-title", "Wrong title");
    repo.arc(&repo.root)
        .args([
            "journal",
            "correct",
            &file,
            "--target",
            "artifact",
            "--field",
            "title",
            "--value",
            "Right title",
        ])
        .assert()
        .success();

    let open = json_stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    assert_eq!(open["open"][0]["heading"], "# Right title", "{open}");
    let catchup = json_stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--journal", "--json"]),
    );
    assert_eq!(catchup["files"][0]["heading"], "# Right title", "{catchup}");
    // The artifact keeps the heading it was filed with.
    assert!(artifact_body(&repo, &file).contains("# Wrong title"));
}

#[test]
fn journal_open_counts_positions_standing_on_a_filed_claim() {
    let repo = Repo::new();
    let file = todo_fixture(&repo, "amended-claim", "A claim");
    let plain = todo_fixture(&repo, "plain-claim", "Another claim");
    for _ in 0..2 {
        stanced_position(&repo, &file, "amend");
    }

    let queue = json_stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    let row = |name: &str| {
        queue["open"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["file"] == name)
            .unwrap()
            .clone()
    };
    assert_eq!(row(&file)["amendments"], 2, "{queue}");
    assert!(row(&plain)["amendments"].is_null(), "{queue}");
    let text = stdout(repo.arc(&repo.root).args(["journal", "open"]));
    assert!(text.contains("[amended ×2]"), "{text}");
    assert_eq!(text.matches("[amended ×").count(), 1, "{text}");

    // A retracted position is not an amendment in force.
    let withdrawn = journal_events(&journal_dir(&repo))
        .into_iter()
        .rev()
        .find(|event| event["event"] == "position")
        .unwrap()["position_id"]
        .as_str()
        .unwrap()
        .to_string();
    repo.arc(&repo.root)
        .args([
            "journal",
            "retract",
            &file,
            "--target",
            &withdrawn,
            "--body-file",
            "-",
        ])
        .write_stdin("Filed against the wrong claim.\n")
        .assert()
        .success();
    let queue = json_stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    assert_eq!(
        row(&file)["amendments"],
        2,
        "the earlier queue is unchanged"
    );
    assert_eq!(
        queue["open"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["file"] == file.as_str())
            .unwrap()["amendments"],
        1,
        "{queue}"
    );
}

#[test]
fn journal_open_leaves_a_discussion_without_an_amendment_count() {
    let repo = Repo::new();
    let file = discussion_fixture(&repo, "argued-not-amended");
    stanced_position(&repo, &file, "for");

    let queue = json_stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    let row = queue["open"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["file"] == file.as_str())
        .unwrap();
    assert!(row["amendments"].is_null(), "{queue}");
}

#[test]
fn journal_correct_renames_the_identity_a_position_is_attributed_to() {
    let repo = Repo::new();
    let file = discussion_fixture(&repo, "corrected-identity");
    let position = stanced_position(&repo, &file, "for");

    for (field, value) in [("actor", "the-real-author"), ("model", "the-real-model")] {
        repo.arc(&repo.root)
            .args([
                "journal", "correct", &file, "--target", &position, "--field", field, "--value",
                value,
            ])
            .assert()
            .success();
    }

    let summary = discussion_summary_json(&repo, &file);
    assert_eq!(
        summary["rounds"][0]["positions"][0]["actor"], "the-real-author",
        "{summary}"
    );
    assert_eq!(
        summary["participants"][0], "the-real-model via test",
        "{summary}"
    );
    // The heading keeps the identity that filed it: a correction says who
    // argued, never that somebody else wrote the block.
    assert!(
        artifact_body(&repo, &file).contains(&format!("### Position {position} (tester,")),
        "{}",
        artifact_body(&repo, &file)
    );
}

/// The mechanical half of a handoff is read from the repository rather than
/// transcribed: branch, head, distance from the change's target, cleanliness,
/// worktree, change and claim, queue depth, and the installed build.
#[test]
fn journal_handoff_derives_state_inside_a_change_worktree() {
    let repo = Repo::new();
    let (change_id, worktree, head) = change_with_patchset(&repo, "derived");
    let body = repo.home.join("body.md");
    fs::write(&body, "learned x\n").unwrap();

    let out = stdout(repo.arc(&worktree).args([
        "journal",
        "handoff",
        "derived-state",
        "--derive",
        "--body-file",
        body.to_str().unwrap(),
    ]));
    let text = fs::read_to_string(out.trim()).unwrap();

    // The heading comes first, then the derived state, then the body.
    assert!(
        text.starts_with("# Derived state\n\n## State (derived at "),
        "{text}"
    );
    let root = fs::canonicalize(&repo.root).unwrap();
    let checkout = fs::canonicalize(&worktree).unwrap();
    let branch = git_out(&worktree, &["rev-parse", "--abbrev-ref", "HEAD"]);
    for line in [
        format!("- repository: {}\n", root.display()),
        format!("- branch: {branch}\n"),
        format!("- head: {}\n", &head[..8]),
        "- target: master\n".to_string(),
        // One commit sits on the branch and nothing has moved on master.
        "- ahead: 1\n".to_string(),
        "- behind: 0\n".to_string(),
        "- tree: clean\n".to_string(),
        format!("- worktree: {}\n", checkout.display()),
        format!("- change: {change_id}\n"),
    ] {
        assert!(text.contains(&line), "missing {line:?} in {text}");
    }
    // Stage, claim, queue depth and installed build are answered rather than
    // left unknown from inside a claimed change.
    for label in ["- stage: ", "- claim: ", "- open journal items: "] {
        let value = text
            .lines()
            .find_map(|line| line.strip_prefix(label))
            .unwrap_or_else(|| panic!("no {label:?} line in {text}"));
        assert_ne!(value, "unknown", "{label} in {text}");
    }
    assert!(text.contains("- installed Arc build: "), "{text}");
    assert!(
        text.contains(&format!(
            "- primary repository head: {}\n",
            &repo.head(&repo.root)[..8]
        )),
        "{text}"
    );
    // The body follows the derived section rather than being replaced by it.
    assert!(text.ends_with("learned x\n"), "{text}");
}

/// A handoff only reads the ledger for its change facts, so a checkout whose
/// policy cannot be parsed still names its change, stage, and claim.
#[test]
fn journal_handoff_derives_change_facts_past_a_broken_policy() {
    let repo = Repo::new();
    let (change_id, worktree, _) = change_with_patchset(&repo, "derived-broken");
    fs::create_dir_all(worktree.join(".arc")).unwrap();
    fs::write(worktree.join(".arc/policy.toml"), "[policy\n").unwrap();
    let body = repo.home.join("body.md");
    fs::write(&body, "learned x\n").unwrap();

    let out = stdout(repo.arc(&worktree).args([
        "journal",
        "handoff",
        "derived-broken-state",
        "--derive",
        "--body-file",
        body.to_str().unwrap(),
    ]));
    let text = fs::read_to_string(out.trim()).unwrap();
    assert!(text.contains(&format!("- change: {change_id}\n")), "{text}");
    for label in ["- stage: ", "- claim: "] {
        let value = text
            .lines()
            .find_map(|line| line.strip_prefix(label))
            .unwrap_or_else(|| panic!("no {label:?} line in {text}"));
        assert_ne!(value, "unknown", "{label} in {text}");
    }
}

/// A handoff is written wherever a session stops, including outside every
/// open change. The facts that depend on one say so instead of vanishing: an
/// absent line cannot be told apart from a fact nobody recorded.
#[test]
fn journal_handoff_derive_reports_unknown_outside_any_change() {
    let repo = Repo::new();
    let body = repo.home.join("body.md");
    fs::write(&body, "learned x\n").unwrap();

    let out = stdout(repo.arc(&repo.root).args([
        "journal",
        "handoff",
        "no-change",
        "--derive",
        "--body-file",
        body.to_str().unwrap(),
    ]));
    let text = fs::read_to_string(out.trim()).unwrap();

    for line in [
        "- target: unknown\n",
        "- ahead: unknown\n",
        "- behind: unknown\n",
        "- change: unknown\n",
        "- stage: unknown\n",
        "- claim: unknown\n",
    ] {
        assert!(text.contains(line), "missing {line:?} in {text}");
    }
    // What the repository can still answer is answered.
    assert!(text.contains("- branch: master\n"), "{text}");
    assert!(text.contains("- tree: clean\n"), "{text}");
}

/// Uncommitted work is the fact a successor most needs and the one a
/// hand-written handoff most often omits.
#[test]
fn journal_handoff_derive_reports_a_dirty_tree() {
    let repo = Repo::new();
    let body = repo.home.join("body.md");
    fs::write(&body, "learned x\n").unwrap();
    fs::write(repo.root.join("scratch.txt"), "half-done\n").unwrap();

    let out = stdout(repo.arc(&repo.root).args([
        "journal",
        "handoff",
        "dirty-tree",
        "--derive",
        "--body-file",
        body.to_str().unwrap(),
    ]));

    let text = fs::read_to_string(out.trim()).unwrap();
    assert!(text.contains("- tree: dirty\n"), "{text}");
}

/// There is no repository state to read outside a repository, and the refusal
/// lands before the body is read so `--body-file -` cannot wait on stdin for a
/// write that can never happen.
#[test]
fn journal_handoff_derive_is_refused_outside_git() {
    let repo = Repo::new();
    let outside = repo.home.join("elsewhere");
    fs::create_dir_all(&outside).unwrap();

    repo.arc(&outside)
        .args([
            "journal",
            "handoff",
            "no-repo",
            "--derive",
            "--body-file",
            "-",
        ])
        .write_stdin("learned x\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains("is not inside a Git repository"));
}

/// Without `--derive` a handoff is the body and nothing else, so an author
/// who wants to write the whole artifact by hand still can.
#[test]
fn journal_handoff_without_derive_writes_the_body_verbatim() {
    let repo = Repo::new();
    let body_path = repo.home.join("body.md");
    let body = "# Handoff\n\nbranch: mine\nlearned x\n";
    fs::write(&body_path, body).unwrap();

    let out = stdout(repo.arc(&repo.root).args([
        "journal",
        "handoff",
        "verbatim",
        "--body-file",
        body_path.to_str().unwrap(),
    ]));

    assert_eq!(fs::read_to_string(out.trim()).unwrap(), body);
}

/// The spec a source-carrying write declares in these tests.
const PROBE_SOURCE: &str = "harness=claude session=abc ts=2026-09-03T00:00:00Z";

/// Write one artifact of `kind` under `topic`, declaring a source and key.
fn source_write(repo: &Repo, kind: &str, topic: &str, spec: &str, item_key: &str) -> String {
    let mut args = if matches!(kind, "later" | "incident" | "review") {
        vec!["journal", "note", "--kind", kind, topic]
    } else {
        vec!["journal", kind, topic]
    };
    args.extend(["--title", "T", "--source", spec, "--item-key", item_key]);
    stdout(repo.arc(&repo.root).args(args)).trim().to_string()
}

fn file_of(printed: &str) -> String {
    PathBuf::from(printed)
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string()
}

fn source_json(repo: &Repo, harness: &str, session: &str) -> serde_json::Value {
    json_stdout(repo.arc(&repo.root).args([
        "journal",
        "source",
        "--harness",
        harness,
        "--session",
        session,
        "--json",
    ]))
}

#[test]
fn journal_source_reference_is_recorded_by_every_write_kind_and_by_log() {
    let repo = Repo::new();
    let dir = journal_dir(&repo);
    // Every kind routes through the same write, so a source declared on any of
    // them lands on the event that filed it.
    for (index, kind) in [
        "todo",
        "handoff",
        "plan",
        "conclusion",
        "decision",
        "memory",
        "later",
        "feature-request",
        "incident",
        "review",
        "note",
    ]
    .iter()
    .enumerate()
    {
        let key = format!("k{index}");
        let printed = source_write(&repo, kind, "sourced", PROBE_SOURCE, &key);
        let file = file_of(&printed);
        let event = journal_events(&dir)
            .into_iter()
            .find(|event| event["file"] == file.as_str())
            .unwrap_or_else(|| panic!("no event for {file}"));
        assert_eq!(event["source"]["harness"], "claude", "{event}");
        assert_eq!(event["source"]["session"], "abc", "{event}");
        assert_eq!(event["source"]["ts"], "2026-09-03T00:00:00Z", "{event}");
        assert_eq!(event["item_key"], key.as_str(), "{event}");
    }

    repo.arc(&repo.root)
        .args([
            "journal",
            "log",
            "sourced",
            "a logged item",
            "--source",
            PROBE_SOURCE,
            "--item-key",
            "logged",
        ])
        .assert()
        .success();
    let logged = journal_events(&dir)
        .into_iter()
        .find(|event| event["item_key"] == "logged")
        .unwrap();
    assert_eq!(logged["event"], "log", "{logged}");
    assert_eq!(logged["source"]["session"], "abc", "{logged}");
}

#[test]
fn journal_source_omits_optional_fields_that_were_not_supplied() {
    let repo = Repo::new();
    let dir = journal_dir(&repo);
    source_write(&repo, "todo", "minimal", PROBE_SOURCE, "bare");
    let event = journal_events(&dir)
        .into_iter()
        .find(|event| event["item_key"] == "bare")
        .unwrap();
    // Absent stays absent: a turn reference is never synthesized from the
    // timestamp that is present.
    assert!(event["source"].get("turn").is_none(), "{event}");
    assert!(event["source"].get("schema").is_none(), "{event}");
    assert!(event["source"].get("coverage").is_none(), "{event}");

    source_write(
        &repo,
        "todo",
        "full",
        "harness=codex session=zzz ts=2026-09-01T00:00:00Z turn=7 schema=ending/2 coverage=truncated",
        "rich",
    );
    let event = journal_events(&dir)
        .into_iter()
        .find(|event| event["item_key"] == "rich")
        .unwrap();
    assert_eq!(event["source"]["turn"], 7, "{event}");
    assert_eq!(event["source"]["schema"], "ending/2", "{event}");
    assert_eq!(event["source"]["coverage"], "truncated", "{event}");
}

#[test]
fn journal_repeating_one_source_item_writes_nothing_and_returns_its_disposition() {
    let repo = Repo::new();
    let dir = journal_dir(&repo);
    let file = file_of(&source_write(&repo, "todo", "rescan", PROBE_SOURCE, "k1"));

    let before = journal_events(&dir).len();
    let repeated = stdout(repo.arc(&repo.root).args([
        "journal",
        "todo",
        "rescan",
        "--title",
        "T",
        "--source",
        PROBE_SOURCE,
        "--item-key",
        "k1",
    ]));
    assert_eq!(repeated, format!("existing: {file} [open]\n"));
    assert_eq!(
        journal_events(&dir).len(),
        before,
        "a repeat recorded an event"
    );
    let artifacts: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .filter_map(|entry| {
            let name = entry.unwrap().file_name().to_string_lossy().to_string();
            name.ends_with("-todo.md").then_some(name)
        })
        .collect();
    assert_eq!(artifacts, vec![file], "a repeat wrote a second artifact");
}

#[test]
fn journal_two_item_keys_from_one_session_stay_distinct() {
    let repo = Repo::new();
    let first = file_of(&source_write(&repo, "todo", "one", PROBE_SOURCE, "k1"));
    let second = file_of(&source_write(&repo, "todo", "two", PROBE_SOURCE, "k2"));
    assert_ne!(first, second);

    let report = source_json(&repo, "claude", "abc");
    let items = report["items"].as_array().unwrap();
    assert_eq!(items.len(), 2, "{report}");
    assert_eq!(items[0]["item_key"], "k1", "{report}");
    assert_eq!(items[0]["file"], first.as_str(), "{report}");
    assert_eq!(items[1]["item_key"], "k2", "{report}");
    assert_eq!(items[1]["file"], second.as_str(), "{report}");
}

#[test]
fn journal_consuming_an_item_changes_the_disposition_a_rescan_is_given() {
    let repo = Repo::new();
    let file = file_of(&source_write(
        &repo,
        "todo",
        "discharged",
        PROBE_SOURCE,
        "k1",
    ));
    repo.arc(&repo.root)
        .args(["journal", "consume", &file, "--outcome", "done"])
        .assert()
        .success();

    let repeated = stdout(repo.arc(&repo.root).args([
        "journal",
        "todo",
        "discharged",
        "--title",
        "T",
        "--source",
        PROBE_SOURCE,
        "--item-key",
        "k1",
    ]));
    assert_eq!(repeated, format!("existing: {file} [consumed:done]\n"));
    let report = source_json(&repo, "claude", "abc");
    assert_eq!(
        report["items"][0]["disposition"], "consumed:done",
        "{report}"
    );

    // Every consume outcome spells the same way, so the prefix alone separates
    // a disposed item from one still waiting.
    let moved = file_of(&source_write(&repo, "todo", "moved", PROBE_SOURCE, "k2"));
    repo.arc(&repo.root)
        .args(["journal", "consume", &moved, "--outcome", "superseded"])
        .assert()
        .success();
    let discarded = file_of(&source_write(&repo, "todo", "dropped", PROBE_SOURCE, "k3"));
    repo.arc(&repo.root)
        .args(["journal", "consume", &discarded, "--outcome", "discarded"])
        .assert()
        .success();
    let report = source_json(&repo, "claude", "abc");
    assert_eq!(
        report["items"][1]["disposition"], "consumed:superseded",
        "{report}"
    );
    assert_eq!(
        report["items"][2]["disposition"], "consumed:discarded",
        "{report}"
    );
}

#[test]
fn journal_no_action_is_recorded_as_a_log_event_and_answers_a_rescan() {
    let repo = Repo::new();
    let dir = journal_dir(&repo);
    repo.arc(&repo.root)
        .args([
            "journal",
            "log",
            "judged",
            "nothing worth filing",
            "--source",
            PROBE_SOURCE,
            "--item-key",
            "k1",
            "--outcome",
            "no-action",
        ])
        .assert()
        .success();
    // A no-action judgment must not put an artifact into any queue.
    let text = stdout(repo.arc(&repo.root).args(["journal", "open"]));
    assert!(!text.contains("judged"), "{text}");

    let event = journal_events(&dir)
        .into_iter()
        .find(|event| event["item_key"] == "k1")
        .unwrap();
    assert_eq!(event["event"], "log", "{event}");
    assert_eq!(event["outcome"], "no-action", "{event}");
    let recorded_ts = event["ts"].as_str().unwrap().to_string();

    let repeated = stdout(repo.arc(&repo.root).args([
        "journal",
        "todo",
        "judged",
        "--title",
        "T",
        "--source",
        PROBE_SOURCE,
        "--item-key",
        "k1",
    ]));
    assert_eq!(repeated, format!("existing: {recorded_ts} [no-action]\n"));
    let report = source_json(&repo, "claude", "abc");
    assert_eq!(report["items"][0]["disposition"], "no-action", "{report}");
    assert!(report["items"][0].get("file").is_none(), "{report}");
}

#[test]
fn journal_source_attach_adds_a_second_recording_to_one_artifact() {
    let repo = Repo::new();
    let file = file_of(&source_write(
        &repo,
        "todo",
        "twice-evidenced",
        PROBE_SOURCE,
        "k1",
    ));
    let second = "harness=codex session=zzz ts=2026-09-01T00:00:00Z turn=7";
    let attached = stdout(repo.arc(&repo.root).args([
        "journal",
        "source-attach",
        &file,
        "--source",
        second,
        "--item-key",
        "j9",
    ]));
    assert_eq!(attached, format!("attached: {file}\n"));

    // One artifact, reachable from either recording.
    let claude = source_json(&repo, "claude", "abc");
    assert_eq!(claude["items"][0]["file"], file.as_str(), "{claude}");
    let codex = source_json(&repo, "codex", "zzz");
    assert_eq!(codex["items"][0]["item_key"], "j9", "{codex}");
    assert_eq!(codex["items"][0]["file"], file.as_str(), "{codex}");
    assert_eq!(codex["items"][0]["disposition"], "open", "{codex}");
    assert_eq!(
        codex["items"][0]["events"][0]["event"], "source-attach",
        "{codex}"
    );

    // Both sources ride the queue row and the artifact view.
    let open = json_stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    let sources = open["open"][0]["sources"].as_array().unwrap();
    assert_eq!(sources.len(), 2, "{open}");
    assert_eq!(sources[1]["turn"], 7, "{open}");

    let shown = repo
        .arc(&repo.root)
        .args(["journal", "show", &file])
        .output()
        .unwrap();
    let annotations = String::from_utf8_lossy(&shown.stderr);
    assert!(annotations.contains("session=abc"), "{annotations}");
    assert!(
        annotations.contains("session=zzz ts=2026-09-01T00:00:00Z turn=7 item-key=j9"),
        "{annotations}"
    );
    // The body is what `show` prints: its stream stays the artifact, verbatim.
    assert_eq!(String::from_utf8_lossy(&shown.stdout), "# T\n\n");
}

#[test]
fn journal_refuses_a_malformed_source_and_a_key_without_one() {
    let repo = Repo::new();
    let dir = journal_dir(&repo);
    for spec in [
        "harness=claude session=abc",
        "harness=claude session=abc ts=not-a-timestamp",
        "harness=claude session=abc ts=2026-09-03T00:00:00Z bogus=1",
        "harness=claude session=abc ts=2026-09-03T00:00:00Z turn=seven",
        "harness=claude session=abc ts=2026-09-03T00:00:00Z harness=other",
        "harnessclaude",
        "harness= session=abc ts=2026-09-03T00:00:00Z",
    ] {
        repo.arc(&repo.root)
            .args([
                "journal", "todo", "refused", "--title", "T", "--source", spec,
            ])
            .assert()
            .failure();
    }
    // A key indexes into a source, so it is refused without one.
    repo.arc(&repo.root)
        .args([
            "journal",
            "todo",
            "refused",
            "--title",
            "T",
            "--item-key",
            "k1",
        ])
        .assert()
        .failure();
    // `no-action` is the only outcome a log line may carry.
    repo.arc(&repo.root)
        .args([
            "journal",
            "log",
            "refused",
            "m",
            "--source",
            PROBE_SOURCE,
            "--item-key",
            "k1",
            "--outcome",
            "done",
        ])
        .assert()
        .failure();
    assert!(
        !dir.join("events.jsonl").exists(),
        "a refusal wrote an event"
    );
}

#[test]
fn journal_events_without_source_fields_still_load() {
    let repo = Repo::new();
    let dir = journal_dir(&repo);
    fs::create_dir_all(&dir).unwrap();
    let name = "20260101T000000Z-legacy-todo.md";
    fs::write(dir.join(name), "# Legacy\n").unwrap();
    fs::write(
        dir.join("events.jsonl"),
        concat!(
            "{\"schema\":\"journal-events/1\",\"ts\":\"2026-01-01T00:00:00Z\",",
            "\"harness\":\"test\",\"session\":\"test\",\"topic\":\"legacy\",",
            "\"event\":\"note\",\"file\":\"20260101T000000Z-legacy-todo.md\"}\n",
        ),
    )
    .unwrap();

    let text = stdout(repo.arc(&repo.root).args(["journal", "open"]));
    assert!(text.contains("legacy"), "{text}");
    // An item carrying no source is not a source-less row with an empty list.
    let open = json_stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    assert!(open["open"][0].get("sources").is_none(), "{open}");
    repo.arc(&repo.root)
        .args(["journal", "doctor"])
        .assert()
        .success()
        .stdout(predicates::str::contains("unknown-jsonl-event").not());
}

#[test]
fn journal_doctor_reports_an_unusable_source_reference() {
    let repo = Repo::new();
    let dir = journal_dir(&repo);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("events.jsonl"),
        concat!(
            // A coordinate whose timestamp resolves to nothing.
            "{\"schema\":\"journal-events/1\",\"ts\":\"2026-01-01T00:00:00Z\",",
            "\"harness\":\"test\",\"session\":\"test\",\"topic\":\"broken\",",
            "\"event\":\"log\",\"message\":\"m\",",
            "\"source\":{\"harness\":\"c\",\"session\":\"s\",\"ts\":\"whenever\"}}\n",
            // A key with no source to index into.
            "{\"schema\":\"journal-events/1\",\"ts\":\"2026-01-01T00:00:01Z\",",
            "\"harness\":\"test\",\"session\":\"test\",\"topic\":\"broken\",",
            "\"event\":\"log\",\"message\":\"m\",\"item_key\":\"orphan\"}\n",
        ),
    )
    .unwrap();
    let text = stdout_any_status(repo.arc(&repo.root).args(["journal", "doctor"]));
    assert_eq!(text.matches("unknown-jsonl-event").count(), 2, "{text}");
}

#[test]
fn journal_source_report_shape_and_empty_answer() {
    let repo = Repo::new();
    let file = file_of(&source_write(&repo, "todo", "shaped", PROBE_SOURCE, "k1"));
    let report = source_json(&repo, "claude", "abc");
    assert_eq!(report["schema"], "journal-source/2", "{report}");
    assert_eq!(report["harness"], "claude", "{report}");
    assert_eq!(report["session"], "abc", "{report}");
    let item = &report["items"][0];
    assert_eq!(item["item_key"], "k1", "{report}");
    assert_eq!(item["disposition"], "open", "{report}");
    assert_eq!(item["file"], file.as_str(), "{report}");
    let event = &item["events"][0];
    assert_eq!(event["event"], "note", "{report}");
    assert_eq!(event["topic"], "shaped", "{report}");
    assert_eq!(event["file"], file.as_str(), "{report}");
    assert_eq!(event["source"]["session"], "abc", "{report}");

    // One key can be asked for on its own.
    let one = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "source",
        "--harness",
        "claude",
        "--session",
        "abc",
        "--item-key",
        "k1",
        "--json",
    ]));
    assert_eq!(one["items"].as_array().unwrap().len(), 1, "{one}");

    // A recording that produced nothing here says so rather than failing.
    let none = stdout(repo.arc(&repo.root).args([
        "journal",
        "source",
        "--harness",
        "claude",
        "--session",
        "never",
    ]));
    assert_eq!(none, "no items recorded for claude/never\n");
}

/// Every question id on one discussion, oldest first.
fn question_ids(repo: &Repo, file: &str) -> Vec<String> {
    json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "discussion", file, "--json"]),
    )["questions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|question| question["id"].as_str().unwrap().to_string())
        .collect()
}

fn pose(repo: &Repo, file: &str, body: &str) {
    repo.arc(&repo.root)
        .args([
            "journal",
            "question",
            file,
            "--placement",
            "closing",
            "--option",
            "one-go",
            "--option",
            "staged",
            "--body-file",
            "-",
        ])
        .write_stdin(body.to_string())
        .assert()
        .success();
}

fn deliver(repo: &Repo, file: &str, question: &str, to: &str) -> assert_cmd::assert::Assert {
    repo.arc(&repo.root)
        .args([
            "journal",
            "delivered",
            file,
            "--question",
            question,
            "--to",
            to,
        ])
        .assert()
}

/// How many markers name the delivery facility. One is the invariant: the
/// marker dates the facility, and a second would redate it.
fn delivery_markers(repo: &Repo) -> usize {
    fs::read_to_string(journal_dir(repo).join("events.jsonl"))
        .unwrap()
        .lines()
        .filter(|line| {
            let event: serde_json::Value = serde_json::from_str(line).unwrap();
            event["event"] == "capability" && event["name"] == "question-delivery"
        })
        .count()
}

/// The delivery state of one question in the `questions` queue.
fn queue_state(repo: &Repo, question: &str) -> String {
    let queue = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "questions", "--json"]),
    );
    queue["questions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["question"] == question)
        .unwrap_or_else(|| panic!("{question} is not in the queue: {queue}"))["delivery"]
        .as_str()
        .unwrap()
        .to_string()
}

/// Who may settle a question and whether anybody was asked are different
/// facts, and a queue carrying only the first reports a question nobody
/// prompted and a question waiting on a reply as the same work.
#[test]
fn a_question_records_whether_anyone_was_asked() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "rollout", "# One go, or staged?\n");

    // A question from before this journal recorded the facility. It is written
    // as a bare event because that is the only way one can exist: every build
    // that poses a question now marks the facility while doing so.
    let legacy = "q-01legacy0000000000000000";
    let event = serde_json::json!({
        "schema": "journal-events/1",
        "ts": "2026-01-01T00:00:01Z",
        "harness": "test",
        "session": "test",
        "topic": "rollout",
        "event": "question",
        "file": file,
        "question_id": legacy,
        "placement": "closing",
        "options": ["one-go", "staged"],
    });
    use std::io::Write;
    writeln!(
        fs::OpenOptions::new()
            .append(true)
            .open(journal_dir(&repo).join("events.jsonl"))
            .unwrap(),
        "{event}"
    )
    .unwrap();
    assert_eq!(queue_state(&repo, legacy), "unknown");

    // Posing marks the facility, so the question posed under it carries a real
    // negative: nobody was asked, and prompting work remains.
    pose(&repo, &file, "The one that gets delivered.\n");
    let delivered = question_ids(&repo, &file)
        .into_iter()
        .find(|id| id != legacy)
        .expect("the posed question");
    assert_eq!(queue_state(&repo, &delivered), "unasked");
    // The marker does not reach backwards over what preceded it.
    assert_eq!(queue_state(&repo, legacy), "unknown");

    deliver(&repo, &file, &delivered, "person").success();
    assert_eq!(queue_state(&repo, &delivered), "delivered");
    assert_eq!(queue_state(&repo, legacy), "unknown");

    // Every event this build wrote shares one second-granular timestamp, so
    // the boundary is the marker's place in the log rather than a comparison
    // of stamps.
    pose(&repo, &file, "Posed once deliveries were being recorded.\n");
    let unasked = question_ids(&repo, &file)
        .into_iter()
        .find(|id| id != legacy && *id != delivered)
        .expect("the second posed question");
    assert_eq!(queue_state(&repo, &unasked), "unasked");
    assert_eq!(delivery_markers(&repo), 1);

    let queue = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "questions", "--json"]),
    );
    assert_eq!(queue["schema"], "arc-journal-questions/4", "{queue}");
    // The boundary is published, because `unknown` cannot be read without it.
    assert!(queue["question_delivery"]["since"].is_string(), "{queue}");
    assert!(
        queue["question_delivery"]["revision"].is_string(),
        "{queue}"
    );

    // The text listing leads with the state, and the answer hint stays.
    let text = stdout(repo.arc(&repo.root).args(["journal", "questions"]));
    assert!(text.contains("[unasked]"), "{text}");
    assert!(text.contains("[delivered]"), "{text}");
    assert!(text.contains("[unknown]"), "{text}");
    assert!(
        text.contains(&format!(
            "answer: arc journal answer {file} --question {delivered}"
        )),
        "{text}"
    );
}

/// A project that has never delivered anything must still be able to say that
/// nobody has been asked. Posing marks the facility for that reason: waiting
/// for a first delivery would leave every question in such a project reading
/// as though it predated the record, and the state that means prompting work
/// remains would be unreachable.
#[test]
fn posing_a_question_marks_the_delivery_facility() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "fresh", "# Nothing delivered here.\n");
    pose(&repo, &file, "The first question this journal has held.\n");

    let question = question_id(&repo, &file);
    assert_eq!(queue_state(&repo, &question), "unasked");
    assert_eq!(delivery_markers(&repo), 1);

    // A second question does not redate the facility.
    pose(&repo, &file, "The second.\n");
    assert_eq!(delivery_markers(&repo), 1);
}

/// A delivery is recorded for each shape a question's settle-by can take, and
/// a question waiting on one named delegate is not asked by prompting somebody
/// else: recording that would report prompting work against an audience that
/// cannot settle the question.
#[test]
fn delivery_matches_the_audience_a_question_waits_on() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "audiences", "# Who settles what?\n");

    for settle in [
        vec!["--settle-by", "person"],
        vec!["--settle-by", "anyone"],
        vec!["--settle-by", "delegate", "--delegate", "sol"],
    ] {
        let mut args = vec![
            "journal",
            "question",
            &file,
            "--placement",
            "closing",
            "--option",
            "one-go",
            "--option",
            "staged",
            "--body-file",
            "-",
        ];
        args.extend(settle);
        repo.arc(&repo.root)
            .args(args)
            .write_stdin("Posed for one audience.\n")
            .assert()
            .success();
    }
    let posed = question_ids(&repo, &file);

    deliver(&repo, &file, &posed[0], "person").success();
    deliver(&repo, &file, &posed[1], "anyone").success();

    // A different delegate is refused, and the refusal names the delegate that
    // may answer rather than only rejecting the value.
    let refused = deliver(&repo, &file, &posed[2], "delegate:luna").failure();
    let message = String::from_utf8(refused.get_output().stderr.clone()).unwrap();
    assert!(message.contains("delegate:sol"), "{message}");

    deliver(&repo, &file, &posed[2], "delegate:sol").success();
    for question in &posed {
        assert_eq!(queue_state(&repo, question), "delivered");
    }

    // A recipient outside the vocabulary is not a recipient.
    deliver(&repo, &file, &posed[0], "the-team").failure();
}

/// Asking twice and hearing nothing is a different fact from asking once, so a
/// repeat delivery is another row and the earlier attempt still stands.
#[test]
fn repeated_deliveries_accumulate_and_the_marker_is_written_once() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "repeat", "# Ask again?\n");
    pose(&repo, &file, "Needs asking more than once.\n");
    let question = question_id(&repo, &file);

    deliver(&repo, &file, &question, "person").success();
    repo.arc(&repo.root)
        .args([
            "journal",
            "delivered",
            &file,
            "--question",
            &question,
            "--to",
            "anyone",
            "--handle",
            "thread/42",
        ])
        .assert()
        .success();
    deliver(&repo, &file, &question, "person").success();

    let queue = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "questions", "--json"]),
    );
    let deliveries = queue["questions"][0]["deliveries"].as_array().unwrap();
    assert_eq!(deliveries.len(), 3, "{queue}");
    assert_eq!(deliveries[0]["to"], "person", "{queue}");
    assert_eq!(deliveries[1]["to"], "anyone", "{queue}");
    // The opaque handle is carried verbatim and only where it was supplied.
    assert_eq!(deliveries[1]["handle"], "thread/42", "{queue}");
    assert!(deliveries[0]["handle"].is_null(), "{queue}");
    assert_eq!(deliveries[2]["to"], "person", "{queue}");
    for delivery in deliveries {
        assert_eq!(delivery["actor"], "tester", "{queue}");
        assert_eq!(delivery["harness"], "test", "{queue}");
        assert_eq!(delivery["session"], "session-a", "{queue}");
    }

    // One marker for the facility, however many deliveries it covers.
    assert_eq!(delivery_markers(&repo), 1);
}

/// An answer ends the question: what was asked on the way stays listed, but
/// nothing is waiting on anybody, and asking again would prompt for a
/// settlement the question already has.
#[test]
fn an_answer_settles_a_delivered_question_and_closes_it_to_delivery() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "settled", "# Decide it.\n");
    pose(&repo, &file, "Delivered, then answered.\n");
    let question = question_id(&repo, &file);
    deliver(&repo, &file, &question, "person").success();

    repo.arc(&repo.root)
        .args([
            "journal",
            "answer",
            &file,
            "--question",
            &question,
            "--option",
            "staged",
            "--body-file",
            "-",
        ])
        .write_stdin("Rollback appetite is low.\n")
        .assert()
        .success();

    let summary =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &file, "--json"]),
        );
    assert_eq!(summary["questions"][0]["delivery"], "answered", "{summary}");
    // The delivery is not erased by the answer; it is how the answer arrived.
    assert_eq!(
        summary["questions"][0]["deliveries"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "{summary}"
    );

    deliver(&repo, &file, &question, "person").failure();
    // A question nobody posed cannot be delivered either.
    deliver(&repo, &file, "q-nope", "person").failure();

    // Both new events replay cleanly.
    let doctor = stdout(repo.arc(&repo.root).args(["journal", "doctor"]));
    assert!(doctor.contains("problems:"), "{doctor}");
    assert!(!doctor.contains("unknown-jsonl-event"), "{doctor}");
    assert!(!doctor.contains("invalid-question-state"), "{doctor}");
}

/// A journal directory this process cannot write, as a sandboxed executor
/// finds it. Restored by the caller so the fixture can be cleaned up.
fn unwritable_journal(repo: &Repo) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let dir = repo.home.join("sealed-journal");
    fs::create_dir_all(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
    dir
}

fn reopen(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();
}

fn outbox(repo: &Repo) -> PathBuf {
    repo.root.join(".arc").join("outbox")
}

fn spool_files(repo: &Repo) -> Vec<String> {
    spool_files_in(&outbox(repo))
}

fn spool_files_in(dir: &Path) -> Vec<String> {
    if !dir.is_dir() {
        return Vec::new();
    }
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
        .filter(|name| name.ends_with(".json"))
        .collect();
    names.sort();
    names
}

/// `--spool` parks a write where a sandbox can reach it, leaving the journal
/// alone. The outbox ignores itself: a spooled write is in-flight state, not
/// project content.
#[test]
fn spool_parks_a_write_in_the_repository() {
    let repo = Repo::new();
    let dir = journal_dir(&repo);
    let spooled = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "todo",
                "sandboxed",
                "--body-file",
                "-",
                "--spool",
            ])
            .write_stdin("what the round deferred\n"),
    );
    assert!(spooled.starts_with("spooled: "), "{spooled}");
    assert_eq!(spool_files(&repo).len(), 1, "{spooled}");
    assert!(
        !dir.join("events.jsonl").exists(),
        "the journal must be untouched"
    );
    assert_eq!(
        fs::read_to_string(outbox(&repo).join(".gitignore")).unwrap(),
        "*\n"
    );

    let name = &spool_files(&repo)[0];
    assert!(name.ends_with("-todo-sandboxed.json"), "{name}");
    let file: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(outbox(&repo).join(name)).unwrap()).unwrap();
    assert_eq!(file["schema"], "arc-journal-spool/2", "{file}");
    assert_eq!(
        file["body"], "# Sandboxed\n\nwhat the round deferred\n",
        "{file}"
    );
    assert_eq!(file["event"]["event"], "note", "{file}");
    assert_eq!(file["event"]["actor"], "tester", "{file}");
    assert_eq!(file["filename"], file["event"]["file"], "{file}");
}

/// The executor that most needs to record a deferral is the one that cannot
/// write the journal, so an unreachable journal spools instead of failing.
#[test]
fn an_unwritable_journal_spools_rather_than_refusing_the_write() {
    let repo = Repo::new();
    let sealed = unwritable_journal(&repo);

    let spooled = stdout(
        repo.arc(&repo.root)
            .env("ARC_JOURNAL_DIR", &sealed)
            .args(["journal", "todo", "sealed", "--body-file", "-"])
            .write_stdin("deferred\n"),
    );
    assert!(spooled.starts_with("spooled: "), "{spooled}");

    let logged = stdout(repo.arc(&repo.root).env("ARC_JOURNAL_DIR", &sealed).args([
        "journal",
        "log",
        "sealed",
        "a line nobody could file",
    ]));
    assert!(logged.starts_with("spooled: "), "{logged}");
    assert_eq!(spool_files(&repo).len(), 2);
    assert!(
        fs::read_dir(&sealed).unwrap().next().is_none(),
        "nothing reached the sealed journal"
    );

    // The writability probe says so before a write discovers it.
    let checked = stdout(
        repo.arc(&repo.root)
            .env("ARC_JOURNAL_DIR", &sealed)
            .args(["config", "--check-writable"]),
    );
    assert!(checked.contains("ok: journal:"), "{checked}");
    assert!(checked.contains("is unwritable"), "{checked}");
    assert!(checked.contains("arc journal spool --promote"), "{checked}");
    reopen(&sealed);
}

/// Promotion files the write and adds a carrier, never a new author: the
/// spooled identity is what the record is for.
#[test]
fn promote_files_the_write_with_its_own_identity() {
    let repo = Repo::new();
    let sealed = unwritable_journal(&repo);
    stdout(
        repo.arc(&repo.root)
            .env("ARC_JOURNAL_DIR", &sealed)
            .env("ARC_ACTOR", "executor")
            .env("ARC_HARNESS", "codex")
            .env("ARC_SESSION", "sandboxed-run")
            .env("ARC_MODEL", "some-model#high")
            .args(["journal", "todo", "sealed", "--body-file", "-"])
            .write_stdin("what the round deferred\n"),
    );
    let listed = stdout(repo.arc(&repo.root).args(["journal", "spool"]));
    assert!(listed.contains("1 spooled write(s)"), "{listed}");
    assert!(listed.contains("-todo-sealed.json"), "{listed}");
    reopen(&sealed);

    let promoted = stdout(
        repo.arc(&repo.root)
            .env("ARC_JOURNAL_DIR", &sealed)
            .env("ARC_ACTOR", "lead")
            .args(["journal", "spool", "--promote"]),
    );
    assert!(promoted.contains("promoted 1, kept 0"), "{promoted}");
    assert!(spool_files(&repo).is_empty(), "the spool file is removed");

    let events = journal_events(&sealed);
    assert_eq!(events.len(), 1, "{events:?}");
    let event = &events[0];
    assert_eq!(event["actor"], "executor", "{event}");
    assert_eq!(event["harness"], "codex", "{event}");
    assert_eq!(event["session"], "sandboxed-run", "{event}");
    assert_eq!(event["model"], "some-model#high", "{event}");
    assert_eq!(event["promoted_by"], "lead", "{event}");

    let artifact = sealed.join(event["file"].as_str().unwrap());
    assert_eq!(
        fs::read_to_string(&artifact).unwrap(),
        "# Sealed\n\nwhat the round deferred\n"
    );
    // A promoted event is valid journal input, not something doctor reports.
    let doctored = stdout(
        repo.arc(&repo.root)
            .env("ARC_JOURNAL_DIR", &sealed)
            .args(["journal", "doctor"]),
    );
    assert!(doctored.contains("problems:\n  (none)"), "{doctored}");
}

/// Two sessions can spool the same text under the same second. Each entry is a
/// write of its own: promoting both files both.
#[test]
fn identical_writes_spooled_in_one_second_are_both_filed() {
    let repo = Repo::new();
    let sealed = unwritable_journal(&repo);
    stdout(
        repo.arc(&repo.root)
            .env("ARC_JOURNAL_DIR", &sealed)
            .args(["journal", "todo", "sealed", "--body-file", "-"])
            .write_stdin("deferred once\n"),
    );
    reopen(&sealed);
    let name = spool_files(&repo)[0].clone();
    let entry = outbox(&repo).join(&name);
    fs::copy(&entry, outbox(&repo).join(format!("twin-{name}"))).unwrap();
    let promoted = stdout(repo.arc(&repo.root).env("ARC_JOURNAL_DIR", &sealed).args([
        "journal",
        "spool",
        "--promote",
    ]));
    assert!(promoted.contains("promoted 2, kept 0"), "{promoted}");
    assert!(spool_files(&repo).is_empty());

    let events = journal_events(&sealed);
    assert_eq!(events.len(), 2, "{events:?}");
    assert_ne!(events[0]["file"], events[1]["file"]);
}

/// A log line the journal refuses goes to the outbox alone. An intent left
/// beside it would file the line a second time once the log is writable.
#[test]
fn a_line_diverted_from_a_read_only_log_is_filed_once() {
    use std::os::unix::fs::PermissionsExt;
    let repo = Repo::new();
    let line = |text: &str| {
        stdout(
            repo.arc(&repo.root)
                .args(["journal", "log", "sealed", text]),
        )
    };
    line("before");
    let dir = journal_dir(&repo);
    let log = dir.join("events.jsonl");
    fs::set_permissions(&log, fs::Permissions::from_mode(0o444)).unwrap();
    let diverted = line("diverted");
    assert!(diverted.contains("spooled:"), "{diverted}");
    assert!(!dir.join("exchange/pending.json").exists());

    fs::set_permissions(&log, fs::Permissions::from_mode(0o644)).unwrap();
    line("after");
    stdout(repo.arc(&repo.root).args(["journal", "spool", "--promote"]));
    let messages: Vec<_> = journal_events(&dir)
        .iter()
        .map(|event| event["message"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(messages, ["before", "after", "diverted"]);
}

/// A spool file arc cannot read is the only copy of that write, so it is
/// reported and left where it is rather than dropped.
#[test]
fn a_malformed_spool_file_is_reported_and_kept() {
    let repo = Repo::new();
    let sealed = unwritable_journal(&repo);
    stdout(repo.arc(&repo.root).env("ARC_JOURNAL_DIR", &sealed).args([
        "journal",
        "log",
        "sealed",
        "a line worth keeping",
    ]));
    reopen(&sealed);
    let broken = outbox(&repo).join("20260101T000000Z-note-broken.json");
    fs::write(&broken, "{not json").unwrap();

    let listed = stdout(repo.arc(&repo.root).args(["journal", "spool"]));
    assert!(listed.contains("unreadable"), "{listed}");

    let promoted = stdout(repo.arc(&repo.root).env("ARC_JOURNAL_DIR", &sealed).args([
        "journal",
        "spool",
        "--promote",
    ]));
    assert!(
        promoted.contains("kept 20260101T000000Z-note-broken.json"),
        "{promoted}"
    );
    assert!(promoted.contains("promoted 1, kept 1"), "{promoted}");
    assert!(broken.is_file(), "the unreadable write stays on disk");
    assert_eq!(
        spool_files(&repo),
        vec![broken.file_name().unwrap().to_string_lossy().to_string()]
    );
    assert_eq!(journal_events(&sealed).len(), 1);
}

#[test]
fn checkpoint_records_structured_fields_and_a_digest_of_the_block_it_appended() {
    let repo = Repo::new();
    let (dir, file) = journal_artifact(&repo, "checkpoint-fields", "todo", "# Queued\n");
    repo.arc(&repo.root)
        .args(["claim", &file])
        .assert()
        .success();

    repo.arc(&repo.root)
        .args(["journal", "checkpoint", &file, "--body-file", "-"])
        .write_stdin("bare direction\n")
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "journal",
            "checkpoint",
            &file,
            "--next",
            "rerun the gate",
            "--gate",
            "cargo test",
            "--blocker",
            "change:abc",
            "--body-file",
            "-",
        ])
        .write_stdin("structured direction\n")
        .assert()
        .success();

    let events = journal_event_log(&dir);
    let checkpoints: Vec<&serde_json::Value> = events
        .iter()
        .filter(|event| event["event"] == "checkpoint")
        .collect();
    assert_eq!(checkpoints.len(), 2);
    assert!(checkpoints[0].get("next").is_none());
    assert_eq!(checkpoints[1]["next"], "rerun the gate");
    assert_eq!(checkpoints[1]["gate"], "cargo test");
    assert_eq!(checkpoints[1]["blocker"], "change:abc");

    // The digest is over exactly the bytes the artifact received, which is
    // what lets a reader tell a rewritten block from an intact one.
    let body = fs::read_to_string(dir.join(&file)).unwrap();
    let id = checkpoints[1]["checkpoint_id"].as_str().unwrap();
    let start = body.find(&format!("\n### Work checkpoint {id}")).unwrap();
    let digest = format!("sha256:{:x}", Sha256::digest(&body.as_bytes()[start..]));
    assert_eq!(checkpoints[1]["digest"], digest.as_str());
    assert!(body.contains(&format!("### Work checkpoint {id} (tester via test,")));
}

#[test]
fn a_checkpoint_correction_supersedes_the_earlier_one_and_doctor_reports_two_tips() {
    let repo = Repo::new();
    let (dir, file) = journal_artifact(&repo, "checkpoint-tips", "todo", "# Queued\n");
    repo.arc(&repo.root)
        .args(["claim", &file])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "journal",
            "checkpoint",
            &file,
            "--next",
            "first",
            "--body-file",
            "-",
        ])
        .write_stdin("first\n")
        .assert()
        .success();
    let first = journal_event_log(&dir)
        .into_iter()
        .rfind(|event| event["event"] == "checkpoint")
        .unwrap()["checkpoint_id"]
        .as_str()
        .unwrap()
        .to_string();

    // A correction is another checkpoint; both blocks stay readable.
    repo.arc(&repo.root)
        .args([
            "journal",
            "checkpoint",
            &file,
            "--next",
            "second",
            "--supersedes",
            &first,
            "--body-file",
            "-",
        ])
        .write_stdin("second\n")
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "journal",
            "checkpoint",
            &file,
            "--supersedes",
            "cp-nosuchcheckpoint",
            "--body-file",
            "-",
        ])
        .write_stdin("dangling\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "no checkpoint cp-nosuchcheckpoint",
        ));

    let body = fs::read_to_string(dir.join(&file)).unwrap();
    assert!(body.contains("first\n") && body.contains("second\n"));
    // Views follow the uncorrected tip.
    let rescued = stdout(repo.arc(&repo.root).args(["catchup", &file]));
    assert!(rescued.contains("next: second"), "{rescued}");
    assert!(!rescued.contains("next: first"), "{rescued}");
    repo.arc(&repo.root)
        .args(["journal", "doctor"])
        .assert()
        .success();

    // Two claims whose tips no `--supersedes` edge converges are two answers
    // to what a successor should read.
    repo.arc(&repo.root)
        .args(["claim", "--release", &file])
        .assert()
        .success();
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "model-b")
        .env("ARC_HARNESS", "cb")
        .env("ARC_SESSION", "sb")
        .args(["claim", &file])
        .assert()
        .success();
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "model-b")
        .env("ARC_HARNESS", "cb")
        .env("ARC_SESSION", "sb")
        .args([
            "journal",
            "checkpoint",
            &file,
            "--next",
            "third",
            "--body-file",
            "-",
        ])
        .write_stdin("third\n")
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["journal", "doctor"])
        .assert()
        .failure()
        .stdout(predicates::str::contains("contested-checkpoint-tip"));
}

/// Run one journal command as `actor`, with harness and session derived from
/// the actor so each identity is distinct.
fn as_actor(repo: &Repo, actor: &str) -> AssertCommand {
    let mut cmd = repo.arc(&repo.root);
    cmd.env("ARC_ACTOR", actor)
        .env("ARC_HARNESS", "h")
        .env("ARC_SESSION", actor);
    cmd
}

/// The newest checkpoint event's id in this journal.
fn last_checkpoint_id(repo: &Repo) -> String {
    journal_event_log(&journal_dir(repo))
        .into_iter()
        .rfind(|event| event["event"] == "checkpoint")
        .unwrap()["checkpoint_id"]
        .as_str()
        .unwrap()
        .to_string()
}

/// Sequential checkpoints are ordinary progress: a claim's later checkpoint
/// replaces its earlier ones without a `--supersedes` edge, so the artifact
/// keeps one current continuation.
#[test]
fn sequential_checkpoints_leave_one_tip_without_an_edge() {
    let repo = Repo::new();
    let (_, file) = journal_artifact(&repo, "progress-tip", "todo", "# Queued\n");
    as_actor(&repo, "model-a")
        .args(["claim", &file])
        .assert()
        .success();
    for next in ["first", "second", "third"] {
        as_actor(&repo, "model-a")
            .args([
                "journal",
                "checkpoint",
                &file,
                "--next",
                next,
                "--body-file",
                "-",
            ])
            .write_stdin(format!("{next}\n"))
            .assert()
            .success();
    }

    let inventory = json_stdout(as_actor(&repo, "model-a").args([
        "journal",
        "list",
        "--inventory",
        "--file",
        &file,
        "--json",
    ]));
    let tips = inventory["items"][0]["checkpoint_tips"].as_array().unwrap();
    assert_eq!(tips.len(), 1, "{inventory}");
    assert_eq!(tips[0]["checkpoint"]["next"], "third");
    as_actor(&repo, "model-a")
        .args(["journal", "doctor"])
        .assert()
        .success();
}

/// A takeover converges several ended claims' tips in one checkpoint, and the
/// history of every claim stays readable.
#[test]
fn a_takeover_converges_several_ended_claims_in_one_checkpoint() {
    let repo = Repo::new();
    let (_, file) = journal_artifact(&repo, "many-tips", "todo", "# Queued\n");
    let mut ended = Vec::new();
    for actor in ["model-a", "model-b"] {
        as_actor(&repo, actor)
            .args(["claim", &file])
            .assert()
            .success();
        as_actor(&repo, actor)
            .args([
                "journal",
                "checkpoint",
                &file,
                "--next",
                actor,
                "--body-file",
                "-",
            ])
            .write_stdin(format!("{actor}\n"))
            .assert()
            .success();
        ended.push(last_checkpoint_id(&repo));
        as_actor(&repo, actor)
            .args(["claim", "--release", &file])
            .assert()
            .success();
    }

    as_actor(&repo, "model-c")
        .args(["claim", &file])
        .assert()
        .success();
    let mut command = as_actor(&repo, "model-c");
    command.args(["journal", "checkpoint", &file, "--next", "takeover"]);
    for target in &ended {
        command.args(["--supersedes", target]);
    }
    command
        .args(["--body-file", "-"])
        .write_stdin("takeover\n")
        .assert()
        .success();
    let takeover = last_checkpoint_id(&repo);

    let events = journal_event_log(&journal_dir(&repo));
    let event = events
        .iter()
        .rfind(|event| event["event"] == "checkpoint")
        .unwrap();
    assert_eq!(
        event["supersedes_checkpoint"].as_str().unwrap(),
        ended[0].as_str()
    );
    let recorded: Vec<&str> = event["supersedes_checkpoints"]
        .as_array()
        .unwrap()
        .iter()
        .map(|target| target.as_str().unwrap())
        .collect();
    assert_eq!(recorded, vec![ended[0].as_str(), ended[1].as_str()]);

    let inventory = json_stdout(as_actor(&repo, "model-c").args([
        "journal",
        "list",
        "--inventory",
        "--file",
        &file,
        "--json",
    ]));
    let tips: Vec<&str> = inventory["items"][0]["checkpoint_tips"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tip| tip["checkpoint"]["checkpoint_id"].as_str().unwrap())
        .collect();
    assert_eq!(tips, vec![takeover.as_str()], "{inventory}");

    // Both ended claims and their checkpoints remain in the projection.
    let claims = inventory["items"][0]["claims"].as_array().unwrap();
    assert_eq!(claims.len(), 3, "{inventory}");
    let history: Vec<&str> = claims
        .iter()
        .flat_map(|claim| claim["checkpoints"].as_array().unwrap().iter())
        .map(|checkpoint| checkpoint["checkpoint_id"].as_str().unwrap())
        .collect();
    for target in &ended {
        assert!(history.contains(&target.as_str()), "{inventory}");
    }

    as_actor(&repo, "model-c")
        .args(["journal", "doctor"])
        .assert()
        .success();
}

/// A prose label written into the artifact body is not an event id: naming it
/// as a `--supersedes` target refuses instead of resolving by position.
#[test]
fn a_prose_checkpoint_label_never_resolves_as_a_supersedes_target() {
    let repo = Repo::new();
    let (dir, file) = journal_artifact(&repo, "prose-label", "todo", "# Queued\n");
    as_actor(&repo, "model-a")
        .args(["claim", &file])
        .assert()
        .success();
    as_actor(&repo, "model-a")
        .args([
            "journal",
            "checkpoint",
            &file,
            "--next",
            "first",
            "--body-file",
            "-",
        ])
        .write_stdin("first\n")
        .assert()
        .success();

    let path = dir.join(&file);
    let mut body = fs::read_to_string(&path).unwrap();
    body.push_str(
        "\n### Work checkpoint cp-hand-written (model-a via h, 2026-01-01T00:00:00Z)\n\nprose only\n",
    );
    fs::write(&path, body).unwrap();

    as_actor(&repo, "model-a")
        .args([
            "journal",
            "checkpoint",
            &file,
            "--next",
            "second",
            "--supersedes",
            "cp-hand-written",
            "--body-file",
            "-",
        ])
        .write_stdin("second\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains("no checkpoint cp-hand-written"));
}

/// A takeover checkpoint that supersedes a tip written by another claim
/// converges the artifact's current continuation: one tip, not two. This is
/// the discriminator between supersession that follows the recorded edge
/// wherever it points and supersession that only counts inside the writing
/// claim.
#[test]
fn a_takeover_checkpoint_converges_a_tip_from_the_previous_claim() {
    let repo = Repo::new();
    let (_, file) = journal_artifact(&repo, "cross-claim-tip", "todo", "# Queued\n");
    let first_owner = |cmd: &mut AssertCommand| {
        cmd.env("ARC_ACTOR", "model-a")
            .env("ARC_HARNESS", "ca")
            .env("ARC_SESSION", "sa");
    };
    let second_owner = |cmd: &mut AssertCommand| {
        cmd.env("ARC_ACTOR", "model-b")
            .env("ARC_HARNESS", "cb")
            .env("ARC_SESSION", "sb");
    };

    let mut claim = repo.arc(&repo.root);
    first_owner(&mut claim);
    claim.args(["claim", &file]).assert().success();
    let mut checkpoint = repo.arc(&repo.root);
    first_owner(&mut checkpoint);
    checkpoint
        .args([
            "journal",
            "checkpoint",
            &file,
            "--next",
            "first",
            "--body-file",
            "-",
        ])
        .write_stdin("first\n")
        .assert()
        .success();
    let first = journal_event_log(&journal_dir(&repo))
        .into_iter()
        .rfind(|event| event["event"] == "checkpoint")
        .unwrap()["checkpoint_id"]
        .as_str()
        .unwrap()
        .to_string();

    let mut release = repo.arc(&repo.root);
    first_owner(&mut release);
    release
        .args(["claim", "--release", &file])
        .assert()
        .success();

    let mut claim = repo.arc(&repo.root);
    second_owner(&mut claim);
    claim.args(["claim", &file]).assert().success();
    let mut checkpoint = repo.arc(&repo.root);
    second_owner(&mut checkpoint);
    checkpoint
        .args([
            "journal",
            "checkpoint",
            &file,
            "--next",
            "second",
            "--supersedes",
            &first,
            "--body-file",
            "-",
        ])
        .write_stdin("second\n")
        .assert()
        .success();

    let inventory = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "list",
        "--inventory",
        "--file",
        &file,
        "--json",
    ]));
    let tips: Vec<&str> = inventory["items"][0]["checkpoint_tips"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tip| tip["checkpoint"]["checkpoint_id"].as_str().unwrap())
        .collect();
    assert_eq!(tips.len(), 1, "{inventory}");
    assert_ne!(tips[0], first.as_str(), "{inventory}");

    repo.arc(&repo.root)
        .args(["journal", "doctor"])
        .assert()
        .success();
}

/// File one artifact whose creation event records the given identity.
///
/// A write refuses a placeholder identity, so the artifact is filed under
/// stand-in values and its creation event then edited to carry the history
/// being repaired, the way an older log records it.
fn artifact_with_identity(
    repo: &Repo,
    topic: &str,
    kind: &str,
    harness: &str,
    session: &str,
    actor: &str,
    model: &str,
) -> String {
    let body = repo.home.join(format!("{topic}-body.md"));
    fs::write(&body, format!("# {topic}\n")).unwrap();
    let out = stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "seed-harness")
            .env("ARC_SESSION", "seed-session")
            .env("ARC_ACTOR", "seed-actor")
            .env("ARC_MODEL", "seed-model")
            .args([
                "journal",
                "note",
                topic,
                "--kind",
                kind,
                "--body-file",
                body.to_str().unwrap(),
            ]),
    );
    let file = PathBuf::from(out.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    let path = journal_dir(repo).join("events.jsonl");
    let log = fs::read_to_string(&path).unwrap();
    let seeded: String = log
        .split_inclusive('\n')
        .map(|line| {
            let event: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
            if event["event"] != "note" || event["file"] != file.as_str() {
                return line.to_string();
            }
            [
                ("harness", "seed-harness", harness),
                ("session", "seed-session", session),
                ("actor", "seed-actor", actor),
                ("model", "seed-model", model),
            ]
            .into_iter()
            .fold(line.to_string(), |line, (field, seed, value)| {
                let recorded = format!("\"{field}\":\"{seed}\"");
                assert!(line.contains(&recorded), "{recorded} missing from {line}");
                line.replace(
                    &recorded,
                    &format!("\"{field}\":{}", serde_json::json!(value)),
                )
            })
        })
        .collect();
    fs::write(&path, seeded).unwrap();
    file
}

/// The event log's lines, so a test can say exactly which one moved.
fn events_bytes(repo: &Repo) -> Vec<u8> {
    fs::read(journal_dir(repo).join("events.jsonl")).unwrap()
}

#[test]
fn journal_reattribute_dry_run_names_the_record_and_writes_nothing() {
    let repo = Repo::new();
    let file = artifact_with_identity(
        &repo,
        "mistyped",
        "todo",
        "pi",
        "unknown",
        "pi:unknown",
        "unknown",
    );
    let before = events_bytes(&repo);

    let text = stdout(repo.arc(&repo.root).args([
        "journal",
        "reattribute",
        &file,
        "--dry-run",
        "--set-actor",
        "model-x",
        "--set-harness",
        "claude",
        "--set-session",
        "sess-x",
        "--set-model",
        "claude-opus-5#high",
    ]));
    assert!(text.contains(&file), "{text}");
    assert!(text.contains("actor: pi:unknown -> model-x"), "{text}");
    assert!(text.contains("harness: pi -> claude"), "{text}");
    assert!(text.contains("session: unknown -> sess-x"), "{text}");
    assert!(text.contains("dry run: nothing written"), "{text}");
    assert_eq!(events_bytes(&repo), before, "dry run must not write");
}

#[test]
fn journal_reattribute_repairs_only_the_selected_creation_event() {
    let repo = Repo::new();
    let file = artifact_with_identity(
        &repo,
        "first-mistype",
        "todo",
        "pi",
        "unknown",
        "pi:unknown",
        "unknown",
    );
    let sibling = artifact_with_identity(
        &repo,
        "second-mistype",
        "todo",
        "pi",
        "unknown",
        "pi:unknown",
        "unknown",
    );
    let before = events_bytes(&repo);

    let text = stdout(repo.arc(&repo.root).args([
        "journal",
        "reattribute",
        &file,
        "--set-actor",
        "model-x",
        "--set-session",
        "sess-x",
    ]));
    assert!(text.contains("repaired:"), "{text}");

    // Only the creation line moved; every other line is byte-identical, and
    // the fields nobody named keep their recorded values.
    let after = events_bytes(&repo);
    let before_lines: Vec<&str> = std::str::from_utf8(&before)
        .unwrap()
        .split_inclusive('\n')
        .collect();
    let after_lines: Vec<&str> = std::str::from_utf8(&after)
        .unwrap()
        .split_inclusive('\n')
        .collect();
    assert_eq!(before_lines.len(), after_lines.len());
    let mut repaired = 0;
    for (index, (before_line, after_line)) in before_lines.iter().zip(&after_lines).enumerate() {
        let event: serde_json::Value = serde_json::from_str(before_line.trim()).unwrap();
        if event["file"] == file.as_str() && event["event"] == "note" {
            repaired += 1;
            let event: serde_json::Value = serde_json::from_str(after_line.trim()).unwrap();
            assert_eq!(event["actor"], "model-x");
            assert_eq!(event["session"], "sess-x");
            assert_eq!(event["harness"], "pi", "an unnamed field keeps its value");
            assert_eq!(
                event["model"], "unknown",
                "an unnamed field keeps its value"
            );
        } else {
            assert_eq!(before_line, after_line, "line {} changed bytes", index + 1);
        }
    }
    assert_eq!(repaired, 1);

    // A sibling filed with the same wrong identity is a separate decision.
    let sibling_event = journal_event_log(&journal_dir(&repo))
        .into_iter()
        .find(|event| event["file"] == sibling.as_str())
        .unwrap();
    assert_eq!(sibling_event["session"], "unknown");

    // Derived views read the corrected identity; the body still round-trips.
    let show = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "show", &file, "--json"]),
    );
    assert_eq!(show["recorded_by"]["actor"], "model-x");
    assert_eq!(show["recorded_by"]["session"], "sess-x");
    assert_eq!(show["recorded_by"]["harness"], "pi");
    repo.arc(&repo.root)
        .args(["journal", "show", &file])
        .assert()
        .success()
        .stdout(predicates::str::contains("# first-mistype"));
    repo.arc(&repo.root)
        .args(["journal", "list", "--inventory", "--file", &file, "--json"])
        .assert()
        .success();

    let doctor = json_stdout(repo.arc(&repo.root).args(["journal", "doctor", "--json"]));
    assert!(
        doctor["problems"].as_array().unwrap().is_empty(),
        "{doctor}"
    );

    // A temporary left by an interrupted replace sits in the staging directory
    // and is not a record or a health problem.
    let staging = journal_dir(&repo).join(".repair-staging");
    fs::create_dir_all(&staging).unwrap();
    fs::write(staging.join(".events.jsonl.crash.tmp"), "partial").unwrap();
    let doctor = json_stdout(repo.arc(&repo.root).args(["journal", "doctor", "--json"]));
    assert!(
        doctor["problems"].as_array().unwrap().is_empty(),
        "{doctor}"
    );

    assert_eq!(
        fs::read(journal_dir(&repo).join("events.jsonl.bak")).unwrap(),
        before,
        "the previous bytes stay recoverable"
    );
}

#[test]
fn journal_reattribute_refuses_a_repeat_or_an_empty_selection() {
    let repo = Repo::new();
    let file = artifact_with_identity(
        &repo,
        "repeatable",
        "todo",
        "pi",
        "unknown",
        "pi:unknown",
        "unknown",
    );
    repo.arc(&repo.root)
        .args(["journal", "reattribute", &file])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "pass at least one of --set-actor",
        ));
    repo.arc(&repo.root)
        .args(["journal", "reattribute", &file, "--set-actor", " "])
        .assert()
        .failure()
        .stderr(predicates::str::contains("--set-actor must not be empty"));

    repo.arc(&repo.root)
        .args(["journal", "reattribute", &file, "--set-actor", "model-x"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["journal", "reattribute", &file, "--set-actor", "model-x"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("already records the requested"));
}

#[test]
fn journal_reattribute_refuses_other_kinds_and_delegated_records() {
    let repo = Repo::new();
    let file = artifact_with_identity(
        &repo,
        "guarded",
        "todo",
        "pi",
        "unknown",
        "pi:unknown",
        "unknown",
    );
    repo.arc(&repo.root)
        .args([
            "journal",
            "reattribute",
            &file,
            "--event",
            "position",
            "--set-actor",
            "model-x",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "events record contribution or decisions",
        ));

    // A creation event recorded for a subject is refused, not reattributed.
    let body = repo.home.join("delegated-body.md");
    fs::write(&body, "# Delegated\n").unwrap();
    let delegated = stdout(
        repo.arc(&repo.root)
            .env("ARC_ON_BEHALF_OF", "someone")
            .args([
                "journal",
                "note",
                "delegated",
                "--kind",
                "todo",
                "--body-file",
                body.to_str().unwrap(),
            ]),
    );
    let delegated = PathBuf::from(delegated.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    repo.arc(&repo.root)
        .args([
            "journal",
            "reattribute",
            &delegated,
            "--set-actor",
            "model-x",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("on-behalf-of subject"));
}

#[test]
fn journal_reattribute_refuses_a_malformed_log_and_writes_nothing() {
    let repo = Repo::new();
    let file = artifact_with_identity(
        &repo,
        "malformed-log",
        "todo",
        "pi",
        "unknown",
        "pi:unknown",
        "unknown",
    );
    let path = journal_dir(&repo).join("events.jsonl");
    let mut text = String::from_utf8(events_bytes(&repo)).unwrap();
    text.push_str("this is not a journal event\n");
    fs::write(&path, &text).unwrap();
    let malformed = fs::read(&path).unwrap();

    repo.arc(&repo.root)
        .args(["journal", "reattribute", &file, "--set-actor", "model-x"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("line 2 is not JSON"));
    assert_eq!(fs::read(&path).unwrap(), malformed, "nothing was rewritten");
}

#[test]
fn journal_reattribute_repairs_a_consumed_artifact_without_touching_lifecycle() {
    let repo = Repo::new();
    let file = artifact_with_identity(
        &repo,
        "consumed-mistype",
        "todo",
        "pi",
        "unknown",
        "pi:unknown",
        "unknown",
    );
    repo.arc(&repo.root)
        .args(["claim", &file])
        .assert()
        .success();
    let claim = artifact_claim_ids(&journal_dir(&repo), &file).remove(0);
    repo.arc(&repo.root)
        .args(["journal", "consume", &file, "--acknowledge-claim", &claim])
        .assert()
        .success();
    let before = events_bytes(&repo);

    repo.arc(&repo.root)
        .args([
            "journal",
            "reattribute",
            &file,
            "--set-session",
            "corrected",
        ])
        .assert()
        .success();
    let show = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "show", &file, "--json"]),
    );
    assert_eq!(show["recorded_by"]["session"], "corrected");

    // The lifecycle events are byte-identical.
    let after = String::from_utf8(events_bytes(&repo)).unwrap();
    let before = String::from_utf8(before).unwrap();
    for (before_line, after_line) in before.lines().zip(after.lines()) {
        let event: serde_json::Value = serde_json::from_str(before_line).unwrap();
        if event["event"] == "note" {
            continue;
        }
        assert_eq!(before_line, after_line);
    }
    let doctor = json_stdout(repo.arc(&repo.root).args(["journal", "doctor", "--json"]));
    assert!(
        doctor["problems"].as_array().unwrap().is_empty(),
        "{doctor}"
    );
}

/// Appending a log line and replacing its file share the event-write lock.
#[test]
fn journal_reattribute_survives_a_concurrent_writer() {
    let repo = Repo::new();
    let file = artifact_with_identity(
        &repo,
        "racing",
        "todo",
        "pi",
        "unknown",
        "pi:unknown",
        "unknown",
    );
    repo.arc(&repo.root)
        .args(["claim", &file])
        .assert()
        .success();
    let binary = std::ffi::OsString::from(arc_binary());
    let arc = || {
        let mut command = Command::new(&binary);
        command
            .current_dir(&repo.root)
            .env("HOME", &repo.home)
            .env("ARC_SANDBOX", &repo.home)
            .env("ARC_ACTOR", "tester")
            .env("ARC_HARNESS", "test")
            .env("ARC_SESSION", "session-a")
            .env("GIT_EDITOR", "true");
        command
    };
    let mut repair = arc();
    repair.args([
        "journal",
        "reattribute",
        &file,
        "--set-session",
        "corrected",
    ]);
    let mut writer = arc();
    writer.args(["journal", "log", "concurrent", "must survive repair"]);
    repair.stdout(Stdio::null()).stderr(Stdio::piped());
    writer.stdout(Stdio::null()).stderr(Stdio::piped());

    let lock_dir = journal_dir(&repo).join(".locks");
    fs::create_dir_all(&lock_dir).unwrap();
    let event_lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_dir.join("events.lock"))
        .unwrap();
    event_lock.lock().unwrap();
    let mut repair = repair.spawn().unwrap();
    let mut writer = writer.spawn().unwrap();
    assert_waiting_on_transition_lock(&mut [&mut repair, &mut writer]);
    event_lock.unlock().unwrap();
    let repair = repair.wait_with_output().unwrap();
    let writer = writer.wait_with_output().unwrap();
    assert!(
        repair.status.success(),
        "the repair failed: {}",
        String::from_utf8_lossy(&repair.stderr)
    );
    assert!(
        writer.status.success(),
        "the writer failed: {}",
        String::from_utf8_lossy(&writer.stderr)
    );

    let events = journal_event_log(&journal_dir(&repo));
    let creation = events
        .iter()
        .find(|event| event["event"] == "note" && event["file"] == file.as_str())
        .unwrap();
    assert_eq!(creation["session"], "corrected");
    assert!(events
        .iter()
        .any(|event| event["event"] == "log" && event["topic"] == "concurrent"));
}

/// File a plan artifact and return its filename.
fn plan_named(repo: &Repo, topic: &str) -> String {
    let out = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                topic,
                "--kind",
                "plan",
                "--body-file",
                "-",
            ])
            .write_stdin(format!("{topic} plan\n")),
    );
    PathBuf::from(out.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string()
}

/// Open a change promoted from `plan`, give it a patchset, and approve it, so
/// closing it is one command away.
fn promoted_change(repo: &Repo, slug: &str, plan: &str) {
    let worktree = repo.home.join(".worktrees").join(format!("repo-{slug}"));
    repo.arc(&repo.root)
        .args(["begin", slug, "--from-journal", plan])
        .assert()
        .success();
    repo.commit(
        &worktree,
        &format!("{slug}.txt"),
        &format!("{slug}\n"),
        &format!("feat: {slug}"),
    );
    repo.arc(&worktree)
        .args(["snapshot", slug])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["review", slug, "--verdict", "approved"])
        .assert()
        .success();
}

/// The queue row for one artifact, from `journal open --json`.
fn open_row(repo: &Repo, file: &str) -> serde_json::Value {
    let open = json_stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    open["open"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["file"] == file)
        .unwrap_or_else(|| panic!("{file} is missing from the open queue: {open}"))
        .clone()
}

#[test]
fn a_plan_with_every_promotion_closed_reads_closed_and_stays_live() {
    let repo = Repo::new();
    let plan = plan_named(&repo, "roadmap");
    promoted_change(&repo, "roadmap-one", &plan);
    assert!(
        open_row(&repo, &plan).get("promotion_state").is_none(),
        "an open promotion leaves the ordinary row"
    );

    repo.arc(&repo.root)
        .args(["land", "roadmap-one"])
        .assert()
        .success();
    assert_eq!(open_row(&repo, &plan)["promotion_state"], "closed");

    // The work the plan drove is over; the artifact is not consumed.
    assert!(!journal_events(&journal_dir(&repo))
        .iter()
        .any(|event| { event["event"] == "consumed" && event["file"] == plan.as_str() }));
    let text = stdout(repo.arc(&repo.root).args(["journal", "open"]));
    assert!(text.contains("roadmap"), "{text}");
    assert!(text.contains("promotions: closed"), "{text}");
}

#[test]
fn a_plan_with_one_open_promotion_keeps_its_ordinary_row() {
    let repo = Repo::new();
    let plan = plan_named(&repo, "umbrella");
    promoted_change(&repo, "umbrella-one", &plan);
    promoted_change(&repo, "umbrella-two", &plan);

    repo.arc(&repo.root)
        .args(["land", "umbrella-one"])
        .assert()
        .success();
    assert!(
        open_row(&repo, &plan).get("promotion_state").is_none(),
        "one promotion still open is not settled"
    );

    repo.arc(&repo.root)
        .args(["land", "--shape", "no-ff", "umbrella-two"])
        .assert()
        .success();
    assert_eq!(open_row(&repo, &plan)["promotion_state"], "closed");
}

#[test]
fn an_abandoned_promotion_counts_as_closed() {
    let repo = Repo::new();
    let plan = plan_named(&repo, "shelved");
    promoted_change(&repo, "shelved-one", &plan);
    repo.arc(&repo.root)
        .args(["close", "shelved-one", "--abandoned"])
        .assert()
        .success();
    assert_eq!(open_row(&repo, &plan)["promotion_state"], "closed");
}

#[test]
fn a_plan_nobody_promoted_has_no_promotion_state() {
    let repo = Repo::new();
    let plan = plan_named(&repo, "untouched");
    let row = open_row(&repo, &plan);
    assert!(row.get("promotion_state").is_none(), "{row}");
    assert!(row["promotions"].as_array().unwrap().is_empty(), "{row}");
}

#[test]
fn integrate_names_the_consume_command_for_the_last_promotion() {
    let repo = Repo::new();
    let plan = plan_named(&repo, "closing-wave");
    promoted_change(&repo, "wave-one", &plan);
    promoted_change(&repo, "wave-two", &plan);

    repo.arc(&repo.root)
        .args(["land", "wave-one"])
        .assert()
        .success()
        .stderr(predicates::str::contains("arc journal consume").not());

    repo.arc(&repo.root)
        .args(["land", "--shape", "no-ff", "wave-two"])
        .assert()
        .success()
        .stderr(predicates::str::contains("every promotion"))
        .stderr(predicates::str::contains(format!(
            "arc journal consume {plan}"
        )));
}

#[test]
fn close_names_the_consume_command_for_the_last_promotion() {
    let repo = Repo::new();
    let plan = plan_named(&repo, "abandoned-wave");
    promoted_change(&repo, "abandon-wave", &plan);
    repo.arc(&repo.root)
        .args(["close", "abandon-wave", "--abandoned"])
        .assert()
        .success()
        .stderr(predicates::str::contains("every promotion"))
        .stderr(predicates::str::contains(format!(
            "arc journal consume {plan}"
        )));
}

#[test]
fn a_checkpoint_needs_a_claim_and_is_refused_once_the_artifact_is_consumed() {
    let repo = Repo::new();
    let (dir, file) = journal_artifact(&repo, "checkpoint-guarded", "todo", "# Queued\n");
    repo.arc(&repo.root)
        .args(["journal", "checkpoint", &file, "--body-file", "-"])
        .write_stdin("unclaimed\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "a checkpoint records progress on a claim",
        ));

    repo.arc(&repo.root)
        .args(["claim", &file])
        .assert()
        .success();
    let claim = artifact_claim_ids(&dir, &file).remove(0);
    repo.arc(&repo.root)
        .args(["journal", "consume", &file, "--acknowledge-claim", &claim])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["journal", "checkpoint", &file, "--body-file", "-"])
        .write_stdin("after the end\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "work on it ended with the artifact",
        ));
}

#[test]
fn consume_refuses_open_claims_and_ends_acknowledged_ones_without_an_owner_outcome() {
    let repo = Repo::new();
    let (dir, file) = journal_artifact(&repo, "consume-guarded", "todo", "# Queued\n");
    repo.arc(&repo.root)
        .args(["claim", &file, "--ttl", "30m"])
        .assert()
        .success();
    let live = artifact_claim_ids(&dir, &file).remove(0);

    repo.arc(&repo.root)
        .args(["journal", "consume", &file])
        .assert()
        .failure()
        .stderr(predicates::str::contains(&live))
        .stderr(predicates::str::contains("--acknowledge-claim"));

    // A lease that has run out needs the acknowledgment too: the claim being
    // dead is a fact about the clock, not its holder's consent.
    age_journal_events(&dir, 3_600);
    repo.arc(&repo.root)
        .args(["journal", "consume", &file])
        .assert()
        .failure()
        .stderr(predicates::str::contains("expired)"));

    repo.arc(&repo.root)
        .args(["journal", "consume", &file, "--acknowledge-claim", &live])
        .assert()
        .success();
    let catchup: serde_json::Value = serde_json::from_str(&stdout(repo.arc(&repo.root).args([
        "catchup",
        "--journal",
        "--json",
    ])))
    .unwrap();
    let claim = catchup["claims"]
        .as_array()
        .unwrap()
        .iter()
        .find(|claim| claim["claim_id"] == live.as_str())
        .unwrap();
    assert_eq!(claim["closure"]["ended_by"], "consumed");
    assert!(claim["closure"].get("outcome").is_none());
}

#[test]
fn transition_refuses_an_open_claim_and_accepts_the_acknowledgment() {
    let repo = Repo::new();
    let (dir, file) = journal_artifact(&repo, "transition-guarded", "todo", "# Queued\n");
    repo.arc(&repo.root)
        .args(["claim", &file])
        .assert()
        .success();
    let claim = artifact_claim_ids(&dir, &file).remove(0);
    repo.arc(&repo.root)
        .args(["journal", "transition", &file, "--to", "plan"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("--acknowledge-claim"));
    repo.arc(&repo.root)
        .args([
            "journal",
            "transition",
            &file,
            "--to",
            "plan",
            "--acknowledge-claim",
            &claim,
        ])
        .assert()
        .success();
    let ended = stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--journal", "--json"]),
    );
    let ended: serde_json::Value = serde_json::from_str(&ended).unwrap();
    let claim = ended["claims"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["claim_id"] == claim.as_str())
        .unwrap();
    assert_eq!(claim["closure"]["ended_by"], "transition");
    assert!(claim["closure"].get("outcome").is_none());
}

#[test]
fn begin_from_journal_promotes_the_invokers_claim_and_ends_every_other() {
    let repo = Repo::new();
    let (dir, file) = journal_artifact(&repo, "promoted-work", "todo", "# Queued\n");
    repo.arc(&repo.root)
        .args(["claim", &file, "--ttl", "30m"])
        .assert()
        .success();
    let theirs = artifact_claim_ids(&dir, &file).remove(0);
    age_journal_events(&dir, 3_600);
    repo.arc(&repo.root)
        .env("ARC_SESSION", "session-b")
        .env("ARC_ACTOR", "other")
        .args(["claim", &file, "--takeover"])
        .assert()
        .success();
    let mine = artifact_claim_ids(&dir, &file).remove(1);

    repo.arc(&repo.root)
        .env("ARC_SESSION", "session-b")
        .env("ARC_ACTOR", "other")
        .args([
            "begin",
            "promoted-work",
            "--from-journal",
            &file,
            "--no-worktree",
        ])
        .assert()
        .success();

    let events = journal_event_log(&dir);
    // The invoker knows where their own work went; nothing here knows how
    // anybody else's stopped.
    let promoted = events
        .iter()
        .find(|event| event["event"] == "claim-released" && event["claim_id"] == mine.as_str())
        .unwrap();
    assert_eq!(promoted["outcome"], "promoted");
    assert!(promoted["note"].as_str().unwrap().starts_with("change "));
    assert!(!events
        .iter()
        .any(|event| event["event"] == "claim-released" && event["claim_id"] == theirs.as_str()));
    let catchup: serde_json::Value = serde_json::from_str(&stdout(repo.arc(&repo.root).args([
        "catchup",
        "--journal",
        "--json",
    ])))
    .unwrap();
    let displaced = catchup["claims"]
        .as_array()
        .unwrap()
        .iter()
        .find(|claim| claim["claim_id"] == theirs.as_str())
        .unwrap();
    assert_eq!(displaced["closure"]["ended_by"], "displaced");
    let promoted = catchup["claims"]
        .as_array()
        .unwrap()
        .iter()
        .find(|claim| claim["claim_id"] == mine.as_str())
        .unwrap();
    assert_eq!(promoted["closure"]["outcome"], "promoted");
}

#[test]
fn the_artifact_claim_capability_is_marked_once_and_separates_unknown_from_never_started() {
    let repo = Repo::new();
    // Filed before anything recorded claims: its silence is a missing record.
    let (dir, before) = journal_artifact(&repo, "filed-before", "todo", "# Before\n");
    let (_, claimed) = journal_artifact(&repo, "filed-claimed", "todo", "# Claimed\n");
    repo.arc(&repo.root)
        .args(["claim", &claimed])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["claim", "--release", &claimed])
        .assert()
        .success();
    // Filed after the marker and never claimed: nobody started it.
    let (_, after) = journal_artifact(&repo, "filed-after", "todo", "# After\n");
    repo.arc(&repo.root)
        .args(["claim", &after])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["claim", "--release", &after, "--outcome", "abandoned"])
        .assert()
        .success();
    let (_, untouched) = journal_artifact(&repo, "filed-untouched", "todo", "# Untouched\n");

    // Marked once for the journal, by whichever command first recorded a
    // claim; every later claim reads the marker rather than writing another.
    let markers = journal_event_log(&dir)
        .into_iter()
        .filter(|event| event["event"] == "capability" && event["name"] == "artifact-claims")
        .count();
    assert_eq!(markers, 1);

    let open: serde_json::Value = serde_json::from_str(&stdout(
        repo.arc(&repo.root).args(["journal", "open", "--json"]),
    ))
    .unwrap();
    let row = |file: &str| -> serde_json::Value {
        open["open"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["file"] == file)
            .unwrap()
            .clone()
    };
    assert_eq!(row(&before)["claim_history"], "unknown");
    assert_eq!(row(&untouched)["claim_history"], "never-started");
    // An artifact that carries claims says so with the claims themselves.
    assert!(row(&claimed).get("claim_history").is_none());
    for file in [&before, &untouched, &claimed] {
        assert_eq!(row(file)["availability"], "available");
    }
}

#[test]
fn a_lane_and_an_artifact_claim_render_on_the_same_row() {
    let repo = Repo::new();
    let (_, file) = journal_artifact(&repo, "lane-and-claim", "todo", "# Queued\n");
    repo.arc(&repo.root)
        .args(["journal", "lane", "open", "lane-and-claim"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["claim", &file])
        .assert()
        .success();
    // A lane is occupancy of a topic and a claim is occupancy of a file;
    // neither is ever converted into the other.
    let text = stdout(repo.arc(&repo.root).args(["journal", "open"]));
    assert!(text.contains("[lane: lane-and-claim"), "{text}");
    assert!(
        text.contains("[claimed by tester via test: active]"),
        "{text}"
    );
    let catchup = stdout(repo.arc(&repo.root).args(["catchup", "--journal"]));
    assert!(catchup.contains("lanes:"), "{catchup}");
    assert!(catchup.contains("artifact claims:"), "{catchup}");
}

#[test]
fn a_consumed_artifact_reports_terminal_availability() {
    let repo = Repo::new();
    let (dir, file) = journal_artifact(&repo, "terminal-artifact", "todo", "# Queued\n");
    repo.arc(&repo.root)
        .args(["claim", &file])
        .assert()
        .success();
    let claim = artifact_claim_ids(&dir, &file).remove(0);
    repo.arc(&repo.root)
        .args(["journal", "consume", &file, "--acknowledge-claim", &claim])
        .assert()
        .success();
    let rescued: serde_json::Value = serde_json::from_str(&stdout(
        repo.arc(&repo.root).args(["catchup", &file, "--json"]),
    ))
    .unwrap();
    assert_eq!(rescued["availability"], "terminal");
    assert_eq!(rescued["claims"][0]["closure"]["ended_by"], "consumed");
}

#[test]
fn journal_note_uniquifies_a_name_already_taken_in_cold_storage() {
    let repo = Repo::new();
    let hot = journal_dir(&repo);
    let cold = PathBuf::from(format!("{}-archive", hot.display()));
    fs::create_dir_all(&hot).unwrap();
    fs::create_dir_all(&cold).unwrap();
    // Which second the note is stamped with is the clock's to choose, so every
    // second it could reach is occupied in cold storage beforehand.
    let now = chrono::Utc::now();
    for offset in 0..3 {
        let stamp = (now + chrono::Duration::seconds(offset))
            .format("%Y%m%dT%H%M%SZ")
            .to_string();
        fs::write(cold.join(format!("{stamp}-collide-note.md")), "# First\n").unwrap();
    }

    let body = repo.home.join("second.md");
    fs::write(&body, "# Second\n").unwrap();
    let printed = stdout(repo.arc(&repo.root).args([
        "journal",
        "note",
        "collide",
        "--kind",
        "note",
        "--no-scaffold",
        "--body-file",
        body.to_str().unwrap(),
    ]));
    let path = PathBuf::from(printed.trim());
    let name = path.file_name().unwrap().to_string_lossy().to_string();
    assert!(name.ends_with("-collide-note-2.md"), "{name}");
    assert_eq!(fs::read_to_string(&path).unwrap(), "# Second\n");
    let stamp = name.strip_suffix("-collide-note-2.md").unwrap();
    let first = format!("{stamp}-collide-note.md");
    assert!(cold.join(&first).is_file());
    assert_eq!(fs::read_to_string(cold.join(&first)).unwrap(), "# First\n");

    let filed = journal_events(&hot).pop().unwrap();
    assert_eq!(filed["file"], name);
    assert_eq!(filed["topic"], "collide");

    let catchup = stdout(repo.arc(&repo.root).args(["catchup", "--journal"]));
    assert!(catchup.contains(&name), "{catchup}");

    repo.arc(&repo.root)
        .args(["journal", "archive", &name])
        .assert()
        .success();
    assert!(!hot.join(&name).exists());
    assert!(cold.join(&name).is_file());
    assert!(cold.join(&first).is_file());
}

#[test]
fn journal_spool_promote_uniquifies_a_name_taken_while_the_write_waited() {
    let repo = Repo::new();
    let hot = journal_dir(&repo);
    let cold = PathBuf::from(format!("{}-archive", hot.display()));
    fs::create_dir_all(&hot).unwrap();
    fs::create_dir_all(&cold).unwrap();
    let body = repo.home.join("parked.md");
    fs::write(&body, "# Parked\n").unwrap();
    repo.arc(&repo.root)
        .args([
            "journal",
            "note",
            "parked",
            "--kind",
            "note",
            "--no-scaffold",
            "--spool",
            "--body-file",
            body.to_str().unwrap(),
        ])
        .assert()
        .success();

    // The name the parked write derived belongs to an artifact that reached
    // cold storage while it waited.
    let spool_file = fs::read_dir(repo.root.join(".arc/outbox"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|ext| ext == "json"))
        .unwrap_or_else(|| panic!("no spooled write in {:?}", repo.root.join(".arc/outbox")));
    let spooled: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&spool_file).unwrap()).unwrap();
    let taken = spooled["filename"].as_str().unwrap().to_string();
    fs::write(cold.join(&taken), "# Filed earlier\n").unwrap();

    let promoted = stdout(repo.arc(&repo.root).args(["journal", "spool", "--promote"]));
    let expected = taken.replace("-note.md", "-note-2.md");
    assert!(promoted.contains(&expected), "{promoted}");
    assert_eq!(
        fs::read_to_string(hot.join(&expected)).unwrap(),
        "# Parked\n"
    );
    assert!(!hot.join(&taken).exists());
    let filed = journal_events(&hot).pop().unwrap();
    assert_eq!(filed["file"], expected);
}

/// A queue row reads its description from the artifact's heading, so a body
/// that opens on prose is headed from its topic rather than listing blank.
#[test]
fn journal_todo_without_a_heading_lists_under_a_slug_heading() {
    let repo = Repo::new();
    let out = repo
        .arc(&repo.root)
        .args([
            "journal",
            "todo",
            "toolchain-fingerprint-covers-only-qt",
            "--body-file",
            "-",
        ])
        .write_stdin("the fingerprint misses the linker.\n")
        .assert()
        .success();
    let notice = String::from_utf8_lossy(&out.get_output().stderr).into_owned();
    assert!(
        notice.contains("heading derived from slug: # Toolchain fingerprint covers only qt"),
        "{notice}"
    );

    let file = PathBuf::from(
        String::from_utf8_lossy(&out.get_output().stdout)
            .trim()
            .to_owned(),
    );
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "# Toolchain fingerprint covers only qt\n\nthe fingerprint misses the linker.\n"
    );

    let open = stdout(repo.arc(&repo.root).args(["journal", "open"]));
    assert!(
        open.contains("Toolchain fingerprint covers only qt"),
        "{open}"
    );
}

/// An explicit title outranks the slug, and a body that supplies its own
/// heading is left as its author wrote it.
#[test]
fn journal_title_and_an_authored_heading_outrank_the_slug() {
    let repo = Repo::new();
    let titled = repo
        .arc(&repo.root)
        .args([
            "journal",
            "todo",
            "topic-a",
            "--body-file",
            "-",
            "--title",
            "The Real Name",
        ])
        .write_stdin("prose first.\n")
        .assert()
        .success();
    assert!(
        String::from_utf8_lossy(&titled.get_output().stderr).is_empty(),
        "an explicit title derives nothing"
    );
    let file = PathBuf::from(
        String::from_utf8_lossy(&titled.get_output().stdout)
            .trim()
            .to_owned(),
    );
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "# The Real Name\n\nprose first.\n"
    );

    let authored = repo
        .arc(&repo.root)
        .args(["journal", "todo", "topic-b", "--body-file", "-"])
        .write_stdin("# Author's Heading\n\nbody.\n")
        .assert()
        .success();
    assert!(
        String::from_utf8_lossy(&authored.get_output().stderr).is_empty(),
        "a body with its own heading derives nothing"
    );
    let file = PathBuf::from(
        String::from_utf8_lossy(&authored.get_output().stdout)
            .trim()
            .to_owned(),
    );
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "# Author's Heading\n\nbody.\n"
    );
}

/// Claim: a body recorded through a scaffold keeps the heading its author
/// opened it with as the artifact's first line, above the template, and
/// `heading derived from slug` prints only when a heading was derived.
/// Rejects a discussion whose authored heading is buried under the template
/// with a second heading derived from the slug above it, and the notice
/// printed for a body that brought its own heading.
#[test]
fn a_scaffolded_body_keeps_its_authored_heading_on_top() {
    let repo = Repo::new();
    let authored = repo
        .arc(&repo.root)
        .args([
            "journal",
            "note",
            "pick-a-store",
            "--kind",
            "discussion",
            "--body-file",
            "-",
        ])
        .write_stdin("\n# Which store holds it\n\nThe choice is open.\n")
        .assert()
        .success();
    let stderr = String::from_utf8_lossy(&authored.get_output().stderr).into_owned();
    assert!(!stderr.contains("heading derived"), "{stderr}");
    let file = PathBuf::from(
        String::from_utf8_lossy(&authored.get_output().stdout)
            .trim()
            .to_owned(),
    );
    let text = fs::read_to_string(&file).unwrap();
    assert!(text.starts_with("# Which store holds it\n\n> "), "{text}");
    assert_eq!(text.matches("Which store holds it").count(), 1, "{text}");
    assert!(text.contains("The choice is open.\n"), "{text}");
    assert_eq!(
        text.lines().filter(|line| line.starts_with("# ")).count(),
        1,
        "{text}"
    );

    let derived = repo
        .arc(&repo.root)
        .args([
            "journal",
            "note",
            "pick-a-queue",
            "--kind",
            "discussion",
            "--body-file",
            "-",
        ])
        .write_stdin("The choice is open.\n")
        .assert()
        .success();
    let stderr = String::from_utf8_lossy(&derived.get_output().stderr).into_owned();
    assert!(
        stderr.contains("heading derived from slug: # Pick a queue"),
        "{stderr}"
    );
}

/// A sandboxed executor spools into the worktree it is confined to, and that
/// worktree is removed once the change lands. Snapshotting from the anchor
/// files those writes with the identity each was spooled under.
#[test]
fn snapshot_promotes_the_spool_left_in_the_change_worktree() {
    let repo = Repo::new();
    let journal = journal_dir(&repo);
    stdout(repo.arc(&repo.root).args(["begin", "spooled-snapshot"]));
    let wt = repo.home.join(".worktrees/repo-spooled-snapshot");
    repo.commit(&wt, "work.txt", "work\n", "feat: work");

    stdout(
        repo.arc(&wt)
            .env("ARC_ACTOR", "executor")
            .env("ARC_HARNESS", "codex")
            .args([
                "journal",
                "todo",
                "sandboxed",
                "--body-file",
                "-",
                "--spool",
            ])
            .write_stdin("what the round deferred\n"),
    );
    let worktree_outbox = wt.join(".arc").join("outbox");
    assert_eq!(spool_files_in(&worktree_outbox).len(), 1);
    assert!(
        spool_files(&repo).is_empty(),
        "the write spools in the worktree, not the anchor"
    );

    let snapped = stdout(
        repo.arc(&repo.root)
            .env("ARC_ACTOR", "lead")
            .args(["snapshot", "spooled-snapshot"]),
    );
    assert!(snapped.contains("spool: 1 write(s)"), "{snapped}");
    assert!(snapped.contains("promoted 1, kept 0"), "{snapped}");
    assert!(
        spool_files_in(&worktree_outbox).is_empty(),
        "the promoted write leaves the outbox"
    );

    let events = journal_events(&journal);
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["actor"], "executor", "{:?}", events[0]);
    assert_eq!(events[0]["harness"], "codex", "{:?}", events[0]);
    assert_eq!(events[0]["promoted_by"], "lead", "{:?}", events[0]);
    let artifact = journal.join(events[0]["file"].as_str().unwrap());
    assert_eq!(
        fs::read_to_string(&artifact).unwrap(),
        "# Sandboxed\n\nwhat the round deferred\n"
    );
}

/// Integration files spooled writes and removes a checkout holding only outbox metadata.
#[test]
fn audit_fix_integrate_promotes_spool_and_removes_empty_outbox_checkout() {
    let repo = Repo::new();
    let journal = journal_dir(&repo);
    stdout(repo.arc(&repo.root).args(["begin", "spooled-integrate"]));
    let wt = repo.home.join(".worktrees/repo-spooled-integrate");
    repo.commit(&wt, "work.txt", "work\n", "feat: work");
    stdout(repo.arc(&wt).args(["snapshot", "spooled-integrate"]));
    repo.arc(&wt)
        .args(["review", "spooled-integrate", "--verdict", "approved"])
        .assert()
        .success();
    stdout(repo.arc(&wt).env("ARC_ACTOR", "executor").args([
        "journal",
        "log",
        "sandboxed",
        "--spool",
        "a status note",
    ]));
    assert_eq!(spool_files_in(&wt.join(".arc").join("outbox")).len(), 1);

    let integrated = stdout(
        repo.arc(&repo.root)
            .args(["land", "spooled-integrate", "--cleanup"]),
    );
    assert!(integrated.contains("spool: 1 write(s)"), "{integrated}");
    assert!(integrated.contains("promoted 1, kept 0"), "{integrated}");
    assert!(!wt.exists(), "{integrated}");
    assert!(integrated.contains("deleted branch"), "{integrated}");

    let events = journal_events(&journal);
    let logged = events
        .iter()
        .find(|event| event["message"] == "a status note")
        .unwrap_or_else(|| panic!("{events:?}"));
    assert_eq!(logged["actor"], "executor", "{logged}");
}

/// `catchup` answers what is waiting, and a spool nobody has filed is waiting
/// in exactly that sense: it names the worktree holding it and the command
/// that files it.
#[test]
fn catchup_lists_a_spool_waiting_in_a_change_worktree() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "spooled-catchup"]));
    let wt = repo.home.join(".worktrees/repo-spooled-catchup");
    stdout(repo.arc(&wt).args([
        "journal",
        "log",
        "sandboxed",
        "--spool",
        "waiting to be filed",
    ]));

    let caught = stdout(repo.arc(&repo.root).args(["catchup"]));
    assert!(caught.contains("waiting spools (1)"), "{caught}");
    assert!(
        caught.contains(&wt.join(".arc").join("outbox").display().to_string()),
        "{caught}"
    );
    assert!(caught.contains("arc journal spool --promote"), "{caught}");
}

/// `arc config` answers the same journal location `arc journal dir` resolves,
/// in the JSON block a caller collecting paths already reads. Every resolver
/// source agrees across the two commands, an unanchored directory succeeds
/// with null plus a diagnostic, and neither command creates anything.
#[test]
fn config_reports_journal_dir_for_cwd_across_resolver_sources() {
    // Normal repository and ARC_JOURNAL_DIR.
    let repo = Repo::new();
    let canon = fs::canonicalize(&repo.root).unwrap();
    let expected_default = repo
        .home
        .join(".local/ai/journals")
        .join(journal_slug(&canon));

    let config_json = |cmd: &mut AssertCommand| {
        let out = stdout(cmd.args(["config"]));
        serde_json::from_str::<serde_json::Value>(&out).unwrap()
    };
    let got = config_json(&mut repo.arc(&repo.root));
    assert_eq!(
        got["journal_dir_for_cwd"],
        expected_default.display().to_string()
    );
    assert!(got.get("journal_resolution_error").is_none(), "{got}");
    // Resolution answers without creating the journal.
    assert!(!expected_default.exists());

    let env_dir = repo.home.join("env-journal-dir");
    let got = config_json(repo.arc(&repo.root).env("ARC_JOURNAL_DIR", &env_dir));
    assert_eq!(
        got["journal_dir_for_cwd"],
        env_dir.display().to_string(),
        "{got}"
    );

    // A linked worktree resolves through the repository's shared root.
    let linked = repo.home.join("linked-config-worktree");
    git(&repo.root, &["branch", "linked-config"]);
    git(
        &repo.root,
        &["worktree", "add", linked.to_str().unwrap(), "linked-config"],
    );
    let got = config_json(&mut repo.arc(&linked));
    assert_eq!(
        got["journal_dir_for_cwd"],
        expected_default.display().to_string(),
        "{got}"
    );

    // A configured path-prefix mapping wins over Git identity.
    let cfg_dir = repo.home.join(".local/ai/arc");
    fs::create_dir_all(&cfg_dir).unwrap();
    let override_dir = repo.home.join("custom-journal-dir");
    fs::write(
        cfg_dir.join("config.toml"),
        format!(
            "[journals]\ndirs = {{ \"{}\" = \"{}\" }}\n",
            canon.display(),
            override_dir.display()
        ),
    )
    .unwrap();
    let got = config_json(&mut repo.arc(&repo.root));
    assert_eq!(
        got["journal_dir_for_cwd"],
        override_dir.display().to_string(),
        "{got}"
    );
    let dir_out = stdout(repo.arc(&repo.root).args(["journal", "dir"]));
    assert_eq!(PathBuf::from(dir_out.trim()), override_dir);

    // An unanchored directory: config succeeds with null plus a diagnostic
    // and creates nothing.
    let unanchored = repo.home.join("unanchored");
    fs::create_dir_all(&unanchored).unwrap();
    let mut cmd = repo.arc(&unanchored);
    cmd.env_remove("ARC_JOURNAL_DIR").args(["config"]);
    let out = stdout(&mut cmd);
    let got: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(got["journal_dir_for_cwd"].is_null(), "{got}");
    let error = got["journal_resolution_error"].as_str().unwrap();
    assert!(
        error.contains("cannot resolve a stable journal anchor"),
        "{error}"
    );
    cmd.assert().success();
    assert!(!unanchored.join(".arc").exists(), "config created state");
    assert!(
        !expected_default.exists() && !override_dir.exists(),
        "config created a journal"
    );
}

/// A second project beside `repo`'s, sharing its home, so each has its own
/// ledger and journal and a cross-project reference is a real one.
fn sibling_project(repo: &Repo, name: &str) -> PathBuf {
    let root = repo.root.parent().unwrap().join(name);
    fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "-b", "master"]);
    git(&root, &["config", "user.name", "Tester"]);
    git(&root, &["config", "user.email", "tester@example.invalid"]);
    git(&root, &["config", "commit.gpgsign", "false"]);
    fs::write(root.join("README.md"), "other\n").unwrap();
    git(&root, &["add", "."]);
    git(&root, &["commit", "-m", "init"]);
    fs::canonicalize(root).unwrap()
}

fn filed_artifact(repo: &Repo, kind: &str, topic: &str, body: &str) -> String {
    let args = if matches!(kind, "later" | "incident" | "review") {
        vec!["journal", "note", "--kind", kind, topic, "--body-file", "-"]
    } else {
        vec!["journal", kind, topic, "--body-file", "-"]
    };
    let out = stdout(
        repo.arc(&repo.root)
            .args(args)
            .write_stdin(body.to_string()),
    );
    Path::new(out.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string()
}

fn repository_id(repo: &Repo, cwd: &Path) -> String {
    let id = json_stdout(repo.arc(cwd).args(["replica", "id", "--json"]));
    id["repository_id"].as_str().unwrap().to_string()
}

fn inventory_item(repo: &Repo, file: &str) -> serde_json::Value {
    let inventory =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "list", "--inventory", "--json"]),
        );
    inventory["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["file"] == file)
        .unwrap_or_else(|| panic!("{file} not in {inventory}"))
        .clone()
}

#[test]
fn cross_project_begin_records_the_promotion_in_the_owning_journal() {
    let owner = Repo::new();
    let plan = filed_artifact(&owner, "plan", "shared-plan", "# Shared plan\n\nslices\n");
    let owner_journal = journal_dir(&owner);
    let promoter = sibling_project(&owner, "promoter");
    let reference = format!("{}::{plan}", owner_journal.display());

    owner
        .arc(&promoter)
        .args([
            "begin",
            "slice-a",
            "--no-worktree",
            "--from-journal",
            &reference,
        ])
        .assert()
        .success();

    // The change opens in the promoting project, recording the reference as
    // given and the digest read from the owning journal.
    let show = json_stdout(owner.arc(&promoter).args(["show", "slice-a", "--json"]));
    assert_eq!(show["journal_ref"], reference, "{show}");
    assert!(
        show["journal_ref_digest"]
            .as_str()
            .is_some_and(|digest| digest.starts_with("sha256:")),
        "{show}"
    );
    let change_id = show["change_id"].as_str().unwrap().to_string();
    let promoting_repository = repository_id(&owner, &promoter);

    // The owning journal records the promotion, naming the promoting
    // repository, change, and checkout, without binding itself to them.
    let events = journal_events(&owner_journal);
    let promoted = events
        .iter()
        .find(|event| event["event"] == "promoted")
        .unwrap_or_else(|| panic!("no promotion in {events:?}"));
    assert_eq!(promoted["file"], plan);
    assert_eq!(promoted["promotion"]["change_id"], change_id);
    assert_eq!(promoted["promotion"]["repository_id"], promoting_repository);
    assert_eq!(
        promoted["promotion"]["anchor"],
        promoter.display().to_string()
    );
    assert_eq!(promoted["promotion"]["basis"], "journal_ref");
    assert_eq!(promoted["actor"], "tester");
    let bindings = fs::read_to_string(owner_journal.join("bindings.jsonl")).unwrap();
    assert!(
        !bindings.contains(&promoter.display().to_string()),
        "{bindings}"
    );

    // The owning inventory shows the promotion with its foreign repository,
    // read open from the promoting ledger, and the plan stays in the queue.
    let item = inventory_item(&owner, &plan);
    let promotions = item["promotions"].as_array().unwrap();
    assert_eq!(promotions.len(), 1, "{item}");
    assert_eq!(promotions[0]["change_id"], change_id);
    assert_eq!(promotions[0]["repository_id"], promoting_repository);
    assert_eq!(promotions[0]["status"], "open");
    assert!(
        item.get("promotion_state")
            .is_none_or(|state| state.is_null()),
        "{item}"
    );
    let open = stdout(owner.arc(&owner.root).args(["journal", "open"]));
    assert!(open.contains("shared-plan"), "{open}");
    assert!(
        open.contains(&format!("promotion: {change_id}"))
            && open.contains(&format!("in repository {promoting_repository}")),
        "{open}"
    );

    // Once the foreign change closes, the plan's promotion state counts it,
    // and the workspace report classifies the plan by it.
    owner
        .arc(&promoter)
        .args(["close", "slice-a", "--abandoned"])
        .assert()
        .success();
    let item = inventory_item(&owner, &plan);
    assert_eq!(item["promotions"][0]["status"], "closed", "{item}");
    assert_eq!(item["promotion_state"], "closed", "{item}");
    let report =
        json_stdout(
            owner
                .arc(&owner.root)
                .args(["workspace", "report", "--json", "--global"]),
        );
    let row = report["sections"]
        .as_object()
        .unwrap()
        .values()
        .filter_map(|rows| rows.as_array())
        .flatten()
        .find(|row| row["file"] == plan)
        .unwrap_or_else(|| panic!("{plan} not in {report}"));
    assert_eq!(row["status"], "abandoned-promotion", "{row}");
}

#[test]
fn cross_project_begin_consumes_a_foreign_todo_in_its_own_journal() {
    let owner = Repo::new();
    let todo = filed_artifact(&owner, "todo", "shared-todo", "do the thing\n");
    let owner_journal = journal_dir(&owner);
    let promoter = sibling_project(&owner, "promoter");
    let reference = format!("{}::{todo}", owner_journal.display());

    owner
        .arc(&promoter)
        .args([
            "begin",
            "thing",
            "--no-worktree",
            "--from-journal",
            &reference,
        ])
        .assert()
        .success();
    let show = json_stdout(owner.arc(&promoter).args(["show", "thing", "--json"]));
    let change_id = show["change_id"].as_str().unwrap().to_string();
    owner
        .arc(&promoter)
        .args(["brief", "thing"])
        .assert()
        .success()
        .stdout(predicates::str::contains("do the thing"));

    let events = journal_events(&owner_journal);
    let consumed = events
        .iter()
        .find(|event| event["event"] == "consumed")
        .unwrap_or_else(|| panic!("no consumption in {events:?}"));
    assert_eq!(consumed["file"], todo);
    assert_eq!(consumed["outcome"], "superseded");
    assert_eq!(consumed["promotion"]["change_id"], change_id);
    let open = stdout(owner.arc(&owner.root).args(["journal", "open"]));
    assert!(!open.contains("shared-todo"), "{open}");
    // The promoting project's own journal holds nothing of it.
    let promoter_journal =
        PathBuf::from(stdout(owner.arc(&promoter).args(["journal", "dir"])).trim());
    assert!(
        !promoter_journal.join("events.jsonl").is_file()
            || !fs::read_to_string(promoter_journal.join("events.jsonl"))
                .unwrap()
                .contains(&todo),
    );
}

/// Every flag that takes a journal reference, given `reference`, against
/// the change `linked` in `cwd`.
fn journal_reference_refusal(repo: &Repo, cwd: &Path, reference: &str) -> Vec<String> {
    let snapshot = repo
        .arc(cwd)
        .args(["snapshot", "linked", "--journal-ref", reference])
        .assert()
        .failure();
    let begin = repo
        .arc(cwd)
        .args([
            "begin",
            "other",
            "--no-worktree",
            "--from-journal",
            reference,
        ])
        .assert()
        .failure();
    let brief = repo
        .arc(cwd)
        .args([
            "brief",
            "linked",
            "--body-file",
            "-",
            "--must-read",
            reference,
        ])
        .write_stdin("Read it.\n")
        .assert()
        .failure();
    [snapshot, begin, brief]
        .iter()
        .map(|assert| String::from_utf8_lossy(&assert.get_output().stderr).to_string())
        .collect()
}

#[test]
fn a_journal_reference_refusal_names_the_reference_that_resolves() {
    let owner = Repo::new();
    let foreign = filed_artifact(&owner, "todo", "elsewhere", "do it\n");
    let owner_journal = fs::canonicalize(journal_dir(&owner)).unwrap();
    let qualified = format!("{}::{foreign}", owner_journal.display());
    let promoter = sibling_project(&owner, "promoter");
    owner
        .arc(&promoter)
        .args(["begin", "linked", "--no-worktree"])
        .assert()
        .success();
    owner.commit(&promoter, "work.txt", "work\n", "test: work");
    let own = stdout(
        owner
            .arc(&promoter)
            .args(["journal", "todo", "here", "--body-file", "-"])
            .write_stdin("here\n"),
    );
    let own = PathBuf::from(own.trim());
    let own_name = own.file_name().unwrap().to_string_lossy().to_string();

    // A filename this journal does not hold names each journal that does.
    for stderr in journal_reference_refusal(&owner, &promoter, &foreign) {
        assert!(stderr.contains("no such artifact"), "{stderr}");
        assert!(
            stderr.contains(&format!("another project's journal holds it: {qualified}")),
            "{stderr}"
        );
    }
    // A filename no journal holds names the qualified form.
    let nowhere = "20990101T000000Z-nowhere-todo.md";
    for stderr in journal_reference_refusal(&owner, &promoter, nowhere) {
        assert!(stderr.contains("no such artifact"), "{stderr}");
        assert!(
            stderr.contains(&format!("<journal-dir>::{nowhere}")),
            "{stderr}"
        );
    }
    // A path to another project's artifact names its qualified reference.
    let foreign_path = owner_journal.join(&foreign).display().to_string();
    for stderr in journal_reference_refusal(&owner, &promoter, &foreign_path) {
        assert!(
            stderr.contains(&format!("name {foreign_path} as {qualified}")),
            "{stderr}"
        );
    }
    // A path to this project's artifact names its filename.
    let own_path = own.display().to_string();
    for stderr in journal_reference_refusal(&owner, &promoter, &own_path) {
        assert!(
            stderr.contains(&format!("name {own_path} as {own_name}")),
            "{stderr}"
        );
    }
    // A path that is no journal artifact names both forms.
    for stderr in journal_reference_refusal(&owner, &promoter, "../plan.md") {
        assert!(stderr.contains("<journal-dir>::<file>"), "{stderr}");
        assert!(stderr.contains("not a path: ../plan.md"), "{stderr}");
    }
    // A journal write given a path to another project's artifact names the
    // journal that owns it; given its own artifact's path, the filename.
    owner
        .arc(&promoter)
        .args(["journal", "verified", &foreign_path])
        .assert()
        .failure()
        .stderr(predicates::str::contains(format!(
            "{foreign} belongs to the journal at {}",
            owner_journal.display()
        )));
    owner
        .arc(&promoter)
        .args(["journal", "verified", &own_path])
        .assert()
        .failure()
        .stderr(predicates::str::contains(format!(
            "name {own_path} as {own_name}"
        )));
}

#[test]
fn cross_project_plan_ref_briefs_from_the_owning_journal() {
    let owner = Repo::new();
    let plan = filed_artifact(
        &owner,
        "plan",
        "framing-plan",
        "# Framing plan\n\n## slice-b\n",
    );
    let owner_journal = journal_dir(&owner);
    let promoter = sibling_project(&owner, "promoter");
    let reference = format!("{}::{plan}", owner_journal.display());
    owner
        .arc(&promoter)
        .args(["begin", "slice-b", "--no-worktree"])
        .assert()
        .success();
    let brief = json_stdout(
        owner
            .arc(&promoter)
            .env("ARC_ROLE", "lead")
            .args([
                "brief",
                "slice-b",
                "--body-file",
                "-",
                "--plan-ref",
                &reference,
                "--plan-slice",
                "slice-b",
                "--json",
            ])
            .write_stdin("build slice b\n"),
    );
    assert_eq!(brief["brief"]["plan_ref"], reference, "{brief}");
    assert_eq!(brief["brief"]["plan_slice"], "slice-b", "{brief}");
    let source = &brief["brief"]["plan_source"];
    assert_eq!(source["journal_dir"], owner_journal.display().to_string());
    assert_eq!(source["filename"], plan);
    assert_eq!(
        source["anchor"],
        fs::canonicalize(&owner.root).unwrap().display().to_string(),
        "{source}"
    );
    let body = fs::read(owner_journal.join(&plan)).unwrap();
    assert_eq!(source["sha256"], hex_sha256(&body));

    // The owning journal counts the brief as a promotion of the plan.
    let item = inventory_item(&owner, &plan);
    let promotion = &item["promotions"][0];
    assert_eq!(promotion["basis"], "brief.plan_ref", "{item}");
    assert_eq!(promotion["slice"], "slice-b", "{item}");
    assert_eq!(promotion["repository_id"], repository_id(&owner, &promoter));

    // A later snapshot defaults its journal link to the qualified name.
    fs::write(promoter.join("slice.txt"), "b\n").unwrap();
    git(&promoter, &["add", "."]);
    git(&promoter, &["commit", "-m", "slice b"]);
    owner
        .arc(&promoter)
        .args(["snapshot", "slice-b"])
        .assert()
        .success();
    let show = json_stdout(owner.arc(&promoter).args(["show", "slice-b", "--json"]));
    let links = show["patchsets"][0]["journal_refs"].as_array().unwrap();
    assert_eq!(links.len(), 1, "{show}");
    assert_eq!(links[0]["file"], reference);
    assert_eq!(links[0]["via"], "brief");
    assert_eq!(
        links[0]["digest"],
        format!("sha256:{}", hex_sha256(&body)),
        "{show}"
    );
}

#[test]
fn consume_from_a_non_owning_project_is_refused() {
    let owner = Repo::new();
    let todo = filed_artifact(&owner, "todo", "owned-todo", "owned\n");
    let owner_journal = journal_dir(&owner);
    let promoter = sibling_project(&owner, "promoter");
    let reference = format!("{}::{todo}", owner_journal.display());
    let before = fs::read_to_string(owner_journal.join("events.jsonl")).unwrap_or_default();
    for args in [
        vec!["journal", "consume", &reference, "--outcome", "done"],
        vec!["journal", "archive", &reference],
        vec!["journal", "transition", &reference, "--to", "later"],
    ] {
        owner
            .arc(&promoter)
            .args(&args)
            .assert()
            .failure()
            .stderr(predicates::str::contains(format!(
                "belongs to the journal at {}",
                owner_journal.display()
            )));
    }
    let after = fs::read_to_string(owner_journal.join("events.jsonl")).unwrap_or_default();
    assert_eq!(before, after);
    assert!(owner_journal.join(&todo).is_file());
}

/// A journal write naming a bare filename only another project's journal
/// holds is still refused, and the refusal names that journal and its project
/// as where the write runs from.
#[test]
fn a_write_naming_another_journals_filename_names_the_owning_journal() {
    let owner = Repo::new();
    let todo = filed_artifact(&owner, "todo", "owned-todo", "owned\n");
    let discussion = discussion_fixture(&owner, "owned-talk");
    let owner_journal = fs::canonicalize(journal_dir(&owner)).unwrap();
    let owner_root = fs::canonicalize(&owner.root).unwrap();
    let promoter = sibling_project(&owner, "promoter");
    let before = fs::read_to_string(owner_journal.join("events.jsonl")).unwrap_or_default();
    let cases: [(&str, Vec<&str>); 5] = [
        (&todo, vec!["journal", "verified", &todo]),
        (
            &todo,
            vec![
                "journal", "correct", &todo, "--target", "artifact", "--field", "title", "--value",
                "renamed",
            ],
        ),
        (
            &todo,
            vec!["journal", "consume", &todo, "--outcome", "done"],
        ),
        (&todo, vec!["journal", "transition", &todo, "--to", "later"]),
        (
            &discussion,
            vec![
                "journal",
                "delivered",
                &discussion,
                "--question",
                "q1",
                "--to",
                "person",
            ],
        ),
    ];
    for (file, args) in cases {
        let refusal = owner.arc(&promoter).args(&args).assert().failure();
        let stderr = String::from_utf8_lossy(&refusal.get_output().stderr).to_string();
        assert!(
            stderr.contains(&format!("no such artifact {file} in ")),
            "{args:?}: {stderr}"
        );
        assert!(
            stderr.contains(&format!(
                "another project's journal holds it: {} (project {}); a journal write runs from the project that owns it, with the bare filename",
                owner_journal.display(),
                owner_root.display()
            )),
            "{args:?}: {stderr}"
        );
    }
    let after = fs::read_to_string(owner_journal.join("events.jsonl")).unwrap_or_default();
    assert_eq!(before, after);

    // A filename no journal holds keeps the plain local refusal.
    let nowhere = "20990101T000000Z-nowhere-todo.md";
    let refusal = owner
        .arc(&promoter)
        .args(["journal", "verified", nowhere])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&refusal.get_output().stderr).to_string();
    assert!(
        stderr.contains(&format!("no such artifact {nowhere} in ")),
        "{stderr}"
    );
    assert!(!stderr.contains("another project's journal"), "{stderr}");
}

/// Storage moves and cold appends naming a bare filename that only another
/// project's journal holds, in its hot directory or its cold archive, name
/// that journal and its project; a filename no journal holds keeps the plain
/// refusal.
#[test]
fn storage_writes_naming_another_journals_filename_name_the_owning_journal() {
    let owner = Repo::new();
    let hot_note = filed_artifact(&owner, "note", "hot-note", "hot\n");
    let cold_note = filed_artifact(&owner, "note", "cold-note", "cold\n");
    let cold_talk = discussion_fixture(&owner, "cold-talk");
    owner
        .arc(&owner.root)
        .args(["journal", "archive", &cold_note])
        .assert()
        .success();
    owner
        .arc(&owner.root)
        .args([
            "journal",
            "archive",
            &cold_talk,
            "--unresolved",
            "--note",
            "shelved",
        ])
        .assert()
        .success();
    let owner_journal = fs::canonicalize(journal_dir(&owner)).unwrap();
    let owner_cold = PathBuf::from(format!("{}-archive", owner_journal.display()));
    assert!(owner_journal.join(&hot_note).is_file());
    assert!(owner_cold.join(&cold_note).is_file());
    assert!(owner_cold.join(&cold_talk).is_file());
    let owner_root = fs::canonicalize(&owner.root).unwrap();
    let promoter = sibling_project(&owner, "promoter");
    owner
        .arc(&promoter)
        .args(["journal", "note", "own-note", "--body-file", "-"])
        .write_stdin("own\n")
        .assert()
        .success();
    let before = fs::read_to_string(owner_journal.join("events.jsonl")).unwrap();
    let cases: [(&str, Vec<&str>); 6] = [
        (&hot_note, vec!["journal", "archive", &hot_note]),
        (&hot_note, vec!["journal", "unarchive", &hot_note]),
        (&cold_note, vec!["journal", "archive", &cold_note]),
        (&cold_note, vec!["journal", "unarchive", &cold_note]),
        (
            &cold_talk,
            vec![
                "journal",
                "position",
                &cold_talk,
                "--archived",
                "--body-file",
                "-",
            ],
        ),
        (
            &hot_note,
            vec![
                "journal",
                "reattribute",
                &hot_note,
                "--set-actor",
                "someone",
            ],
        ),
    ];
    for (file, args) in cases {
        let refusal = owner
            .arc(&promoter)
            .args(&args)
            .write_stdin("Position: for\nArgument\n")
            .assert()
            .failure();
        let stderr = String::from_utf8_lossy(&refusal.get_output().stderr).to_string();
        assert!(
            stderr.contains(&format!("no such artifact {file} in ")),
            "{args:?}: {stderr}"
        );
        assert!(
            stderr.contains(&format!(
                "another project's journal holds it: {} (project {}); a journal write runs from the project that owns it, with the bare filename",
                owner_journal.display(),
                owner_root.display()
            )),
            "{args:?}: {stderr}"
        );
    }
    let after = fs::read_to_string(owner_journal.join("events.jsonl")).unwrap();
    assert_eq!(before, after);
    assert!(owner_journal.join(&hot_note).is_file());
    assert!(owner_cold.join(&cold_note).is_file());
    assert!(owner_cold.join(&cold_talk).is_file());

    let nowhere = "20990101T000000Z-nowhere-note.md";
    for verb in ["archive", "unarchive"] {
        let refusal = owner
            .arc(&promoter)
            .args(["journal", verb, nowhere])
            .assert()
            .failure();
        let stderr = String::from_utf8_lossy(&refusal.get_output().stderr).to_string();
        assert!(
            stderr.contains(&format!("no such artifact {nowhere} in ")),
            "{verb}: {stderr}"
        );
        assert!(
            !stderr.contains("another project's journal"),
            "{verb}: {stderr}"
        );
    }
}

/// Provenance repair from a project whose journal has recorded nothing names
/// the journal owning the artifact, for a bare filename and for a qualified
/// reference alike, before the local event log is read.
#[test]
fn reattribute_naming_another_journals_artifact_names_the_owning_journal() {
    let owner = Repo::new();
    let note = filed_artifact(&owner, "note", "owned-note", "owned\n");
    let owner_journal = fs::canonicalize(journal_dir(&owner)).unwrap();
    let owner_root = fs::canonicalize(&owner.root).unwrap();
    let promoter = sibling_project(&owner, "promoter");
    let promoter_journal = PathBuf::from(
        stdout(owner.arc(&promoter).args(["journal", "dir"]))
            .trim()
            .to_string(),
    );
    assert!(!promoter_journal.join("events.jsonl").exists());
    let before = fs::read_to_string(owner_journal.join("events.jsonl")).unwrap();

    let refusal = owner
        .arc(&promoter)
        .args(["journal", "reattribute", &note, "--set-actor", "someone"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&refusal.get_output().stderr).to_string();
    assert!(
        stderr.contains(&format!(
            "no such artifact {note} in {}; another project's journal holds it: {} (project {}); a journal write runs from the project that owns it, with the bare filename",
            promoter_journal.display(),
            owner_journal.display(),
            owner_root.display()
        )),
        "{stderr}"
    );

    let reference = format!("{}::{note}", owner_journal.display());
    let refusal = owner
        .arc(&promoter)
        .args([
            "journal",
            "reattribute",
            &reference,
            "--set-actor",
            "someone",
        ])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&refusal.get_output().stderr).to_string();
    assert!(
        stderr.contains(&format!(
            "{note} belongs to the journal at {} (project {})",
            owner_journal.display(),
            owner_root.display()
        )),
        "{stderr}"
    );

    let nowhere = "20990101T000000Z-nowhere-note.md";
    let refusal = owner
        .arc(&promoter)
        .args(["journal", "reattribute", nowhere, "--set-actor", "someone"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&refusal.get_output().stderr).to_string();
    assert!(
        stderr.contains(&format!(
            "no such artifact {nowhere} in {}",
            promoter_journal.display()
        )),
        "{stderr}"
    );
    assert!(!stderr.contains("another project's journal"), "{stderr}");

    let after = fs::read_to_string(owner_journal.join("events.jsonl")).unwrap();
    assert_eq!(before, after);
    assert!(!promoter_journal.join("events.jsonl").exists());
}

#[test]
fn cross_project_reference_to_a_missing_artifact_is_refused() {
    let owner = Repo::new();
    let owner_journal = journal_dir(&owner);
    filed_artifact(&owner, "todo", "present-todo", "here\n");
    let promoter = sibling_project(&owner, "promoter");
    let missing = "20260101T000000Z-absent-plan.md";

    // A file the journal does not hold is refused naming both.
    let reference = format!("{}::{missing}", owner_journal.display());
    owner
        .arc(&promoter)
        .args([
            "begin",
            "absent",
            "--no-worktree",
            "--from-journal",
            &reference,
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains(missing))
        .stderr(predicates::str::contains(
            owner_journal.display().to_string(),
        ));
    // A directory that is not a journal is refused naming both.
    let not_a_journal = promoter.join("src");
    fs::create_dir_all(&not_a_journal).unwrap();
    let reference = format!("{}::{missing}", not_a_journal.display());
    owner
        .arc(&promoter)
        .args([
            "begin",
            "absent",
            "--no-worktree",
            "--from-journal",
            &reference,
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("is not a journal directory"))
        .stderr(predicates::str::contains(
            not_a_journal.display().to_string(),
        ))
        .stderr(predicates::str::contains(missing));
    // Nothing opened.
    let list = stdout(owner.arc(&promoter).args(["list"]));
    assert!(!list.contains("absent"), "{list}");

    // The brief and snapshot surfaces refuse the same way.
    owner
        .arc(&promoter)
        .args(["begin", "present", "--no-worktree"])
        .assert()
        .success();
    let reference = format!("{}::{missing}", owner_journal.display());
    owner
        .arc(&promoter)
        .env("ARC_ROLE", "lead")
        .args([
            "brief",
            "present",
            "--body-file",
            "-",
            "--plan-ref",
            &reference,
            "--plan-slice",
            "s",
        ])
        .write_stdin("b\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains(missing))
        .stderr(predicates::str::contains(
            owner_journal.display().to_string(),
        ));
    owner
        .arc(&promoter)
        .args(["snapshot", "present", "--journal-ref", &reference])
        .assert()
        .failure()
        .stderr(predicates::str::contains(missing))
        .stderr(predicates::str::contains(
            owner_journal.display().to_string(),
        ));
}

fn hex_sha256(bytes: &[u8]) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(bytes))
}

fn foreign_artifact_subject_refusal(command: &str) {
    let owner = Repo::new();
    let hot = filed_artifact(&owner, "todo", "foreign-subject", "queued\n");
    let cold = filed_artifact(&owner, "note", "cold-subject", "reference\n");
    owner
        .arc(&owner.root)
        .args(["journal", "archive", &cold])
        .assert()
        .success();
    let owner_journal = fs::canonicalize(journal_dir(&owner)).unwrap();
    let owner_root = fs::canonicalize(&owner.root).unwrap();
    let sibling = sibling_project(&owner, "subject-caller");
    let before = fs::read(owner_journal.join("events.jsonl")).unwrap();
    for file in [&hot, &cold] {
        let mut args = match command {
            "release-claim" => vec!["claim", "--release", file.as_str()],
            "rescue" => vec!["catchup", file.as_str()],
            _ => vec![command, file.as_str()],
        };
        if command == "stage" {
            args.push("implementing");
        }
        if command == "watch" {
            args.extend(["--until", "stalled", "--timeout", "1"]);
        }
        {
            let refusal = owner.arc(&sibling).args(&args).assert().failure();
            let stderr = String::from_utf8_lossy(&refusal.get_output().stderr);
            assert!(
                stderr.contains(&format!("no such artifact {file} in ")),
                "{args:?}: {stderr}"
            );
            assert!(
                stderr.contains(&format!(
                    "another project's journal holds it: {} (project {})",
                    owner_journal.display(),
                    owner_root.display()
                )),
                "{args:?}: {stderr}"
            );
        }
    }
    assert_eq!(
        before,
        fs::read(owner_journal.join("events.jsonl")).unwrap()
    );
}

#[test]
fn foreign_artifact_subject_claim_names_owner() {
    foreign_artifact_subject_refusal("claim");
}
#[test]
fn foreign_artifact_subject_stage_names_owner() {
    foreign_artifact_subject_refusal("stage");
}
#[test]
fn foreign_artifact_subject_release_claim_names_owner() {
    foreign_artifact_subject_refusal("release-claim");
}
#[test]
fn foreign_artifact_subject_watch_names_owner() {
    foreign_artifact_subject_refusal("watch");
}
#[test]
fn foreign_artifact_subject_rescue_names_owner() {
    foreign_artifact_subject_refusal("rescue");
}

#[test]
fn audit_fix_outbox_foreign_or_unpromoted_content_keeps_checkout() {
    for (name, body) in [
        ("foreign.txt", "local work"),
        ("pending.json", "invalid spool"),
    ] {
        let repo = Repo::new();
        stdout(repo.arc(&repo.root).args(["begin", "outbox-content"]));
        let wt = repo.home.join(".worktrees/repo-outbox-content");
        repo.commit(&wt, "work.txt", "work\n", "feat: work");
        stdout(repo.arc(&wt).args(["snapshot", "outbox-content"]));
        stdout(
            repo.arc(&wt)
                .args(["review", "outbox-content", "--verdict", "approved"]),
        );
        stdout(
            repo.arc(&wt)
                .args(["journal", "log", "spooled", "--spool", "note"]),
        );
        fs::write(wt.join(".arc/outbox").join(name), body).unwrap();
        let out = stdout(
            repo.arc(&repo.root)
                .args(["land", "outbox-content", "--cleanup"]),
        );
        assert!(
            out.contains("holds local content not in the branch"),
            "{out}"
        );
        assert_eq!(
            fs::read_to_string(wt.join(".arc/outbox").join(name)).unwrap(),
            body
        );
    }
}

#[test]
fn third_round_foreign_matching_outbox_metadata_keeps_checkout() {
    for spool in [false, true] {
        let repo = Repo::new();
        stdout(repo.arc(&repo.root).args(["begin", "foreign-ignore"]));
        let wt = repo.home.join(".worktrees/repo-foreign-ignore");
        repo.commit(&wt, "work.txt", "work\n", "feat: work");
        stdout(repo.arc(&wt).args(["snapshot", "foreign-ignore"]));
        stdout(
            repo.arc(&wt)
                .args(["review", "foreign-ignore", "--verdict", "approved"]),
        );
        fs::create_dir_all(wt.join(".arc/outbox")).unwrap();
        fs::write(wt.join(".arc/outbox/.gitignore"), "*\n").unwrap();
        if spool {
            stdout(
                repo.arc(&wt)
                    .args(["journal", "log", "foreign", "--spool", "note"]),
            );
        }
        let out = stdout(
            repo.arc(&repo.root)
                .args(["land", "foreign-ignore", "--cleanup"]),
        );
        assert!(wt.exists(), "{out}");
        assert_eq!(fs::read(wt.join(".arc/outbox/.gitignore")).unwrap(), b"*\n");
    }
}

#[test]
fn third_round_replaced_owned_outbox_metadata_keeps_checkout() {
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "replaced-ignore"]));
    let wt = repo.home.join(".worktrees/repo-replaced-ignore");
    repo.commit(&wt, "work.txt", "work\n", "feat: work");
    stdout(repo.arc(&wt).args(["snapshot", "replaced-ignore"]));
    stdout(
        repo.arc(&wt)
            .args(["review", "replaced-ignore", "--verdict", "approved"]),
    );
    stdout(
        repo.arc(&wt)
            .args(["journal", "log", "owned", "--spool", "note"]),
    );
    fs::write(wt.join(".arc/outbox/replacement"), "*\n").unwrap();
    fs::rename(
        wt.join(".arc/outbox/replacement"),
        wt.join(".arc/outbox/.gitignore"),
    )
    .unwrap();
    let out = stdout(
        repo.arc(&repo.root)
            .args(["land", "replaced-ignore", "--cleanup"]),
    );
    assert!(out.contains("promoted 1, kept 0"), "{out}");
    assert!(wt.exists(), "{out}");
}

#[test]
fn first_spool_survives_unwritable_linked_git_directory() {
    use std::os::unix::fs::PermissionsExt;
    let repo = Repo::new();
    stdout(repo.arc(&repo.root).args(["begin", "confined-spool"]));
    let wt = repo.home.join(".worktrees/repo-confined-spool");
    let admin = PathBuf::from(git_out(&wt, &["rev-parse", "--absolute-git-dir"]));
    let permissions = fs::metadata(&admin).unwrap().permissions();
    fs::set_permissions(&admin, fs::Permissions::from_mode(0o555)).unwrap();
    let output = repo
        .arc(&wt)
        .args(["journal", "todo", "confined", "--body-file", "-", "--spool"])
        .write_stdin("durable deferred work\n")
        .output()
        .unwrap();
    fs::set_permissions(&admin, permissions).unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(spool_files_in(&wt.join(".arc/outbox")).len(), 1);
    assert!(!admin.join("arc-outbox-owner").exists());
    stdout(repo.arc(&wt).args(["journal", "spool", "--promote"]));
    assert!(spool_files_in(&wt.join(".arc/outbox")).is_empty());
    assert!(!admin.join("arc-outbox-owner").exists());
    repo.commit(&wt, "work.txt", "work\n", "feat: work");
    stdout(repo.arc(&wt).args(["snapshot", "confined-spool"]));
    stdout(
        repo.arc(&wt)
            .args(["review", "confined-spool", "--verdict", "approved"]),
    );
    let integrated = stdout(
        repo.arc(&repo.root)
            .args(["land", "confined-spool", "--cleanup"]),
    );
    assert!(wt.exists(), "{integrated}");
    assert_eq!(
        git_out(&wt, &["branch", "--show-current"]),
        "arc/confined-spool"
    );
}

#[test]
fn global_memory_outside_repository_and_sandbox_containment() {
    let repo = Repo::new();
    let dir = repo.home.join(".local/ai/arc/journals/global");
    let path = stdout(
        repo.arc(&repo.home)
            .args([
                "journal",
                "memory",
                "--global",
                "operator-rule",
                "--title",
                "Operator rule",
                "--body-file",
                "-",
            ])
            .write_stdin("Private body sentinel\n"),
    );
    assert_eq!(Path::new(path.trim()).parent(), Some(dir.as_path()));
    let file = Path::new(path.trim())
        .file_name()
        .unwrap()
        .to_str()
        .unwrap();
    assert!(stdout(
        repo.arc(&repo.home)
            .args(["journal", "list", "--global", "--json"])
    )
    .contains(file));
    assert!(stdout(
        repo.arc(&repo.home)
            .args(["journal", "show", "--global", file])
    )
    .contains("Private body sentinel"));
    stdout(
        repo.arc(&repo.home)
            .args(["journal", "position", "--global", file, "--body-file", "-"])
            .write_stdin("Position: agree\nConfirmed across projects.\n"),
    );
    stdout(
        repo.arc(&repo.home)
            .args(["journal", "consume", "--global", file]),
    );
    assert!(!stdout(
        repo.arc(&repo.home)
            .args(["journal", "list", "--global", "--kind", "memory", "--active"])
    )
    .contains("Operator rule"));
    assert!(!dir.join("bindings.jsonl").exists());
}

#[test]
fn catchup_global_memory_titles_have_ages_without_bodies() {
    let repo = Repo::new();
    let dir = repo.home.join(".local/ai/arc/journals/global");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("20260101T000000Z-operator-rule-memory.md"),
        "# Global title\n\nHidden global body\n",
    )
    .unwrap();
    let out = stdout(repo.arc(&repo.root).args(["catchup"]));
    assert!(
        out.contains("global memory (read with `arc journal show --global <file>`):"),
        "{out}"
    );
    assert!(
        out.contains("20260101T000000Z-operator-rule-memory.md  Global title  ("),
        "{out}"
    );
    assert!(out.contains("d)"), "{out}");
    assert!(!out.contains("Hidden global body"));
    let out = json_stdout(repo.arc(&repo.root).args(["catchup", "--json"]));
    assert!(out.to_string().contains("global_memories"));
    assert!(!out.to_string().contains("Hidden global body"));
}

#[test]
fn promote_memory_to_global_links_and_consumes_project_copy() {
    let repo = Repo::new();
    let path = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "memory",
                "shared-rule",
                "--title",
                "Shared rule",
                "--body-file",
                "-",
            ])
            .write_stdin("Shared body\n"),
    );
    let file = Path::new(path.trim())
        .file_name()
        .unwrap()
        .to_str()
        .unwrap();
    let promoted = stdout(
        repo.arc(&repo.root)
            .args(["journal", "promote", file, "--global"]),
    );
    let global_file = Path::new(promoted.trim())
        .file_name()
        .unwrap()
        .to_str()
        .unwrap();
    let project = journal_dir(&repo);
    let global = repo.home.join(".local/ai/arc/journals/global");
    assert!(fs::read_to_string(global.join(global_file))
        .unwrap()
        .contains("Shared body"));
    let project_events = fs::read_to_string(project.join("events.jsonl")).unwrap();
    let global_events = fs::read_to_string(global.join("events.jsonl")).unwrap();
    assert!(project_events.contains("superseded"));
    assert!(project_events.contains(global_file));
    assert!(global_events.contains(file));
    let parsed = journal_events(&global);
    assert!(parsed.iter().any(|event| event["note"]
        .as_str()
        .is_some_and(|source| source.ends_with(file))));
    let bundle = repo.home.join("promoted-global.json");
    stdout(repo.arc(&repo.home).args([
        "journal",
        "export",
        "--global",
        global_file,
        "--output",
        bundle.to_str().unwrap(),
    ]));
    let receiver = Repo::new();
    stdout(receiver.arc(&receiver.home).args([
        "journal",
        "import",
        "--global",
        bundle.to_str().unwrap(),
    ]));
    assert!(fs::read_to_string(
        receiver
            .home
            .join(".local/ai/arc/journals/global/events.jsonl")
    )
    .unwrap()
    .contains(file));
    assert!(!stdout(
        repo.arc(&repo.root)
            .args(["journal", "list", "--kind", "memory", "--active"])
    )
    .contains("Shared rule"));
    repo.arc(&repo.root)
        .args(["journal", "promote", file, "--global"])
        .assert()
        .failure();
}

#[test]
fn global_journal_exchange_outside_repository() {
    let sender = Repo::new();
    let receiver = Repo::new();
    let path = stdout(sender.arc(&sender.home).args([
        "journal",
        "memory",
        "--global",
        "portable-rule",
        "--title",
        "Portable rule",
    ]));
    let file = Path::new(path.trim())
        .file_name()
        .unwrap()
        .to_str()
        .unwrap();
    let bundle = sender.home.join("global.json");
    stdout(sender.arc(&sender.home).args([
        "journal",
        "export",
        "--global",
        file,
        "--output",
        bundle.to_str().unwrap(),
    ]));
    stdout(receiver.arc(&receiver.home).args([
        "journal",
        "import",
        "--global",
        bundle.to_str().unwrap(),
    ]));
    assert!(stdout(
        receiver
            .arc(&receiver.home)
            .args(["journal", "show", "--global", file])
    )
    .contains("Portable rule"));
    assert!(stdout(receiver.arc(&receiver.home).args([
        "journal",
        "import",
        "--global",
        bundle.to_str().unwrap()
    ]))
    .contains("receipt already recorded"));
}

#[test]
fn global_scope_overrides_project_journal_and_honors_ai_home() {
    let repo = Repo::new();
    let ai = repo.home.join("explicit-ai");
    let project_override = repo.home.join("project-override");
    let path = stdout(
        repo.arc(&repo.home)
            .env("ARC_AI_HOME", &ai)
            .env("ARC_JOURNAL_DIR", &project_override)
            .args([
                "journal",
                "note",
                "--global",
                "environment-fact",
                "--title",
                "Environment fact",
            ]),
    );
    let global = ai.join("arc/journals/global");
    assert_eq!(Path::new(path.trim()).parent(), Some(global.as_path()));
    assert!(!project_override.exists());
    assert!(!repo.home.join(".local/ai/arc/journals/global").exists());
    let file = Path::new(path.trim())
        .file_name()
        .unwrap()
        .to_str()
        .unwrap();
    assert!(stdout(
        repo.arc(&repo.home)
            .env("ARC_AI_HOME", &ai)
            .env("ARC_JOURNAL_DIR", &project_override)
            .args(["journal", "show", "--global", file])
    )
    .contains("Environment fact"));
}

#[test]
fn global_sandbox_flag_selects_contained_journal() {
    let repo = Repo::new();
    let sandbox = repo.home.join("sandbox");
    let path = stdout(repo.arc(&repo.home).args([
        "--sandbox",
        sandbox.to_str().unwrap(),
        "journal",
        "memory",
        "--global",
        "contained-rule",
        "--title",
        "Contained rule",
    ]));
    assert_eq!(
        Path::new(path.trim()).parent(),
        Some(sandbox.join(".local/ai/arc/journals/global").as_path())
    );
    assert!(!repo.home.join(".local/ai/arc/journals/global").exists());
}

#[test]
fn filed_requires_ledger_discovery_for_legacy_pickups_and_rollups() {
    let repo = Repo::new();
    let file = filed_artifact(&repo, "todo", "pickup", "work\n");
    let tree = repo.home.join("linked");
    repo.arc(&repo.root)
        .args(["begin", "pickup", "--from-journal", &file, "--worktree"])
        .arg(&tree)
        .assert()
        .success();
    let dir = journal_dir(&repo);
    let args = ["journal", "list", "--filed", "--json"];
    let healthy = json_stdout(repo.arc(&tree).args(args));
    let item = &healthy["sessions"][0]["items"][0];
    assert_eq!(item["file"], file);
    assert_eq!(item["fate"], "taken");
    assert_eq!(item["changes"].as_array().unwrap().len(), 1);
    assert_eq!(healthy["counts"]["taken"], 1);
    assert_eq!(healthy["counts"]["superseded"], 0);
    assert_eq!(healthy["stale_count"], 0);

    // A legacy consumption names the change only in its note.
    let mut events = journal_events(&dir);
    for event in &mut events {
        event.as_object_mut().unwrap().remove("promotion");
    }
    let log = dir.join("events.jsonl");
    let legacy = events.iter().map(|e| format!("{e}\n")).collect::<String>();
    fs::write(&log, &legacy).unwrap();
    assert_eq!(json_stdout(repo.arc(&dir).args(args)), healthy);

    let config = repo.root.join(".git/config");
    let original = fs::read_to_string(&config).unwrap();
    fs::write(&config, format!("{original}\n[broken\n")).unwrap();
    for flags in [&args[..], &args[..3]] {
        repo.arc(&tree)
            .env("ARC_JOURNAL_DIR", &dir)
            .args(flags)
            .assert()
            .failure()
            .stdout("")
            .stderr(predicates::str::contains("bad config"));
    }

    let observer = Repo::new();
    let explicit = json_stdout(
        repo.arc(&observer.root)
            .env("ARC_JOURNAL_DIR", &dir)
            .env("ARC_DATA_DIR", repo.root.join(".git/arc"))
            .args(args),
    );
    assert_eq!(explicit, healthy);

    // Catchup can still read its own scope when the journal's anchor fails.
    let catchup = json_stdout(
        repo.arc(&observer.root)
            .env("ARC_JOURNAL_DIR", &dir)
            .args(["catchup", "--json"]),
    );
    let workspace = json_stdout(
        repo.arc(&observer.root)
            .args(["workspace", "inbox", "--json"]),
    );
    for row in [&catchup, &workspace["repos"][0]] {
        assert_eq!(
            row.get("stale_filed_count"),
            Some(&serde_json::Value::Null),
            "{row}"
        );
        assert!(
            row["filed_error"].as_str().unwrap().contains("bad config"),
            "{row}"
        );
    }
    fs::write(config, original).unwrap();
    assert_eq!(json_stdout(repo.arc(&tree).args(args)), healthy);
    assert_eq!(fs::read_to_string(log).unwrap(), legacy);
}

#[test]
fn filed_distinguishes_missing_git_metadata_from_a_plain_or_global_journal() {
    let repo = Repo::new();
    // A bound directory can sit below an unrelated repository excluded by Git.
    let ceiling = repo.root.join("ceiling");
    let plain = ceiling.join("plain");
    fs::create_dir_all(&plain).unwrap();
    repo.arc(&plain)
        .env("GIT_CEILING_DIRECTORIES", &ceiling)
        .args(["journal", "bind"])
        .assert()
        .success();
    let scopes = [(&plain, &[][..]), (&repo.root, &["--global"][..])];
    for (cwd, scope) in scopes {
        repo.arc(cwd)
            .env("GIT_CEILING_DIRECTORIES", &ceiling)
            .arg("journal")
            .args(scope)
            .args(["todo", "waiting", "--title", "Waiting"])
            .assert()
            .success();
    }
    filed_artifact(&repo, "todo", "project", "work\n");
    let dir = journal_dir(&repo);
    // Git reports "not a git repository" even with a damaged checkout.
    fs::remove_file(repo.root.join(".git/HEAD")).unwrap();
    repo.arc(&repo.root)
        .env("ARC_JOURNAL_DIR", &dir)
        .args(["journal", "list", "--filed", "--json"])
        .assert()
        .failure()
        .stdout("")
        .stderr(predicates::str::contains(".git"));
    for (cwd, scope) in scopes {
        let report = json_stdout(
            repo.arc(cwd)
                .env("GIT_CEILING_DIRECTORIES", &ceiling)
                .arg("journal")
                .args(scope)
                .args(["list", "--filed", "--json"]),
        );
        assert_eq!(report["counts"]["open"], 1, "{report}");
        assert_eq!(report["stale_count"], 0);
    }
}

#[test]
fn filed_groups_origins_and_tracks_fates_and_recorded_inactivity() {
    let repo = Repo::new();
    let open = filed_artifact(&repo, "todo", "waiting", "work\n");
    let taken = filed_artifact(&repo, "todo", "promoted", "work\n");
    let second = stdout(
        repo.arc(&repo.root)
            .env("ARC_SESSION", "session-b")
            .args(["journal", "todo", "second", "--title", "Second"]),
    );
    repo.arc(&repo.root)
        .args([
            "begin",
            "promoted",
            "--no-worktree",
            "--from-journal",
            &taken,
        ])
        .assert()
        .success();
    for outcome in ["done", "superseded", "discarded"] {
        let file = filed_artifact(&repo, "todo", outcome, "work\n");
        repo.arc(&repo.root)
            .args(["journal", "consume", &file, "--outcome", outcome])
            .assert()
            .success();
    }
    let dir = journal_dir(&repo);
    let mut events = journal_events(&dir);
    let old = (chrono::Utc::now() - chrono::Duration::days(20)).to_rfc3339();
    for event in &mut events {
        if event["file"] == open {
            event["ts"] = old.clone().into();
        }
    }
    fs::write(
        dir.join("events.jsonl"),
        events
            .iter()
            .map(|event| format!("{event}\n"))
            .collect::<String>(),
    )
    .unwrap();
    let report = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "list", "--filed", "--json"]),
    );
    assert_eq!(report["schema"], "arc-journal-filed/1");
    assert_eq!(report["stale_count"], 1);
    assert_eq!(
        report["counts"],
        serde_json::json!({"open":1,"taken":1,"done":1,"superseded":1,"discarded":1,"relocated":0,"stale":1})
    );
    let groups = report["sessions"].as_array().unwrap();
    assert_eq!(groups.len(), 2, "{report}");
    let items = groups
        .iter()
        .find(|group| group["session"] == "session-a")
        .unwrap()["items"]
        .as_array()
        .unwrap();
    assert_eq!(
        items.iter().find(|item| item["file"] == open).unwrap()["fate"],
        "stale"
    );
    let promoted = items.iter().find(|item| item["file"] == taken).unwrap();
    assert_eq!(promoted["fate"], "taken", "{promoted}");
    assert!(promoted["changes"].as_array().unwrap()[0]
        .as_str()
        .unwrap()
        .starts_with("promoted-"));
    for fate in ["done", "superseded", "discarded"] {
        assert!(items.iter().any(|item| item["fate"] == fate), "{report}");
    }
    let filtered = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "list",
        "--filed",
        "--session",
        "session-b",
        "--json",
    ]));
    assert_eq!(filtered["sessions"].as_array().unwrap().len(), 1);
    assert!(second.contains(
        filtered["sessions"][0]["items"][0]["file"]
            .as_str()
            .unwrap()
    ));
    let catchup = stdout(repo.arc(&repo.root).args(["catchup"]));
    assert!(
        catchup.contains("1 filed items untouched for >14 days"),
        "{catchup}"
    );
    repo.arc(&repo.root)
        .args(["claim", &open])
        .assert()
        .success();
    let touched = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "list", "--filed", "--json"]),
    );
    assert_eq!(touched["stale_count"], 0);
}

#[test]
fn catchup_merges_recorded_sessions_and_marks_unfiled_activity() {
    let repo = Repo::new();
    filed_artifact(&repo, "todo", "filed", "work\n");
    repo.arc(&repo.root)
        .env("ARC_SESSION", "session-b")
        .args([
            "journal",
            "handoff",
            "ending",
            "--title",
            "Ending",
            "--source",
            "harness=test session=session-a ts=2026-01-01T00:00:00Z",
        ])
        .assert()
        .success();
    let session = "11111111-2222-3333-4444-555555555555";
    let store = repo.home.join(".claude/projects/-fixture");
    fs::create_dir_all(&store).unwrap();
    let ts = chrono::Utc::now().to_rfc3339();
    let rows = [
        serde_json::json!({"type":"user", "sessionId":session, "cwd":repo.root, "timestamp":ts, "message":{"role":"user", "content":"work"}}),
        serde_json::json!({"type":"assistant", "sessionId":session, "timestamp":ts, "message":{"role":"assistant", "model":"fixture-model", "content":"answer"}}),
    ];
    fs::write(
        store.join(format!("{session}.jsonl")),
        rows.iter()
            .map(|row| format!("{row}\n"))
            .collect::<String>(),
    )
    .unwrap();
    let pi_store = repo.home.join("pi-sessions");
    fs::create_dir_all(&pi_store).unwrap();
    let pi = [
        serde_json::json!({"type":"session", "version":3, "id":session, "timestamp":ts, "cwd":repo.root}),
        serde_json::json!({"type":"message", "id":"assistant-1", "parentId":null, "timestamp":ts, "message":{"role":"assistant", "model":"pi-model", "provider":"openai", "content":[{"type":"text", "text":"answer"}]}}),
    ];
    fs::write(
        pi_store.join(format!("2026-01-01T00-00-00Z_{session}.jsonl")),
        pi.map(|row| format!("{row}\n")).concat(),
    )
    .unwrap();
    let value = json_stdout(
        repo.arc(&repo.root)
            .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
            .env("PI_CODING_AGENT_SESSION_DIR", &pi_store)
            .args(["catchup", "--sessions", "10", "--json"]),
    );
    assert_eq!(value["schema"], "arc-catchup/12");
    let sessions = value["recent_sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 4, "{value}");
    let recorded = sessions
        .iter()
        .find(|row| row["session"] == session && row["harness"] == "claude")
        .unwrap();
    assert_eq!(recorded["unfiled"], true);
    assert_eq!(recorded["model"], "fixture-model");
    let pi = sessions
        .iter()
        .find(|row| row["session"] == session && row["harness"] == "pi")
        .unwrap();
    assert_eq!(pi["model"], "pi-model");
    assert_eq!(pi["unfiled"], true);
    let filed = sessions
        .iter()
        .find(|row| row["session"] == "session-a")
        .unwrap();
    assert_eq!(filed["journal_items"], 1);
    assert_eq!(filed["handoffs"].as_array().unwrap().len(), 1);
    assert_eq!(filed["unfiled"], false);
    let text = stdout(
        repo.arc(&repo.root)
            .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
            .env("PI_CODING_AGENT_SESSION_DIR", &pi_store)
            .args(["catchup"]),
    );
    assert!(text.contains("recent sessions"), "{text}");
    assert!(text.contains("unfiled"), "{text}");
    let limited = json_stdout(
        repo.arc(&repo.root)
            .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
            .env("PI_CODING_AGENT_SESSION_DIR", &pi_store)
            .args(["catchup", "--sessions", "1", "--json"]),
    );
    assert_eq!(limited["recent_sessions"].as_array().unwrap().len(), 1);
    let handoff = filed["handoffs"][0].as_str().unwrap();
    let source = format!("harness=claude session={session} ts={ts}");
    repo.arc(&repo.root)
        .args(["journal", "source-attach", handoff, "--source", &source])
        .assert()
        .success();
    let named = json_stdout(
        repo.arc(&repo.root)
            .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
            .env("PI_CODING_AGENT_SESSION_DIR", &pi_store)
            .args(["catchup", "--json"]),
    );
    let named = named["recent_sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["harness"] == "claude" && row["session"] == session)
        .unwrap();
    assert_eq!(named["unfiled"], false);
    assert_eq!(named["handoffs"][0], handoff);
}

#[test]
fn catchup_discovers_worktree_recordings_and_merges_ledger_writers() {
    let repo = Repo::new();
    let worktree = repo.home.join("project-worktree");
    git(
        &repo.root,
        &["worktree", "add", "-b", "side", worktree.to_str().unwrap()],
    );
    let session = "11111111-2222-3333-4444-555555555555";
    let store = repo.home.join(".claude/projects/-fixture");
    fs::create_dir_all(&store).unwrap();
    let old = (chrono::Utc::now() - chrono::Duration::days(8)).to_rfc3339();
    let row = serde_json::json!({"type":"user", "sessionId":session, "cwd":worktree, "timestamp":old, "message":{"role":"user", "content":"work"}});
    fs::write(store.join(format!("{session}.jsonl")), format!("{row}\n")).unwrap();
    let tapes_only = json_stdout(
        repo.arc(&repo.root)
            .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
            .args(["catchup", "--json"]),
    );
    assert_eq!(tapes_only["recent_sessions"][0]["session"], session);
    assert_eq!(tapes_only["recent_sessions"][0]["unfiled"], false);
    repo.arc(&repo.root)
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", session)
        .env("ARC_MODEL", "writer-model#medium")
        .args(["begin", "ledger-only", "--no-worktree"])
        .assert()
        .success();
    let merged = json_stdout(
        repo.arc(&repo.root)
            .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
            .args(["catchup", "--json"]),
    );
    assert_eq!(
        merged["recent_sessions"].as_array().unwrap().len(),
        1,
        "{merged}"
    );
    assert_eq!(merged["recent_sessions"][0]["model"], "writer-model#medium");
    assert_eq!(merged["recent_sessions"][0]["unfiled"], true);
    repo.arc(&repo.root)
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", session)
        .args(["journal", "conclusion", "ending", "--title", "Ending"])
        .assert()
        .success();
    let ended = json_stdout(
        repo.arc(&repo.root)
            .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
            .args(["catchup", "--json"]),
    );
    assert_eq!(
        ended["recent_sessions"][0]["conclusions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(ended["recent_sessions"][0]["unfiled"], false);
    let disabled = json_stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--sessions", "0", "--json"]),
    );
    assert!(disabled["recent_sessions"].as_array().unwrap().is_empty());
}

#[test]
fn filed_retains_distillation_sources_archived_fates_and_thresholds() {
    let repo = Repo::new();
    let out = stdout(repo.arc(&repo.root).args([
        "journal",
        "todo",
        "distilled",
        "--title",
        "Distilled",
        "--source",
        "harness=claude session=source-session ts=2026-01-01T00:00:00Z",
        "--item-key",
        "request-a",
    ]));
    let file = Path::new(out.trim()).file_name().unwrap().to_str().unwrap();
    let dir = journal_dir(&repo);
    let mut events = journal_events(&dir);
    events[0]["ts"] = (chrono::Utc::now() - chrono::Duration::days(20))
        .to_rfc3339()
        .into();
    fs::write(
        dir.join("events.jsonl"),
        events
            .iter()
            .map(|event| format!("{event}\n"))
            .collect::<String>(),
    )
    .unwrap();
    let report = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "list",
        "--filed",
        "--session",
        "source-session",
        "--stale",
        "30",
        "--json",
    ]));
    assert_eq!(report["sessions"][0]["session"], "session-a");
    let item = &report["sessions"][0]["items"][0];
    assert_eq!(item["fate"], "open");
    assert_eq!(item["untouched_days"], 20);
    assert_eq!(item["sources"][0]["session"], "source-session");
    assert_eq!(item["sources"][0]["item_key"], "request-a");
    let absent = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "list",
        "--filed",
        "--session",
        "absent",
        "--json",
    ]));
    assert!(absent["sessions"].as_array().unwrap().is_empty());
    repo.arc(&repo.root)
        .args(["journal", "consume", file, "--outcome", "done"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["journal", "archive", file])
        .assert()
        .success();
    let archived = json_stdout(
        repo.arc(&dir)
            .args(["journal", "list", "--filed", "--json"]),
    );
    assert_eq!(archived["sessions"][0]["items"][0]["fate"], "done");
    assert_eq!(archived["stale_count"], 0);
}

#[test]
fn filed_reads_preserve_the_event_log_and_ignore_append_policy() {
    let repo = Repo::new();
    filed_artifact(&repo, "todo", "queued", "work\n");
    let dir = journal_dir(&repo);
    let before = fs::read(dir.join("events.jsonl")).unwrap();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(repo.root.join(".arc/policy.toml"), "not valid toml [").unwrap();
    let value = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "list", "--filed", "--json"]),
    );
    assert_eq!(value["counts"]["open"], 1);
    assert_eq!(fs::read(dir.join("events.jsonl")).unwrap(), before);
    repo.arc(&repo.root)
        .args(["journal", "list", "--filed", "--help"])
        .assert()
        .success()
        .stdout(predicates::str::contains("arc-journal-filed/1"));
}

#[test]
fn catchup_discovery_keeps_opencode_store_commands_inside_the_sandbox() {
    use std::os::unix::fs::PermissionsExt;
    let repo = Repo::new();
    let outside_data = repo.home.join("outside-data");
    let db = outside_data.join("opencode/opencode.db");
    fs::create_dir_all(db.parent().unwrap()).unwrap();
    fs::write(&db, b"SQLite format 3\0").unwrap();
    fs::write(
        outside_data.join("opencode/opencode-next.db"),
        b"SQLite format 3\0",
    )
    .unwrap();
    let bin = repo.home.join("probe-bin");
    fs::create_dir_all(&bin).unwrap();
    for program in ["opencode", "opencode2"] {
        let path = bin.join(program);
        fs::write(
            &path,
            "#!/bin/sh\n: > \"$ARC_DISCOVERY_PROBE\"\nprintf '[]\\n'\n",
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let marker = repo.home.join("store-command-ran");
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    repo.arc(&repo.root)
        .env("PATH", path)
        .env("XDG_DATA_HOME", &outside_data)
        .env("ARC_DISCOVERY_PROBE", &marker)
        .args(["catchup", "--json"])
        .assert()
        .success();
    assert!(
        !marker.exists(),
        "discovery invoked a store command outside the sandbox"
    );
}

#[test]
fn global_memory_fixture_clears_inherited_root_overrides() {
    let repo = Repo::new();
    let mut command = AssertCommand::new("sh");
    let variables = [
        "ARC_AI_HOME",
        "AI_HOME",
        "ARC_DATA_DIR",
        "ARC_DATA_ROOT",
        "ARC_WORKTREES_DIR",
        "ARC_JOURNAL_DIR",
    ];
    for variable in variables {
        command.env(variable, repo.home.join("inherited-root"));
    }
    command.args(["-c", "for name in ARC_AI_HOME AI_HOME ARC_DATA_DIR ARC_DATA_ROOT ARC_WORKTREES_DIR ARC_JOURNAL_DIR; do eval \"present=\\${$name+x}\"; test -z \"$present\" || printf \"%s=present\\n\" \"$name\"; done; true"]);
    let output = stdout(&mut repo.fixture_env(command, &repo.root));
    for variable in variables {
        assert!(
            !output
                .lines()
                .any(|line| line.starts_with(&format!("{variable}="))),
            "{output}"
        );
    }
}

fn global_memory_pending_exchange(dir: &Path) {
    fs::create_dir_all(dir.join("exchange")).unwrap();
    fs::write(
        dir.join("exchange/pending.json"),
        serde_json::to_vec(&serde_json::json!({
            "bodies": [], "events": "",
            "receipt": {
                "schema": "arc-journal-import/1", "bundle_sha256": "a".repeat(64),
                "source_replica": {"name": "sender", "repository_id": "sender-id"},
                "imported_by": {"name": "receiver", "repository_id": "receiver-id"},
                "imported_at": "2026-01-01T00:00:00Z", "artifacts": []
            }
        }))
        .unwrap(),
    )
    .unwrap();
}

#[test]
fn global_memory_catchup_preserves_project_when_global_is_unavailable() {
    let repo = Repo::new();
    let (_, memory) = journal_artifact(&repo, "local-rule", "memory", "# Project rule\n");
    let (_, todo) = journal_artifact(&repo, "local-work", "todo", "# Project work\n");
    let (_, discussion) =
        journal_artifact(&repo, "local-choice", "discussion", "# Project choice\n");
    let question = pose_choice(&repo, &discussion, &["continue", "defer"]);
    let global = repo.home.join(".local/ai/arc/journals/global");
    fs::create_dir_all(&global).unwrap();
    fs::write(global.join("events.jsonl"), [0xff]).unwrap();
    let output = json_stdout(repo.arc(&repo.root).args(["catchup", "--json"]));
    assert!(output["journal"].to_string().contains(&memory), "{output}");
    assert!(output["journal"].to_string().contains(&todo), "{output}");
    assert!(
        output["journal"]["open_questions"]
            .to_string()
            .contains(&question),
        "{output}"
    );
    assert!(
        output["journal"]["global_memory_error"]
            .as_str()
            .unwrap()
            .contains(&global.display().to_string()),
        "{output}"
    );
    let output = stdout(repo.arc(&repo.root).args(["catchup"]));
    assert!(
        output.contains("Project rule") && output.contains("Project work"),
        "{output}"
    );
    assert!(output.contains(&question), "{output}");
    assert_eq!(
        output
            .lines()
            .filter(|line| line.starts_with("global memory: unavailable"))
            .count(),
        1,
        "{output}"
    );
    fs::remove_file(global.join("events.jsonl")).unwrap();
    global_memory_pending_exchange(&global);
    let output = json_stdout(repo.arc(&repo.root).args(["catchup", "--json"]));
    assert!(
        output["journal"]["global_memory_error"]
            .as_str()
            .unwrap()
            .contains("incomplete"),
        "{output}"
    );
    assert!(output["journal"].to_string().contains(&memory), "{output}");
}

#[test]
fn global_memory_promotion_claim_hint_names_accepted_recovery() {
    let repo = Repo::new();
    let (_, file) = journal_artifact(&repo, "claimed-rule", "memory", "# Rule\n");
    stdout(repo.arc(&repo.root).args(["claim", &file]));
    repo.arc(&repo.root)
        .args(["journal", "promote", &file, "--global"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("arc claim "))
        .stderr(predicates::str::contains("--release"))
        .stderr(predicates::str::contains("--acknowledge-claim").not());
    stdout(
        repo.arc(&repo.root)
            .args(["claim", "--release", &file, "--outcome", "paused"]),
    );
    stdout(
        repo.arc(&repo.root)
            .args(["journal", "promote", &file, "--global"]),
    );
}

#[test]
fn global_memory_promotion_preflights_both_exchanges() {
    for pending_global in [false, true] {
        let repo = Repo::new();
        let (project, file) = journal_artifact(&repo, "pending-rule", "memory", "# Rule\n");
        let global = repo.home.join(".local/ai/arc/journals/global");
        global_memory_pending_exchange(if pending_global { &global } else { &project });
        let before = journal_event_log(&project);
        let refusal = repo
            .arc(&repo.root)
            .args(["journal", "promote", &file, "--global"])
            .assert()
            .failure()
            .stderr(predicates::str::contains("exchange is incomplete"));
        if pending_global {
            refusal
                .stderr(predicates::str::contains(
                    "arc journal --global import <bundle>",
                ))
                .stderr(predicates::str::contains("arc journal import <bundle>").not());
        } else {
            refusal
                .stderr(predicates::str::contains("arc journal import <bundle>"))
                .stderr(predicates::str::contains("--global import").not());
        }
        assert_eq!(journal_event_log(&project), before);
        assert!(journal_event_log(&global).is_empty());
        assert!(
            !global.exists()
                || fs::read_dir(&global).unwrap().all(|entry| !entry
                    .unwrap()
                    .path()
                    .extension()
                    .is_some_and(|ext| ext == "md"))
        );
    }
}

#[test]
fn pending_global_exchange_refuses_global_writes_naming_the_global_import() {
    let repo = Repo::new();
    let global = repo.home.join(".local/ai/arc/journals/global");
    let path = stdout(
        repo.arc(&repo.home)
            .args([
                "journal",
                "memory",
                "--global",
                "operator-rule",
                "--title",
                "Operator rule",
                "--body-file",
                "-",
            ])
            .write_stdin("Rule body.\n"),
    );
    let file = Path::new(path.trim())
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    global_memory_pending_exchange(&global);
    let log = journal_event_log(&global);
    let body = fs::read(global.join(&file)).unwrap();
    for args in [
        vec![
            "journal",
            "memory",
            "--global",
            "second-rule",
            "--title",
            "Second rule",
            "--body-file",
            "-",
        ],
        vec!["journal", "position", "--global", &file, "--body-file", "-"],
        vec!["journal", "consume", "--global", &file],
    ] {
        repo.arc(&repo.home)
            .args(&args)
            .write_stdin("Position: for\n\nBody\n")
            .assert()
            .failure()
            .stderr(predicates::str::contains("exchange is incomplete"))
            .stderr(predicates::str::contains(
                "arc journal --global import <bundle>",
            ))
            .stderr(predicates::str::contains("arc journal import <bundle>").not());
        assert_eq!(journal_event_log(&global), log, "{args:?}");
        assert_eq!(fs::read(global.join(&file)).unwrap(), body, "{args:?}");
    }
}

#[test]
fn global_memory_promotion_retry_reuses_published_destination() {
    use std::os::unix::fs::PermissionsExt;
    for fail_global_event in [false, true] {
        let repo = Repo::new();
        let (project, file) = journal_artifact(&repo, "retry-rule", "memory", "# Rule\n");
        let global = repo.home.join(".local/ai/arc/journals/global");
        fs::create_dir_all(&global).unwrap();
        let events = if fail_global_event {
            let events = global.join("events.jsonl");
            fs::write(&events, "").unwrap();
            events
        } else {
            project.join("events.jsonl")
        };
        let permissions = fs::metadata(&events).unwrap().permissions();
        fs::set_permissions(&events, fs::Permissions::from_mode(0o400)).unwrap();
        let output = repo
            .arc(&repo.root)
            .args(["journal", "promote", &file, "--global"])
            .output()
            .unwrap();
        fs::set_permissions(&events, permissions).unwrap();
        assert!(!output.status.success(), "{output:?}");
        let before = journal_event_log(&global);
        assert_eq!(before.len(), usize::from(!fail_global_event));
        let destination = fs::read_dir(&global)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.extension().is_some_and(|ext| ext == "md"))
            .unwrap();
        let intent = project.join(".promotions").join(format!("{file}.json"));
        assert!(intent.is_file());
        let path = stdout(
            repo.arc(&repo.root)
                .args(["journal", "promote", &file, "--global"]),
        );
        assert_eq!(path.trim(), destination.to_str().unwrap());
        if !fail_global_event {
            assert_eq!(journal_event_log(&global), before);
        }
        assert_eq!(journal_event_log(&global).len(), 1);
        assert_eq!(
            fs::read_dir(&global)
                .unwrap()
                .filter(|entry| entry
                    .as_ref()
                    .unwrap()
                    .path()
                    .extension()
                    .is_some_and(|ext| ext == "md"))
                .count(),
            1
        );
        assert_eq!(
            journal_event_log(&project)
                .iter()
                .filter(|event| event["event"] == "consumed")
                .count(),
            1
        );
        assert!(!intent.exists());
    }
}

#[test]
fn global_memory_promotion_recovery_refuses_changed_bodies_and_scope() {
    use std::os::unix::fs::PermissionsExt;
    for changed in ["source", "destination", "global"] {
        let repo = Repo::new();
        let (project, file) = journal_artifact(&repo, "changed-rule", "memory", "# Rule\n");
        let events = project.join("events.jsonl");
        let permissions = fs::metadata(&events).unwrap().permissions();
        fs::set_permissions(&events, fs::Permissions::from_mode(0o400)).unwrap();
        let output = repo
            .arc(&repo.root)
            .args(["journal", "promote", &file, "--global"])
            .output()
            .unwrap();
        fs::set_permissions(&events, permissions).unwrap();
        assert!(!output.status.success(), "{output:?}");
        let global = repo.home.join(".local/ai/arc/journals/global");
        let before = journal_event_log(&global);
        let destination = global.join(before[0]["file"].as_str().unwrap());
        let mut retry = repo.arc(&repo.root);
        match changed {
            "source" => fs::write(project.join(&file), "Changed source\n").unwrap(),
            "destination" => fs::write(destination, "Changed destination\n").unwrap(),
            "global" => {
                retry
                    .env("ARC_AI_HOME", repo.home.join("different-ai"))
                    .env("ARC_JOURNAL_DIR", &project);
            }
            _ => unreachable!(),
        }
        retry
            .args(["journal", "promote", &file, "--global"])
            .assert()
            .failure()
            .stderr(predicates::str::contains("recovery refuses"));
        assert_eq!(journal_event_log(&global), before);
        assert!(!journal_event_log(&project)
            .iter()
            .any(|event| event["event"] == "consumed"));
        assert!(project
            .join(".promotions")
            .join(format!("{file}.json"))
            .is_file());
    }
}

#[test]
fn global_memory_catchup_preserves_global_when_project_is_unavailable() {
    let repo = Repo::new();
    let (project, _) = journal_artifact(&repo, "project-rule", "memory", "# Project rule\n");
    let path = stdout(repo.arc(&repo.home).args([
        "journal",
        "memory",
        "--global",
        "global-rule",
        "--title",
        "Global rule",
    ]));
    let file = Path::new(path.trim())
        .file_name()
        .unwrap()
        .to_str()
        .unwrap();
    fs::write(project.join("events.jsonl"), [0xff]).unwrap();
    let output = json_stdout(repo.arc(&repo.root).args(["catchup", "--json"]));
    assert!(
        output["journal"]["global_memories"]
            .to_string()
            .contains(file),
        "{output}"
    );
    assert!(
        output["journal"]["project_journal_error"]
            .as_str()
            .unwrap()
            .contains(&project.display().to_string()),
        "{output}"
    );
    let output = stdout(repo.arc(&repo.root).args(["catchup"]));
    assert!(output.contains("Global rule"), "{output}");
    assert_eq!(
        output
            .lines()
            .filter(|line| line.starts_with("journal: unavailable"))
            .count(),
        1,
        "{output}"
    );
}

#[test]
fn catchup_ranks_recorded_activity_before_display_limit_despite_mtime() {
    for harness in ["claude", "codex", "pi"] {
        let repo = Repo::new();
        let store = match harness {
            "claude" => repo.home.join(".claude/projects/-fixture"),
            "codex" => repo.home.join(".codex/sessions/2026/01/01"),
            _ => repo.home.join("pi-sessions"),
        };
        fs::create_dir_all(&store).unwrap();
        let old = "2026-01-01T00:00:00Z";
        let recent = chrono::Utc::now().to_rfc3339();
        let newest = "11111111-2222-3333-4444-555555555555";
        let restored = "22222222-2222-3333-4444-555555555555";
        for (session, activity, mtime) in [
            (
                newest,
                recent.as_str(),
                std::time::UNIX_EPOCH + Duration::from_secs(1),
            ),
            (restored, old, std::time::SystemTime::now()),
        ] {
            let (name, rows) = match harness {
                "claude" => (
                    format!("{session}.jsonl"),
                    vec![
                        serde_json::json!({"type":"user", "sessionId":session, "cwd":repo.root, "timestamp":old, "message":{"role":"user", "content":"start"}}),
                        serde_json::json!({"type":"assistant", "sessionId":session, "timestamp":activity, "message":{"role":"assistant", "model":"fixture-model", "content":"answer"}}),
                    ],
                ),
                "codex" => (
                    format!("rollout-2026-01-01T00-00-00-{session}.jsonl"),
                    vec![
                        serde_json::json!({"type":"session_meta", "timestamp":old, "payload":{"id":session, "cwd":repo.root}}),
                        serde_json::json!({"type":"response_item", "timestamp":activity, "payload":{"type":"message", "role":"assistant", "content":[{"type":"output_text", "text":"answer"}]}}),
                    ],
                ),
                _ => (
                    format!("2026-01-01T00-00-00Z_{session}.jsonl"),
                    vec![
                        serde_json::json!({"type":"session", "version":3, "id":session, "timestamp":old, "cwd":repo.root}),
                        serde_json::json!({"type":"message", "id":"assistant-1", "parentId":null, "timestamp":activity, "message":{"role":"assistant", "model":"fixture-model", "provider":"openai", "content":[{"type":"text", "text":"answer"}]}}),
                    ],
                ),
            };
            let path = store.join(name);
            fs::write(
                &path,
                rows.iter()
                    .map(|row| format!("{row}\n"))
                    .collect::<String>(),
            )
            .unwrap();
            fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_times(fs::FileTimes::new().set_modified(mtime))
                .unwrap();
        }
        let value = json_stdout(
            repo.arc(&repo.root)
                .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
                .env("CODEX_HOME", repo.home.join(".codex"))
                .env("PI_CODING_AGENT_SESSION_DIR", repo.home.join("pi-sessions"))
                .args(["catchup", "--sessions", "1", "--json"]),
        );
        assert_eq!(
            value["recent_sessions"][0]["session"], newest,
            "{harness}: {value}"
        );
        assert_eq!(
            chrono::DateTime::parse_from_rfc3339(
                value["recent_sessions"][0]["last_activity"]
                    .as_str()
                    .unwrap()
            )
            .unwrap(),
            chrono::DateTime::parse_from_rfc3339(&recent).unwrap(),
            "{harness}: {value}"
        );
    }
}

#[test]
fn filed_counts_transition_successors_and_names_their_writers() {
    let repo = Repo::new();
    let todo = filed_artifact(&repo, "todo", "successors", "work\n");
    stdout(repo.arc(&repo.root).env("ARC_SESSION", "session-b").args([
        "journal",
        "transition",
        &todo,
        "--to",
        "plan",
    ]));
    let dir = journal_dir(&repo);
    let plan = journal_events(&dir)
        .into_iter()
        .find(|event| event["event"] == "transition")
        .unwrap()["file"]
        .as_str()
        .unwrap()
        .to_string();
    let old = (chrono::Utc::now() - chrono::Duration::days(20)).to_rfc3339();
    let mut events = journal_events(&dir);
    for event in &mut events {
        event["ts"] = serde_json::json!(old);
    }
    fs::write(
        dir.join("events.jsonl"),
        events
            .iter()
            .map(|event| format!("{event}\n"))
            .collect::<String>(),
    )
    .unwrap();
    let report = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "list",
        "--filed",
        "--session",
        "session-b",
        "--json",
    ]));
    assert_eq!(report["stale_count"], 1, "{report}");
    assert_eq!(report["sessions"][0]["items"][0]["file"], plan, "{report}");
    assert_eq!(
        report["sessions"][0]["items"][0]["supersedes"], todo,
        "{report}"
    );
    stdout(repo.arc(&repo.root).env("ARC_SESSION", "session-c").args([
        "journal",
        "transition",
        &plan,
        "--to",
        "handoff",
    ]));
    let handoff = journal_events(&dir)
        .into_iter()
        .rev()
        .find(|event| event["event"] == "transition")
        .unwrap()["file"]
        .as_str()
        .unwrap()
        .to_string();
    let catchup = json_stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--sessions", "10", "--json"]),
    );
    let writer = catchup["recent_sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["session"] == "session-c")
        .unwrap();
    assert_eq!(writer["journal_items"], 1, "{catchup}");
    assert_eq!(
        writer["handoffs"],
        serde_json::json!([handoff]),
        "{catchup}"
    );
    assert_eq!(writer["unfiled"], false, "{catchup}");
    let report = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "list", "--filed", "--json"]),
    );
    assert_eq!(
        report["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["items"].as_array().unwrap().len())
            .sum::<usize>(),
        3,
        "{report}"
    );
    let text = stdout(repo.arc(&repo.root).args(["journal", "list", "--filed"]));
    assert!(text.contains(&format!("supersedes: {plan}")), "{text}");
    let receiver = Repo::new();
    pair_filed_repositories(&repo, &receiver);
    let bundle = repo.home.join("successors.json");
    stdout(repo.arc(&repo.root).args([
        "journal",
        "export",
        &handoff,
        "--output",
        bundle.to_str().unwrap(),
    ]));
    stdout(
        receiver
            .arc(&receiver.root)
            .env("ARC_SESSION", "importer")
            .args(["journal", "import", bundle.to_str().unwrap()]),
    );
    let imported = json_stdout(
        receiver
            .arc(&receiver.root)
            .args(["journal", "list", "--filed", "--json"]),
    );
    let writer = imported["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["session"] == "session-c")
        .unwrap();
    assert_eq!(writer["items"][0]["file"], handoff, "{imported}");
    assert_eq!(writer["items"][0]["supersedes"], plan, "{imported}");
    let imported = json_stdout(receiver.arc(&receiver.root).args(["catchup", "--json"]));
    let writer = imported["recent_sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["session"] == "session-c")
        .unwrap();
    assert_eq!(writer["journal_items"], 1, "{imported}");
    assert_eq!(
        writer["handoffs"],
        serde_json::json!([handoff]),
        "{imported}"
    );
}

#[test]
fn filed_counts_direct_imported_spooled_and_promoted_artifacts() {
    let repo = Repo::new();
    let direct = filed_artifact(&repo, "conclusion", "direct", "ending\n");
    stdout(
        repo.arc(&repo.root)
            .env("ARC_SESSION", "spool-writer")
            .args([
                "journal",
                "handoff",
                "parked",
                "--title",
                "Parked",
                "--spool",
                "--source",
                "harness=test session=source-session ts=2026-01-01T00:00:00Z",
            ]),
    );
    stdout(repo.arc(&repo.root).env("ARC_SESSION", "promoter").args([
        "journal",
        "spool",
        "--promote",
    ]));
    let report = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "list", "--filed", "--json"]),
    );
    let spool = report["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["session"] == "spool-writer")
        .unwrap();
    assert_eq!(spool["items"].as_array().unwrap().len(), 1, "{report}");
    assert_eq!(
        spool["items"][0]["sources"][0]["session"], "source-session",
        "{report}"
    );
    let handoff = spool["items"][0]["file"].as_str().unwrap();
    let catchup = json_stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--sessions", "10", "--json"]),
    );
    let rows = catchup["recent_sessions"].as_array().unwrap();
    let writer = rows
        .iter()
        .find(|row| row["session"] == "spool-writer")
        .unwrap();
    assert_eq!(writer["journal_items"], 1, "{catchup}");
    assert_eq!(
        writer["handoffs"],
        serde_json::json!([handoff]),
        "{catchup}"
    );
    let source = rows
        .iter()
        .find(|row| row["session"] == "source-session")
        .unwrap();
    assert_eq!(
        source["handoffs"],
        serde_json::json!([handoff]),
        "{catchup}"
    );
    let receiver = Repo::new();
    pair_filed_repositories(&repo, &receiver);
    let bundle = repo.home.join("direct.json");
    stdout(repo.arc(&repo.root).args([
        "journal",
        "export",
        &direct,
        "--output",
        bundle.to_str().unwrap(),
    ]));
    stdout(
        receiver
            .arc(&receiver.root)
            .env("ARC_SESSION", "importer")
            .args(["journal", "import", bundle.to_str().unwrap()]),
    );
    let imported = json_stdout(
        receiver
            .arc(&receiver.root)
            .args(["journal", "list", "--filed", "--json"]),
    );
    assert_eq!(
        imported["sessions"][0]["session"], "session-a",
        "{imported}"
    );
    assert_eq!(
        imported["sessions"][0]["items"][0]["file"], direct,
        "{imported}"
    );
    let imported = json_stdout(receiver.arc(&receiver.root).args(["catchup", "--json"]));
    assert_eq!(
        imported["recent_sessions"][0]["journal_items"], 1,
        "{imported}"
    );
    assert_eq!(
        imported["recent_sessions"][0]["conclusions"],
        serde_json::json!([direct]),
        "{imported}"
    );
    let memory = filed_artifact(&repo, "memory", "shared", "rule\n");
    let promoted = stdout(
        repo.arc(&repo.root)
            .env("ARC_SESSION", "memory-writer")
            .args(["journal", "promote", &memory, "--global"]),
    );
    let path = Path::new(promoted.trim());
    let global = path.parent().unwrap();
    let file = path.file_name().unwrap().to_str().unwrap();
    let report = json_stdout(
        repo.arc(&repo.root)
            .env("ARC_JOURNAL_DIR", global)
            .args(["journal", "list", "--filed", "--json"]),
    );
    assert_eq!(
        report["sessions"][0]["session"], "memory-writer",
        "{report}"
    );
    assert_eq!(report["sessions"][0]["items"][0]["file"], file, "{report}");
    let caught = json_stdout(
        repo.arc(&repo.root)
            .env("ARC_JOURNAL_DIR", global)
            .args(["catchup", "--json"]),
    );
    let writer = caught["recent_sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["session"] == "memory-writer")
        .unwrap();
    assert_eq!(writer["journal_items"], 1, "{caught}");
}

fn pair_filed_repositories(source: &Repo, receiver: &Repo) {
    let id = repository_id(receiver, &receiver.root);
    stdout(source.arc(&source.root).args(["replica", "init", "source"]));
    stdout(
        source
            .arc(&source.root)
            .args(["replica", "pair", "receiver", "--repository-id", &id]),
    );
    let bundle = source.home.join("pairing.json");
    stdout(source.arc(&source.root).args([
        "replica",
        "export",
        "--output",
        bundle.to_str().unwrap(),
    ]));
    stdout(
        receiver
            .arc(&receiver.root)
            .args(["replica", "import", bundle.to_str().unwrap()]),
    );
}

#[test]
fn promotion_recovers_torn_prepared_event() {
    use std::os::unix::fs::PermissionsExt;
    let repo = Repo::new();
    let (project, file) = journal_artifact(&repo, "torn-rule", "memory", "# Rule\n");
    let global = repo.home.join(".local/ai/arc/journals/global");
    let source_log = project.join("events.jsonl");
    let permissions = fs::metadata(&source_log).unwrap().permissions();
    fs::set_permissions(&source_log, fs::Permissions::from_mode(0o400)).unwrap();
    repo.arc(&repo.root)
        .args(["journal", "promote", &file, "--global"])
        .assert()
        .failure();
    fs::set_permissions(&source_log, permissions).unwrap();
    let log = global.join("events.jsonl");
    let event = fs::read_to_string(&log).unwrap();
    fs::write(&log, &event[..event.len() / 2]).unwrap();
    stdout(
        repo.arc(&repo.root)
            .args(["journal", "promote", &file, "--global"]),
    );
    assert_eq!(journal_event_log(&global).len(), 1);
    assert_eq!(
        journal_event_log(&project)
            .iter()
            .filter(|event| event["event"] == "consumed")
            .count(),
        1
    );
}

#[test]
fn promotion_body_failure_never_publishes_a_prefix() {
    use std::os::unix::fs::PermissionsExt;
    let repo = Repo::new();
    let body = format!("# Rule\n{}", "x".repeat(32768));
    let (project, file) = journal_artifact(&repo, "large-rule", "memory", &body);
    let global = repo.home.join(".local/ai/arc/journals/global");
    fs::create_dir_all(&global).unwrap();
    let log = global.join("events.jsonl");
    fs::write(&log, "").unwrap();
    fs::set_permissions(&log, fs::Permissions::from_mode(0o400)).unwrap();
    repo.arc(&repo.root)
        .args(["journal", "promote", &file, "--global"])
        .assert()
        .failure();
    fs::set_permissions(&log, fs::Permissions::from_mode(0o600)).unwrap();
    let intent: serde_json::Value = serde_json::from_slice(
        &fs::read(project.join(".promotions").join(format!("{file}.json"))).unwrap(),
    )
    .unwrap();
    let destination = global.join(intent["promoted"]["file"].as_str().unwrap());
    if destination.exists() {
        fs::remove_file(&destination).unwrap();
    }
    repo.arc_shell(
        &repo.root,
        &format!("ulimit -f 8; arc journal promote {file} --global"),
    )
    .assert()
    .failure();
    assert!(!destination.exists(), "partial destination published");
    stdout(
        repo.arc(&repo.root)
            .args(["journal", "promote", &file, "--global"]),
    );
    assert_eq!(fs::read_to_string(destination).unwrap(), body);
    assert_eq!(journal_event_log(&global).len(), 1);
}

/// Claim: a journal event log ending in a torn event refuses readers and
/// writers alike, naming it, and stays byte-identical. Rejects reading past the
/// tear, and appending after it, which would bury it.
#[test]
fn journal_reader_and_writer_refuse_unprepared_torn_tail() {
    let repo = Repo::new();
    let (project, _) = journal_artifact(&repo, "tail-rule", "memory", "# Rule\n");
    let path = project.join("events.jsonl");
    let mut bytes = fs::read(&path).unwrap();
    bytes.extend_from_slice(b"{\"event\":");
    fs::write(&path, &bytes).unwrap();
    repo.arc(&repo.root)
        .args(["journal", "events"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("torn trailing event"));
    repo.arc(&repo.root)
        .args(["journal", "log", "tail-rule", "text"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("torn trailing event"));
    assert_eq!(fs::read(path).unwrap(), bytes);
}

#[test]
fn promotion_failure_boundaries_converge_on_retry() {
    use std::os::unix::fs::PermissionsExt;
    for step in [
        "intent",
        "stage",
        "body",
        "global-event",
        "consumption",
        "cleanup",
    ] {
        let repo = Repo::new();
        let (project, file) = journal_artifact(&repo, "boundary-rule", "memory", "# Rule\n");
        let global = repo.home.join(".local/ai/arc/journals/global");
        fs::create_dir_all(global.join("exchange")).unwrap();
        fs::create_dir_all(project.join(".promotions")).unwrap();
        fs::write(global.join("events.jsonl"), "").unwrap();
        let seal = match step {
            "intent" | "cleanup" => project.join(".promotions"),
            "stage" => global.join("exchange"),
            "body" => global.clone(),
            "global-event" => global.join("events.jsonl"),
            "consumption" => project.join("events.jsonl"),
            _ => unreachable!(),
        };
        if matches!(step, "body" | "cleanup") {
            let log = global.join("events.jsonl");
            fs::set_permissions(&log, fs::Permissions::from_mode(0o400)).unwrap();
            repo.arc(&repo.root)
                .args(["journal", "promote", &file, "--global"])
                .assert()
                .failure();
            fs::set_permissions(&log, fs::Permissions::from_mode(0o600)).unwrap();
            if step == "body" {
                let prepared: serde_json::Value = serde_json::from_slice(
                    &fs::read(project.join(".promotions").join(format!("{file}.json"))).unwrap(),
                )
                .unwrap();
                fs::remove_file(global.join(prepared["promoted"]["file"].as_str().unwrap()))
                    .unwrap();
            }
        }
        let permissions = fs::metadata(&seal).unwrap().permissions();
        fs::set_permissions(
            &seal,
            fs::Permissions::from_mode(if seal.is_dir() { 0o500 } else { 0o400 }),
        )
        .unwrap();
        repo.arc(&repo.root)
            .args(["journal", "promote", &file, "--global"])
            .assert()
            .failure();
        fs::set_permissions(&seal, permissions).unwrap();
        let result = stdout(
            repo.arc(&repo.root)
                .args(["journal", "promote", &file, "--global"]),
        );
        assert_eq!(
            fs::read_to_string(result.trim()).unwrap(),
            "# Rule\n",
            "{step}"
        );
        assert_eq!(journal_event_log(&global).len(), 1, "{step}");
        assert_eq!(
            journal_event_log(&project)
                .iter()
                .filter(|event| event["event"] == "consumed")
                .count(),
            1,
            "{step}"
        );
        assert!(!global.join("exchange/pending.json").exists(), "{step}");
        assert!(
            !project
                .join(".promotions")
                .join(format!("{file}.json"))
                .exists(),
            "{step}"
        );
    }
}

#[test]
fn subsequent_writers_finish_promotion_in_either_journal() {
    use std::os::unix::fs::PermissionsExt;
    for global_write in [false, true] {
        let repo = Repo::new();
        let (project, file) = journal_artifact(&repo, "later-rule", "memory", "# Rule\n");
        let log = project.join("events.jsonl");
        let permissions = fs::metadata(&log).unwrap().permissions();
        fs::set_permissions(&log, fs::Permissions::from_mode(0o400)).unwrap();
        repo.arc(&repo.root)
            .args(["journal", "promote", &file, "--global"])
            .assert()
            .failure();
        fs::set_permissions(&log, permissions).unwrap();
        let mut command = repo.arc(&repo.root);
        command.args(["journal", "log", "later-rule", "after recovery"]);
        if global_write {
            command.arg("--global");
        }
        command.assert().success();
        let global = repo.home.join(".local/ai/arc/journals/global");
        assert_eq!(
            journal_event_log(&global)
                .iter()
                .filter(|event| event["event"] == "note")
                .count(),
            1
        );
        assert_eq!(
            journal_event_log(&project)
                .iter()
                .filter(|event| event["event"] == "consumed")
                .count(),
            1
        );
        assert!(!project
            .join(".promotions")
            .join(format!("{file}.json"))
            .exists());
    }
}

#[test]
fn shared_writer_completes_prepared_torn_append() {
    let repo = Repo::new();
    let (project, _) = journal_artifact(&repo, "append-rule", "memory", "# Rule\n");
    let path = project.join("events.jsonl");
    let basis = fs::read_to_string(&path).unwrap();
    let mut event = journal_event_log(&project)[0].clone();
    event["event"] = serde_json::json!("log");
    event["message"] = serde_json::json!("prepared append");
    let line = format!("{}\n", serde_json::to_string(&event).unwrap());
    let expected = format!("{basis}{line}");
    fs::write(
        project.join("exchange/pending.json"),
        serde_json::to_vec(&serde_json::json!({
            "bodies": [], "body_bases": [], "events": expected,
            "events_basis": basis, "receipt": null, "promotion": null
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(&path, format!("{basis}{}", &line[..line.len() / 2])).unwrap();
    stdout(
        repo.arc(&repo.root)
            .args(["journal", "log", "append-rule", "next append"]),
    );
    let events = journal_event_log(&project);
    assert_eq!(
        events
            .iter()
            .filter(|event| event["message"] == "prepared append")
            .count(),
        1
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| event["message"] == "next append")
            .count(),
        1
    );
    assert!(!project.join("exchange/pending.json").exists());
}

#[test]
fn promotion_recovers_torn_source_consumption() {
    use std::os::unix::fs::PermissionsExt;
    let repo = Repo::new();
    let (project, file) = journal_artifact(&repo, "source-tail", "memory", "# Rule\n");
    let log = project.join("events.jsonl");
    let permissions = fs::metadata(&log).unwrap().permissions();
    fs::set_permissions(&log, fs::Permissions::from_mode(0o400)).unwrap();
    repo.arc(&repo.root)
        .args(["journal", "promote", &file, "--global"])
        .assert()
        .failure();
    fs::set_permissions(&log, permissions).unwrap();
    let global = repo.home.join(".local/ai/arc/journals/global");
    let pending: serde_json::Value =
        serde_json::from_slice(&fs::read(global.join("exchange/pending.json")).unwrap()).unwrap();
    let prepared = pending["promotion"]["events"].as_str().unwrap();
    fs::write(&log, &prepared[..prepared.len() - 1]).unwrap();
    stdout(
        repo.arc(&repo.root)
            .args(["journal", "promote", &file, "--global"]),
    );
    assert_eq!(
        journal_event_log(&project)
            .iter()
            .filter(|event| event["event"] == "consumed")
            .count(),
        1
    );
    assert_eq!(journal_event_log(&global).len(), 1);
}

#[test]
fn shared_writer_recovers_append_split_inside_utf8() {
    let repo = Repo::new();
    let (project, _) = journal_artifact(&repo, "utf8-tail", "memory", "# Rule\n");
    let path = project.join("events.jsonl");
    let basis = fs::read_to_string(&path).unwrap();
    let mut event = journal_event_log(&project)[0].clone();
    event["event"] = serde_json::json!("log");
    event["message"] = serde_json::json!("prepared 🌍 append");
    let line = format!("{}\n", serde_json::to_string(&event).unwrap());
    let expected = format!("{basis}{line}");
    fs::write(
        project.join("exchange/pending.json"),
        serde_json::to_vec(&serde_json::json!({
            "bodies": [], "body_bases": [], "events": expected,
            "events_basis": basis, "receipt": null, "promotion": null
        }))
        .unwrap(),
    )
    .unwrap();
    let mut torn = basis.as_bytes().to_vec();
    torn.extend_from_slice(&line.as_bytes()[..line.find('🌍').unwrap() + 1]);
    fs::write(&path, &torn).unwrap();
    repo.arc(&repo.root)
        .args(["journal", "events"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("torn trailing event"));
    stdout(
        repo.arc(&repo.root)
            .args(["journal", "log", "utf8-tail", "next append"]),
    );
    assert_eq!(
        journal_event_log(&project)
            .iter()
            .filter(|event| event["message"] == "prepared 🌍 append")
            .count(),
        1
    );
}

#[test]
fn catchup_keeps_capped_backend_rows_beside_readable_recordings() {
    use std::os::unix::fs::PermissionsExt;
    let repo = Repo::new();
    let data = repo.home.join(".local/share/opencode");
    fs::create_dir_all(&data).unwrap();
    fs::write(data.join("opencode.db"), b"SQLite format 3\0").unwrap();
    let rows = repo.home.join("opencode-rows");
    let now = chrono::Utc::now();
    let mut contents = String::from("row\n");
    for index in 0..1_000 {
        let row = serde_json::json!({
            "id": format!("ses_capped_{index:04}"), "directory": repo.root,
            "time_created": 1, "time_updated": now.timestamp_millis() - index,
        });
        contents.push_str(&format!("row\t{row}\n"));
    }
    fs::write(&rows, contents).unwrap();
    let bin = repo.home.join("probe-bin");
    fs::create_dir_all(&bin).unwrap();
    let program = bin.join("sqlite3");
    fs::write(
        &program,
        "#!/bin/sh\nprintf 'query\n' >> \"$ARC_SCAN_PROBE\"\ncat \"$ARC_SCAN_ROWS\"\n",
    )
    .unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    let marker = repo.home.join("queries");
    let store = repo.home.join(".claude/projects/-fixture");
    fs::create_dir_all(&store).unwrap();
    let session = "11111111-2222-3333-4444-555555555555";
    let row = serde_json::json!({"type":"user", "sessionId":session, "cwd":repo.root,
        "timestamp": (now + chrono::Duration::seconds(1)).to_rfc3339(),
        "message":{"role":"user", "content":"start"}});
    fs::write(store.join(format!("{session}.jsonl")), format!("{row}\n")).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let report = json_stdout(
        repo.arc(&repo.root)
            .env("PATH", &path)
            .env("ARC_SCAN_PROBE", &marker)
            .env("ARC_SCAN_ROWS", &rows)
            .args(["catchup", "--sessions", "2", "--json"]),
    );
    assert_eq!(report["recent_sessions"][0]["session"], session, "{report}");
    assert_eq!(
        report["recent_sessions"][1]["session"], "ses_capped_0000",
        "{report}"
    );
    assert_eq!(fs::read_to_string(&marker).unwrap().lines().count(), 1);
    assert!(
        report["session_discovery_errors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|error| error.as_str().unwrap().contains("ranking may omit")),
        "{report}"
    );
    let text = stdout(
        repo.arc(&repo.root)
            .env("PATH", path)
            .env("ARC_SCAN_PROBE", &marker)
            .env("ARC_SCAN_ROWS", &rows)
            .args(["catchup", "--sessions", "2"]),
    );
    assert_eq!(
        text.lines()
            .filter(|line| line.contains("ranking may omit"))
            .count(),
        1,
        "{text}"
    );
}

#[test]
fn filed_excludes_pending_transition_intent_and_keeps_writer_unfiled() {
    let repo = Repo::new();
    let todo = filed_artifact(&repo, "todo", "pending", "work\n");
    let dir = journal_dir(&repo);
    let mut intent = journal_events(&dir)
        .into_iter()
        .find(|event| event["event"] == "note")
        .unwrap();
    let successor = "20261004T120000Z-pending-handoff.md";
    intent["event"] = serde_json::json!("transition");
    intent["file"] = serde_json::json!(successor);
    intent["supersedes"] = serde_json::json!(todo);
    intent["session"] = serde_json::json!("pending-writer");
    intent["ts"] = serde_json::json!(chrono::Utc::now().to_rfc3339());
    use std::io::Write;
    writeln!(
        fs::OpenOptions::new()
            .append(true)
            .open(dir.join("events.jsonl"))
            .unwrap(),
        "{intent}"
    )
    .unwrap();
    let truncated = format!("supersedes: {todo}\n\n# Handoff\nA truncated ");
    for body in [
        None,
        Some(""),
        Some("supersedes: other-todo.md\n# Handoff\n"),
        Some(truncated.as_str()),
    ] {
        if let Some(body) = body {
            fs::write(dir.join(successor), body).unwrap();
        }
        let report = json_stdout(repo.arc(&repo.root).args([
            "journal",
            "list",
            "--filed",
            "--session",
            "pending-writer",
            "--json",
        ]));
        assert!(
            report["sessions"].as_array().unwrap().is_empty(),
            "{report}"
        );
        let report =
            json_stdout(
                repo.arc(&repo.root)
                    .args(["catchup", "--sessions", "10", "--json"]),
            );
        let writer = report["recent_sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["session"] == "pending-writer")
            .unwrap();
        assert_eq!(writer["journal_items"], 0, "{report}");
        assert_eq!(writer["handoffs"], serde_json::json!([]), "{report}");
        assert_eq!(writer["unfiled"], true, "{report}");
        assert!(
            report["session_discovery_errors"]
                .as_array()
                .unwrap()
                .iter()
                .any(|error| error.as_str().unwrap().contains("transition pending")),
            "{report}"
        );
    }
    fs::remove_file(dir.join(successor)).unwrap();
    stdout(
        repo.arc(&repo.root)
            .args(["journal", "transition", &todo, "--to", "handoff"]),
    );
    let report = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "list",
        "--filed",
        "--session",
        "pending-writer",
        "--json",
    ]));
    assert_eq!(
        report["sessions"][0]["items"][0]["file"], successor,
        "{report}"
    );
    let report = json_stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--sessions", "10", "--json"]),
    );
    let writer = report["recent_sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["session"] == "pending-writer")
        .unwrap();
    assert_eq!(writer["journal_items"], 1, "{report}");
    assert_eq!(
        writer["handoffs"],
        serde_json::json!([successor]),
        "{report}"
    );
    assert_eq!(writer["unfiled"], false, "{report}");
}

fn promotion_cleanup_probe(boundary: &str, archive_source: bool) {
    use std::os::unix::fs::PermissionsExt;
    let repo = Repo::new();
    let (project, file) = journal_artifact(&repo, "cleanup-crash", "memory", "# Rule\n");
    let global = repo.home.join(".local/ai/arc/journals/global");
    let source_log = project.join("events.jsonl");
    fs::set_permissions(&source_log, fs::Permissions::from_mode(0o400)).unwrap();
    repo.arc(&repo.root)
        .args(["journal", "promote", &file, "--global"])
        .assert()
        .failure();
    fs::set_permissions(&source_log, fs::Permissions::from_mode(0o600)).unwrap();
    let pending_path = global.join("exchange/pending.json");
    let pending: serde_json::Value =
        serde_json::from_slice(&fs::read(&pending_path).unwrap()).unwrap();
    let intent = project.join(".promotions").join(format!("{file}.json"));
    let destination = pending["promotion"]["prepared"]["promoted"]["file"]
        .as_str()
        .unwrap();
    fs::write(
        &source_log,
        pending["promotion"]["events"].as_str().unwrap(),
    )
    .unwrap();
    match boundary {
        "global-unlink" | "global-sync" => fs::remove_file(&pending_path).unwrap(),
        "source-unlink" | "source-sync" => fs::remove_file(&intent).unwrap(),
        "complete" => {
            fs::remove_file(&intent).unwrap();
            fs::remove_file(&pending_path).unwrap();
        }
        "before-cleanup" => {}
        _ => unreachable!(),
    }
    // The global writer must settle discoverable recovery before normal disposal.
    stdout(repo.arc(&repo.root).args([
        "journal",
        "consume",
        destination,
        "--outcome",
        "done",
        "--global",
    ]));
    stdout(
        repo.arc(&repo.root)
            .args(["journal", "archive", destination, "--global"]),
    );
    if archive_source {
        stdout(repo.arc(&repo.root).args(["journal", "archive", &file]));
    }
    stdout(
        repo.arc(&repo.root)
            .args(["journal", "log", "cleanup-crash", "next write"]),
    );
    assert!(!intent.exists(), "{boundary}: stranded source intent");
    assert!(
        !pending_path.exists(),
        "{boundary}: stranded global transaction"
    );
    assert!(
        !global.join(destination).exists(),
        "{boundary}: hot duplicate"
    );
    assert_eq!(
        fs::read_to_string(
            PathBuf::from(format!("{}-archive", global.display())).join(destination)
        )
        .unwrap(),
        "# Rule\n"
    );
    assert_eq!(
        journal_events(&global)
            .iter()
            .filter(|event| event["event"] == "note")
            .count(),
        1
    );
    assert_eq!(
        journal_events(&project)
            .iter()
            .filter(|event| event["event"] == "consumed")
            .count(),
        1
    );
}

#[test]
fn promotion_cleanup_before_cleanup() {
    promotion_cleanup_probe("before-cleanup", false);
}
#[test]
fn promotion_cleanup_global_unlink() {
    promotion_cleanup_probe("global-unlink", false);
}
#[test]
fn promotion_cleanup_global_sync() {
    promotion_cleanup_probe("global-sync", false);
}
#[test]
fn promotion_cleanup_source_unlink() {
    promotion_cleanup_probe("source-unlink", false);
}
#[test]
fn promotion_cleanup_source_sync() {
    promotion_cleanup_probe("source-sync", false);
}
#[test]
fn promotion_cleanup_complete() {
    promotion_cleanup_probe("complete", false);
}
#[test]
fn promotion_cleanup_archived_source() {
    promotion_cleanup_probe("global-sync", true);
}

#[test]
fn transition_short_write_keeps_source_unfiled() {
    let repo = Repo::new();
    let source = filed_artifact(&repo, "todo", "short-successor", &"body\n".repeat(4096));
    stdout(
        repo.arc(&repo.root)
            .env("ARC_SESSION", "short-writer")
            .args(["journal", "log", "short-successor", "starting transition"]),
    );
    let mut shell = AssertCommand::new("sh");
    shell.args([
        "-c",
        "ulimit -f 16; exec \"$@\"",
        "crash-probe",
        arc_binary(),
    ]);
    repo.fixture_env(shell, &repo.root)
        .env("ARC_SESSION", "short-writer")
        .args(["journal", "transition", &source, "--to", "handoff"])
        .assert()
        .failure();
    let dir = journal_dir(&repo);
    let final_names: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .filter(|name| name.to_string_lossy().contains("-handoff"))
        .collect();
    assert!(
        final_names.is_empty(),
        "short write exposed {final_names:?}"
    );
    let filed = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "list",
        "--filed",
        "--session",
        "short-writer",
        "--json",
    ]));
    assert!(filed["sessions"].as_array().unwrap().is_empty(), "{filed}");
    let catchup = json_stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--sessions", "10", "--json"]),
    );
    let writer = catchup["recent_sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["session"] == "short-writer")
        .unwrap();
    assert_eq!(writer["unfiled"], true, "{catchup}");
    assert_eq!(writer["handoffs"], serde_json::json!([]), "{catchup}");
    let open = json_stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    assert!(open.to_string().contains(&source), "{open}");
    stdout(
        repo.arc(&repo.root)
            .env("ARC_SESSION", "short-writer")
            .args(["journal", "transition", &source, "--to", "handoff"]),
    );
    let successor = journal_events(&dir)
        .into_iter()
        .find(|event| event["event"] == "transition")
        .unwrap();
    let text = fs::read_to_string(dir.join(successor["file"].as_str().unwrap())).unwrap();
    assert!(text.contains(&"body\n".repeat(4096)));
}

#[test]
fn transition_retry_verifies_prepared_custom_body_and_preserves_prefix_evidence() {
    let repo = Repo::new();
    let source = filed_artifact(&repo, "todo", "prepared-retry", "source work\n");
    stdout(
        repo.arc(&repo.root)
            .env("ARC_SESSION", "prepared-writer")
            .args([
                "journal",
                "transition",
                &source,
                "--to",
                "handoff",
                "--title",
                "Saved title",
                "--body-file",
                "-",
            ])
            .write_stdin("The custom body survives retry.\n"),
    );
    let dir = journal_dir(&repo);
    let mut events = journal_events(&dir);
    let relation = events
        .iter()
        .find(|event| event["event"] == "transition")
        .unwrap()
        .clone();
    let successor = relation["file"].as_str().unwrap();
    let path = dir.join(successor);
    let complete = fs::read(&path).unwrap();
    events.retain(|event| !(event["event"] == "consumed" && event["file"] == source));
    let log = events
        .iter()
        .map(|event| format!("{event}\n"))
        .collect::<String>();
    fs::write(dir.join("events.jsonl"), &log).unwrap();
    fs::create_dir_all(dir.join(".transitions")).unwrap();
    let prepared = dir.join(".transitions").join(successor);
    fs::write(&prepared, &complete).unwrap();
    let prefix = format!("supersedes: {source}\n\n# Saved title\nThe custom ");
    fs::write(&path, &prefix).unwrap();
    repo.arc(&repo.root)
        .args(["begin", "pending-promotion", "--from-journal", successor])
        .assert()
        .failure()
        .stderr(predicates::str::contains("pending transition"));
    let backlog = json_stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    assert_eq!(backlog["schema"], "arc-journal-open/1");
    assert!(backlog["open"]
        .as_array()
        .unwrap()
        .iter()
        .all(|row| row["file"] != successor));
    assert_eq!(backlog["pending"][0]["file"], successor, "{backlog}");
    assert_eq!(backlog["pending"][0]["availability"], "pending-transition");
    repo.arc(&repo.root)
        .args(["journal", "open"])
        .assert()
        .success()
        .stdout(predicates::str::contains("pending transitions"));
    let inventory = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "list",
        "--inventory",
        "--file",
        successor,
        "--json",
    ]));
    assert_eq!(inventory["items"][0]["availability"], "pending-transition");
    let workspace =
        json_stdout(
            repo.arc(&repo.root)
                .args(["workspace", "backlog", "--items", "--json"]),
        );
    let project = workspace["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|project| project["journal_dir"] == dir.display().to_string())
        .unwrap();
    assert_eq!(project["open_items"], 1, "{workspace}");
    assert_eq!(project["pending_transitions"], 1, "{workspace}");
    assert_eq!(project["items"]["pending"][0]["file"], successor);
    assert_eq!(
        workspace["summary"]["pending_transitions"], 1,
        "{workspace}"
    );
    repo.arc(&repo.root)
        .args(["workspace", "backlog"])
        .assert()
        .success()
        .stdout(predicates::str::contains("1 pending transitions"));
    let catchup = json_stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--journal", "--json"]),
    );
    assert_eq!(catchup["schema"], "arc-journal-catchup/9");
    assert!(catchup["files"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["file"] == successor && row["availability"] == "pending-transition"));
    let report = json_stdout(repo.arc(&repo.root).args(["workspace", "report", "--json"]));
    assert!(
        report["sections"]["work"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["file"] == successor && row["status"] == "pending-transition"),
        "{report}"
    );
    let filed = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "list",
        "--filed",
        "--session",
        "prepared-writer",
        "--json",
    ]));
    assert!(filed["sessions"].as_array().unwrap().is_empty(), "{filed}");
    repo.arc(&repo.root)
        .args(["journal", "doctor"])
        .assert()
        .failure()
        .stdout(predicates::str::contains("complete publication evidence"));
    repo.arc(&repo.root)
        .args(["journal", "transition", &source, "--to", "handoff"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("complete prepared body"));
    assert_eq!(fs::read(&path).unwrap(), prefix.as_bytes());
    assert_eq!(fs::read(&prepared).unwrap(), complete);
    assert_eq!(fs::read_to_string(dir.join("events.jsonl")).unwrap(), log);
    let evidence = dir.join(".truncated-successor-evidence");
    fs::rename(&path, &evidence).unwrap();
    stdout(
        repo.arc(&repo.root)
            .args(["journal", "transition", &source, "--to", "handoff"]),
    );
    assert_eq!(fs::read(&path).unwrap(), complete);
    assert_eq!(fs::read(&evidence).unwrap(), prefix.as_bytes());
    assert!(!prepared.exists());
    assert_eq!(
        journal_events(&dir)
            .iter()
            .find(|event| event["event"] == "transition")
            .unwrap(),
        &relation
    );
    let filed = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "list",
        "--filed",
        "--session",
        "prepared-writer",
        "--json",
    ]));
    assert_eq!(
        filed["sessions"][0]["items"][0]["file"], successor,
        "{filed}"
    );
}

/// A successor whose publication evidence is incomplete is a pending
/// transition; no writer may treat it as a live source.
#[test]
fn pending_successor_is_refused_as_a_transition_source_and_claim_target() {
    let repo = Repo::new();
    let source = filed_artifact(&repo, "todo", "pending-source", "source work\n");
    stdout(
        repo.arc(&repo.root)
            .env("ARC_SESSION", "pending-writer")
            .args([
                "journal",
                "transition",
                &source,
                "--to",
                "handoff",
                "--body-file",
                "-",
            ])
            .write_stdin("The full successor body.\n"),
    );
    let dir = journal_dir(&repo);
    let mut events = journal_events(&dir);
    let relation = events
        .iter()
        .find(|event| event["event"] == "transition")
        .unwrap()
        .clone();
    let successor = relation["file"].as_str().unwrap().to_string();
    let path = dir.join(&successor);
    let complete = fs::read(&path).unwrap();
    events.retain(|event| !(event["event"] == "consumed" && event["file"] == source));
    let log = events
        .iter()
        .map(|event| format!("{event}\n"))
        .collect::<String>();
    fs::write(dir.join("events.jsonl"), &log).unwrap();
    fs::create_dir_all(dir.join(".transitions")).unwrap();
    fs::write(dir.join(".transitions").join(&successor), &complete).unwrap();
    let prefix = format!("supersedes: {source}\n\n# Pending\nThe full ");
    fs::write(&path, &prefix).unwrap();
    for target in ["plan", "later"] {
        repo.arc(&repo.root)
            .args(["journal", "transition", &successor, "--to", target])
            .assert()
            .failure()
            .stderr(predicates::str::contains("pending transition"));
    }
    repo.arc(&repo.root)
        .args([
            "journal",
            "transition",
            &successor,
            "--to",
            "plan",
            "--dry-run",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("pending transition"));
    repo.arc(&repo.root)
        .env("ARC_SESSION", "pending-claimer")
        .args(["claim", &successor])
        .assert()
        .failure()
        .stderr(predicates::str::contains("pending transition"));
    assert_eq!(fs::read(&path).unwrap(), prefix.as_bytes());
    assert_eq!(fs::read_to_string(dir.join("events.jsonl")).unwrap(), log);
}

#[test]
fn committed_promotion_cleanup_refuses_changed_bodies_and_relation_identity() {
    use std::os::unix::fs::PermissionsExt;
    for changed in ["source", "destination", "relation"] {
        let repo = Repo::new();
        let (project, file) = journal_artifact(&repo, "cleanup-identity", "memory", "# Rule\n");
        let global = repo.home.join(".local/ai/arc/journals/global");
        let log = project.join("events.jsonl");
        fs::set_permissions(&log, fs::Permissions::from_mode(0o400)).unwrap();
        repo.arc(&repo.root)
            .args(["journal", "promote", &file, "--global"])
            .assert()
            .failure();
        fs::set_permissions(&log, fs::Permissions::from_mode(0o600)).unwrap();
        let pending_path = global.join("exchange/pending.json");
        let pending: serde_json::Value =
            serde_json::from_slice(&fs::read(&pending_path).unwrap()).unwrap();
        fs::write(&log, pending["promotion"]["events"].as_str().unwrap()).unwrap();
        fs::remove_file(&pending_path).unwrap();
        let successor = pending["promotion"]["prepared"]["promoted"]["file"]
            .as_str()
            .unwrap();
        match changed {
            "source" => fs::write(project.join(&file), "changed source\n").unwrap(),
            "destination" => fs::write(global.join(successor), "changed destination\n").unwrap(),
            "relation" => {
                let mut records = journal_events(&project);
                records
                    .iter_mut()
                    .find(|event| event["event"] == "consumed")
                    .unwrap()["session"] = serde_json::json!("other-writer");
                fs::write(
                    &log,
                    records
                        .iter()
                        .map(|event| format!("{event}\n"))
                        .collect::<String>(),
                )
                .unwrap();
            }
            _ => unreachable!(),
        }
        let before = (
            fs::read(&log).unwrap(),
            fs::read(global.join("events.jsonl")).unwrap(),
            fs::read(project.join(&file)).unwrap(),
            fs::read(global.join(successor)).unwrap(),
        );
        repo.arc(&repo.root)
            .args(["journal", "log", "cleanup-identity", "next write"])
            .assert()
            .failure();
        assert_eq!(
            before,
            (
                fs::read(&log).unwrap(),
                fs::read(global.join("events.jsonl")).unwrap(),
                fs::read(project.join(&file)).unwrap(),
                fs::read(global.join(successor)).unwrap()
            ),
            "{changed}"
        );
        assert!(
            project
                .join(".promotions")
                .join(format!("{file}.json"))
                .exists(),
            "{changed}"
        );
        assert!(!pending_path.exists(), "{changed}");
    }
}

#[test]
fn separate_writers_replay_delayed_spool_events_in_append_order() {
    let repo = Repo::new();
    let spooled = stdout(repo.arc(&repo.root).args([
        "journal",
        "log",
        "writer-order",
        "delayed writer",
        "--spool",
    ]));
    let path = PathBuf::from(spooled.trim().strip_prefix("spooled: ").unwrap());
    let mut spool: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    spool["event"]["ts"] = "2026-01-01T00:00:00Z".into();
    fs::write(&path, serde_json::to_vec(&spool).unwrap()).unwrap();
    repo.arc(&repo.root)
        .env("ARC_SESSION", "writer-b")
        .args(["journal", "log", "writer-order", "fresh writer"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .env("ARC_SESSION", "writer-c")
        .args(["journal", "spool", "--promote"])
        .assert()
        .success();
    let dir = journal_dir(&repo);
    let append_order = journal_events(&dir);
    assert_eq!(append_order[0]["message"], "fresh writer");
    assert_eq!(append_order[1]["message"], "delayed writer");
    let replay = stdout(repo.arc(&repo.root).args(["journal", "events"]));
    let replay: Vec<serde_json::Value> = replay
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(replay, append_order);
}

/// A lane's activity is the latest the owner has recorded, whatever order the
/// records reached the log in.
#[test]
fn a_delayed_spool_replay_cannot_age_a_lane_that_was_recently_active() {
    let repo = Repo::new();
    let owner = |command: &mut assert_cmd::Command| {
        command
            .env("ARC_HARNESS", "codex")
            .env("ARC_SESSION", "lane-owner");
    };
    let spooled = {
        let mut command = repo.arc(&repo.root);
        owner(&mut command);
        stdout(command.args(["journal", "log", "lane-order", "delayed note", "--spool"]))
    };
    let path = PathBuf::from(spooled.trim().strip_prefix("spooled: ").unwrap());
    let mut spool: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let old = chrono::Utc::now() - chrono::Duration::minutes(45);
    spool["event"]["ts"] = old
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        .into();
    fs::write(&path, serde_json::to_vec(&spool).unwrap()).unwrap();
    for args in [
        &["journal", "lane", "open", "lane-order", "--ttl", "30m"][..],
        &["journal", "log", "lane-order", "fresh note"][..],
        &["journal", "spool", "--promote"][..],
    ] {
        let mut command = repo.arc(&repo.root);
        owner(&mut command);
        command.args(args).assert().success();
    }
    let lanes = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "lane", "list", "--json"]),
    );
    assert_eq!(lanes["lanes"][0]["state"], "live", "{lanes}");
    repo.arc(&repo.root)
        .env("ARC_HARNESS", "codex")
        .env("ARC_SESSION", "lane-foreign")
        .args([
            "journal",
            "lane",
            "close",
            "lane-order",
            "--outcome",
            "expired",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("conflict"));
}

#[test]
fn journal_doctor_and_question_state_follow_append_order() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "clock-order", "# Clock order\n");
    repo.arc(&repo.root)
        .args([
            "journal",
            "question",
            &file,
            "--placement",
            "opening",
            "--option",
            "yes",
            "--option",
            "no",
            "--body-file",
            "-",
        ])
        .write_stdin("Proceed?\n")
        .assert()
        .success();
    let question = question_id(&repo, &file);
    repo.arc(&repo.root)
        .args([
            "journal",
            "answer",
            &file,
            "--question",
            &question,
            "--option",
            "yes",
            "--body-file",
            "-",
        ])
        .write_stdin("Proceed.\n")
        .assert()
        .success();
    let dir = journal_dir(&repo);
    let mut records = journal_events(&dir);
    for record in &mut records {
        if record["event"] == "question" {
            record["ts"] = "2026-01-01T00:00:01Z".into();
        } else if record["event"] == "answer" {
            record["ts"] = "2026-01-01T00:00:00Z".into();
        }
    }
    fs::write(
        dir.join("events.jsonl"),
        records
            .into_iter()
            .map(|record| record.to_string() + "\n")
            .collect::<String>(),
    )
    .unwrap();
    let problems = doctor_findings(&repo, "problems");
    assert!(
        !problems
            .iter()
            .any(|finding| finding.starts_with("invalid-question-state")),
        "{problems:?}"
    );
    let questions = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "questions", "--json"]),
    );
    assert!(
        questions["questions"].as_array().unwrap().is_empty(),
        "{questions}"
    );
}

#[test]
fn journal_evidence_accepts_amendments_after_consumption_and_archive() {
    let repo = Repo::new();
    let file = evidence_artifact(&repo, "todo", "amended-evidence", "# Loader\n");
    stdout(
        repo.arc(&repo.root)
            .args(["journal", "evidence", &file, "--body-file", "-"])
            .write_stdin("Cold cache finding.\n"),
    );
    let dir = journal_dir(&repo);
    let event = journal_events(&dir)
        .into_iter()
        .find(|event| event["event"] == "evidence")
        .unwrap();
    let id = event["evidence_id"].as_str().unwrap();
    stdout(
        repo.arc(&repo.root)
            .args(["journal", "consume", &file, "--outcome", "done"]),
    );
    stdout(repo.arc(&repo.root).args(["journal", "archive", &file]));
    for (field, value) in [("actor", "finder"), ("model", "model-x#high")] {
        stdout(repo.arc(&repo.root).args([
            "journal", "correct", &file, "--target", id, "--field", field, "--value", value,
        ]));
    }
    repo.arc(&repo.root)
        .args([
            "journal", "correct", &file, "--target", id, "--field", "stance", "--value", "for",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("has no stance"));
    stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "retract",
                &file,
                "--target",
                id,
                "--body-file",
                "-",
            ])
            .write_stdin("The cache was warm.\n"),
    );
    let shown = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "show", &file, "--json"]),
    );
    assert_eq!(shown["schema"], "arc-journal-artifact/3");
    assert_eq!(shown["evidence"][0]["id"], id);
    assert_eq!(shown["evidence"][0]["actor"], "finder");
    assert_eq!(shown["evidence"][0]["model"], "model-x#high");
    assert_eq!(shown["evidence"][0]["retracted"], true);
    assert!(shown["evidence"][0]["body"]
        .as_str()
        .unwrap()
        .contains("Cold cache finding."));
    assert_eq!(shown["corrections"].as_array().unwrap().len(), 2);
    assert_eq!(shown["retractions"].as_array().unwrap().len(), 1);
    repo.arc(&repo.root)
        .args(["journal", "doctor"])
        .assert()
        .success();
}

#[test]
fn journal_evidence_show_lists_positions_and_unrecorded_blocks() {
    let repo = Repo::new();
    let file = evidence_artifact(&repo, "todo", "structured-entries", "# Loader\n");
    stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "position",
                &file,
                "--stance",
                "for",
                "--body-file",
                "-",
            ])
            .write_stdin("Reproduce first.\n"),
    );
    let path = journal_dir(&repo).join(&file);
    let mut body = fs::read_to_string(&path).unwrap();
    body.push_str("\n---\n\n### Evidence evd-manual\n\nHandwritten finding.\n\n```md\n### Evidence (example)\n```\n");
    fs::write(&path, body).unwrap();
    let shown = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "show", &file, "--json"]),
    );
    assert_eq!(shown["positions"].as_array().unwrap().len(), 1);
    assert_eq!(shown["positions"][0]["stance"], "for");
    assert_eq!(shown["positions"][0]["recorded_by"]["actor"], "tester");
    assert_eq!(shown["evidence"].as_array().unwrap().len(), 1);
    assert_eq!(shown["evidence"][0]["id"], "evd-manual");
    assert!(shown["evidence"][0]["recorded_by"].is_null());
    assert!(shown["corrections"].as_array().unwrap().is_empty());
}

#[test]
fn journal_evidence_doctor_reconciles_blocks_and_events_in_every_storage_tier() {
    for kind in ["todo", "discussion"] {
        for archived in [false, true] {
            for entry in ["evidence", "position"] {
                let repo = Repo::new();
                let file = evidence_artifact(&repo, kind, "entry-pairing", "# Loader\n");
                stdout(
                    repo.arc(&repo.root)
                        .args(["journal", entry, &file, "--body-file", "-"])
                        .write_stdin("A finding.\n"),
                );
                let dir = journal_dir(&repo);
                let recorded = journal_events(&dir)
                    .into_iter()
                    .find(|event| event["event"] == entry)
                    .unwrap();
                let id = recorded[format!("{entry}_id")].as_str().unwrap();
                if archived {
                    if kind == "discussion" {
                        stdout(repo.arc(&repo.root).args([
                            "journal",
                            "archive",
                            &file,
                            "--unresolved",
                            "--note",
                            "Waiting",
                        ]));
                    } else {
                        stdout(repo.arc(&repo.root).args([
                            "journal",
                            "consume",
                            &file,
                            "--outcome",
                            "done",
                        ]));
                        stdout(repo.arc(&repo.root).args(["journal", "archive", &file]));
                    }
                }
                let storage = if archived {
                    PathBuf::from(
                        stdout(repo.arc(&repo.root).args(["journal", "dir", "--archive"])).trim(),
                    )
                } else {
                    dir.clone()
                };
                let path = storage.join(&file);
                let before = fs::read_to_string(&path).unwrap();
                let heading = if entry == "evidence" {
                    "Evidence"
                } else {
                    "Position"
                };
                fs::write(&path, before.replace(id, "missing-id")).unwrap();
                let problems = doctor_findings(&repo, "problems");
                for code in [
                    format!("unrecorded-{entry}-block"),
                    format!("detached-{entry}-event"),
                ] {
                    assert!(
                        problems
                            .iter()
                            .any(|finding| finding.starts_with(&code) && finding.contains(&file)),
                        "{problems:?}"
                    );
                }
                fs::write(&path, before).unwrap();
                repo.arc(&repo.root)
                    .args(["journal", "doctor"])
                    .assert()
                    .success();
                let log = fs::read_to_string(dir.join("events.jsonl")).unwrap();
                fs::write(
                    dir.join("events.jsonl"),
                    log.lines()
                        .filter(|line| {
                            let event: serde_json::Value = serde_json::from_str(line).unwrap();
                            event["event"] != entry
                        })
                        .map(|line| format!("{line}\n"))
                        .collect::<String>(),
                )
                .unwrap();
                let problems = doctor_findings(&repo, "problems");
                assert!(
                    problems.iter().any(|finding| finding
                        .starts_with(&format!("unrecorded-{entry}-block"))
                        && finding.contains(id)),
                    "{heading}: {problems:?}"
                );
            }
        }
    }
}

#[test]
fn journal_evidence_archived_limit_is_documented_and_refused() {
    let repo = Repo::new();
    let file = evidence_artifact(&repo, "discussion", "cold-evidence", "# Loader\n");
    stdout(repo.arc(&repo.root).args([
        "journal",
        "archive",
        &file,
        "--unresolved",
        "--note",
        "Waiting",
    ]));
    repo.arc(&repo.root)
        .args(["journal", "evidence", &file, "--body-file", "-"])
        .assert()
        .failure();
    let help = stdout(repo.arc(&repo.root).args(["journal", "evidence", "--help"]));
    assert!(
        help.contains("cold storage") && help.contains("unarchive"),
        "{help}"
    );
    let guide = crate::common::instruction_topics(&repo, &["journal-lookup"]);
    assert!(
        guide.contains("Evidence cannot be appended in cold storage"),
        "missing evidence limit"
    );
}

#[test]
fn journal_evidence_show_preserves_body_sections_and_reports_detached_events() {
    let repo = Repo::new();
    let file = evidence_artifact(&repo, "todo", "evidence-sections", "# Loader\n");
    let finding = "First finding.\n\n---\n\n## Details\n\nSecond finding.\n";
    stdout(
        repo.arc(&repo.root)
            .args(["journal", "evidence", &file, "--body-file", "-"])
            .write_stdin(finding),
    );
    let event = journal_events(&journal_dir(&repo))
        .into_iter()
        .find(|event| event["event"] == "evidence")
        .unwrap();
    let id = event["evidence_id"].as_str().unwrap();
    stdout(repo.arc(&repo.root).args([
        "journal", "correct", &file, "--target", id, "--field", "actor", "--value", "finder",
    ]));
    let shown = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "show", &file, "--json"]),
    );
    assert_eq!(shown["evidence"][0]["body"], finding.trim());
    fs::write(journal_dir(&repo).join(&file), "# Loader\n").unwrap();
    let shown = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "show", &file, "--json"]),
    );
    assert_eq!(shown["evidence"][0]["id"], id);
    assert!(shown["evidence"][0]["body"].is_null());
    assert!(shown["evidence"][0]["heading"].is_null());
    assert_eq!(shown["evidence"][0]["actor"], "finder");
}

#[test]
fn journal_evidence_doctor_and_json_ignore_fenced_entry_examples() {
    let repo = Repo::new();
    let file = evidence_artifact(&repo, "todo", "quoted-entries", "# Loader\n");
    for fence in ["```md", "~~~md"] {
        let closing = &fence[..3];
        stdout(repo.arc(&repo.root).args(["journal", "evidence", &file, "--body-file", "-"])
            .write_stdin(format!("Example:\n\n{fence}\n### Evidence evd-example\n\n### Position pos-example\nPosition: for\n{closing}\n")));
    }
    repo.arc(&repo.root)
        .args(["journal", "doctor"])
        .assert()
        .success();
    let shown = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "show", &file, "--json"]),
    );
    assert_eq!(shown["evidence"].as_array().unwrap().len(), 2);
    assert!(shown["positions"].as_array().unwrap().is_empty());
}

#[test]
fn sentinel_reattribute_omits_legacy_unknown_coordinates_from_sibling_references() {
    let repo = Repo::new();
    let file = artifact_with_identity(
        &repo,
        "legacy-harness",
        "todo",
        "unknown",
        "unknown",
        "author",
        "model-x",
    );
    artifact_with_identity(
        &repo,
        "legacy-sibling",
        "todo",
        "unknown",
        "unknown",
        "other-author",
        "model-y",
    );
    let before = events_bytes(&repo);
    let text = stdout(repo.arc(&repo.root).args([
        "journal",
        "reattribute",
        &file,
        "--set-harness",
        "codex",
        "--set-session",
        "native-thread",
        "--dry-run",
    ]));
    assert!(
        !text.contains("other records naming the replaced identity"),
        "{text}"
    );
    assert_eq!(events_bytes(&repo), before);
    let help = stdout(
        repo.arc(&repo.root)
            .args(["journal", "reattribute", "--help"]),
    );
    assert!(
        help.contains("Legacy placeholder harnesses and sessions"),
        "{help}"
    );
    let guide = crate::common::instruction_topics(&repo, &["questions"]);
    assert!(guide.contains("Legacy placeholder harnesses and sessions"));
}

#[test]
fn sentinel_hostname_fallback_is_a_documented_host_fact() {
    let repo = Repo::new();
    let guide = crate::common::instruction_topics(&repo, &["rules-evidence"]);
    assert!(guide.contains("A hostname arc could not read is recorded as `unknown`"));
    let help = stdout(repo.arc(&repo.root).args(["verify", "--help"]));
    assert!(help.contains("hostname") && help.contains("unknown"));
}

#[test]
fn journal_entries_ignore_indented_headings_and_fences() {
    for indent in ["    ", "\t", "   \t"] {
        let repo = Repo::new();
        let file = discussion_named(&repo, "indented-entries", "# Examples\n");
        let body = format!("Position: for\n\nExample:\n\n{indent}### Evidence evd-example\n{indent}### Position pos-example\n{indent}Position: against\n{indent}### Correction example\n{indent}```md\n\nTail.\n");
        for kind in ["position", "evidence"] {
            stdout(
                repo.arc(&repo.root)
                    .args(["journal", kind, &file, "--body-file", "-"])
                    .write_stdin(body.as_str()),
            );
        }
        let shown = json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "show", &file, "--json"]),
        );
        for kind in ["positions", "evidence"] {
            assert_eq!(shown[kind].as_array().unwrap().len(), 1, "{shown}");
            assert_eq!(shown[kind][0]["body"], body.trim(), "{shown}");
        }
        let discussion =
            json_stdout(
                repo.arc(&repo.root)
                    .args(["journal", "discussion", &file, "--json"]),
            );
        assert_eq!(discussion["positions"], 1, "{discussion}");
        repo.arc(&repo.root)
            .args(["journal", "doctor"])
            .assert()
            .success();
    }
}

/// The tally and `show --json` read one stance for each position block, and
/// a body keeps the indentation it was written with.
#[test]
fn show_json_reads_the_stance_the_tally_reads_and_keeps_body_indentation() {
    let cases: [(&str, Option<&str>); 8] = [
        ("    Position: for\n", None),
        ("\tPosition: for\n", None),
        ("   Position: against\n", Some("against")),
        ("\n\n  Position: amend\nBody.\n", Some("amend")),
        ("```\nPosition: for\n```\n", None),
        ("It argues first.\nPosition: for\n", None),
        ("Position: for\n    Position: against\n", Some("for")),
        ("Position: maybe\n", Some("maybe")),
    ];
    for (body, expected) in cases {
        let repo = Repo::new();
        let file = discussion_named(&repo, "stance-reading", "# Debate\n");
        stdout(
            repo.arc(&repo.root)
                .args(["journal", "position", &file, "--body-file", "-"])
                .write_stdin(body),
        );
        let shown = json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "show", &file, "--json"]),
        );
        let summary =
            json_stdout(
                repo.arc(&repo.root)
                    .args(["journal", "discussion", &file, "--json"]),
            );
        let stances = &summary["stances"];
        let tallied = |name: &str| stances[name].as_u64().unwrap();
        let from_tally = match expected {
            Some("for") => tallied("for") == 1,
            Some("against") => tallied("against") == 1,
            Some("amend") => tallied("amend") == 1,
            Some(_) => tallied("other") == 1,
            None => tallied("unstated") == 1,
        };
        assert!(from_tally, "{body:?}: {summary}");
        assert_eq!(
            shown["positions"][0]["stance"],
            serde_json::json!(expected),
            "{body:?}: {shown}"
        );
    }
}

#[test]
fn evidence_body_keeps_its_initial_indentation() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "evidence-indent", "# Debate\n");
    let body = "\n    let code = 1;\n    more();\nProse after.\n";
    stdout(
        repo.arc(&repo.root)
            .args(["journal", "evidence", &file, "--body-file", "-"])
            .write_stdin(body),
    );
    let shown = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "show", &file, "--json"]),
    );
    assert_eq!(
        shown["evidence"][0]["body"], "    let code = 1;\n    more();\nProse after.",
        "{shown}"
    );
}

#[test]
fn position_stance_flag_ignores_an_indented_example_stance_line() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "stance-flag", "# Debate\n");
    stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "position",
                &file,
                "--stance",
                "for",
                "--body-file",
                "-",
            ])
            .write_stdin("    Position: against\n"),
    );
    let summary =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &file, "--json"]),
        );
    assert_eq!(summary["stances"]["for"], 1, "{summary}");
    assert_eq!(summary["stances"]["against"], 0, "{summary}");
}

/// An entry ID names one entry: a later heading repeating it is a quotation,
/// whichever body carries it.
#[test]
fn quoting_a_recorded_entry_id_creates_no_second_entry() {
    for writer in ["evidence", "position", "question"] {
        let repo = Repo::new();
        let file = discussion_named(&repo, "quoted-id", "# Debate\n");
        stdout(
            repo.arc(&repo.root)
                .args(["journal", "position", &file, "--body-file", "-"])
                .write_stdin("Position: for\nThe original.\n"),
        );
        let first = json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "show", &file, "--json"]),
        );
        let id = first["positions"][0]["id"].as_str().unwrap().to_string();
        let quotation = format!("Quoting it:\n\n```md\n### Position {id} (someone, 2026-01-01T00:00:00Z)\n\nPosition: against\nInside the example.\n```\n\nAfter.\n");
        let mut command = repo.arc(&repo.root);
        match writer {
            "question" => command.args([
                "journal",
                "question",
                &file,
                "--placement",
                "closing",
                "--option",
                "A",
                "--option",
                "B",
                "--body-file",
                "-",
            ]),
            kind => command.args(["journal", kind, &file, "--body-file", "-"]),
        };
        let body = if writer == "position" {
            format!("Position: amend\n{quotation}")
        } else {
            quotation
        };
        stdout(command.write_stdin(body));
        let shown = json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "show", &file, "--json"]),
        );
        let positions = shown["positions"].as_array().unwrap();
        let ids: Vec<_> = positions.iter().map(|row| row["id"].clone()).collect();
        assert_eq!(
            positions.len(),
            if writer == "position" { 2 } else { 1 },
            "{writer}: {ids:?}"
        );
        let summary =
            json_stdout(
                repo.arc(&repo.root)
                    .args(["journal", "discussion", &file, "--json"]),
            );
        assert_eq!(summary["stances"]["against"], 0, "{writer}: {summary}");
        assert_eq!(
            summary["positions"],
            if writer == "position" { 2 } else { 1 },
            "{writer}: {summary}"
        );
        repo.arc(&repo.root)
            .args(["journal", "doctor"])
            .assert()
            .success();
    }
}

#[test]
fn journal_entries_recover_recorded_markers_after_unclosed_fences() {
    for fence in ["```md", "~~~md"] {
        let repo = Repo::new();
        let file = discussion_named(&repo, "unclosed-entries", "# Recovery\n");
        let first = format!("Position: for\n\n{fence}\n### Position pos-example\nPosition: against\n### Evidence evd-example\nLiteral example.\n");
        for (kind, body) in [
            ("position", first.as_str()),
            ("evidence", first.as_str()),
            ("position", "Position: against\nSecond argument.\n"),
            ("evidence", "Second finding.\n"),
        ] {
            stdout(
                repo.arc(&repo.root)
                    .args(["journal", kind, &file, "--body-file", "-"])
                    .write_stdin(body),
            );
        }
        let shown = json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "show", &file, "--json"]),
        );
        for kind in ["positions", "evidence"] {
            assert_eq!(shown[kind].as_array().unwrap().len(), 2, "{shown}");
            assert_eq!(shown[kind][0]["body"], first.trim(), "{shown}");
            assert!(shown[kind][1]["heading"].is_string(), "{shown}");
            assert!(
                shown[kind][1]["body"].as_str().unwrap().contains("Second"),
                "{shown}"
            );
        }
        let discussion = stdout(repo.arc(&repo.root).args(["journal", "discussion", &file]));
        assert!(
            discussion.contains("positions: 2 — for 1, against 1"),
            "{discussion}"
        );
        assert!(!discussion.contains("detached:"), "{discussion}");
        repo.arc(&repo.root)
            .args(["journal", "doctor"])
            .assert()
            .success();
    }
}

#[test]
fn journal_entry_examples_cannot_be_amendment_targets() {
    for example in [
        "    ### Position pos-example\n",
        "```md\n### Position pos-example\n```\n",
    ] {
        let repo = Repo::new();
        let file = discussion_named(&repo, "quoted-target", "# Examples\n");
        stdout(
            repo.arc(&repo.root)
                .args(["journal", "position", &file, "--body-file", "-"])
                .write_stdin(format!("Position: for\n\n{example}")),
        );
        repo.arc(&repo.root)
            .args([
                "journal",
                "correct",
                &file,
                "--target",
                "pos-example",
                "--field",
                "stance",
                "--value",
                "against",
            ])
            .assert()
            .failure()
            .stderr(predicates::str::contains("no pos-example on"));
    }
}

#[test]
fn historical_show_producer_json_marks_missing_models() {
    let repo = Repo::new();
    for model in ["unknown", "fixture-recording#high", "m#high"] {
        let file = artifact_with_identity(
            &repo,
            "producer",
            "note",
            "codex",
            "fixture-recording",
            "writer",
            model,
        );
        let value = json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "show", &file, "--json"]),
        );
        let identity = &value["recorded_by"];
        assert_eq!(identity["model"], model);
        assert_eq!(
            identity.get("model_recorded"),
            (model != "m#high").then_some(&serde_json::Value::Bool(false))
        );
    }
}

#[test]
fn historical_entry_producer_json_marks_missing_models() {
    for detached in [false, true] {
        let repo = Repo::new();
        let file = evidence_artifact(&repo, "discussion", "entry-producers", "# Entries\n");
        stdout(
            repo.arc(&repo.root)
                .args([
                    "journal",
                    "position",
                    &file,
                    "--stance",
                    "for",
                    "--body-file",
                    "-",
                ])
                .write_stdin("Position finding.\n"),
        );
        stdout(
            repo.arc(&repo.root)
                .args(["journal", "evidence", &file, "--body-file", "-"])
                .write_stdin("Evidence finding.\n"),
        );
        let dir = journal_dir(&repo);
        if detached {
            fs::write(dir.join(&file), "# Entries\n").unwrap();
        }
        for model in [
            None,
            Some("unknown"),
            Some(""),
            Some("m#none"),
            Some("fixture-recording#high"),
            Some("m#high"),
        ] {
            let mut events = journal_events(&dir);
            for event in &mut events {
                if ["position", "evidence"]
                    .iter()
                    .any(|kind| event["event"] == *kind)
                {
                    event["harness"] = "codex".into();
                    event["session"] = "fixture-recording".into();
                    match model {
                        Some(model) => {
                            event["model"] = model.into();
                        }
                        None => {
                            event.as_object_mut().unwrap().remove("model");
                        }
                    }
                }
            }
            fs::write(
                dir.join("events.jsonl"),
                events
                    .iter()
                    .map(|event| event.to_string() + "\n")
                    .collect::<String>(),
            )
            .unwrap();
            let shown = json_stdout(
                repo.arc(&repo.root)
                    .args(["journal", "show", &file, "--json"]),
            );
            for kind in ["positions", "evidence"] {
                let rows = shown[kind].as_array().unwrap();
                assert_eq!(rows.len(), 1, "{kind}: {shown}");
                let identity = &rows[0]["recorded_by"];
                assert_eq!(identity["model"].as_str(), model, "{kind}: {identity}");
                assert_eq!(
                    identity.get("model_recorded"),
                    (model != Some("m#high")).then_some(&serde_json::Value::Bool(false)),
                    "{kind}: {identity}"
                );
                assert_eq!(rows[0]["body"].is_null(), detached);
            }
        }
    }
}

#[test]
fn ownership_round_trip_preserves_identity_whitespace() {
    let repo = Repo::new();
    let file = evidence_artifact(&repo, "todo", "ownership-spaces", "# Work\n");
    for args in [
        vec!["claim", &file],
        vec!["claim", &file],
        vec!["claim", "--release", &file],
        vec!["journal", "lane", "open", "spaces"],
        vec!["journal", "lane", "renew", "spaces"],
        vec!["journal", "lane", "close", "spaces", "--outcome", "done"],
    ] {
        repo.arc(&repo.root)
            .env("ARC_SESSION", " holder ")
            .env("ARC_HARNESS", " test ")
            .args(args)
            .assert()
            .success();
    }
}

#[test]
fn evidence_refuses_structural_position_headings() {
    let repo = Repo::new();
    let file = evidence_artifact(&repo, "discussion", "evidence-vote", "# Work\n");
    for heading in ["### Position", "   ### Position pos-example"] {
        repo.arc(&repo.root)
            .args(["journal", "evidence", &file, "--body-file", "-"])
            .write_stdin(format!("{heading}\nPosition: against\n"))
            .assert()
            .failure();
    }
}

#[test]
fn append_preflight_refuses_missing_targets_with_stdin_open() {
    let mut waited = Vec::new();
    for args in [
        vec![
            "journal",
            "question",
            "20200101T000000Z-missing-discussion.md",
            "--placement",
            "opening",
            "--option",
            "a",
            "--option",
            "b",
            "--body-file",
            "-",
        ],
        vec![
            "journal",
            "answer",
            "20200101T000000Z-missing-discussion.md",
            "--question",
            "q-a",
            "--option",
            "a",
            "--body-file",
            "-",
        ],
        vec![
            "journal",
            "suggest",
            "20200101T000000Z-missing-discussion.md",
            "--question",
            "q-a",
            "--option",
            "a",
            "--body-file",
            "-",
        ],
        vec![
            "journal",
            "retract",
            "20200101T000000Z-missing-todo.md",
            "--target",
            "pos-a",
            "--body-file",
            "-",
        ],
        vec![
            "journal",
            "checkpoint",
            "20200101T000000Z-missing-todo.md",
            "--body-file",
            "-",
        ],
        vec![
            "journal",
            "evidence",
            "20200101T000000Z-missing-todo.md",
            "--body-file",
            "-",
        ],
        vec![
            "journal",
            "position",
            "20200101T000000Z-missing-todo.md",
            "--body-file",
            "-",
        ],
        vec![
            "journal",
            "position",
            "20200101T000000Z-missing-discussion.md",
            "--archived",
            "--body-file",
            "-",
        ],
    ] {
        let repo = Repo::new();
        let mut child = spawn_arc_with_open_stdin(&repo, &repo.root, &args);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break Some(status);
            }
            if std::time::Instant::now() >= deadline {
                break None;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        if status.is_none() {
            child.kill().unwrap();
        }
        let output = child.wait_with_output().unwrap();
        if status.is_none() {
            waited.push(args);
            continue;
        }
        assert!(!status.unwrap().success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("missing"));
    }
    assert!(waited.is_empty(), "waited for stdin: {waited:?}");
}

#[test]
fn question_text_recovers_at_recorded_marker_after_open_fence() {
    let repo = Repo::new();
    let file = evidence_artifact(
        &repo,
        "discussion",
        "question-fence",
        "# Work\n\n```md\nExample.\n",
    );
    stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "question",
                &file,
                "--placement",
                "opening",
                "--option",
                "a",
                "--option",
                "b",
                "--body-file",
                "-",
            ])
            .write_stdin("Which choice?\n"),
    );
    let output = stdout(
        repo.arc(&repo.root)
            .args(["journal", "questions", "--json"]),
    );
    assert!(output.contains("Which choice?"), "{output}");
}

#[test]
fn claim_renewal_replaces_ttl_and_controls_expiry() {
    for (initial, renewed, age, expired) in [("1h", "1m", 120, true), ("1m", "1h", 120, false)] {
        let repo = Repo::new();
        let file = evidence_artifact(&repo, "todo", "renewed-lease", "# Work\n");
        repo.arc(&repo.root)
            .args(["claim", &file, "--ttl", initial])
            .assert()
            .success();
        repo.arc(&repo.root)
            .args(["claim", &file, "--ttl", renewed])
            .assert()
            .success();
        repo.arc(&repo.root)
            .args(["claim", &file])
            .assert()
            .success();
        age_journal_events(&journal_dir(&repo), age);
        let availability = json_stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
        let row = &availability["open"][0];
        assert_eq!(
            row["availability"],
            if expired { "reclaimable" } else { "occupied" },
            "{availability}"
        );
        assert_eq!(
            row["claims"][0]["ttl_seconds"],
            if renewed == "1m" { 60 } else { 3600 },
            "{availability}"
        );
    }
}

#[test]
fn lane_renewal_preflights_status_stdin() {
    for foreign in [false, true] {
        let repo = Repo::new();
        if foreign {
            repo.arc(&repo.root)
                .env("ARC_SESSION", "other")
                .args(["journal", "lane", "open", "renew-preflight"])
                .assert()
                .success();
        }
        let before = fs::read(journal_dir(&repo).join("events.jsonl")).unwrap_or_default();
        let mut child = spawn_arc_with_open_stdin(
            &repo,
            &repo.root,
            &[
                "journal",
                "lane",
                "renew",
                "renew-preflight",
                "--status-file",
                "-",
            ],
        );
        let deadline = Instant::now() + HANG_BOUND;
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break Some(status);
            }
            if Instant::now() >= deadline {
                break None;
            }
            thread::sleep(Duration::from_millis(20));
        };
        if status.is_none() {
            child.kill().unwrap();
        }
        let output = child.wait_with_output().unwrap();
        assert!(
            status.is_some(),
            "lane renewal waited on stdin: foreign={foreign}"
        );
        assert!(!status.unwrap().success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains(if foreign {
                "owned by"
            } else {
                "does not exist"
            }),
            "{stderr}"
        );
        assert_eq!(
            fs::read(journal_dir(&repo).join("events.jsonl")).unwrap_or_default(),
            before
        );
    }
}

#[test]
fn lane_renewal_rechecks_state_under_transition_lock() {
    use std::io::Write;
    let repo = Repo::new();
    repo.arc(&repo.root)
        .args(["journal", "lane", "open", "renew-race"])
        .assert()
        .success();
    let dir = journal_dir(&repo);
    fs::create_dir_all(dir.join(".locks")).unwrap();
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(".locks/transition.lock"))
        .unwrap();
    lock.lock().unwrap();
    let mut child = spawn_arc_with_open_stdin(
        &repo,
        &repo.root,
        &[
            "journal",
            "lane",
            "renew",
            "renew-race",
            "--status-file",
            "-",
        ],
    );
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"Working.\n")
        .unwrap();
    assert_waiting_on_transition_lock(&mut [&mut child]);
    let mut closed = journal_events(&dir)
        .into_iter()
        .find(|event| event["event"] == "lane-opened")
        .unwrap();
    closed["event"] = "lane-closed".into();
    closed["outcome"] = "done".into();
    let mut events = fs::read_to_string(dir.join("events.jsonl")).unwrap();
    events.push_str(&format!("{closed}\n"));
    fs::write(dir.join("events.jsonl"), &events).unwrap();
    lock.unlock().unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("does not exist"));
    assert_eq!(
        fs::read_to_string(dir.join("events.jsonl")).unwrap(),
        events
    );
}

#[test]
fn lane_state_writers_share_transition_lock() {
    for verb in ["open", "close"] {
        let repo = Repo::new();
        repo.arc(&repo.root)
            .args(["journal", "lane", "open", "serialized"])
            .assert()
            .success();
        let dir = journal_dir(&repo);
        fs::create_dir_all(dir.join(".locks")).unwrap();
        let lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join(".locks/transition.lock"))
            .unwrap();
        lock.lock().unwrap();
        let mut child = spawn_arc_keeping_stderr(
            &repo,
            &repo.root,
            &["journal", "lane", verb, "serialized"],
            "session-a",
        );
        assert_waiting_on_transition_lock(&mut [&mut child]);
        lock.unlock().unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

/// Claim: `arc journal show <topic>` shows the topic's newest live artifact
/// and names it on stderr. Rejects refusing a topic, which cost a second
/// lookup, and showing an older artifact under the same topic.
#[test]
fn journal_show_resolves_a_topic_to_its_newest_artifact() {
    let repo = Repo::new();
    for body in ["# Older\n\nfirst\n", "# Newer\n\nsecond\n"] {
        repo.arc(&repo.root)
            .args(["journal", "todo", "show-topic", "--body-file", "-"])
            .write_stdin(body)
            .assert()
            .success();
        std::thread::sleep(std::time::Duration::from_millis(1100));
    }
    let output = repo
        .arc(&repo.root)
        .args(["journal", "show", "show-topic"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let shown = String::from_utf8_lossy(&output.stdout);
    assert!(
        shown.contains("second") && !shown.contains("first"),
        "{shown}"
    );
    let note = String::from_utf8_lossy(&output.stderr);
    assert!(note.contains("the newest of 2 live artifact(s)"), "{note}");
    repo.arc(&repo.root)
        .args(["journal", "show", "no-such-topic"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("no live artifact under topic"));
}

/// A title correction is what every view prints for the artifact afterwards:
/// memories, catchup's memory list, list and latest all show the corrected
/// title, as the queue views already do. A view reading the file's first
/// heading would keep printing the title the correction replaced.
#[test]
fn every_view_prints_a_corrected_title() {
    let repo = Repo::new();
    let memory = filed_artifact(&repo, "memory", "kept-fact", "# Filed title\n\nThe fact.\n");
    repo.arc(&repo.root)
        .args([
            "journal",
            "correct",
            &memory,
            "--target",
            "artifact",
            "--field",
            "title",
            "--value",
            "Corrected title",
        ])
        .assert()
        .success();
    let wanted = serde_json::json!("# Corrected title");
    let memories = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "list", "--kind", "memory", "--active", "--json"]),
    );
    assert_eq!(memories["artifacts"][0]["heading"], wanted, "{memories:#}");
    let catchup = json_stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--journal", "--json"]),
    );
    assert_eq!(catchup["memories"][0]["heading"], wanted, "{catchup:#}");
    let list = json_stdout(repo.arc(&repo.root).args(["journal", "list", "--json"]));
    let listed = list["artifacts"]
        .as_array()
        .or_else(|| list["files"].as_array())
        .or_else(|| list.as_array())
        .unwrap_or_else(|| panic!("{list:#}"))
        .iter()
        .find(|row| row["file"] == memory.as_str())
        .cloned()
        .unwrap_or_else(|| panic!("{list:#}"));
    assert_eq!(listed["heading"], wanted, "{list:#}");
    let latest = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "show",
        "--latest",
        "kept-fact",
        "--json",
    ]));
    assert_eq!(latest["heading"], wanted, "{latest:#}");
    let text = stdout(
        repo.arc(&repo.root)
            .args(["journal", "list", "--kind", "memory", "--active"]),
    );
    assert!(text.contains("Corrected title"), "{text}");
}

/// The ID of the newest evidence entry on `file`, as `show --json` lists it.
fn evidence_id(repo: &Repo, cwd: &Path, file: &str) -> String {
    let artifact = json_stdout(repo.arc(cwd).args(["journal", "show", file, "--json"]));
    artifact["evidence"]
        .as_array()
        .and_then(|entries| entries.last())
        .and_then(|entry| entry["id"].as_str())
        .unwrap_or_else(|| panic!("no evidence on {file}: {artifact}"))
        .to_string()
}

fn add_evidence(repo: &Repo, file: &str, body: &str) -> String {
    repo.arc(&repo.root)
        .args(["journal", "evidence", file, "--body-file", "-"])
        .write_stdin(body.to_string())
        .assert()
        .success();
    evidence_id(repo, &repo.root, file)
}

/// Claim: an entry ID copied from `show --json` prints exactly that entry.
/// Rejects reading the ID as a topic, and printing the whole artifact.
#[test]
fn show_reads_one_entry_by_its_id() {
    let repo = Repo::new();
    let todo = filed_artifact(&repo, "todo", "cited-todo", "# Cited\n\nthe todo body\n");
    let first = add_evidence(&repo, &todo, "first finding\n");
    let second = add_evidence(&repo, &todo, "second finding\n");

    let output = repo
        .arc(&repo.root)
        .args(["journal", "show", &first])
        .assert()
        .success();
    let out = String::from_utf8_lossy(&output.get_output().stdout).to_string();
    let err = String::from_utf8_lossy(&output.get_output().stderr).to_string();
    assert!(out.starts_with(&format!("### Evidence {first} ")), "{out}");
    assert!(out.contains("first finding"), "{out}");
    assert!(!out.contains("second finding"), "{out}");
    assert!(!out.contains("the todo body"), "{out}");
    assert!(err.contains(&todo), "{err}");

    let addressed =
        stdout(
            repo.arc(&repo.root)
                .args(["journal", "show", &format!("{todo}#{second}")]),
        );
    assert!(addressed.contains("second finding"), "{addressed}");
    assert!(!addressed.contains("first finding"), "{addressed}");

    let entry = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "show", &first, "--json"]),
    );
    assert_eq!(entry["schema"], "arc-journal-entry/1");
    assert_eq!(entry["file"], todo);
    assert_eq!(entry["kind"], "evidence");
    assert_eq!(entry["storage"], "hot");
    // The ID is the whole address; the checked `file#id` form is not echoed.
    assert_eq!(entry["address"], first);
    assert_eq!(entry["entry"]["id"], first);
    assert_eq!(entry["text"], out.trim_end());
}

/// Claim: an entry of an archived artifact resolves and says where it lives.
/// Rejects resolving only the hot journal.
#[test]
fn show_reads_an_entry_from_the_cold_archive() {
    let repo = Repo::new();
    let note = filed_artifact(&repo, "note", "archived-note", "# Archived\n");
    let id = add_evidence(&repo, &note, "kept finding\n");
    repo.arc(&repo.root)
        .args(["journal", "archive", &note])
        .assert()
        .success();

    let output = repo
        .arc(&repo.root)
        .args(["journal", "show", &id])
        .assert()
        .success();
    let out = String::from_utf8_lossy(&output.get_output().stdout).to_string();
    let err = String::from_utf8_lossy(&output.get_output().stderr).to_string();
    assert!(out.contains("kept finding"), "{out}");
    assert!(err.contains("cold archive"), "{err}");
    let entry = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "show", &id, "--json"]),
    );
    assert_eq!(entry["storage"], "cold");
}

/// Claim: naming an entry under the wrong artifact is refused with the
/// artifact that records it. Rejects printing an entry another artifact holds
/// under the name given.
#[test]
fn show_refuses_an_entry_named_under_another_artifact() {
    let repo = Repo::new();
    let holder = filed_artifact(&repo, "todo", "holder", "# Holder\n");
    let other = filed_artifact(&repo, "todo", "other", "# Other\n");
    let id = add_evidence(&repo, &holder, "held here\n");

    repo.arc(&repo.root)
        .args(["journal", "show", &format!("{other}#{id}")])
        .assert()
        .failure()
        .stdout(predicates::str::is_empty())
        .stderr(predicates::str::contains(format!(
            "{id} is recorded on {holder}, not {other}; read it as {id}"
        )));
}

/// Claim: another project's entries and artifacts resolve from this checkout
/// by journal directory or registered project label, and a bare ID held only
/// there is refused naming the qualified form. Rejects resolving only this
/// project's journal, and a silent read of a foreign journal.
#[test]
fn show_resolves_qualified_addresses_from_another_project() {
    let owner = Repo::new();
    let todo = filed_artifact(&owner, "todo", "shared-todo", "# Shared\n\nowner body\n");
    let id = add_evidence(&owner, &todo, "owner finding\n");
    let owner_journal = journal_dir(&owner);
    let label = owner
        .root
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    let reader = sibling_project(&owner, "reader");

    for address in [
        format!("{}::{id}", owner_journal.display()),
        format!("{label}::{id}"),
        format!("{label}::{todo}#{id}"),
    ] {
        let out = stdout(owner.arc(&reader).args(["journal", "show", &address]));
        assert!(out.contains("owner finding"), "{address}: {out}");
        assert!(!out.contains("owner body"), "{address}: {out}");
    }
    let entry = json_stdout(owner.arc(&reader).args([
        "journal",
        "show",
        &format!("{label}::{todo}#{id}"),
        "--json",
    ]));
    assert_eq!(entry["address"], format!("{label}::{id}"));
    let body = stdout(
        owner
            .arc(&reader)
            .args(["journal", "show", &format!("{label}::{todo}")]),
    );
    assert!(body.contains("owner body"), "{body}");

    owner
        .arc(&reader)
        .args(["journal", "show", &id])
        .assert()
        .failure()
        .stderr(predicates::str::contains(format!("{label}::{id}")));
    owner
        .arc(&reader)
        .args(["journal", "show", &format!("no-such-project::{id}")])
        .assert()
        .failure()
        .stderr(predicates::str::contains("no registered project matched"));
}

/// Claim: every discovery row prints the filename the journal holds, so the
/// row's text reads that exact artifact. Rejects rows a reader must rebuild
/// from timestamp, topic and kind, which miss same-second suffixes.
#[test]
fn discovery_rows_print_the_held_filename() {
    let repo = Repo::new();
    let hot = journal_dir(&repo);
    fs::create_dir_all(&hot).unwrap();
    let bare = "20260101T000000Z-twins-todo.md";
    let suffixed = "20260101T000000Z-twins-todo-2.md";
    record_artifact(&hot, bare, "# Bare twin\n", "note", None);
    record_artifact(&hot, suffixed, "# Suffixed twin\n", "note", None);
    let memory = filed_artifact(&repo, "memory", "kept-fact", "# A kept fact\n");

    let open = stdout(repo.arc(&repo.root).args(["journal", "open"]));
    let list = stdout(repo.arc(&repo.root).args(["journal", "list"]));
    let catchup = stdout(repo.arc(&repo.root).args(["catchup", "--journal"]));
    for (view, rows) in [("open", &open), ("list", &list), ("catchup", &catchup)] {
        for file in [bare, suffixed] {
            assert!(
                rows.lines().any(|row| row.trim_start().starts_with(file)),
                "{view} lacks a row opening with {file}:\n{rows}"
            );
        }
    }
    assert!(
        catchup
            .lines()
            .any(|row| row.trim_start().starts_with(&memory)),
        "{catchup}"
    );
    for (file, heading) in [(bare, "# Bare twin"), (suffixed, "# Suffixed twin")] {
        let body = stdout(repo.arc(&repo.root).args(["journal", "show", file]));
        assert_eq!(body.trim_end(), heading);
    }
}

/// Claim: `consume --decision <project>::<file>` resolves the decision in the
/// project the label names, and an unknown label refuses. Guards the
/// project-prefix resolution `journal show` shares with it.
#[test]
fn consume_decision_resolves_a_project_prefix() {
    let owner = Repo::new();
    let decision = filed_artifact(&owner, "decision", "shared-call", "# Shared call\n");
    let label = owner
        .root
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();
    let reader = sibling_project(&owner, "reader");
    let filed = |topic: &str| {
        let out = stdout(
            owner
                .arc(&reader)
                .args([
                    "journal",
                    "note",
                    topic,
                    "--kind",
                    "discussion",
                    "--body-file",
                    "-",
                ])
                .write_stdin("# Which way?\n"),
        );
        Path::new(out.trim())
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_string()
    };
    let unknown = filed("unknown-way");
    owner
        .arc(&reader)
        .args([
            "journal",
            "consume",
            &unknown,
            "--outcome",
            "done",
            "--decision",
            &format!("no-such-project::{decision}"),
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("no registered project matched"));

    let discussion = filed("which-way");
    owner
        .arc(&reader)
        .args([
            "journal",
            "consume",
            &discussion,
            "--outcome",
            "done",
            "--decision",
            &format!("{label}::{decision}"),
        ])
        .assert()
        .success();
}

#[test]
fn global_doctor_skips_replica_identity_files_and_flags_malformed_names() {
    let repo = Repo::new();
    let global = repo.home.join(".local/ai/arc/journals/global");
    stdout(
        repo.arc(&repo.home)
            .args([
                "journal",
                "memory",
                "--global",
                "operator-practice",
                "--title",
                "Operator practice",
                "--body-file",
                "-",
            ])
            .write_stdin("Keep global journals clean.\n"),
    );
    assert!(
        global.join("replica.json").is_file(),
        "global write should allocate replica.json"
    );

    let report = json_stdout(
        repo.arc(&repo.home)
            .args(["journal", "doctor", "--global", "--json"]),
    );
    assert_eq!(report["problems"].as_array().unwrap().len(), 0, "{report}");

    // The staging file written during replica identity creation is also skipped.
    fs::write(global.join(".replica.json.pending"), "{}").unwrap();
    let report = json_stdout(
        repo.arc(&repo.home)
            .args(["journal", "doctor", "--global", "--json"]),
    );
    assert_eq!(report["problems"].as_array().unwrap().len(), 0, "{report}");

    // A genuinely malformed filename in the global journal is still flagged.
    fs::write(global.join("stray-notes.md"), "# Stray\n").unwrap();
    repo.arc(&repo.home)
        .args(["journal", "doctor", "--global"])
        .assert()
        .code(1)
        .stdout(predicates::str::contains(
            "malformed-artifact-name: stray-notes.md",
        ));

    // A project journal does not use replica.json, so dropping one there still reports.
    let project_hot = journal_dir(&repo);
    fs::create_dir_all(&project_hot).unwrap();
    fs::write(project_hot.join("replica.json"), "{}").unwrap();
    repo.arc(&repo.root)
        .args(["journal", "doctor"])
        .assert()
        .code(1)
        .stdout(predicates::str::contains(
            "malformed-artifact-name: replica.json",
        ));
}

#[test]
fn redact_allows_hyphen_leading_replace_and_with_values() {
    let repo = Repo::new();
    let path = stdout(
        repo.arc(&repo.root)
            .args(["journal", "note", "list-secret", "--body-file", "-"])
            .write_stdin("# Notes\n\n- secret token value\n- keep this item\n"),
    );
    let file = Path::new(path.trim())
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    repo.arc(&repo.root)
        .args([
            "journal",
            "redact",
            &file,
            "--replace",
            "- secret token value",
            "--with",
            "- [redacted item]",
            "--reason",
            "remove secret list item",
        ])
        .assert()
        .success();

    let body = fs::read_to_string(path.trim()).unwrap();
    assert!(body.contains("- [redacted item]"), "{body}");
    assert!(!body.contains("secret token value"), "{body}");
    assert!(body.contains("- keep this item"), "{body}");
}

#[test]
fn title_flag_refuses_body_opening_with_h1_and_allows_h2() {
    let repo = Repo::new();
    let dir = journal_dir(&repo);

    for kind in ["note", "todo", "handoff"] {
        repo.arc(&repo.root)
            .args([
                "journal",
                kind,
                "dup-h1",
                "--title",
                "Given title",
                "--body-file",
                "-",
            ])
            .write_stdin("\n# Heading in body\n\nBody text.\n")
            .assert()
            .failure()
            .stderr(predicates::str::contains("Given title"))
            .stderr(predicates::str::contains("# Given title"))
            .stderr(predicates::str::contains("# Heading in body"));
    }
    assert!(
        !dir.exists() || journal_event_log(&dir).is_empty(),
        "refused --title writes must record nothing"
    );

    // A body opening with H2 under --title is valid and emits one H1.
    let ok_path = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "h2-under-title",
                "--title",
                "Given title",
                "--body-file",
                "-",
            ])
            .write_stdin("## Subheading\n\nDetails.\n"),
    );
    let written = fs::read_to_string(ok_path.trim()).unwrap();
    assert_eq!(written, "# Given title\n\n## Subheading\n\nDetails.\n");
}

#[test]
fn unanchored_journal_refusal_names_candidate_slug_existence_bind_and_caveats() {
    let repo = Repo::new();
    let cwd = repo.home.join("unanchored/work");
    fs::create_dir_all(&cwd).unwrap();
    let canonical = fs::canonicalize(&cwd).unwrap();
    let slug = canonical.to_string_lossy().replace(['/', '.'], "-");
    let candidate = repo.home.join(".local/ai/journals").join(&slug);

    repo.arc(&cwd)
        .args(["journal", "dir"])
        .assert()
        .failure()
        .stderr(predicates::str::contains(format!(
            "{} (does not exist)",
            candidate.display()
        )))
        .stderr(predicates::str::contains("arc journal bind"))
        .stderr(predicates::str::contains(
            "ARC_JOURNAL_DIR for a per-invocation override (records no anchor)",
        ))
        .stderr(predicates::str::contains(
            "a path-prefix entry covering a directory with repositories beneath it will shadow their Git discovery",
        ));

    // When the candidate slug directory already exists and is bound to another
    // anchor, the refusal reports that it exists and names its bound anchor.
    let other = repo.home.join("other-owner");
    fs::create_dir_all(&other).unwrap();
    let other_canonical = fs::canonicalize(&other).unwrap();
    fs::create_dir_all(&candidate).unwrap();
    fs::write(
        candidate.join("bindings.jsonl"),
        format!(
            "{{\"schema\":\"journal-binding/1\",\"ts\":\"2026-10-16T00:00:00Z\",\"event\":\"bound\",\"anchor\":{}}}\n",
            serde_json::to_string(&other_canonical.display().to_string()).unwrap()
        ),
    )
    .unwrap();

    repo.arc(&cwd)
        .args(["journal", "dir"])
        .assert()
        .failure()
        .stderr(predicates::str::contains(format!(
            "{} (exists, bound to {})",
            candidate.display(),
            other_canonical.display()
        )));
}

#[test]
fn bulk_consume_requires_kind_refuses_mixed_previews_dry_run_and_is_atomic() {
    let repo = Repo::new();
    let dir = journal_dir(&repo);
    let file_of = |kind: &str, topic: &str, body: &str| {
        let out = stdout(
            repo.arc(&repo.root)
                .args(["journal", kind, topic, "--body-file", "-"])
                .write_stdin(body.to_string()),
        );
        Path::new(out.trim())
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .to_string()
    };

    let h1 = file_of("handoff", "batch-one", "# Handoff 1\n\nWork.\n");
    let h2 = file_of("handoff", "batch-two", "# Handoff 2\n\nWork.\n");
    let h_claimed = file_of("handoff", "batch-claimed", "# Handoff claimed\n\nWork.\n");
    let d1 = file_of("decision", "keep-decision", "# Decision\n\nKeep.\n");
    let m1 = file_of("memory", "keep-memory", "# Memory\n\nKeep.\n");
    let disc_q = {
        let out = stdout(
            repo.arc(&repo.root)
                .args([
                    "journal",
                    "note",
                    "open-q",
                    "--kind",
                    "discussion",
                    "--body-file",
                    "-",
                ])
                .write_stdin("# Open Q\n\nDiscuss.\n"),
        );
        Path::new(out.trim())
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .to_string()
    };

    stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "question",
                &disc_q,
                "--placement",
                "opening",
                "--option",
                "yes",
                "--option",
                "no",
                "--body-file",
                "-",
            ])
            .write_stdin("Should we ship?\n"),
    );

    repo.arc(&repo.root)
        .env("ARC_SESSION", "holder-session")
        .args(["claim", &h_claimed])
        .assert()
        .success();

    let consumed_count = || {
        journal_event_log(&dir)
            .into_iter()
            .filter(|event| event["event"] == "consumed")
            .count()
    };

    // Multiple files without --kind must refuse before writing anything.
    repo.arc(&repo.root)
        .args(["journal", "consume", &h1, &h2])
        .assert()
        .failure()
        .stderr(predicates::str::contains("requires --kind"));
    assert_eq!(consumed_count(), 0);

    // Mixed kinds with --kind handoff must refuse naming every mismatched file and its kind.
    repo.arc(&repo.root)
        .args(["journal", "consume", &h1, &d1, &m1, "--kind", "handoff"])
        .assert()
        .failure()
        .stderr(predicates::str::contains(format!("{d1} (decision)")))
        .stderr(predicates::str::contains(format!("{m1} (memory)")));
    assert_eq!(consumed_count(), 0);

    // Single file with mismatched --kind also refuses naming the file and kind.
    repo.arc(&repo.root)
        .args(["journal", "consume", &m1, "--kind", "handoff"])
        .assert()
        .failure()
        .stderr(predicates::str::contains(format!("{m1} (memory)")));
    assert_eq!(consumed_count(), 0);

    // Dry-run works for single file (no --kind needed) and writes no events.
    let single_preview =
        stdout(
            repo.arc(&repo.root)
                .args(["journal", "consume", &h1, "--dry-run"]),
        );
    assert!(
        single_preview.contains(&format!("would consume: {h1} (handoff) [done]")),
        "{single_preview}"
    );
    assert!(
        single_preview.contains("nothing written"),
        "{single_preview}"
    );
    assert_eq!(consumed_count(), 0);

    // Dry-run works for multiple files with matching --kind and writes no events.
    let multi_preview = stdout(repo.arc(&repo.root).args([
        "journal",
        "consume",
        &h1,
        &h2,
        "--kind",
        "handoff",
        "--outcome",
        "discarded",
        "--dry-run",
    ]));
    assert!(
        multi_preview.contains(&format!("would consume: {h1} (handoff) [discarded]")),
        "{multi_preview}"
    );
    assert!(
        multi_preview.contains(&format!("would consume: {h2} (handoff) [discarded]")),
        "{multi_preview}"
    );
    assert!(
        multi_preview.contains("dry run: would consume 2 artifact(s) [discarded]; nothing written"),
        "{multi_preview}"
    );
    assert_eq!(consumed_count(), 0);

    // Atomic preflight: claim check on 2nd artifact refuses both in dry-run and real run,
    // leaving 1st artifact unconsumed.
    for extra in [&["--dry-run"][..], &[][..]] {
        let mut cmd = repo.arc(&repo.root);
        cmd.args(["journal", "consume", &h1, &h_claimed, "--kind", "handoff"]);
        cmd.args(extra);
        cmd.assert()
            .failure()
            .stderr(predicates::str::contains(&h_claimed))
            .stderr(predicates::str::contains("open claim"));
        assert_eq!(consumed_count(), 0);
    }

    // Dry-run also enforces unanswered question checks.
    repo.arc(&repo.root)
        .args(["journal", "consume", &disc_q, "--dry-run"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("unanswered question"));
    assert_eq!(consumed_count(), 0);

    // Valid bulk consume marks both handoffs consumed and leaves decision/memory untouched.
    let out = stdout(repo.arc(&repo.root).args([
        "journal",
        "consume",
        &h1,
        &h2,
        "--kind",
        "handoff",
        "--outcome",
        "done",
        "--note",
        "batch handoff cleanup",
    ]));
    assert!(out.contains(&format!("consumed: {h1} [done]")), "{out}");
    assert!(out.contains(&format!("consumed: {h2} [done]")), "{out}");
    assert_eq!(consumed_count(), 2);

    // Already-consumed check fails on dry-run too.
    repo.arc(&repo.root)
        .args(["journal", "consume", &h1, "--dry-run"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("already consumed"));
}

/// Claim: `arc journal questions` reports active same-journal `progress` items
/// and open gated `milestone` waves waiting on each open question (omitting
/// `waited_by` when empty and ignoring non-standing items, retired series, and
/// closed milestones), and `arc journal answer` reports each released waiter
/// honestly with `"no longer waits on <id>"` plus its derived post-answer
/// readiness (`ready` vs remaining blockers).
#[test]
fn ob0_waited_by_and_honest_release_reporting() {
    let repo = Repo::new();
    let disc = discussion_named(&repo, "routing-choice", "# Routing choice?\n");
    let q_waited = pose_choice(&repo, &disc, &["alpha", "beta"]);
    let q_plain = pose_choice(&repo, &disc, &["left", "right"]);

    // Active series with:
    // - i1: unmet prerequisite (not waiting on q_waited)
    // - i2: standing item waiting on q_waited with no other blockers -> ready
    // - i3: standing item waiting on q_waited AND depends on i1 -> still blocked
    // - i4: dropped item that previously waited on q_waited -> ignored
    // - i5: done item that previously waited on q_waited -> ignored
    let active_series = stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "active-work",
        "--title",
        "Active work",
        "--item",
        "Prerequisite work",
        "--item",
        "Unblocked task",
        "--item",
        "Dependent task",
        "--item",
        "Dropped task",
        "--item",
        "Done task",
    ]))
    .lines()
    .next()
    .unwrap()
    .trim()
    .to_string();

    repo.arc(&repo.root)
        .args(["progress", "depend", &active_series, "i3", "--on", "i1"])
        .assert()
        .success();
    for item in ["i2", "i3", "i4", "i5"] {
        repo.arc(&repo.root)
            .args([
                "progress",
                "wait",
                &active_series,
                item,
                &disc,
                "--question",
                &q_waited,
            ])
            .assert()
            .success();
    }
    repo.arc(&repo.root)
        .args([
            "progress",
            "drop",
            &active_series,
            "i4",
            "--reason",
            "obsolete",
        ])
        .assert()
        .success();
    let done_conclusion = stdout(
        repo.arc(&repo.root)
            .args(["journal", "conclusion", "done-item", "--body-file", "-"])
            .write_stdin("# Done\n\nResolved out of band.\n"),
    )
    .lines()
    .next()
    .unwrap()
    .to_string();
    let done_conclusion_name = std::path::Path::new(&done_conclusion)
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    repo.arc(&repo.root)
        .args([
            "progress",
            "done",
            &active_series,
            "i5",
            "--note",
            "completed",
            "--by",
            &done_conclusion_name,
        ])
        .assert()
        .success();

    // Retired series with an item waiting on q_waited -> ignored everywhere.
    let retired_series = stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "retired-work",
        "--title",
        "Retired work",
        "--item",
        "Retired waiter",
    ]))
    .lines()
    .next()
    .unwrap()
    .trim()
    .to_string();
    repo.arc(&repo.root)
        .args([
            "progress",
            "wait",
            &retired_series,
            "i1",
            &disc,
            "--question",
            &q_waited,
        ])
        .assert()
        .success();
    let retire_conclusion = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "conclusion",
                "retired-series",
                "--body-file",
                "-",
            ])
            .write_stdin("# Retired\n\nSeries closed.\n"),
    )
    .lines()
    .next()
    .unwrap()
    .to_string();
    let retire_conclusion_name = std::path::Path::new(&retire_conclusion)
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    repo.arc(&repo.root)
        .args([
            "progress",
            "retire",
            &retired_series,
            "--by",
            &retire_conclusion_name,
        ])
        .assert()
        .success();

    // Open milestone with:
    // - w1 (ready once q_waited is answered, because wave index 0 has no earlier waves)
    // - w2 (still blocked by incomplete critical item in w1 after q_waited is answered)
    let open_ms = stdout(repo.arc(&repo.root).args([
        "milestone",
        "start",
        "ship-plan",
        "--title",
        "Ship plan",
    ]))
    .lines()
    .next()
    .unwrap()
    .trim()
    .to_string();
    repo.arc(&repo.root)
        .args([
            "milestone",
            "wave",
            "add",
            &open_ms,
            "w1",
            "--title",
            "Foundation",
            "--after-question",
            &format!("{disc}:{q_waited}"),
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "milestone",
            "wave",
            "add",
            &open_ms,
            "w2",
            "--title",
            "Rollout",
            "--after-question",
            &format!("{disc}:{q_waited}"),
        ])
        .assert()
        .success();

    // Attach a local critical track with an open item in w1 so w2 remains blocked by w1.
    let wave_series = stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "wave-track",
        "--title",
        "Wave track",
        "--item",
        "Foundation task",
    ]))
    .lines()
    .next()
    .unwrap()
    .trim()
    .to_string();
    repo.arc(&repo.root)
        .args(["progress", "waves", "add", &wave_series, "w1"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["progress", "wave", &wave_series, "i1", "w1"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "milestone",
            "track",
            "add",
            &open_ms,
            &wave_series,
            "--role",
            "critical",
        ])
        .assert()
        .success();

    // Closed milestone whose wave waited on q_waited -> ignored everywhere.
    let closed_ms = stdout(repo.arc(&repo.root).args([
        "milestone",
        "start",
        "closed-plan",
        "--title",
        "Closed plan",
    ]))
    .lines()
    .next()
    .unwrap()
    .trim()
    .to_string();
    repo.arc(&repo.root)
        .args([
            "milestone",
            "wave",
            "add",
            &closed_ms,
            "w1",
            "--title",
            "Abandoned wave",
            "--after-question",
            &format!("{disc}:{q_waited}"),
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["milestone", "close", &closed_ms, "--note", "superseded"])
        .assert()
        .success();

    // 1. Verify `arc journal questions --json` surfaces waited_by only for active waiters.
    let queue = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "questions", "--json"]),
    );
    assert_eq!(queue["schema"], "arc-journal-questions/4", "{queue}");
    let rows = queue["questions"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{queue}");

    let waited_row = rows
        .iter()
        .find(|row| row["question"] == q_waited.as_str())
        .expect("waited question in queue");
    let plain_row = rows
        .iter()
        .find(|row| row["question"] == q_plain.as_str())
        .expect("plain question in queue");
    assert!(
        plain_row.get("waited_by").is_none(),
        "question with no waiters must omit waited_by: {plain_row}"
    );

    let waited_by = &waited_row["waited_by"];
    let series_items = waited_by["series_items"]
        .as_array()
        .expect("series_items array");
    assert_eq!(
        series_items.len(),
        2,
        "only open standing items i2 and i3 should appear: {waited_by}"
    );
    assert_eq!(series_items[0]["series"], active_series);
    assert_eq!(series_items[0]["item"], "i2");
    assert_eq!(series_items[0]["title"], "Unblocked task");
    assert_eq!(series_items[1]["series"], active_series);
    assert_eq!(series_items[1]["item"], "i3");
    assert_eq!(series_items[1]["title"], "Dependent task");

    let milestone_waves = waited_by["milestone_waves"]
        .as_array()
        .expect("milestone_waves array");
    assert_eq!(
        milestone_waves.len(),
        2,
        "only open milestone waves w1 and w2 should appear: {waited_by}"
    );
    assert_eq!(milestone_waves[0]["milestone"], open_ms);
    assert_eq!(milestone_waves[0]["wave"], "w1");
    assert_eq!(milestone_waves[0]["title"], "Foundation");
    assert_eq!(milestone_waves[1]["milestone"], open_ms);
    assert_eq!(milestone_waves[1]["wave"], "w2");
    assert_eq!(milestone_waves[1]["title"], "Rollout");

    // 2. Verify human `arc journal questions` prints a compact `waited on by:` line.
    let human = stdout(repo.arc(&repo.root).args(["journal", "questions"]));
    let waited_lines: Vec<&str> = human
        .lines()
        .filter(|line| line.contains("waited on by:"))
        .collect();
    assert_eq!(
        waited_lines.len(),
        1,
        "only the waited question should print waited on by: {human}"
    );
    let waited_line = waited_lines[0];
    assert!(
        waited_line.contains("active-work:i2 (Unblocked task)"),
        "{waited_line}"
    );
    assert!(
        waited_line.contains("active-work:i3 (Dependent task)"),
        "{waited_line}"
    );
    assert!(
        waited_line.contains("milestone ship-plan wave w1 (Foundation)"),
        "{waited_line}"
    );
    assert!(
        waited_line.contains("milestone ship-plan wave w2 (Rollout)"),
        "{waited_line}"
    );
    assert!(!waited_line.contains("i4"), "{waited_line}");
    assert!(!waited_line.contains("i5"), "{waited_line}");
    assert!(!waited_line.contains("retired-work"), "{waited_line}");
    assert!(!waited_line.contains("closed-plan"), "{waited_line}");

    // 3. Answer q_waited and verify honest release reporting.
    let answer_out = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "answer",
                &disc,
                "--question",
                &q_waited,
                "--option",
                "alpha",
                "--body-file",
                "-",
            ])
            .write_stdin("Choose alpha.\n"),
    );

    let i2_line = answer_out
        .lines()
        .find(|line| line.contains("active-work:i2"))
        .unwrap_or_else(|| panic!("missing i2 release line:\n{answer_out}"));
    assert!(
        i2_line.contains(&format!("no longer waits on {q_waited}")),
        "{i2_line}"
    );
    assert!(i2_line.ends_with("; ready"), "{i2_line}");
    assert!(!i2_line.contains("still blocked"), "{i2_line}");

    let i3_line = answer_out
        .lines()
        .find(|line| line.contains("active-work:i3"))
        .unwrap_or_else(|| panic!("missing i3 release line:\n{answer_out}"));
    assert!(
        i3_line.contains(&format!("no longer waits on {q_waited}")),
        "{i3_line}"
    );
    assert!(i3_line.contains("still blocked by"), "{i3_line}");
    assert!(i3_line.contains("i1"), "{i3_line}");
    assert!(!i3_line.contains("; ready"), "{i3_line}");

    let w1_line = answer_out
        .lines()
        .find(|line| line.contains("milestone ship-plan wave w1"))
        .unwrap_or_else(|| panic!("missing w1 release line:\n{answer_out}"));
    assert!(
        w1_line.contains(&format!("no longer waits on {q_waited}")),
        "{w1_line}"
    );
    assert!(w1_line.contains("ready"), "{w1_line}");
    assert!(!w1_line.contains("blocked"), "{w1_line}");

    let w2_line = answer_out
        .lines()
        .find(|line| line.contains("milestone ship-plan wave w2"))
        .unwrap_or_else(|| panic!("missing w2 release line:\n{answer_out}"));
    assert!(
        w2_line.contains(&format!("no longer waits on {q_waited}")),
        "{w2_line}"
    );
    assert!(w2_line.contains("still blocked by"), "{w2_line}");
    assert!(w2_line.contains("wave w1"), "{w2_line}");
    assert!(!w2_line.contains("; ready"), "{w2_line}");

    // Dropped item, done item, retired series, and closed milestone are all omitted.
    assert!(!answer_out.contains("active-work:i4"), "{answer_out}");
    assert!(!answer_out.contains("active-work:i5"), "{answer_out}");
    assert!(!answer_out.contains("retired-work"), "{answer_out}");
    assert!(!answer_out.contains("closed-plan"), "{answer_out}");

    // Answering a question with no waiters emits no release lines.
    let plain_answer = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "answer",
                &disc,
                "--question",
                &q_plain,
                "--option",
                "left",
                "--body-file",
                "-",
            ])
            .write_stdin("Choose left.\n"),
    );
    assert!(
        !plain_answer.contains("no longer waits on"),
        "{plain_answer}"
    );
}

/// Claim: `arc journal answer` layers cross-track gated wave barriers from open
/// local milestones onto standing series items waiting on the settled question,
/// and omits `split` and `transferred` items from both `waited_by` and release
/// reporting.
#[test]
fn journal_answer_layers_milestone_wave_blockers_and_skips_split_transferred() {
    let repo = Repo::new();
    let disc = discussion_named(&repo, "wave-choice", "# Wave choice?\n");
    let q = pose_choice(&repo, &disc, &["now", "later"]);

    let series_a = stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "track-a",
        "--title",
        "Track A",
        "--item",
        "W1 blocker",
        "--item",
        "W2 waiter",
        "--item",
        "Split waiter",
        "--item",
        "Transfer waiter",
    ]))
    .lines()
    .next()
    .unwrap()
    .trim()
    .to_string();

    let series_b = stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "track-b",
        "--title",
        "Track B",
        "--item",
        "Placeholder",
    ]))
    .lines()
    .next()
    .unwrap()
    .trim()
    .to_string();

    // Put i1 in w1 and i2 in w2 on track-a (track-a itself does NOT gate waves).
    for wave in ["w1", "w2"] {
        repo.arc(&repo.root)
            .args(["progress", "waves", "add", &series_a, wave])
            .assert()
            .success();
    }
    repo.arc(&repo.root)
        .args(["progress", "wave", &series_a, "i1", "w1"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["progress", "wave", &series_a, "i2", "w2"])
        .assert()
        .success();

    for item in ["i2", "i3", "i4"] {
        repo.arc(&repo.root)
            .args(["progress", "wait", &series_a, item, &disc, "--question", &q])
            .assert()
            .success();
    }

    // Split i3 and transfer i4 to series_b; neither should remain a waiter.
    repo.arc(&repo.root)
        .args([
            "progress",
            "split",
            &series_a,
            "i3",
            "--into",
            "Part one",
            "--into",
            "Part two",
            "--reason",
            "too large",
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "progress", "transfer", &series_a, "i4", "--to", &series_b, "--reason", "moved",
        ])
        .assert()
        .success();

    // Open milestone with default gated waves w1 -> w2 attaches track-a as critical.
    let ms = stdout(repo.arc(&repo.root).args([
        "milestone",
        "start",
        "gated-ms",
        "--title",
        "Gated MS",
        "--wave",
        "w1=First",
        "--wave",
        "w2=Second",
    ]))
    .lines()
    .next()
    .unwrap()
    .trim()
    .to_string();
    repo.arc(&repo.root)
        .args([
            "milestone",
            "track",
            "add",
            &ms,
            &series_a,
            "--role",
            "critical",
        ])
        .assert()
        .success();

    let queue = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "questions", "--json"]),
    );
    let waiters = queue["questions"][0]["waited_by"]["series_items"]
        .as_array()
        .expect("series_items");
    assert_eq!(waiters.len(), 1, "{queue}");
    assert_eq!(waiters[0]["item"], "i2");

    let answer_out = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "answer",
                &disc,
                "--question",
                &q,
                "--option",
                "now",
                "--body-file",
                "-",
            ])
            .write_stdin("Now.\n"),
    );
    let i2_line = answer_out
        .lines()
        .find(|line| line.contains("track-a:i2"))
        .unwrap_or_else(|| panic!("missing track-a:i2 line:\n{answer_out}"));
    assert!(
        i2_line.contains(&format!("no longer waits on {q}")),
        "{i2_line}"
    );
    assert!(i2_line.contains("still blocked by"), "{i2_line}");
    assert!(i2_line.contains("wave w1"), "{i2_line}");
    assert!(!i2_line.ends_with("; ready"), "{i2_line}");
    assert!(!answer_out.contains("track-a:i3"), "{answer_out}");
    assert!(!answer_out.contains("track-a:i4"), "{answer_out}");
}

fn ballot_slot(repo: &Repo, file: &str, options: &[&str]) {
    let question = pose_choice(repo, file, options);
    repo.arc(&repo.root)
        .args([
            "journal",
            "delivered",
            file,
            "--question",
            &question,
            "--to",
            "person",
            "--handle",
            "menu",
        ])
        .assert()
        .success();
}

const MENU: [&str; 4] = ["journal", "questions", "--handle", "menu"];
const REPLY: [&str; 6] = ["journal", "answer", "--handle", "menu", "--batch", "-"];

#[test]
fn ballot_exact_choices_keep_whitespace_through_settlement_and_replay() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "spaces", "# Spaces\n");
    ballot_slot(&repo, &file, &["alpha", "alpha "]);
    ballot_slot(&repo, &file, &[" beta", " beta\t"]);
    let batch = "  1=alpha \r\n2= beta\t";
    repo.arc(&repo.root)
        .args(REPLY)
        .write_stdin(batch)
        .assert()
        .success();
    let view = json_stdout(repo.arc(&repo.root).args(MENU).arg("--json"));
    assert_eq!(view["questions"][0]["answer"]["option"], "alpha ");
    assert_eq!(view["questions"][1]["answer"]["option"], " beta\t");

    let events = journal_dir(&repo).join("events.jsonl");
    let before = fs::read(&events).unwrap();
    repo.arc(&repo.root)
        .args(REPLY)
        .write_stdin(batch)
        .assert()
        .success()
        .stdout(predicates::str::contains("already settled").count(2));
    for (line, reason) in [
        ("1=alpha\n", "already answered"),
        ("1=alpha  \n", "not one of"),
    ] {
        repo.arc(&repo.root)
            .args(REPLY)
            .write_stdin(line)
            .assert()
            .failure()
            .stderr(predicates::str::contains(reason));
    }
    assert_eq!(fs::read(events).unwrap(), before);
}

#[test]
fn ballot_shortcuts_exclude_only_colliding_letters() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "letters", "# Letters\n");
    ballot_slot(&repo, &file, &["x", "defer"]);
    ballot_slot(&repo, &file, &["keep", "A", "c"]);
    let text = stdout(repo.arc(&repo.root).args(MENU));
    let html = stdout(repo.arc(&repo.root).args(MENU).arg("--html"));
    for (key, value) in [("a)", "x"), ("-", "keep"), ("b)", "A"), ("c)", "c")] {
        assert!(text.contains(&format!("    {key} {value} (")), "{text}");
        assert!(html.contains(&format!("class=\"arc-ballot-option-key\">{key}</span><span class=\"arc-ballot-option-text\">{value}</span>")), "{value}");
    }
    assert!(text.contains("<slot><letter>"));
    assert!(html.contains("&lt;slot&gt;&lt;letter&gt;"));
    let events = journal_dir(&repo).join("events.jsonl");
    let before = fs::read(&events).unwrap();
    repo.arc(&repo.root)
        .args(REPLY)
        .write_stdin("1a\n2A\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains("slot 2").and(predicates::str::contains("ambiguous")));
    assert_eq!(fs::read(events).unwrap(), before);
    repo.arc(&repo.root)
        .args(REPLY)
        .write_stdin("1A  \n2b\n")
        .assert()
        .success();
    let view = json_stdout(repo.arc(&repo.root).args(MENU).arg("--json"));
    assert_eq!(view["questions"][0]["answer"]["option"], "x");
    assert_eq!(view["questions"][1]["answer"]["option"], "A");
}

#[test]
fn ballot_large_menu_has_only_exact_and_other_replies() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "large", "# Large\n");
    let options: Vec<_> = (1..=27).map(|i| format!("item-{i}")).collect();
    let values: Vec<_> = options.iter().map(String::as_str).collect();
    ballot_slot(&repo, &file, &values[..26]);
    ballot_slot(&repo, &file, &values);
    let text = stdout(repo.arc(&repo.root).args(MENU));
    assert_eq!(text.matches("    z) item-26 ").count(), 1);
    repo.arc(&repo.root)
        .args(REPLY)
        .write_stdin("1z\n")
        .assert()
        .success();
    let text = stdout(repo.arc(&repo.root).args(MENU));
    let html = stdout(
        repo.arc(&repo.root)
            .args(MENU)
            .args(["--html", "--fragment"]),
    );
    assert!(!text.contains("<letter>") && text.contains("<slot>=<option>"));
    assert!(!html.contains("&lt;letter&gt;") && html.contains("&lt;slot&gt;=&lt;option&gt;"));
    assert_eq!(text.matches("    - item-").count(), 53);
    assert_eq!(
        html.matches("class=\"arc-ballot-option-key\">-</span>")
            .count(),
        53
    );
    repo.arc(&repo.root)
        .args(REPLY)
        .write_stdin("2a\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains("more than 26"));
    repo.arc(&repo.root)
        .args(REPLY)
        .write_stdin("2=item-27\n")
        .assert()
        .success();
    let view = json_stdout(repo.arc(&repo.root).args(MENU).arg("--json"));
    assert_eq!(view["questions"][0]["answer"]["option"], "item-26");
    assert_eq!(view["questions"][1]["answer"]["option"], "item-27");
}

#[test]
fn ballot_html_allows_http_equiv_prose_and_escapes_markup() {
    let repo = Repo::new();
    let file = discussion_named(&repo, "markup", "# Markup\n");
    ballot_slot(
        &repo,
        &file,
        &["document http-equiv", "<meta http-equiv=refresh>"],
    );
    for fragment in [false, true] {
        let mut cmd = repo.arc(&repo.root);
        cmd.args(MENU).arg("--html");
        if fragment {
            cmd.arg("--fragment");
        }
        let html = stdout(&mut cmd);
        assert!(html.contains("document http-equiv or &lt;meta http-equiv=refresh&gt;?"));
        assert!(!html.contains("<meta http-equiv"));
    }
}

/// Claim: `arc journal questions --handle <h>` groups delivered questions across
/// discussions into immutable 1-based slots ordered by first delivery (including
/// settled slots so numbers never shift, while unanchored `questions` omits
/// slots), surfaces consensus/split `suggestion_summary` and `waited_by`, and
/// `arc journal answer --handle <h> --batch <file|->` validates all specs before
/// writing, applies in slot order, reports cleared waits, skips exact-same
/// already-settled slots idempotently, refuses conflicts or ambiguous
/// single-letter shorthands with zero writes, and returns retracted slots to
/// `open` at the same slot number.
#[test]
fn ob1_handle_grouped_ballots_and_idempotent_batch_answer() {
    let repo = Repo::new();
    let disc1 = discussion_named(&repo, "ballot-one", "# Ballot discussion one\n");
    let disc2 = discussion_named(&repo, "ballot-two", "# Ballot discussion two\n");
    let disc_other = discussion_named(&repo, "ballot-unrelated", "# Unrelated discussion\n");

    let q1 = pose_choice(&repo, &disc1, &["alpha", "beta"]);
    let q2 = pose_choice(&repo, &disc1, &["yes", "no"]);
    let q3 = pose_choice(&repo, &disc2, &["fast", "safe"]);
    let q_unrelated = pose_choice(&repo, &disc_other, &["keep", "drop"]);

    // Consensus suggestions on q1 (two voices recommending `alpha`), split on q2.
    suggest_option(&repo, &disc1, &q1, "alpha", "Cleaner.", "kimi-k3#high");
    suggest_option(&repo, &disc1, &q1, "alpha", "Agreed.", "gpt-6#high");
    suggest_option(&repo, &disc1, &q2, "yes", "Ship it.", "kimi-k3#high");
    suggest_option(&repo, &disc1, &q2, "no", "Wait.", "gpt-6#high");

    // Attach same-journal progress waits on q1 and q3 so batch answering exercises
    // OB0 wait-release reporting.
    let series = stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "ballot-work",
        "--title",
        "Ballot work",
        "--item",
        "Wait on slot one",
        "--item",
        "Wait on slot three",
    ]))
    .lines()
    .next()
    .unwrap()
    .trim()
    .to_string();
    repo.arc(&repo.root)
        .args(["progress", "wait", &series, "i1", &disc1, "--question", &q1])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["progress", "wait", &series, "i2", &disc2, "--question", &q3])
        .assert()
        .success();

    // Deliver q1, q2, q3 under handle `b1`, then re-deliver q1 under `b1` (must keep slot 1).
    for (file, q, handle) in [
        (&disc1, &q1, "b1"),
        (&disc1, &q2, "b1"),
        (&disc2, &q3, "b1"),
        (&disc1, &q1, "b1"),
        (&disc_other, &q_unrelated, "other-ballot"),
    ] {
        repo.arc(&repo.root)
            .args([
                "journal",
                "delivered",
                file,
                "--question",
                q,
                "--to",
                "person",
                "--handle",
                handle,
            ])
            .assert()
            .success();
    }

    // 1. Unanchored `questions` prints no slot numbers and omits handle/slot fields.
    let unanchored_text = stdout(repo.arc(&repo.root).args(["journal", "questions"]));
    for slot_prefix in ["  1. ", "  2. ", "  3. "] {
        assert!(
            !unanchored_text.contains(slot_prefix),
            "unanchored questions must not emit slot numbers:\n{unanchored_text}"
        );
    }
    let unanchored_json =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "questions", "--json"]),
        );
    assert_eq!(unanchored_json["schema"], "arc-journal-questions/4");
    assert!(unanchored_json.get("handle").is_none(), "{unanchored_json}");
    for q in unanchored_json["questions"].as_array().unwrap() {
        assert!(q.get("slot").is_none(), "{q}");
        assert!(q.get("status").is_none(), "{q}");
    }

    // 2. Handle-grouped ballot view (`--handle b1`) shows immutable slots 1..3,
    // excludes q_unrelated, surfaces consensus/split suggestions and waited_by.
    let ballot_json = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "questions",
        "--handle",
        "b1",
        "--json",
    ]));
    assert_eq!(ballot_json["schema"], "arc-journal-questions/4");
    assert_eq!(ballot_json["handle"], "b1");
    let items = ballot_json["questions"].as_array().unwrap();
    assert_eq!(items.len(), 3, "{ballot_json}");
    assert_eq!(items[0]["slot"], 1);
    assert_eq!(items[0]["question"], q1);
    assert_eq!(items[0]["status"], "open");
    assert!(items[0].get("answer").is_none(), "{ballot_json}");
    assert_eq!(items[0]["suggestion_summary"]["kind"], "consensus");
    assert_eq!(items[0]["suggestion_summary"]["option"], "alpha");
    assert_eq!(items[0]["suggestion_summary"]["total"], 2);
    assert_eq!(items[0]["waited_by"]["series_items"][0]["item"], "i1");

    assert_eq!(items[1]["slot"], 2);
    assert_eq!(items[1]["question"], q2);
    assert_eq!(items[1]["status"], "open");
    assert_eq!(items[1]["suggestion_summary"]["kind"], "split");
    assert_eq!(items[1]["suggestion_summary"]["total"], 2);

    assert_eq!(items[2]["slot"], 3);
    assert_eq!(items[2]["question"], q3);
    assert_eq!(items[2]["status"], "open");
    assert_eq!(items[2]["waited_by"]["series_items"][0]["item"], "i2");

    let ballot_text = stdout(
        repo.arc(&repo.root)
            .args(["journal", "questions", "--handle", "b1"]),
    );
    assert!(
        ballot_text.contains("ballot b1 (0 of 3 answered):"),
        "{ballot_text}"
    );
    assert!(ballot_text.contains("  1. [open]"), "{ballot_text}");
    assert!(ballot_text.contains("  2. [open]"), "{ballot_text}");
    assert!(ballot_text.contains("  3. [open]"), "{ballot_text}");
    assert!(ballot_text.contains("a) alpha"), "{ballot_text}");
    assert!(ballot_text.contains("b) beta"), "{ballot_text}");
    assert!(
        ballot_text.contains("suggestions: consensus on alpha (2)"),
        "{ballot_text}"
    );
    assert!(
        ballot_text.contains("suggestions: split (yes 1, no 1)"),
        "{ballot_text}"
    );
    assert!(
        ballot_text.contains("waited on by: ballot-work:i1"),
        "{ballot_text}"
    );
    assert!(
        ballot_text.contains("arc journal answer --handle b1 --batch -"),
        "{ballot_text}"
    );
    assert!(!ballot_text.contains(&q_unrelated), "{ballot_text}");

    // 3. Partial batch answer (with comments/blank lines and --on-behalf-of):
    // settles slot 1 (`alpha`) and slot 3 (`other custom answer`), leaves slot 2 open.
    let batch_reply =
        "# partial ballot reply\n\n1a\n  # off-menu for slot 3\n3 other custom answer\n";
    let batch_out = stdout(
        repo.arc(&repo.root)
            .args([
                "--on-behalf-of",
                "operator",
                "journal",
                "answer",
                "--handle",
                "b1",
                "--batch",
                "-",
            ])
            .write_stdin(batch_reply),
    );
    assert!(
        batch_out.contains(&format!("slot 1 ({q1}): answered with alpha")),
        "{batch_out}"
    );
    assert!(
        batch_out.contains(&format!(
            "slot 3 ({q3}): answered with (other) custom answer"
        )),
        "{batch_out}"
    );
    assert!(
        batch_out.contains(&format!(
            "ballot-work:i1 (Wait on slot one): no longer waits on {q1}; ready"
        )),
        "{batch_out}"
    );
    assert!(
        batch_out.contains(&format!(
            "ballot-work:i2 (Wait on slot three): no longer waits on {q3}; ready"
        )),
        "{batch_out}"
    );

    // Slot 2 stays slot 2 (open); slots 1 and 3 show `answered` with progress `2 of 3 answered`.
    let mid_json = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "questions",
        "--handle",
        "b1",
        "--json",
    ]));
    let mid_items = mid_json["questions"].as_array().unwrap();
    assert_eq!(mid_items.len(), 3, "{mid_json}");
    assert_eq!(mid_items[0]["slot"], 1);
    assert_eq!(mid_items[0]["status"], "answered");
    assert_eq!(mid_items[0]["answer"]["option"], "alpha");
    assert_eq!(mid_items[0]["answer"]["off_menu"], false);
    assert!(mid_items[0]["answer"]["settled_at"].is_string());
    assert!(mid_items[0].get("waited_by").is_none(), "{mid_json}");

    assert_eq!(mid_items[1]["slot"], 2);
    assert_eq!(mid_items[1]["status"], "open");
    assert!(mid_items[1].get("answer").is_none(), "{mid_json}");

    assert_eq!(mid_items[2]["slot"], 3);
    assert_eq!(mid_items[2]["status"], "answered");
    assert_eq!(mid_items[2]["answer"]["option"], "custom answer");
    assert_eq!(mid_items[2]["answer"]["off_menu"], true);
    assert!(mid_items[2]["answer"]["settled_at"].is_string());
    assert!(mid_items[2].get("waited_by").is_none(), "{mid_json}");

    let mid_text = stdout(
        repo.arc(&repo.root)
            .args(["journal", "questions", "--handle", "b1"]),
    );
    assert!(
        mid_text.contains("ballot b1 (2 of 3 answered):"),
        "{mid_text}"
    );
    assert!(mid_text.contains("  1. [answered]"), "{mid_text}");
    assert!(mid_text.contains("  2. [open]"), "{mid_text}");
    assert!(mid_text.contains("  3. [answered]"), "{mid_text}");
    assert!(mid_text.contains("answered: alpha"), "{mid_text}");
    assert!(
        mid_text.contains("answered: (other) custom answer"),
        "{mid_text}"
    );

    // 4. Idempotent retry: re-running the exact same batch reports `already settled`
    // and writes zero duplicate Markdown blocks or answer events.
    let dir = journal_dir(&repo);
    let disc1_before = fs::read_to_string(dir.join(&disc1)).unwrap();
    let disc2_before = fs::read_to_string(dir.join(&disc2)).unwrap();
    let events_before = fs::read_to_string(dir.join("events.jsonl")).unwrap();

    let retry_out = stdout(
        repo.arc(&repo.root)
            .args(["journal", "answer", "--handle", "b1", "--batch", "-"])
            .write_stdin(batch_reply),
    );
    assert!(
        retry_out.contains(&format!("slot 1 ({q1}): already settled with alpha")),
        "{retry_out}"
    );
    assert!(
        retry_out.contains(&format!(
            "slot 3 ({q3}): already settled with (other) custom answer"
        )),
        "{retry_out}"
    );
    assert_eq!(fs::read_to_string(dir.join(&disc1)).unwrap(), disc1_before);
    assert_eq!(fs::read_to_string(dir.join(&disc2)).unwrap(), disc2_before);
    assert_eq!(
        fs::read_to_string(dir.join("events.jsonl")).unwrap(),
        events_before
    );

    // 5. Conflicting batch (`1b` conflicts with settled `alpha`, `2a` is valid open):
    // whole batch refuses with zero writes so slot 2 stays open.
    repo.arc(&repo.root)
        .args(["journal", "answer", "--handle", "b1", "--batch", "-"])
        .write_stdin("1b\n2a\n")
        .assert()
        .failure()
        .stderr(
            predicates::str::contains("slot 1").and(predicates::str::contains("already answered")),
        );
    assert_eq!(fs::read_to_string(dir.join(&disc1)).unwrap(), disc1_before);
    assert_eq!(
        fs::read_to_string(dir.join("events.jsonl")).unwrap(),
        events_before
    );

    // 6. Ambiguous single-letter shorthand (`["b", "a"]`): `1a` refuses instructing `1=<option>`
    // with zero writes, while `1=a` succeeds and chooses `a`.
    let disc_ambig = discussion_named(&repo, "ballot-ambig", "# Ambiguous letters\n");
    let q_ambig = pose_choice(&repo, &disc_ambig, &["b", "a"]);
    repo.arc(&repo.root)
        .args([
            "journal",
            "delivered",
            &disc_ambig,
            "--question",
            &q_ambig,
            "--to",
            "person",
            "--handle",
            "b-ambig",
        ])
        .assert()
        .success();
    let ambig_events_before = fs::read_to_string(dir.join("events.jsonl")).unwrap();
    repo.arc(&repo.root)
        .args(["journal", "answer", "--handle", "b-ambig", "--batch", "-"])
        .write_stdin("1a\n")
        .assert()
        .failure()
        .stderr(
            predicates::str::contains("ambiguous").and(predicates::str::contains("1=<option>")),
        );
    assert_eq!(
        fs::read_to_string(dir.join("events.jsonl")).unwrap(),
        ambig_events_before
    );
    let exact_out = stdout(
        repo.arc(&repo.root)
            .args(["journal", "answer", "--handle", "b-ambig", "--batch", "-"])
            .write_stdin("1=a\n"),
    );
    assert!(
        exact_out.contains(&format!("slot 1 ({q_ambig}): answered with a")),
        "{exact_out}"
    );
    let ambig_json = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "questions",
        "--handle",
        "b-ambig",
        "--json",
    ]));
    assert_eq!(ambig_json["questions"][0]["status"], "answered");
    assert_eq!(ambig_json["questions"][0]["answer"]["option"], "a");
    assert_eq!(ambig_json["questions"][0]["answer"]["off_menu"], false);

    // 7. Retracting slot 1's answer returns slot 1 to `open` at slot `1`.
    repo.arc(&repo.root)
        .args([
            "journal",
            "retract",
            &disc1,
            "--target",
            &format!("answer:{q1}"),
            "--body-file",
            "-",
        ])
        .write_stdin("Reopening slot 1.\n")
        .assert()
        .success();
    let after_retract = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "questions",
        "--handle",
        "b1",
        "--json",
    ]));
    let retracted_items = after_retract["questions"].as_array().unwrap();
    assert_eq!(retracted_items[0]["slot"], 1);
    assert_eq!(retracted_items[0]["question"], q1);
    assert_eq!(retracted_items[0]["status"], "open");
    assert!(
        retracted_items[0].get("answer").is_none(),
        "{after_retract}"
    );
    assert_eq!(retracted_items[1]["slot"], 2);
    assert_eq!(retracted_items[1]["status"], "open");
    assert_eq!(retracted_items[2]["slot"], 3);
    assert_eq!(retracted_items[2]["status"], "answered");
}

/// Claim: batch answering rejects mismatched flag combinations, duplicate slots,
/// unknown slots, and malformed lines with zero writes; consumed discussions
/// retain their ballot slot; and handle deliveries survive journal export/import
/// with identical slot ordering in the recipient journal.
#[test]
fn ob1_batch_answer_validation_and_exchange_handle_roundtrip() {
    let repo = Repo::new();
    let disc1 = discussion_named(&repo, "val-one", "# Validation one\n");
    let disc2 = discussion_named(&repo, "val-two", "# Validation two\n");
    let q1 = pose_choice(&repo, &disc1, &["opt-a", "opt-b"]);
    let q2 = pose_choice(&repo, &disc2, &["opt-c", "opt-d"]);

    for (file, q) in [(&disc1, &q1), (&disc2, &q2)] {
        repo.arc(&repo.root)
            .args([
                "journal",
                "delivered",
                file,
                "--question",
                q,
                "--to",
                "person",
                "--handle",
                "h-val",
            ])
            .assert()
            .success();
    }

    // Mismatched flag combinations refuse cleanly.
    for (args, expected) in [
        (vec!["journal", "answer", "--batch", "-"], "--handle"),
        (vec!["journal", "answer", "--handle", "h-val"], "--batch"),
        (
            vec![
                "journal", "answer", &disc1, "--handle", "h-val", "--batch", "-",
            ],
            "do not pass a filename",
        ),
        (
            vec![
                "journal",
                "answer",
                "--handle",
                "h-val",
                "--batch",
                "-",
                "--question",
                &q1,
            ],
            "do not combine",
        ),
        (
            vec![
                "journal",
                "answer",
                "--handle",
                "h-val",
                "--batch",
                "-",
                "--body-file",
                "-",
            ],
            "cannot both read stdin",
        ),
    ] {
        repo.arc(&repo.root)
            .args(&args)
            .write_stdin("1a\n")
            .assert()
            .failure()
            .stderr(predicates::str::contains(expected));
    }

    // Invalid batch bodies refuse with zero writes.
    let dir = journal_dir(&repo);
    let events_before = fs::read_to_string(dir.join("events.jsonl")).unwrap();
    for (stdin, expected) in [
        ("1a\n1b\n", "duplicate entry for slot 1"),
        ("9a\n", "does not exist"),
        ("1 other   \n", "must say what the answer is"),
        ("# only comments\n\n", "contains no answers"),
        ("nonsense\n", "expected"),
    ] {
        repo.arc(&repo.root)
            .args(["journal", "answer", "--handle", "h-val", "--batch", "-"])
            .write_stdin(stdin)
            .assert()
            .failure()
            .stderr(predicates::str::contains(expected));
    }
    assert_eq!(
        fs::read_to_string(dir.join("events.jsonl")).unwrap(),
        events_before
    );

    // Export both discussions and import into a paired second repo: handle
    // deliveries travel with the discussions and reconstruct slots 1..2
    // identically.
    let recipient = Repo::new();
    crate::journal_exchange::pair(&repo, &recipient, "alpha", "beta");
    let bundle = repo.home.join("handle-ballot.json");
    repo.arc(&repo.root)
        .args([
            "journal",
            "export",
            &disc1,
            &disc2,
            "--output",
            bundle.to_str().unwrap(),
        ])
        .assert()
        .success();
    recipient
        .arc(&recipient.root)
        .args(["journal", "import", bundle.to_str().unwrap()])
        .assert()
        .success();
    let imported = json_stdout(recipient.arc(&recipient.root).args([
        "journal",
        "questions",
        "--handle",
        "h-val",
        "--json",
    ]));
    assert_eq!(imported["handle"], "h-val");
    let imported_slots = imported["questions"].as_array().unwrap();
    assert_eq!(imported_slots.len(), 2, "{imported}");
    assert_eq!(imported_slots[0]["slot"], 1);
    assert_eq!(imported_slots[0]["question"], q1);
    assert_eq!(imported_slots[1]["slot"], 2);
    assert_eq!(imported_slots[1]["question"], q2);

    // Consumed discussion (`--drop-questions`) keeps its slot in `--handle` view.
    repo.arc(&repo.root)
        .args([
            "journal",
            "consume",
            &disc2,
            "--outcome",
            "superseded",
            "--drop-questions",
            "--note",
            "Superseded by another thread.",
        ])
        .assert()
        .success();
    let after_consume = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "questions",
        "--handle",
        "h-val",
        "--json",
    ]));
    assert_eq!(after_consume["questions"].as_array().unwrap().len(), 2);
    assert_eq!(after_consume["questions"][1]["slot"], 2);
    assert_eq!(after_consume["questions"][1]["question"], q2);
}

/// Claim: standing progress items whose linked change is already `integrated`
/// are excluded from both `waited_by` on `arc journal questions` and
/// post-answer wait-release reporting in `arc journal answer`.
#[test]
fn ob0_polish_integrated_linked_item_excluded_from_waited_by_and_release() {
    let repo = Repo::new();
    let disc = discussion_named(&repo, "integrated-wait", "# Integrated wait check\n");
    let q = pose_choice(&repo, &disc, &["go", "hold"]);

    let series = stdout(repo.arc(&repo.root).args([
        "progress",
        "start",
        "ship-series",
        "--title",
        "Ship series",
        "--item",
        "Already integrated task",
        "--item",
        "Still waiting task",
    ]))
    .lines()
    .next()
    .unwrap()
    .trim()
    .to_string();

    for item in ["i1", "i2"] {
        repo.arc(&repo.root)
            .args(["progress", "wait", &series, item, &disc, "--question", &q])
            .assert()
            .success();
    }

    // Open, snapshot, verify, approve, and integrate a change linked to i1.
    repo.redeclare_gates("[gates.ok]\ncommand = \"true\"\n");
    repo.arc(&repo.root)
        .args(["begin", "done-change", "--item", "ship-series:i1"])
        .assert()
        .success();
    let worktree = repo.home.join(".worktrees").join("repo-done-change");
    repo.commit(&worktree, "shipped.txt", "ok\n", "feat: shipped");
    repo.arc(&worktree)
        .args(["snapshot", "done-change"])
        .assert()
        .success();
    repo.arc(&worktree)
        .args(["verify", "done-change", "--all"])
        .assert()
        .success();
    repo.arc(&worktree)
        .args(["review", "done-change", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["land", "done-change"])
        .assert()
        .success();

    // `waited_by` must list only i2, omitting already-integrated i1.
    let queue = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "questions", "--json"]),
    );
    let waiters = queue["questions"][0]["waited_by"]["series_items"]
        .as_array()
        .expect("series_items");
    assert_eq!(waiters.len(), 1, "{queue}");
    assert_eq!(waiters[0]["item"], "i2");

    // Answering reports only i2, omitting already-integrated i1.
    let answer_out = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "answer",
                &disc,
                "--question",
                &q,
                "--option",
                "go",
                "--body-file",
                "-",
            ])
            .write_stdin("Go.\n"),
    );
    assert!(answer_out.contains("ship-series:i2"), "{answer_out}");
    assert!(!answer_out.contains("ship-series:i1"), "{answer_out}");
}

/// Claim: `journal open --json` and `journal catchup --json` populate a
/// validated local derived cache under `.git/arc/cache/journal-projection-v1.json`,
/// return byte-identical JSON (modulo wall-clock age ticks) across cold and
/// warm runs, isolate `ARC_JOURNAL_DIR` overrides by canonical directory,
/// invalidate immediately on artifact edits (including same-tick same-length
/// edits), new artifacts, and new journal events (evidence, consumption,
/// disposition), and fall back silently on corrupt, symlinked, or read-only
/// caches.
#[test]
fn journal_projection_cache_is_byte_identical_invalidates_immediately_and_falls_back_cleanly() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn strip_ages(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::Object(map) => {
                map.remove("age_seconds");
                map.remove("untouched_seconds");
                for child in map.values_mut() {
                    strip_ages(child);
                }
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    strip_ages(item);
                }
            }
            _ => {}
        }
    }

    let repo = Repo::new();
    // Initialize the repository ledger store so `.git/arc/cache/` is active.
    repo.arc(&repo.root)
        .args(["begin", "seed-cache"])
        .assert()
        .success();
    let todo = filed_artifact(&repo, "todo", "alpha", "# Alpha Title AAAA\n\nWork.\n");
    let _later = filed_artifact(&repo, "later", "beta", "# Beta Later\n\nLater.\n");
    let _mem = filed_artifact(&repo, "memory", "gamma", "# Gamma Memory\n\nFact.\n");
    let jdir = journal_dir(&repo);
    let cache_dir = repo.root.join(".git/arc/cache");
    let cache_file = cache_dir.join("journal-projection-v1.json");
    let _ = fs::remove_file(&cache_file);

    // Cold vs warm `journal open --json` and `journal catchup --json` match byte-for-byte.
    let cold_open = stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    assert!(cache_file.is_file(), "expected projection cache file");
    let warm_open = stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    let mut cold_open_json: serde_json::Value = serde_json::from_str(&cold_open).unwrap();
    let mut warm_open_json: serde_json::Value = serde_json::from_str(&warm_open).unwrap();
    strip_ages(&mut cold_open_json);
    strip_ages(&mut warm_open_json);
    assert_eq!(
        serde_json::to_string_pretty(&cold_open_json).unwrap(),
        serde_json::to_string_pretty(&warm_open_json).unwrap()
    );

    let _ = fs::remove_file(&cache_file);
    let cold_catchup = stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--journal", "--json"]),
    );
    let warm_catchup = stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--journal", "--json"]),
    );
    let mut cold_catchup_json: serde_json::Value = serde_json::from_str(&cold_catchup).unwrap();
    let mut warm_catchup_json: serde_json::Value = serde_json::from_str(&warm_catchup).unwrap();
    strip_ages(&mut cold_catchup_json);
    strip_ages(&mut warm_catchup_json);
    assert_eq!(
        serde_json::to_string_pretty(&cold_catchup_json).unwrap(),
        serde_json::to_string_pretty(&warm_catchup_json).unwrap()
    );

    // `ARC_JOURNAL_DIR` override never collides with the default project journal.
    let alt_journal = repo.home.join("alt-journal");
    fs::create_dir_all(&alt_journal).unwrap();
    let alt_open = json_stdout(
        repo.arc(&repo.root)
            .env("ARC_JOURNAL_DIR", &alt_journal)
            .args(["journal", "open", "--json"]),
    );
    assert!(
        alt_open["open"].as_array().unwrap().is_empty(),
        "{alt_open}"
    );
    let main_open = json_stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    assert_eq!(
        main_open["open"].as_array().unwrap().len(),
        1,
        "{main_open}"
    );

    // Same-tick racy in-place edit with identical byte length invalidates immediately.
    let todo_path = jdir.join(&todo);
    let orig_body = fs::read_to_string(&todo_path).unwrap();
    assert!(orig_body.contains("# Alpha Title AAAA"), "{orig_body}");
    let edited_body = orig_body.replacen("# Alpha Title AAAA", "# Alpha Title BBBB", 1);
    assert_eq!(orig_body.len(), edited_body.len());
    fs::write(&todo_path, &edited_body).unwrap();
    let after_edit = json_stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    assert_eq!(after_edit["open"][0]["heading"], "# Alpha Title BBBB");

    // New artifact invalidates immediately.
    let todo2 = filed_artifact(&repo, "todo", "delta", "# Delta New\n\nBody.\n");
    let after_new = json_stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    assert_eq!(
        after_new["open"].as_array().unwrap().len(),
        2,
        "{after_new}"
    );

    // New journal event (evidence) invalidates `journal catchup` tail immediately.
    repo.arc(&repo.root)
        .args([
            "journal",
            "evidence",
            &todo2,
            "--title",
            "Fresh evidence",
            "--body-file",
            "-",
        ])
        .write_stdin("Observed.\n")
        .assert()
        .success();
    let after_ev = json_stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--journal", "--json"]),
    );
    let tail = after_ev["journal_tail"].as_array().unwrap();
    assert!(
        tail.iter()
            .any(|line| line.as_str().unwrap_or("").contains("Fresh evidence")),
        "{after_ev}"
    );

    // Consumption / disposition invalidates `journal open` immediately.
    repo.arc(&repo.root)
        .args(["journal", "consume", &todo2, "--outcome", "done"])
        .assert()
        .success();
    let after_consume = json_stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    assert_eq!(
        after_consume["open"].as_array().unwrap().len(),
        1,
        "{after_consume}"
    );
    assert_eq!(after_consume["open"][0]["file"], todo);

    // Corrupt cache falls back silently with identical output.
    let baseline_after_consume = stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    fs::write(&cache_file, b"corrupt-json!!!").unwrap();
    let corrupt_out = repo
        .arc(&repo.root)
        .args(["journal", "open", "--json"])
        .output()
        .unwrap();
    assert!(corrupt_out.status.success());
    assert!(corrupt_out.stderr.is_empty(), "{corrupt_out:?}");
    let mut c1: serde_json::Value = serde_json::from_str(&baseline_after_consume).unwrap();
    let mut c2: serde_json::Value = serde_json::from_slice(&corrupt_out.stdout).unwrap();
    strip_ages(&mut c1);
    strip_ages(&mut c2);
    assert_eq!(c1, c2);

    // Symlinked cache file is refused cleanly via O_NOFOLLOW without error or stderr noise.
    let outside = repo.home.join("outside-cache.json");
    fs::write(&outside, b"{}").unwrap();
    let _ = fs::remove_file(&cache_file);
    symlink(&outside, &cache_file).unwrap();
    let sym_out = repo
        .arc(&repo.root)
        .args(["journal", "open", "--json"])
        .output()
        .unwrap();
    assert!(sym_out.status.success());
    assert!(sym_out.stderr.is_empty(), "{sym_out:?}");
    let mut s2: serde_json::Value = serde_json::from_slice(&sym_out.stdout).unwrap();
    strip_ages(&mut s2);
    assert_eq!(c1, s2);
    fs::remove_file(&cache_file).unwrap();

    // Read-only (0o555) cache directory falls back silently without error or stderr noise.
    fs::set_permissions(&cache_dir, fs::Permissions::from_mode(0o555)).unwrap();
    let ro_out = repo
        .arc(&repo.root)
        .args(["journal", "open", "--json"])
        .output()
        .unwrap();
    fs::set_permissions(&cache_dir, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(ro_out.status.success());
    assert!(ro_out.stderr.is_empty(), "{ro_out:?}");
    let mut r2: serde_json::Value = serde_json::from_slice(&ro_out.stdout).unwrap();
    strip_ages(&mut r2);
    assert_eq!(c1, r2);
}

fn latest_position_id(repo: &Repo) -> String {
    journal_events(&journal_dir(repo))
        .into_iter()
        .rev()
        .find(|event| event["event"] == "position")
        .unwrap()["position_id"]
        .as_str()
        .unwrap()
        .to_string()
}

/// Claim: `journal position --accepts <id>` records exact typed acceptance
/// bound to the target position's current revision, deriving `agreed` in
/// round 2 with exact position ID, revision, accepting actor/participant,
/// observed round, and participant last positions in JSON, text, and `show`.
#[test]
fn journal_discussion_exact_acceptance_converges_in_round_two() {
    let repo = Repo::new();
    let file = discussion_fixture(&repo, "exact-accept");

    // Empty discussion starts open with no invented agreement or next turn.
    let initial =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &file, "--json"]),
        );
    assert_eq!(initial["schema"], "journal-discussion/5");
    assert_eq!(initial["convergence"]["state"], "open");
    assert!(initial["convergence"]["accepted_position"].is_null());
    assert!(initial["convergence"]["accepted_by"].is_null());
    assert!(initial["convergence"]["accepted_round"].is_null());
    assert!(initial["convergence"]["next_participant"].is_null());
    assert_eq!(
        initial["convergence"]["next_participant_uncertainty"],
        "no-positions"
    );
    assert_eq!(initial["convergence"]["repeated_same_party_turns"], false);

    // Round 1: Opus proposes a resolution.
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &file,
            "--stance",
            "for",
            "--body-file",
            "-",
        ])
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", "s-opus")
        .env("ARC_MODEL", "claude-opus-4-6")
        .env("ARC_ACTOR", "opus-actor")
        .write_stdin("Adopt strategy A with explicit revision binding.\n")
        .assert()
        .success();
    let pos1 = latest_position_id(&repo);

    let after_p1 =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &file, "--json"]),
        );
    assert_eq!(after_p1["convergence"]["state"], "open");
    assert!(after_p1["convergence"]["next_participant"].is_null());
    assert_eq!(
        after_p1["convergence"]["next_participant_uncertainty"],
        "single-participant"
    );
    assert_eq!(
        after_p1["convergence"]["last_positions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        after_p1["convergence"]["last_positions"][0]["position_id"],
        pos1
    );
    assert_eq!(after_p1["convergence"]["last_positions"][0]["round"], 1);
    let rev1 = after_p1["convergence"]["last_positions"][0]["revision"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(rev1.starts_with("sha256:"), "{rev1}");

    // Round 2: Sol replies with typed acceptance (no --body-file required).
    repo.arc(&repo.root)
        .args(["journal", "position", &file, "--accepts", &pos1])
        .env("ARC_HARNESS", "codex")
        .env("ARC_SESSION", "s-sol")
        .env("ARC_MODEL", "gpt-6.2-sol")
        .env("ARC_ACTOR", "sol-actor")
        .assert()
        .success();
    let pos2 = latest_position_id(&repo);

    let summary =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &file, "--json"]),
        );
    assert_eq!(summary["convergence"]["state"], "agreed");
    assert_eq!(summary["convergence"]["accepted_position"]["id"], pos1);
    assert_eq!(
        summary["convergence"]["accepted_position"]["revision"],
        rev1
    );
    assert_eq!(
        summary["convergence"]["accepted_by"],
        "gpt-6.2-sol via codex"
    );
    assert_eq!(summary["convergence"]["accepted_actor"], "sol-actor");
    assert_eq!(summary["convergence"]["accepted_in_position"], pos2);
    assert_eq!(summary["convergence"]["accepted_round"], 2);
    assert_eq!(summary["convergence"]["repeated_same_party_turns"], false);
    assert!(summary["convergence"]["next_participant"].is_null());
    assert_eq!(
        summary["convergence"]["next_participant_uncertainty"],
        "agreed"
    );
    assert_eq!(
        summary["convergence"]["last_positions"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        summary["convergence"]["last_positions"][1]["position_id"],
        pos2
    );
    assert_eq!(summary["convergence"]["last_positions"][1]["accepts"], pos1);
    assert_eq!(summary["rounds"][1]["depth"], 2);
    assert_eq!(summary["rounds"][1]["positions"][0]["accepts"], pos1);
    assert_eq!(
        summary["rounds"][1]["positions"][0]["accepts_revision"],
        rev1
    );

    // Human text summary and `journal show --json` carry the same facts.
    let text = stdout(repo.arc(&repo.root).args(["journal", "discussion", &file]));
    assert!(
        text.contains(&format!(
            "convergence: agreed — gpt-6.2-sol via codex accepted {pos1}"
        )),
        "{text}"
    );
    assert!(text.contains("in round 2"), "{text}");

    let shown = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "show", &file, "--json"]),
    );
    assert_eq!(shown["positions"][1]["accepts"], pos1);
    assert_eq!(shown["positions"][1]["accepts_revision"], rev1);
}

/// Claim: acceptance with commentary prose ("I accept, though watch X")
/// remains `agreed` — structural facts govern, prose never amends the
/// resolution, and the commentary is preserved verbatim.
#[test]
fn journal_discussion_acceptance_with_commentary_remains_agreed() {
    let repo = Repo::new();
    let file = discussion_fixture(&repo, "accept-commentary");

    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &file,
            "--stance",
            "for",
            "--body-file",
            "-",
        ])
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", "s-a")
        .env("ARC_MODEL", "claude-opus-4-6")
        .write_stdin("Keep the timeout at 10s.\n")
        .assert()
        .success();
    let pos1 = latest_position_id(&repo);

    let commentary = "I accept, though watch X — but check edge case Y during rollout.\n";
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &file,
            "--accepts",
            &pos1,
            "--body-file",
            "-",
        ])
        .env("ARC_HARNESS", "codex")
        .env("ARC_SESSION", "s-b")
        .env("ARC_MODEL", "gpt-6.2-sol")
        .write_stdin(commentary)
        .assert()
        .success();

    let summary =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &file, "--json"]),
        );
    assert_eq!(summary["convergence"]["state"], "agreed");
    assert_eq!(summary["convergence"]["accepted_position"]["id"], pos1);
    assert_eq!(summary["convergence"]["accepted_round"], 2);

    let body = fs::read_to_string(journal_dir(&repo).join(&file)).unwrap();
    assert!(body.contains("I accept, though watch X"), "{body}");
}

/// Claim: conditional acceptance filed as `--stance amend` keeps the
/// discussion `open` and passes the turn back; a later amendment after an
/// earlier acceptance does not inherit that acceptance and requires fresh
/// acceptance of the new position.
#[test]
fn journal_discussion_amendment_stays_open_and_does_not_carry_earlier_acceptance() {
    let repo = Repo::new();
    let file = discussion_fixture(&repo, "amend-no-carry");

    // Round 1: Opus proposes.
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &file,
            "--stance",
            "for",
            "--body-file",
            "-",
        ])
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", "s-opus")
        .env("ARC_MODEL", "claude-opus-4-6")
        .write_stdin("Proposal v1.\n")
        .assert()
        .success();
    let pos1 = latest_position_id(&repo);

    // Round 2: Sol posts conditional acceptance as `--stance amend`.
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &file,
            "--ref",
            &pos1,
            "--stance",
            "amend",
            "--body-file",
            "-",
        ])
        .env("ARC_HARNESS", "codex")
        .env("ARC_SESSION", "s-sol")
        .env("ARC_MODEL", "gpt-6.2-sol")
        .write_stdin("I accept if we add guard X (Proposal v2).\n")
        .assert()
        .success();
    let pos2 = latest_position_id(&repo);

    let mid = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "discussion", &file, "--json"]),
    );
    assert_eq!(mid["convergence"]["state"], "open");
    assert!(mid["convergence"]["accepted_position"].is_null());
    assert_eq!(
        mid["convergence"]["next_participant"],
        "claude-opus-4-6 via claude"
    );
    assert!(mid["convergence"]["next_participant_uncertainty"].is_null());

    // Round 3: Opus accepts Proposal v2 -> agreed on pos2.
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &file,
            "--accepts",
            &pos2,
            "--body-file",
            "-",
        ])
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", "s-opus")
        .env("ARC_MODEL", "claude-opus-4-6")
        .write_stdin("Agreed on v2.\n")
        .assert()
        .success();
    let pos3 = latest_position_id(&repo);

    let agreed = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "discussion", &file, "--json"]),
    );
    assert_eq!(agreed["convergence"]["state"], "agreed");
    assert_eq!(agreed["convergence"]["accepted_position"]["id"], pos2);
    assert_eq!(agreed["convergence"]["accepted_round"], 3);
    let rev2 = agreed["convergence"]["accepted_position"]["revision"]
        .as_str()
        .unwrap()
        .to_string();

    // Round 4: Sol posts a new amendment replying to pos3 -> earlier acceptance
    // of pos2 must NOT carry over; state returns to `open` and turn passes to Opus.
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &file,
            "--ref",
            &pos3,
            "--stance",
            "amend",
            "--body-file",
            "-",
        ])
        .env("ARC_HARNESS", "codex")
        .env("ARC_SESSION", "s-sol")
        .env("ARC_MODEL", "gpt-6.2-sol")
        .write_stdin("Actually, Proposal v3 changes the scope.\n")
        .assert()
        .success();
    let pos4 = latest_position_id(&repo);

    let reopened_by_amend =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &file, "--json"]),
        );
    assert_eq!(reopened_by_amend["convergence"]["state"], "open");
    assert!(reopened_by_amend["convergence"]["accepted_position"].is_null());
    assert_eq!(
        reopened_by_amend["convergence"]["next_participant"],
        "claude-opus-4-6 via claude"
    );
    assert_eq!(
        reopened_by_amend["convergence"]["inactive_acceptances"][0]["position_id"],
        pos3
    );
    assert_eq!(
        reopened_by_amend["convergence"]["inactive_acceptances"][0]["reason"],
        "superseded-by-later-position"
    );

    // Round 5: Fresh acceptance of pos4 converges on pos4 with a distinct revision.
    repo.arc(&repo.root)
        .args(["journal", "position", &file, "--accepts", &pos4])
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", "s-opus")
        .env("ARC_MODEL", "claude-opus-4-6")
        .assert()
        .success();
    let final_view =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &file, "--json"]),
        );
    assert_eq!(final_view["convergence"]["state"], "agreed");
    assert_eq!(final_view["convergence"]["accepted_position"]["id"], pos4);
    assert_ne!(
        final_view["convergence"]["accepted_position"]["revision"],
        rev2
    );
    assert_eq!(final_view["convergence"]["accepted_round"], 5);
}

/// Claim: contradictory, duplicate, missing, foreign, self-accepting,
/// retracted, and acceptance-of-acceptance relationships are cleanly refused
/// without writing any block or event.
#[test]
fn journal_position_accepts_refuses_contradictory_duplicate_missing_foreign_and_self() {
    let repo = Repo::new();
    let disc_a = discussion_fixture(&repo, "accept-rules-a");
    let disc_b = discussion_fixture(&repo, "accept-rules-b");

    // Seed positions in disc_a and disc_b.
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &disc_a,
            "--stance",
            "for",
            "--body-file",
            "-",
        ])
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", "s-opus")
        .env("ARC_MODEL", "claude-opus-4-6")
        .write_stdin("Position A1.\n")
        .assert()
        .success();
    let pos_a1 = latest_position_id(&repo);

    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &disc_b,
            "--stance",
            "for",
            "--body-file",
            "-",
        ])
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", "s-opus")
        .env("ARC_MODEL", "claude-opus-4-6")
        .write_stdin("Foreign position B1.\n")
        .assert()
        .success();
    let pos_b1 = latest_position_id(&repo);

    let events_before = fs::read_to_string(journal_dir(&repo).join("events.jsonl")).unwrap();
    let body_before = fs::read_to_string(journal_dir(&repo).join(&disc_a)).unwrap();

    // 1. Contradictory --accepts + --stance amend.
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &disc_a,
            "--accepts",
            &pos_a1,
            "--stance",
            "amend",
            "--body-file",
            "-",
        ])
        .env("ARC_HARNESS", "codex")
        .env("ARC_MODEL", "gpt-6.2-sol")
        .write_stdin("Conditional.\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "cannot combine --accepts with --stance amend",
        ));

    // 2. Contradictory --accepts + --stance against.
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &disc_a,
            "--accepts",
            &pos_a1,
            "--stance",
            "against",
            "--body-file",
            "-",
        ])
        .env("ARC_HARNESS", "codex")
        .env("ARC_MODEL", "gpt-6.2-sol")
        .write_stdin("Nope.\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "cannot combine --accepts with --stance against",
        ));

    // 3. Contradictory --accepts + body opening with `Position: amend`.
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &disc_a,
            "--accepts",
            &pos_a1,
            "--body-file",
            "-",
        ])
        .env("ARC_HARNESS", "codex")
        .env("ARC_MODEL", "gpt-6.2-sol")
        .write_stdin("Position: amend\nChanging scope.\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains("opening `Position: amend`"));

    // 4. Missing / nonexistent position ID.
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &disc_a,
            "--accepts",
            "pos-01000000000000000000000000",
        ])
        .env("ARC_HARNESS", "codex")
        .env("ARC_MODEL", "gpt-6.2-sol")
        .assert()
        .failure()
        .stderr(predicates::str::contains("no recorded position"));

    // 5. Foreign-discussion position ID.
    repo.arc(&repo.root)
        .args(["journal", "position", &disc_a, "--accepts", &pos_b1])
        .env("ARC_HARNESS", "codex")
        .env("ARC_MODEL", "gpt-6.2-sol")
        .assert()
        .failure()
        .stderr(predicates::str::contains(&disc_b));

    // 6. Self-acceptance (same participant).
    repo.arc(&repo.root)
        .args(["journal", "position", &disc_a, "--accepts", &pos_a1])
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", "s-opus-2")
        .env("ARC_MODEL", "claude-opus-4-6")
        .assert()
        .failure()
        .stderr(predicates::str::contains("cannot accept your own position"));

    // None of the refusals wrote any event or Markdown text.
    assert_eq!(
        fs::read_to_string(journal_dir(&repo).join("events.jsonl")).unwrap(),
        events_before
    );
    assert_eq!(
        fs::read_to_string(journal_dir(&repo).join(&disc_a)).unwrap(),
        body_before
    );

    // Now Sol accepts pos_a1 validly.
    repo.arc(&repo.root)
        .args(["journal", "position", &disc_a, "--accepts", &pos_a1])
        .env("ARC_HARNESS", "codex")
        .env("ARC_SESSION", "s-sol")
        .env("ARC_MODEL", "gpt-6.2-sol")
        .assert()
        .success();
    let pos_accept = latest_position_id(&repo);

    // 7. Duplicate acceptance by the same participant at the same revision.
    repo.arc(&repo.root)
        .args(["journal", "position", &disc_a, "--accepts", &pos_a1])
        .env("ARC_HARNESS", "codex")
        .env("ARC_SESSION", "s-sol")
        .env("ARC_MODEL", "gpt-6.2-sol")
        .assert()
        .failure()
        .stderr(predicates::str::contains("already accepted"));

    // 8. Contradictory amendment by the same participant who holds a standing acceptance.
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &disc_a,
            "--ref",
            &pos_a1,
            "--stance",
            "amend",
            "--body-file",
            "-",
        ])
        .env("ARC_HARNESS", "codex")
        .env("ARC_SESSION", "s-sol")
        .env("ARC_MODEL", "gpt-6.2-sol")
        .write_stdin("Wait, amend it.\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "already holds a standing acceptance",
        ));

    // 9. Accepting an acceptance position itself is refused.
    repo.arc(&repo.root)
        .args(["journal", "position", &disc_a, "--accepts", &pos_accept])
        .env("ARC_HARNESS", "opencode")
        .env("ARC_SESSION", "s-third")
        .env("ARC_MODEL", "kimi-k3")
        .assert()
        .failure()
        .stderr(predicates::str::contains("is itself an acceptance"));

    // 10. Correcting an accepting position's stance to amend is refused.
    repo.arc(&repo.root)
        .args([
            "journal",
            "correct",
            &disc_a,
            "--target",
            &pos_accept,
            "--field",
            "stance",
            "--value",
            "amend",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("cannot correct stance"));
}

/// Claim: editing an accepted position (via `journal redact`), correcting its
/// resolution-affecting fields (`stance`), or retracting it invalidates prior
/// acceptance so it does not carry forward; fresh acceptance of the new
/// revision succeeds.
#[test]
fn journal_discussion_edit_correction_and_retraction_invalidate_acceptance() {
    let repo = Repo::new();
    let file = discussion_fixture(&repo, "edit-invalidates");

    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &file,
            "--stance",
            "for",
            "--body-file",
            "-",
        ])
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", "claude-opus-4-6")
        .write_stdin("Ship version alpha.\n")
        .assert()
        .success();
    let pos1 = latest_position_id(&repo);

    repo.arc(&repo.root)
        .args(["journal", "position", &file, "--accepts", &pos1])
        .env("ARC_HARNESS", "codex")
        .env("ARC_MODEL", "gpt-6.2-sol")
        .assert()
        .success();
    let pos2 = latest_position_id(&repo);

    let before = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "discussion", &file, "--json"]),
    );
    assert_eq!(before["convergence"]["state"], "agreed");
    let old_rev = before["convergence"]["accepted_position"]["revision"]
        .as_str()
        .unwrap()
        .to_string();

    // Redact pos1's body text -> acceptance must NOT carry over.
    repo.arc(&repo.root)
        .args([
            "journal",
            "redact",
            &file,
            "--replace",
            "Ship version alpha.",
            "--with",
            "Ship version beta.",
            "--reason",
            "revised target text",
        ])
        .assert()
        .success();

    let after_edit =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &file, "--json"]),
        );
    assert_eq!(after_edit["convergence"]["state"], "open");
    assert!(after_edit["convergence"]["accepted_position"].is_null());
    assert_eq!(
        after_edit["convergence"]["inactive_acceptances"][0]["position_id"],
        pos2
    );
    assert_eq!(
        after_edit["convergence"]["inactive_acceptances"][0]["reason"],
        "target-edited"
    );
    assert_eq!(
        after_edit["convergence"]["inactive_acceptances"][0]["accepts_revision"],
        old_rev
    );
    let new_rev = after_edit["convergence"]["inactive_acceptances"][0]["current_revision"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(new_rev, old_rev);

    // Sol can accept pos1 again at its NEW revision (not a duplicate of old_rev).
    repo.arc(&repo.root)
        .args(["journal", "position", &file, "--accepts", &pos1])
        .env("ARC_HARNESS", "codex")
        .env("ARC_MODEL", "gpt-6.2-sol")
        .assert()
        .success();
    let after_reaccept =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &file, "--json"]),
        );
    assert_eq!(after_reaccept["convergence"]["state"], "agreed");
    assert_eq!(
        after_reaccept["convergence"]["accepted_position"]["revision"],
        new_rev
    );

    // Correcting pos1's stance also invalidates acceptance.
    repo.arc(&repo.root)
        .args([
            "journal", "correct", &file, "--target", &pos1, "--field", "stance", "--value", "amend",
        ])
        .assert()
        .success();
    let after_correct =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &file, "--json"]),
        );
    assert_eq!(after_correct["convergence"]["state"], "open");

    // Retracting pos1 marks it retracted and refuses new acceptance.
    repo.arc(&repo.root)
        .args([
            "journal",
            "retract",
            &file,
            "--target",
            &pos1,
            "--body-file",
            "-",
        ])
        .write_stdin("Withdrawn proposal.\n")
        .assert()
        .success();
    let after_retract =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &file, "--json"]),
        );
    assert_eq!(after_retract["convergence"]["state"], "open");
    assert!(after_retract["convergence"]["inactive_acceptances"]
        .as_array()
        .unwrap()
        .iter()
        .all(|item| item["reason"] == "target-retracted"));

    repo.arc(&repo.root)
        .args(["journal", "position", &file, "--accepts", &pos1])
        .env("ARC_HARNESS", "codex")
        .env("ARC_MODEL", "gpt-6.2-sol")
        .assert()
        .failure()
        .stderr(predicates::str::contains("was retracted"));
}

/// Claim: consecutive positions by the same participant without an intervening
/// reply are flagged; simultaneous and multi-party writers report uncertain
/// `next_participant`.
#[test]
fn journal_discussion_flags_repeated_turns_and_uncertain_next_participant() {
    let repo = Repo::new();

    // 1. Repeated same-party consecutive turns (replaying four posts without a reply).
    let repeated_file = discussion_fixture(&repo, "repeated-turns");
    let mut ids = Vec::new();
    for i in 1..=4 {
        repo.arc(&repo.root)
            .args([
                "journal",
                "position",
                &repeated_file,
                "--stance",
                "for",
                "--body-file",
                "-",
            ])
            .env("ARC_HARNESS", "claude")
            .env("ARC_MODEL", "claude-opus-4-6")
            .write_stdin(format!("Burst position {i}.\n"))
            .assert()
            .success();
        ids.push(latest_position_id(&repo));
    }
    let rep_view =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &repeated_file, "--json"]),
        );
    assert_eq!(rep_view["convergence"]["repeated_same_party_turns"], true);
    assert_eq!(rep_view["convergence"]["repeated_turns"][0]["count"], 4);
    assert_eq!(
        rep_view["convergence"]["repeated_turns"][0]["position_ids"],
        serde_json::json!(ids)
    );
    assert!(rep_view["convergence"]["next_participant"].is_null());

    // Text view flags repeated turns explicitly.
    let rep_text = stdout(
        repo.arc(&repo.root)
            .args(["journal", "discussion", &repeated_file]),
    );
    assert!(
        rep_text.contains("posted 4 consecutive positions without an intervening reply"),
        "{rep_text}"
    );

    // 2. Simultaneous two-party writers (both in round 1 without replying to each other).
    let sim_file = discussion_fixture(&repo, "simultaneous-writers");
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &sim_file,
            "--stance",
            "for",
            "--body-file",
            "-",
        ])
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", "claude-opus-4-6")
        .write_stdin("Opening from Opus.\n")
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &sim_file,
            "--stance",
            "against",
            "--body-file",
            "-",
        ])
        .env("ARC_HARNESS", "codex")
        .env("ARC_MODEL", "gpt-6.2-sol")
        .write_stdin("Simultaneous opening from Sol.\n")
        .assert()
        .success();
    let sim_view =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &sim_file, "--json"]),
        );
    assert_eq!(sim_view["convergence"]["state"], "open");
    assert!(sim_view["convergence"]["next_participant"].is_null());
    assert_eq!(
        sim_view["convergence"]["next_participant_uncertainty"],
        "simultaneous-positions"
    );

    // 3. Multi-party writers (3 distinct participants).
    let multi_file = discussion_fixture(&repo, "multi-party");
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &multi_file,
            "--stance",
            "for",
            "--body-file",
            "-",
        ])
        .env("ARC_HARNESS", "claude")
        .env("ARC_MODEL", "claude-opus-4-6")
        .write_stdin("Party 1.\n")
        .assert()
        .success();
    let mp1 = latest_position_id(&repo);
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &multi_file,
            "--ref",
            &mp1,
            "--stance",
            "amend",
            "--body-file",
            "-",
        ])
        .env("ARC_HARNESS", "codex")
        .env("ARC_MODEL", "gpt-6.2-sol")
        .write_stdin("Party 2.\n")
        .assert()
        .success();
    let mp2 = latest_position_id(&repo);
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &multi_file,
            "--ref",
            &mp2,
            "--stance",
            "for",
            "--body-file",
            "-",
        ])
        .env("ARC_HARNESS", "opencode")
        .env("ARC_MODEL", "kimi-k3")
        .write_stdin("Party 3.\n")
        .assert()
        .success();
    let multi_view =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &multi_file, "--json"]),
        );
    assert_eq!(multi_view["convergence"]["state"], "open");
    assert!(multi_view["convergence"]["next_participant"].is_null());
    assert_eq!(
        multi_view["convergence"]["next_participant_uncertainty"],
        "multi-party"
    );
    assert_eq!(
        multi_view["convergence"]["last_positions"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
}

/// Claim: legacy prose-only discussions (including prose containing `agree: yes`
/// or `I accept`) replay unchanged as `open` with no invented agreement or
/// next participant.
#[test]
fn journal_discussion_legacy_prose_only_replays_open_without_invented_agreement() {
    let repo = Repo::new();
    let seed = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "legacy-prose",
                "--kind",
                "discussion",
                "--no-scaffold",
                "--body-file",
                "-",
            ])
            .write_stdin(
                "# Legacy prose debate\n\n\
                 ### Position (alice, 2026-01-01T00:00:00Z)\n\n\
                 Position: for\n\
                 Proposal A.\n\n\
                 ### Position (bob, 2026-01-01T00:05:00Z)\n\n\
                 Position: for\n\
                 agree: yes — I accept Proposal A.\n",
            ),
    );
    let file = PathBuf::from(seed.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();

    let summary =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &file, "--json"]),
        );
    assert_eq!(summary["positions"], 2);
    assert_eq!(summary["unplaced"], 2);
    assert_eq!(summary["convergence"]["state"], "open");
    assert!(summary["convergence"]["accepted_position"].is_null());
    assert!(summary["convergence"]["accepted_by"].is_null());
    assert!(summary["convergence"]["accepted_round"].is_null());
    assert!(summary["convergence"]["last_positions"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(summary["convergence"]["repeated_same_party_turns"], false);
    assert!(summary["convergence"]["next_participant"].is_null());
    assert_eq!(
        summary["convergence"]["next_participant_uncertainty"],
        "unplaced-positions"
    );
}

fn write_decision_file(repo: &Repo, args: &[&str], stdin: &str) -> String {
    let mut cmd = repo.arc(&repo.root);
    cmd.args(["journal", "decision"]).args(args);
    let out = stdout(cmd.write_stdin(stdin));
    Path::new(out.lines().last().unwrap().trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string()
}

/// Claim: replaying the B035 incident sequence — open discussion, position,
/// reply/acceptance in round 2 (`agreed`), refusal of `--basis ruling --rounds 5`,
/// acceptance of `--basis agreed --rounds 2`, consumption carrying the basis,
/// and late-position refusal printing a runnable `evidence` command that succeeds.
#[test]
fn journal_decision_basis_replays_b035_sequence_and_late_position_recovery() {
    let repo = Repo::new();
    let disc = discussion_fixture(&repo, "b035-sequence");

    // Round 1: Opus proposes a resolution.
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &disc,
            "--stance",
            "for",
            "--body-file",
            "-",
        ])
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", "s-opus")
        .env("ARC_MODEL", "claude-opus-4-6")
        .env("ARC_ACTOR", "opus-proposer")
        .write_stdin("Adopt typed decision basis with exact revision binding.\n")
        .assert()
        .success();
    let pos1 = latest_position_id(&repo);

    // Round 2: Sol replies with typed acceptance (`agreed` in round 2).
    repo.arc(&repo.root)
        .args(["journal", "position", &disc, "--accepts", &pos1])
        .env("ARC_HARNESS", "codex")
        .env("ARC_SESSION", "s-sol")
        .env("ARC_MODEL", "gpt-6.2-sol")
        .env("ARC_ACTOR", "sol-accepter")
        .assert()
        .success();

    let conv = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "discussion", &disc, "--json"]),
    );
    assert_eq!(conv["convergence"]["state"], "agreed");
    assert_eq!(conv["convergence"]["accepted_position"]["id"], pos1);
    assert_eq!(conv["convergence"]["accepted_round"], 2);
    let rev1 = conv["convergence"]["accepted_position"]["revision"]
        .as_str()
        .unwrap()
        .to_string();

    // Invented round count with `--basis ruling --rounds 5` MUST be refused.
    repo.arc(&repo.root)
        .args([
            "journal",
            "decision",
            "b035-ruling-bad",
            "--resolves",
            &disc,
            "--basis",
            "ruling",
            "--rounds",
            "5",
            "--body-file",
            "-",
        ])
        .write_stdin("# Bad ruling\n\nClaims 5 rounds.\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains("--rounds 5 contradicts"))
        .stderr(predicates::str::contains("2 rounds"));

    // Invented round count with `--basis agreed --rounds 5` is also refused.
    repo.arc(&repo.root)
        .args([
            "journal",
            "decision",
            "b035-agreed-bad-rounds",
            "--resolves",
            &disc,
            "--basis",
            "agreed",
            "--rounds",
            "5",
            "--body-file",
            "-",
        ])
        .write_stdin("# Bad agreed\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains("--rounds 5 contradicts"));

    // Valid `--basis agreed --rounds 2` succeeds and binds the exact revision.
    let decision = write_decision_file(
        &repo,
        &[
            "b035-agreed",
            "--resolves",
            &disc,
            "--basis",
            "agreed",
            "--rounds",
            "2",
            "--scope",
            "execute",
            "--body-file",
            "-",
        ],
        "# Settled by agreement\n\nBoth deciders agreed on pos1 in round 2.\n",
    );

    let show_json = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "show", &decision, "--json"]),
    );
    assert_eq!(show_json["decision_basis"]["basis"], "agreed");
    assert_eq!(show_json["decision_basis"]["resolves"], disc);
    assert_eq!(show_json["decision_basis"]["accepted_position"]["id"], pos1);
    assert_eq!(
        show_json["decision_basis"]["accepted_position"]["revision"],
        rev1
    );
    assert_eq!(
        show_json["decision_basis"]["accepted_position_status"],
        "matched"
    );
    assert_eq!(show_json["decision_basis"]["rounds"], 2);
    assert_eq!(show_json["decision_basis"]["scope"], "execute");

    // Text `show` keeps stdout verbatim and surfaces decision basis on stderr.
    let show_text = repo
        .arc(&repo.root)
        .args(["journal", "show", &decision])
        .output()
        .unwrap();
    assert!(show_text.status.success());
    let show_stdout = String::from_utf8_lossy(&show_text.stdout);
    let show_stderr = String::from_utf8_lossy(&show_text.stderr);
    assert!(
        show_stdout.contains("# Settled by agreement"),
        "{show_stdout}"
    );
    assert!(!show_stdout.contains("decision basis:"), "{show_stdout}");
    assert!(
        show_stderr.contains("decision basis: agreed")
            && show_stderr.contains(&pos1)
            && show_stderr.contains("scope: execute"),
        "{show_stderr}"
    );

    // Consuming a different discussion with this decision is refused.
    let other_disc = discussion_fixture(&repo, "other-disc");
    repo.arc(&repo.root)
        .args([
            "journal",
            "consume",
            &other_disc,
            "--outcome",
            "done",
            "--decision",
            &decision,
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("structurally resolves"));

    // Consume the resolved discussion carrying the structured basis.
    let consume_out = stdout(repo.arc(&repo.root).args([
        "journal",
        "consume",
        &disc,
        "--outcome",
        "done",
        "--decision",
        &decision,
    ]));
    assert!(
        consume_out.contains("decision basis: agreed") && consume_out.contains(&pos1),
        "{consume_out}"
    );

    let disc_json =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &disc, "--json"]),
        );
    assert_eq!(disc_json["resolution"]["decision"], decision);
    assert_eq!(disc_json["resolution"]["decision_basis"]["basis"], "agreed");
    assert_eq!(
        disc_json["resolution"]["decision_basis"]["accepted_position"]["id"],
        pos1
    );
    assert_eq!(
        disc_json["resolution"]["decision_basis"]["accepted_position"]["revision"],
        rev1
    );
    assert_eq!(disc_json["resolution"]["decision_basis"]["rounds"], 2);
    assert_eq!(
        disc_json["resolution"]["decision_basis"]["scope"],
        "execute"
    );

    let disc_text = stdout(repo.arc(&repo.root).args(["journal", "discussion", &disc]));
    assert!(
        disc_text.contains("decision basis: agreed") && disc_text.contains("scope: execute"),
        "{disc_text}"
    );

    // Late position on consumed discussion is refused with a runnable evidence command.
    let refusal = repo
        .arc(&repo.root)
        .args([
            "journal",
            "position",
            &disc,
            "--stance",
            "for",
            "--body-file",
            "-",
        ])
        .write_stdin("Late corroboration after consumption.\n")
        .output()
        .unwrap();
    assert!(!refusal.status.success());
    let refusal_err = String::from_utf8_lossy(&refusal.stderr);
    assert!(
        refusal_err.contains("cannot append to consumed artifact")
            && refusal_err.contains("not lost"),
        "{refusal_err}"
    );
    let suggested = refusal_err
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with("arc journal evidence "))
        .unwrap_or_else(|| panic!("expected runnable evidence command in:\n{refusal_err}"));
    assert!(suggested.contains(&decision), "{suggested}");

    // Actually execute the printed evidence command and verify it succeeds!
    let expected_title = format!("Late position on {disc}");
    assert!(
        suggested
            == format!(
                "arc journal evidence {decision} --title \"{expected_title}\" --body-file -"
            ),
        "unexpected printed command: {suggested}"
    );
    repo.arc(&repo.root)
        .args([
            "journal",
            "evidence",
            &decision,
            "--title",
            &expected_title,
            "--body-file",
            "-",
        ])
        .write_stdin("Late corroboration preserved on consuming decision.\n")
        .assert()
        .success();

    let decision_after = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "show", &decision, "--json"]),
    );
    assert_eq!(decision_after["evidence"].as_array().unwrap().len(), 1);
    assert!(decision_after["evidence"][0]["body"]
        .as_str()
        .unwrap()
        .contains("Late corroboration preserved"));

    // Late position on a discussion consumed WITHOUT a decision prints a runnable
    // successor-discussion command that also succeeds when executed.
    repo.arc(&repo.root)
        .args(["journal", "consume", &other_disc, "--outcome", "done"])
        .assert()
        .success();
    let refusal_no_dec = repo
        .arc(&repo.root)
        .args(["journal", "position", &other_disc, "--body-file", "-"])
        .write_stdin("Late point.\n")
        .output()
        .unwrap();
    assert!(!refusal_no_dec.status.success());
    let err_no_dec = String::from_utf8_lossy(&refusal_no_dec.stderr);
    assert!(err_no_dec.contains("not lost"), "{err_no_dec}");
    let note_cmd = err_no_dec
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with("arc journal note "))
        .unwrap_or_else(|| panic!("expected runnable note command in:\n{err_no_dec}"));
    let note_parts: Vec<&str> = note_cmd.split_whitespace().collect();
    assert_eq!(note_parts[0], "arc");
    repo.arc(&repo.root)
        .args(&note_parts[1..])
        .write_stdin("# Late position preserved\n\nFollow-up argument.\n")
        .assert()
        .success();

    // Doctor reports zero problems for the entire valid workflow.
    let doc = json_stdout(repo.arc(&repo.root).args(["journal", "doctor", "--json"]));
    assert!(doc["problems"].as_array().unwrap().is_empty(), "{doc}");
}

/// Claim: typed decision basis refuses invalid flag combinations, unagreed
/// `--basis agreed`, invalid/retracted/foreign/acceptance `--accepted` targets,
/// and stale consumption after post-decision position edits, while permitting
/// explicit `--basis ruling` adopting a valid standing position.
#[test]
fn journal_decision_basis_validation_refuses_contradictions_and_stale_consumption() {
    let repo = Repo::new();
    let disc = discussion_fixture(&repo, "validation-disc");
    let foreign_disc = discussion_fixture(&repo, "foreign-disc");

    // Round 1 position on disc + foreign position on foreign_disc.
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &disc,
            "--stance",
            "for",
            "--body-file",
            "-",
        ])
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", "s-a")
        .env("ARC_MODEL", "claude-opus-4-6")
        .write_stdin("Proposal A.\n")
        .assert()
        .success();
    let pos1 = latest_position_id(&repo);

    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &foreign_disc,
            "--stance",
            "for",
            "--body-file",
            "-",
        ])
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", "s-f")
        .env("ARC_MODEL", "claude-opus-4-6")
        .write_stdin("Foreign proposal.\n")
        .assert()
        .success();
    let foreign_pos = latest_position_id(&repo);

    // Flag combination refusals.
    for (args, expected) in [
        (
            vec!["d1", "--resolves", &disc, "--body-file", "-"],
            "--resolves requires --basis",
        ),
        (
            vec!["d2", "--basis", "agreed", "--body-file", "-"],
            "--basis agreed requires --resolves",
        ),
        (
            vec!["d3", "--accepted", &pos1, "--body-file", "-"],
            "--accepted requires --resolves",
        ),
        (
            vec!["d4", "--rounds", "1", "--body-file", "-"],
            "--rounds requires --resolves",
        ),
        (
            vec!["d5", "--scope", "plan-only", "--body-file", "-"],
            "--scope requires --basis",
        ),
    ] {
        repo.arc(&repo.root)
            .arg("journal")
            .arg("decision")
            .args(&args)
            .write_stdin("# Body\n")
            .assert()
            .failure()
            .stderr(predicates::str::contains(expected));
    }

    // `--basis agreed` refused on an open discussion with no acceptance.
    repo.arc(&repo.root)
        .args([
            "journal",
            "decision",
            "no-accept",
            "--resolves",
            &disc,
            "--basis",
            "agreed",
            "--body-file",
            "-",
        ])
        .write_stdin("# Premature agreed\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains("no active recorded acceptance"));

    // `--basis ruling --accepted <foreign>` refused.
    repo.arc(&repo.root)
        .args([
            "journal",
            "decision",
            "foreign-pos",
            "--resolves",
            &disc,
            "--basis",
            "ruling",
            "--accepted",
            &foreign_pos,
            "--body-file",
            "-",
        ])
        .write_stdin("# Foreign target\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains("is not recorded on"));

    // Retracted position refused under `--basis ruling --accepted`.
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &disc,
            "--stance",
            "against",
            "--ref",
            &pos1,
            "--body-file",
            "-",
        ])
        .env("ARC_HARNESS", "codex")
        .env("ARC_SESSION", "s-b")
        .env("ARC_MODEL", "gpt-6.2-sol")
        .write_stdin("Counterproposal B.\n")
        .assert()
        .success();
    let pos2 = latest_position_id(&repo);
    repo.arc(&repo.root)
        .args([
            "journal",
            "retract",
            &disc,
            "--target",
            &pos2,
            "--body-file",
            "-",
        ])
        .write_stdin("Withdrawn counterproposal.\n")
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "journal",
            "decision",
            "retracted-pos",
            "--resolves",
            &disc,
            "--basis",
            "ruling",
            "--accepted",
            &pos2,
            "--body-file",
            "-",
        ])
        .write_stdin("# Retracted target\n")
        .assert()
        .failure()
        .stderr(predicates::str::contains("retracted position"));

    // Explicit ruling adopting valid standing `pos1` in round 1 succeeds.
    let ruling = write_decision_file(
        &repo,
        &[
            "ruling-pos1",
            "--resolves",
            &disc,
            "--basis",
            "ruling",
            "--accepted",
            &pos1,
            "--rounds",
            "1",
            "--scope",
            "plan-only",
            "--body-file",
            "-",
        ],
        "# Plan-only ruling\n\nAdopts pos1 for planning only.\n",
    );

    // If `pos1` is later edited via redact, `consume --decision <ruling>` refuses
    // because the accepted revision drifted, and `show` surfaces the drift caveat.
    repo.arc(&repo.root)
        .args([
            "journal",
            "redact",
            &disc,
            "--replace",
            "Proposal A.",
            "--with",
            "Proposal A (mutated).",
            "--reason",
            "post-decision mutation",
        ])
        .assert()
        .success();

    let show_drifted = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "show", &ruling, "--json"]),
    );
    assert_eq!(
        show_drifted["decision_basis"]["accepted_position_status"],
        "edited"
    );
    assert!(show_drifted["decision_basis"]["caveats"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c == "accepted-position-edited"));

    repo.arc(&repo.root)
        .args([
            "journal",
            "consume",
            &disc,
            "--outcome",
            "done",
            "--decision",
            &ruling,
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("no longer matches"));
}

/// Claim: operator-authority handoff preserves proposer vs authorizing actor
/// (`--on-behalf-of`), operative scope, corrections, remaining open questions,
/// derived handoff state, and leaves legacy decisions untouched.
#[test]
fn journal_decision_basis_preserves_operator_authority_corrections_and_legacy_compatibility() {
    let repo = Repo::new();
    let disc = discussion_fixture(&repo, "authority-handoff");

    // Pose a closing question so we can verify remaining open questions surface.
    repo.arc(&repo.root)
        .args([
            "journal",
            "question",
            &disc,
            "--placement",
            "closing",
            "--option",
            "yes",
            "--option",
            "no",
            "--body-file",
            "-",
        ])
        .write_stdin("Confirm rollout window?\n")
        .assert()
        .success();

    // Round 1: Proposer files pos1.
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &disc,
            "--stance",
            "for",
            "--body-file",
            "-",
        ])
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", "s-proposer")
        .env("ARC_MODEL", "claude-opus-4-6")
        .env("ARC_ACTOR", "opus-proposer")
        .write_stdin("Propose plan-only rollout design.\n")
        .assert()
        .success();
    let pos1 = latest_position_id(&repo);

    // Round 2: Sol accepts pos1.
    repo.arc(&repo.root)
        .args(["journal", "position", &disc, "--accepts", &pos1])
        .env("ARC_HARNESS", "codex")
        .env("ARC_SESSION", "s-sol")
        .env("ARC_MODEL", "gpt-6.2-sol")
        .env("ARC_ACTOR", "sol-reviewer")
        .assert()
        .success();

    // Delegated lead records decision on behalf of operator with plan-only scope.
    let out = stdout(
        repo.arc(&repo.root)
            .args([
                "--actor",
                "lead-agent",
                "--on-behalf-of",
                "operator-alice",
                "journal",
                "decision",
                "authority-decision",
                "--resolves",
                &disc,
                "--basis",
                "agreed",
                "--rounds",
                "2",
                "--scope",
                "plan-only",
                "--body-file",
                "-",
            ])
            .write_stdin("# Plan-only authorization\n\nPlanning only; execution waits.\n"),
    );
    let decision = Path::new(out.lines().last().unwrap().trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();

    // Operator corrects actor and scope without erasing original records.
    repo.arc(&repo.root)
        .args([
            "--actor",
            "operator-alice",
            "journal",
            "correct",
            &decision,
            "--target",
            "artifact",
            "--field",
            "actor",
            "--value",
            "operator-alice",
            "--note",
            "operator directly confirmed authority",
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "--actor",
            "operator-alice",
            "journal",
            "correct",
            &decision,
            "--target",
            "artifact",
            "--field",
            "scope",
            "--value",
            "design",
            "--note",
            "narrowed to design only",
        ])
        .assert()
        .success();

    // Consume discussion with --drop-questions so open question caveat stays visible.
    repo.arc(&repo.root)
        .args([
            "journal",
            "consume",
            &disc,
            "--outcome",
            "done",
            "--decision",
            &decision,
            "--drop-questions",
            "--note",
            "rollout window deferred",
        ])
        .assert()
        .success();

    let disc_json =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &disc, "--json"]),
        );
    let db = &disc_json["resolution"]["decision_basis"];
    assert_eq!(db["basis"], "agreed");
    assert_eq!(db["recorded_scope"], "plan-only");
    assert_eq!(db["scope"], "design");
    assert_eq!(db["authority"]["recorded_actor"], "lead-agent");
    assert_eq!(db["authority"]["effective_actor"], "operator-alice");
    assert_eq!(db["authority"]["on_behalf_of"], "operator-alice");
    assert_eq!(db["proposer"]["actor"], "opus-proposer");
    assert_eq!(db["corrections"].as_array().unwrap().len(), 2);
    assert_eq!(db["remaining_open_questions"].as_array().unwrap().len(), 1);
    let caveats: Vec<&str> = db["caveats"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(caveats.contains(&"authority-corrected"), "{caveats:?}");
    assert!(caveats.contains(&"scope-corrected"), "{caveats:?}");
    assert!(caveats.contains(&"open-questions-remain"), "{caveats:?}");

    // Open a change whose snapshot cites the decision, and verify `handoff --derive`
    // carries the structured decision basis, authority correction, and proposer.
    let began = stdout(
        repo.arc(&repo.root)
            .args(["begin", "authority-handoff-work"]),
    );
    let worktree = began
        .lines()
        .find_map(|line| line.strip_prefix("worktree: "))
        .map(str::trim)
        .unwrap();
    repo.commit(
        Path::new(worktree),
        "design-notes.md",
        "Design placeholder.\n",
        "docs: add design placeholder",
    );
    repo.arc(Path::new(worktree))
        .args(["snapshot", "--journal-ref", &decision])
        .assert()
        .success();
    let handoff_out = stdout(
        repo.arc(Path::new(worktree))
            .args([
                "journal",
                "handoff",
                "midstream-basis",
                "--derive",
                "--body-file",
                "-",
            ])
            .write_stdin("Stopping before execution pending rollout answer.\n"),
    );
    let handoff_file = Path::new(handoff_out.lines().last().unwrap().trim());
    let handoff_body = fs::read_to_string(handoff_file).unwrap();
    assert!(
        handoff_body.contains("decision basis: agreed")
            && handoff_body.contains("scope: design")
            && handoff_body.contains("operator-alice (corrected from lead-agent)")
            && handoff_body.contains("proposed by"),
        "{handoff_body}"
    );

    // Legacy decision (no structured flags) leaves `decision_basis` completely absent.
    let legacy_disc = discussion_fixture(&repo, "legacy-disc");
    let legacy_dec = write_decision_file(
        &repo,
        &["legacy-verdict", "--body-file", "-"],
        "# Legacy verdict\n\nProse-only legacy decision.\n",
    );
    repo.arc(&repo.root)
        .args([
            "journal",
            "consume",
            &legacy_disc,
            "--outcome",
            "done",
            "--decision",
            &legacy_dec,
        ])
        .assert()
        .success();
    let legacy_show =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "show", &legacy_dec, "--json"]),
        );
    assert!(legacy_show.get("decision_basis").is_none(), "{legacy_show}");
    let legacy_summary =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &legacy_disc, "--json"]),
        );
    assert!(
        legacy_summary["resolution"].get("decision_basis").is_none(),
        "{legacy_summary}"
    );
}

/// Claim: `journal doctor` detects dangling `decision_basis` target discussions,
/// dangling adopted position IDs, and contradictory consumption decisions.
#[test]
fn journal_doctor_reports_dangling_and_contradictory_decision_bases() {
    let repo = Repo::new();
    let disc_a = discussion_fixture(&repo, "doc-disc-a");
    let disc_b = discussion_fixture(&repo, "doc-disc-b");
    let dec = write_decision_file(
        &repo,
        &[
            "doc-dec",
            "--resolves",
            &disc_a,
            "--basis",
            "ruling",
            "--rounds",
            "0",
            "--body-file",
            "-",
        ],
        "# Ruling on A\n",
    );
    let dir = journal_dir(&repo);
    let log = dir.join("events.jsonl");
    let fake_digest = format!("sha256:{}", "a".repeat(64));
    let synthetic = [
        serde_json::json!({
            "schema": "journal-events/2",
            "ts": "2026-12-13T00:00:01Z",
            "topic": "doc-dec",
            "event": "note",
            "file": "20261213T000001Z-missing-target-decision.md",
            "decision_basis": {
                "basis": "ruling",
                "resolves": "20261213T000000Z-absent-discussion.md",
                "rounds": 0
            }
        }),
        serde_json::json!({
            "schema": "journal-events/2",
            "ts": "2026-12-13T00:00:02Z",
            "topic": "doc-dec",
            "event": "note",
            "file": "20261213T000002Z-missing-pos-decision.md",
            "decision_basis": {
                "basis": "agreed",
                "resolves": disc_a,
                "accepted_position": "pos-01zzzzzzzzzzzzzzzzzzzzzz",
                "accepted_revision": fake_digest,
                "rounds": 2
            }
        }),
        serde_json::json!({
            "schema": "journal-events/2",
            "ts": "2026-12-13T00:00:03Z",
            "topic": "doc-disc-b",
            "event": "consumed",
            "file": disc_b,
            "outcome": "done",
            "decision": dec
        }),
    ];
    let mut existing = fs::read_to_string(&log).unwrap();
    for ev in synthetic {
        existing.push_str(&serde_json::to_string(&ev).unwrap());
        existing.push('\n');
    }
    fs::write(&log, existing).unwrap();

    let output = repo
        .arc(&repo.root)
        .args(["journal", "doctor", "--json"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let doc: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let codes: Vec<&str> = doc["problems"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["code"].as_str())
        .collect();
    assert!(codes.contains(&"dangling-decision-basis-target"), "{doc}");
    assert!(codes.contains(&"dangling-decision-basis-position"), "{doc}");
    assert!(codes.contains(&"contradictory-decision-basis"), "{doc}");
}

#[test]
fn inherited_entry_blocks_single_step_transition_agrees_across_doctor_show_and_discussion() {
    let repo = Repo::new();
    let plan = filed_artifact(&repo, "plan", "inherit-single", "# Inherit single\n");

    repo.arc(&repo.root)
        .env("ARC_HARNESS", "codex")
        .env("ARC_SESSION", "sess-alice")
        .args([
            "journal",
            "position",
            &plan,
            "--actor",
            "alice",
            "--model",
            "model-a",
            "--stance",
            "amend",
            "--body-file",
            "-",
        ])
        .write_stdin("First inherited position.\n")
        .assert()
        .success();
    let dir = journal_dir(&repo);
    let pos1 = journal_events(&dir)
        .into_iter()
        .find(|e| e["event"] == "position")
        .unwrap()["position_id"]
        .as_str()
        .unwrap()
        .to_string();

    repo.arc(&repo.root)
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", "sess-bob")
        .args([
            "journal",
            "evidence",
            &plan,
            "--actor",
            "bob",
            "--model",
            "model-b",
            "--title",
            "Field note",
            "--body-file",
            "-",
        ])
        .write_stdin("Observed measurement in predecessor.\n")
        .assert()
        .success();
    let evd1 = journal_events(&dir)
        .into_iter()
        .find(|e| e["event"] == "evidence")
        .unwrap()["evidence_id"]
        .as_str()
        .unwrap()
        .to_string();

    repo.arc(&repo.root)
        .env("ARC_HARNESS", "codex")
        .env("ARC_SESSION", "sess-alice")
        .args([
            "journal",
            "correct",
            &plan,
            "--target",
            &pos1,
            "--field",
            "stance",
            "--value",
            "against",
            "--note",
            "clarified stance",
        ])
        .assert()
        .success();

    // Last block in predecessor so `journal transition` appends its footer right after it.
    repo.arc(&repo.root)
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", "sess-carol")
        .args([
            "journal",
            "position",
            &plan,
            "--actor",
            "carol",
            "--model",
            "model-c",
            "--stance",
            "for",
            "--ref",
            &pos1,
            "--body-file",
            "-",
        ])
        .write_stdin("Trailing inherited position.\n")
        .assert()
        .success();
    let pos2 = journal_events(&dir)
        .into_iter()
        .rfind(|e| e["event"] == "position")
        .unwrap()["position_id"]
        .as_str()
        .unwrap()
        .to_string();

    let pred_disc =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &plan, "--json"]),
        );
    let pred_pos2_rev = pred_disc["convergence"]["last_positions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["position_id"] == pos2)
        .unwrap()["revision"]
        .as_str()
        .unwrap()
        .to_string();

    repo.arc(&repo.root)
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", "sess-trans")
        .args(["journal", "transition", &plan, "--to", "later"])
        .assert()
        .success();

    let events_after_transition = journal_events(&dir);
    let later = events_after_transition
        .iter()
        .find(|e| e["event"] == "transition" && e["supersedes"] == plan)
        .unwrap()["file"]
        .as_str()
        .unwrap()
        .to_string();
    // Transition must not fabricate duplicate producer events on the successor.
    assert!(
        !events_after_transition.iter().any(|e| {
            e["file"] == later && matches!(e["event"].as_str(), Some("position" | "evidence"))
        }),
        "transition duplicated producer events on successor"
    );

    // Append direct position and keyed evidence on the successor.
    repo.arc(&repo.root)
        .env("ARC_HARNESS", "codex")
        .env("ARC_SESSION", "sess-dave")
        .args([
            "journal",
            "position",
            &later,
            "--actor",
            "dave",
            "--model",
            "model-d",
            "--stance",
            "amend",
            "--ref",
            &pos2,
            "--body-file",
            "-",
        ])
        .write_stdin("Successor follow-up position.\n")
        .assert()
        .success();
    let pos3 = journal_events(&dir)
        .into_iter()
        .rfind(|e| e["event"] == "position" && e["file"] == later)
        .unwrap()["position_id"]
        .as_str()
        .unwrap()
        .to_string();

    repo.arc(&repo.root)
        .env("ARC_HARNESS", "codex")
        .env("ARC_SESSION", "sess-dave")
        .args([
            "journal",
            "evidence",
            &later,
            "--actor",
            "dave",
            "--model",
            "model-d",
            "--source",
            "intake=triage item=42",
            "--item-key",
            "item-42",
            "--title",
            "Keyed successor evidence",
            "--body-file",
            "-",
        ])
        .write_stdin("Keyed evidence on transitioned artifact.\n")
        .assert()
        .success();
    let evd2 = journal_events(&dir)
        .into_iter()
        .rfind(|e| e["event"] == "evidence" && e["file"] == later)
        .unwrap()["evidence_id"]
        .as_str()
        .unwrap()
        .to_string();

    // 1. doctor: completely clean.
    let doctor = json_stdout(repo.arc(&repo.root).args(["journal", "doctor", "--json"]));
    assert_eq!(doctor["problems"], serde_json::json!([]), "{doctor}");

    // 2. show --json: original attribution and clean canonical bodies.
    let shown = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "show", &later, "--json"]),
    );
    let shown_positions = shown["positions"].as_array().unwrap();
    assert_eq!(shown_positions.len(), 3, "{shown}");
    assert_eq!(shown_positions[0]["id"], pos1);
    assert_eq!(shown_positions[0]["actor"], "alice");
    assert_eq!(shown_positions[0]["model"], "model-a");
    assert_eq!(shown_positions[0]["stance"], "against");
    assert_eq!(shown_positions[0]["recorded_by"]["session"], "sess-alice");
    assert_eq!(shown_positions[1]["id"], pos2);
    assert_eq!(shown_positions[1]["actor"], "carol");
    assert_eq!(shown_positions[1]["model"], "model-c");
    assert_eq!(shown_positions[1]["ref"], pos1);
    assert_eq!(shown_positions[1]["recorded_by"]["session"], "sess-carol");
    assert!(
        !shown_positions[1]["body"]
            .as_str()
            .unwrap()
            .contains("Transitioned from"),
        "inherited trailing block should omit generated transition footer: {}",
        shown_positions[1]["body"]
    );
    assert_eq!(shown_positions[2]["id"], pos3);
    assert_eq!(shown_positions[2]["actor"], "dave");
    assert_eq!(shown_positions[2]["recorded_by"]["session"], "sess-dave");

    let shown_evidence = shown["evidence"].as_array().unwrap();
    assert_eq!(shown_evidence.len(), 2, "{shown}");
    assert_eq!(shown_evidence[0]["id"], evd1);
    assert_eq!(shown_evidence[0]["actor"], "bob");
    assert_eq!(shown_evidence[0]["model"], "model-b");
    assert_eq!(shown_evidence[0]["title"], "Field note");
    assert_eq!(shown_evidence[0]["recorded_by"]["session"], "sess-bob");
    assert_eq!(shown_evidence[1]["id"], evd2);
    assert_eq!(shown_evidence[1]["actor"], "dave");

    // 3. discussion --json: agrees with doctor and show identically.
    let disc = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "discussion", &later, "--json"]),
    );
    assert_eq!(disc["unplaced"], 0, "{disc}");
    assert_eq!(disc["detached"], 0, "{disc}");
    assert_eq!(disc["positions"], 3, "{disc}");
    assert_eq!(disc["reply_refs"], 2, "{disc}");
    assert_eq!(disc["stances"]["against"], 1, "{disc}");
    assert_eq!(disc["stances"]["for"], 1, "{disc}");
    assert_eq!(disc["stances"]["amend"], 1, "{disc}");
    assert_eq!(
        disc["participants"],
        serde_json::json!([
            "model-a via codex",
            "model-c via claude",
            "model-d via codex"
        ]),
        "{disc}"
    );
    assert_eq!(disc["rounds"].as_array().unwrap().len(), 3, "{disc}");
    let succ_pos2_rev = disc["convergence"]["last_positions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["position_id"] == pos2)
        .unwrap()["revision"]
        .as_str()
        .unwrap();
    assert_eq!(succ_pos2_rev, pred_pos2_rev, "{disc}");
}

#[test]
fn inherited_entry_blocks_multi_step_hot_and_archived_chains() {
    let repo = Repo::new();
    let step_a = filed_artifact(&repo, "plan", "inherit-chain", "# Chain\n");
    let dir = journal_dir(&repo);

    repo.arc(&repo.root)
        .env("ARC_HARNESS", "codex")
        .env("ARC_SESSION", "sess-a")
        .args([
            "journal",
            "position",
            &step_a,
            "--actor",
            "author-a",
            "--model",
            "model-a",
            "--stance",
            "for",
            "--body-file",
            "-",
        ])
        .write_stdin("Origin position on A.\n")
        .assert()
        .success();
    repo.arc(&repo.root)
        .env("ARC_HARNESS", "codex")
        .env("ARC_SESSION", "sess-a")
        .args([
            "journal",
            "evidence",
            &step_a,
            "--actor",
            "author-a",
            "--model",
            "model-a",
            "--title",
            "Origin evidence",
            "--body-file",
            "-",
        ])
        .write_stdin("Origin evidence on A.\n")
        .assert()
        .success();
    let pos_a = journal_events(&dir)
        .into_iter()
        .find(|e| e["event"] == "position")
        .unwrap()["position_id"]
        .as_str()
        .unwrap()
        .to_string();
    let evd_a = journal_events(&dir)
        .into_iter()
        .find(|e| e["event"] == "evidence")
        .unwrap()["evidence_id"]
        .as_str()
        .unwrap()
        .to_string();

    // A -> B (later)
    repo.arc(&repo.root)
        .args(["journal", "transition", &step_a, "--to", "later"])
        .assert()
        .success();
    let step_b = journal_events(&dir)
        .into_iter()
        .find(|e| e["event"] == "transition" && e["supersedes"] == step_a)
        .unwrap()["file"]
        .as_str()
        .unwrap()
        .to_string();

    repo.arc(&repo.root)
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", "sess-b")
        .args([
            "journal",
            "position",
            &step_b,
            "--actor",
            "author-b",
            "--model",
            "model-b",
            "--stance",
            "amend",
            "--ref",
            &pos_a,
            "--body-file",
            "-",
        ])
        .write_stdin("Middle position on B.\n")
        .assert()
        .success();
    let pos_b = journal_events(&dir)
        .into_iter()
        .rfind(|e| e["event"] == "position" && e["file"] == step_b)
        .unwrap()["position_id"]
        .as_str()
        .unwrap()
        .to_string();

    // B -> C (todo) with no new blocks, then C -> D (discussion): stacks footers on pos_b.
    repo.arc(&repo.root)
        .args(["journal", "transition", &step_b, "--to", "todo"])
        .assert()
        .success();
    let step_c = journal_events(&dir)
        .into_iter()
        .find(|e| e["event"] == "transition" && e["supersedes"] == step_b)
        .unwrap()["file"]
        .as_str()
        .unwrap()
        .to_string();

    repo.arc(&repo.root)
        .args(["journal", "transition", &step_c, "--to", "discussion"])
        .assert()
        .success();
    let step_d = journal_events(&dir)
        .into_iter()
        .find(|e| e["event"] == "transition" && e["supersedes"] == step_c)
        .unwrap()["file"]
        .as_str()
        .unwrap()
        .to_string();

    let assert_chain_clean = |expected_storage: &str| {
        let doctor = json_stdout(repo.arc(&repo.root).args(["journal", "doctor", "--json"]));
        assert_eq!(doctor["problems"], serde_json::json!([]), "{doctor}");

        let shown = json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "show", &step_d, "--json"]),
        );
        let positions = shown["positions"].as_array().unwrap();
        assert_eq!(positions.len(), 2, "{shown}");
        assert_eq!(positions[0]["id"], pos_a);
        assert_eq!(positions[0]["actor"], "author-a");
        assert_eq!(positions[0]["recorded_by"]["session"], "sess-a");
        assert_eq!(positions[1]["id"], pos_b);
        assert_eq!(positions[1]["actor"], "author-b");
        assert_eq!(positions[1]["recorded_by"]["session"], "sess-b");
        assert!(
            !positions[1]["body"]
                .as_str()
                .unwrap()
                .contains("Transitioned from"),
            "{}",
            positions[1]["body"]
        );

        let evidence = shown["evidence"].as_array().unwrap();
        assert_eq!(evidence.len(), 1, "{shown}");
        assert_eq!(evidence[0]["id"], evd_a);
        assert_eq!(evidence[0]["actor"], "author-a");
        assert_eq!(evidence[0]["recorded_by"]["session"], "sess-a");

        let disc =
            json_stdout(
                repo.arc(&repo.root)
                    .args(["journal", "discussion", &step_d, "--json"]),
            );
        assert_eq!(disc["storage"], expected_storage, "{disc}");
        assert_eq!(disc["unplaced"], 0, "{disc}");
        assert_eq!(disc["detached"], 0, "{disc}");
        assert_eq!(disc["positions"], 2, "{disc}");
        assert_eq!(disc["reply_refs"], 1, "{disc}");
        assert_eq!(disc["rounds"].as_array().unwrap().len(), 2, "{disc}");
        assert_eq!(
            disc["participants"],
            serde_json::json!(["model-a via codex", "model-b via claude"]),
            "{disc}"
        );
    };

    // Multi-step hot chain.
    assert_chain_clean("hot");

    // Archive consumed predecessors A, B, C into cold storage while D stays hot.
    repo.arc(&repo.root)
        .args(["journal", "archive", "--consumed"])
        .assert()
        .success();
    assert!(!dir.join(&step_a).exists());
    assert!(!dir.join(&step_b).exists());
    assert!(!dir.join(&step_c).exists());
    assert_chain_clean("hot");

    // Archive D itself so the entire chain is in cold storage.
    repo.arc(&repo.root)
        .args([
            "journal",
            "archive",
            &step_d,
            "--unresolved",
            "--note",
            "parked for test",
        ])
        .assert()
        .success();
    assert!(!dir.join(&step_d).exists());
    assert_chain_clean("archived");
}

#[test]
fn inherited_entry_blocks_negative_controls_gain_no_provenance() {
    // 1. Modified copied position body and modified copied evidence body.
    {
        let repo = Repo::new();
        let src = filed_artifact(&repo, "plan", "neg-modified", "# Modified\n");
        let dir = journal_dir(&repo);
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "codex")
            .env("ARC_SESSION", "sess-orig")
            .args([
                "journal",
                "position",
                &src,
                "--actor",
                "orig",
                "--model",
                "model-orig",
                "--stance",
                "for",
                "--body-file",
                "-",
            ])
            .write_stdin("Exact original position text.\n")
            .assert()
            .success();
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "codex")
            .env("ARC_SESSION", "sess-orig")
            .args([
                "journal",
                "evidence",
                &src,
                "--actor",
                "orig",
                "--model",
                "model-orig",
                "--body-file",
                "-",
            ])
            .write_stdin("Exact original evidence text.\n")
            .assert()
            .success();
        let pos_id = journal_events(&dir)
            .into_iter()
            .find(|e| e["event"] == "position")
            .unwrap()["position_id"]
            .as_str()
            .unwrap()
            .to_string();
        let evd_id = journal_events(&dir)
            .into_iter()
            .find(|e| e["event"] == "evidence")
            .unwrap()["evidence_id"]
            .as_str()
            .unwrap()
            .to_string();

        repo.arc(&repo.root)
            .args(["journal", "transition", &src, "--to", "later"])
            .assert()
            .success();
        let dst = journal_events(&dir)
            .into_iter()
            .find(|e| e["event"] == "transition" && e["supersedes"] == src)
            .unwrap()["file"]
            .as_str()
            .unwrap()
            .to_string();

        let tampered = fs::read_to_string(dir.join(&dst))
            .unwrap()
            .replace("Exact original position text.", "Modified position text.")
            .replace("Exact original evidence text.", "Modified evidence text.");
        fs::write(dir.join(&dst), tampered).unwrap();

        let out = repo
            .arc(&repo.root)
            .args(["journal", "doctor", "--json"])
            .output()
            .unwrap();
        assert!(!out.status.success());
        let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let problems = doc["problems"].as_array().unwrap();
        assert!(
            problems.iter().any(|p| {
                p["code"] == "unrecorded-position-block"
                    && p["detail"] == format!("{dst}: {pos_id}")
            }),
            "{doc}"
        );
        assert!(
            problems.iter().any(|p| {
                p["code"] == "unrecorded-evidence-block"
                    && p["detail"] == format!("{dst}: {evd_id}")
            }),
            "{doc}"
        );

        let shown = json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "show", &dst, "--json"]),
        );
        assert!(shown["positions"][0]["recorded_by"].is_null(), "{shown}");
        assert!(shown["evidence"][0]["recorded_by"].is_null(), "{shown}");

        let disc =
            json_stdout(
                repo.arc(&repo.root)
                    .args(["journal", "discussion", &dst, "--json"]),
            );
        assert_eq!(disc["unplaced"], 1, "{disc}");
        assert_eq!(disc["participants"], serde_json::json!([]), "{disc}");
        assert_eq!(
            disc["convergence"]["next_participant_uncertainty"], "unplaced-positions",
            "{disc}"
        );
    }

    // 2. Fabricated position & evidence IDs in a completed transition successor.
    {
        let repo = Repo::new();
        let src = filed_artifact(&repo, "plan", "neg-fabricated", "# Fabricated\n");
        let dir = journal_dir(&repo);
        repo.arc(&repo.root)
            .args(["journal", "transition", &src, "--to", "later"])
            .assert()
            .success();
        let dst = journal_events(&dir)
            .into_iter()
            .find(|e| e["event"] == "transition" && e["supersedes"] == src)
            .unwrap()["file"]
            .as_str()
            .unwrap()
            .to_string();

        let fake_pos = "pos-01zzzzzzzzzzzzzzzzzzzzzz";
        let fake_evd = "evd-01zzzzzzzzzzzzzzzzzzzzzz";
        let mut body = fs::read_to_string(dir.join(&dst)).unwrap();
        body.push_str(&format!(
            "\n### Position {fake_pos} (forged, 2026-10-01T00:00:00Z)\n\nPosition: for\nFake.\n\n\
             ### Evidence {fake_evd} (forged, 2026-10-01T00:00:00Z)\n\nFake evidence.\n"
        ));
        fs::write(dir.join(&dst), body).unwrap();

        let out = repo
            .arc(&repo.root)
            .args(["journal", "doctor", "--json"])
            .output()
            .unwrap();
        assert!(!out.status.success());
        let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let problems = doc["problems"].as_array().unwrap();
        assert!(
            problems.iter().any(|p| {
                p["code"] == "unrecorded-position-block"
                    && p["detail"] == format!("{dst}: {fake_pos}")
            }),
            "{doc}"
        );
        assert!(
            problems.iter().any(|p| {
                p["code"] == "unrecorded-evidence-block"
                    && p["detail"] == format!("{dst}: {fake_evd}")
            }),
            "{doc}"
        );

        let shown = json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "show", &dst, "--json"]),
        );
        assert!(shown["positions"][0]["recorded_by"].is_null(), "{shown}");
        assert!(shown["evidence"][0]["recorded_by"].is_null(), "{shown}");

        let disc =
            json_stdout(
                repo.arc(&repo.root)
                    .args(["journal", "discussion", &dst, "--json"]),
            );
        assert_eq!(disc["unplaced"], 1, "{disc}");
    }

    // 3. Pending / interrupted transition (successor written with complete bytes,
    //    prepared copy present, source retirement missing).
    {
        let repo = Repo::new();
        let src = filed_artifact(&repo, "plan", "neg-pending", "# Pending\n");
        let dir = journal_dir(&repo);
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "codex")
            .env("ARC_SESSION", "sess-p")
            .args([
                "journal",
                "position",
                &src,
                "--actor",
                "alice",
                "--model",
                "model-a",
                "--stance",
                "amend",
                "--body-file",
                "-",
            ])
            .write_stdin("Pending transition position.\n")
            .assert()
            .success();
        let pos_id = journal_events(&dir)
            .into_iter()
            .find(|e| e["event"] == "position")
            .unwrap()["position_id"]
            .as_str()
            .unwrap()
            .to_string();

        repo.arc(&repo.root)
            .args(["journal", "transition", &src, "--to", "later"])
            .assert()
            .success();
        let mut events = journal_events(&dir);
        let dst = events
            .iter()
            .find(|e| e["event"] == "transition" && e["supersedes"] == src)
            .unwrap()["file"]
            .as_str()
            .unwrap()
            .to_string();
        let complete = fs::read(dir.join(&dst)).unwrap();
        events.retain(|e| !(e["event"] == "consumed" && e["file"] == src));
        fs::write(
            dir.join("events.jsonl"),
            events.iter().map(|e| format!("{e}\n")).collect::<String>(),
        )
        .unwrap();
        fs::create_dir_all(dir.join(".transitions")).unwrap();
        fs::write(dir.join(".transitions").join(&dst), &complete).unwrap();

        let out = repo
            .arc(&repo.root)
            .args(["journal", "doctor", "--json"])
            .output()
            .unwrap();
        assert!(!out.status.success());
        let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let problems = doc["problems"].as_array().unwrap();
        assert!(
            problems
                .iter()
                .any(|p| p["code"] == "incomplete-transition"),
            "{doc}"
        );
        assert!(
            problems.iter().any(|p| {
                p["code"] == "unrecorded-position-block"
                    && p["detail"] == format!("{dst}: {pos_id}")
            }),
            "{doc}"
        );

        let shown = json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "show", &dst, "--json"]),
        );
        assert!(shown["positions"][0]["recorded_by"].is_null(), "{shown}");

        let disc =
            json_stdout(
                repo.arc(&repo.root)
                    .args(["journal", "discussion", &dst, "--json"]),
            );
        assert_eq!(disc["unplaced"], 1, "{disc}");
        assert_eq!(disc["participants"], serde_json::json!([]), "{disc}");
    }

    // 4. Unrelated file copying genuine recorded blocks verbatim.
    {
        let repo = Repo::new();
        let src = filed_artifact(&repo, "plan", "neg-unrelated-src", "# Source\n");
        let other = filed_artifact(&repo, "later", "neg-unrelated-dst", "# Unrelated\n");
        let dir = journal_dir(&repo);
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "codex")
            .env("ARC_SESSION", "sess-u")
            .args([
                "journal",
                "position",
                &src,
                "--actor",
                "alice",
                "--model",
                "model-a",
                "--stance",
                "for",
                "--body-file",
                "-",
            ])
            .write_stdin("Copied into unrelated file.\n")
            .assert()
            .success();
        let pos_id = journal_events(&dir)
            .into_iter()
            .find(|e| e["event"] == "position")
            .unwrap()["position_id"]
            .as_str()
            .unwrap()
            .to_string();

        let src_body = fs::read_to_string(dir.join(&src)).unwrap();
        let block_start = src_body.find("### Position ").unwrap();
        let mut other_body = fs::read_to_string(dir.join(&other)).unwrap();
        other_body.push('\n');
        other_body.push_str(&src_body[block_start..]);
        fs::write(dir.join(&other), other_body).unwrap();

        let out = repo
            .arc(&repo.root)
            .args(["journal", "doctor", "--json"])
            .output()
            .unwrap();
        assert!(!out.status.success());
        let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(
            doc["problems"].as_array().unwrap().iter().any(|p| {
                p["code"] == "unrecorded-position-block"
                    && p["detail"] == format!("{other}: {pos_id}")
            }),
            "{doc}"
        );

        let shown = json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "show", &other, "--json"]),
        );
        assert!(shown["positions"][0]["recorded_by"].is_null(), "{shown}");

        let disc =
            json_stdout(
                repo.arc(&repo.root)
                    .args(["journal", "discussion", &other, "--json"]),
            );
        assert_eq!(disc["unplaced"], 1, "{disc}");
    }

    // 5. Detached genuine event: missing from predecessor breaks inheritance on
    //    successor, and a detached direct event on successor stays flagged.
    {
        let repo = Repo::new();
        let src = filed_artifact(&repo, "plan", "neg-detached", "# Detached\n");
        let dir = journal_dir(&repo);
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "codex")
            .env("ARC_SESSION", "sess-d1")
            .args([
                "journal",
                "position",
                &src,
                "--actor",
                "alice",
                "--model",
                "model-a",
                "--stance",
                "for",
                "--body-file",
                "-",
            ])
            .write_stdin("Removed from predecessor later.\n")
            .assert()
            .success();
        let pos_src = journal_events(&dir)
            .into_iter()
            .find(|e| e["event"] == "position")
            .unwrap()["position_id"]
            .as_str()
            .unwrap()
            .to_string();

        repo.arc(&repo.root)
            .args(["journal", "transition", &src, "--to", "later"])
            .assert()
            .success();
        let dst = journal_events(&dir)
            .into_iter()
            .find(|e| e["event"] == "transition" && e["supersedes"] == src)
            .unwrap()["file"]
            .as_str()
            .unwrap()
            .to_string();

        repo.arc(&repo.root)
            .env("ARC_HARNESS", "claude")
            .env("ARC_SESSION", "sess-d2")
            .args([
                "journal",
                "position",
                &dst,
                "--actor",
                "bob",
                "--model",
                "model-b",
                "--stance",
                "against",
                "--body-file",
                "-",
            ])
            .write_stdin("Removed from successor later.\n")
            .assert()
            .success();
        let pos_dst = journal_events(&dir)
            .into_iter()
            .find(|e| e["event"] == "position" && e["file"] == dst)
            .unwrap()["position_id"]
            .as_str()
            .unwrap()
            .to_string();

        // Strip pos_src from predecessor A (detaching A's event) and strip pos_dst from successor B.
        fs::write(dir.join(&src), "# Detached\n").unwrap();
        let dst_body = fs::read_to_string(dir.join(&dst)).unwrap();
        let pos_dst_start = dst_body.find(&format!("### Position {pos_dst}")).unwrap();
        fs::write(dir.join(&dst), &dst_body[..pos_dst_start]).unwrap();

        let out = repo
            .arc(&repo.root)
            .args(["journal", "doctor", "--json"])
            .output()
            .unwrap();
        assert!(!out.status.success());
        let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let problems = doc["problems"].as_array().unwrap();
        assert!(
            problems.iter().any(|p| {
                p["code"] == "detached-position-event" && p["detail"] == format!("{src}: {pos_src}")
            }),
            "{doc}"
        );
        assert!(
            problems.iter().any(|p| {
                p["code"] == "unrecorded-position-block"
                    && p["detail"] == format!("{dst}: {pos_src}")
            }),
            "{doc}"
        );
        assert!(
            problems.iter().any(|p| {
                p["code"] == "detached-position-event" && p["detail"] == format!("{dst}: {pos_dst}")
            }),
            "{doc}"
        );

        let shown = json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "show", &dst, "--json"]),
        );
        let pos_src_row = shown["positions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == pos_src)
            .unwrap();
        assert!(pos_src_row["recorded_by"].is_null(), "{shown}");
        let pos_dst_row = shown["positions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["id"] == pos_dst)
            .unwrap();
        assert!(pos_dst_row["heading"].is_null(), "{shown}");
        assert!(pos_dst_row["body"].is_null(), "{shown}");

        let disc =
            json_stdout(
                repo.arc(&repo.root)
                    .args(["journal", "discussion", &dst, "--json"]),
            );
        assert_eq!(disc["unplaced"], 1, "{disc}");
        assert_eq!(disc["detached"], 1, "{disc}");
    }
}

#[test]
fn inherited_position_can_be_accepted_and_agrees_across_surfaces() {
    let repo = Repo::new();
    let todo = filed_artifact(&repo, "todo", "inherit-accept", "# Accept inherited\n");
    let dir = journal_dir(&repo);

    repo.arc(&repo.root)
        .env("ARC_HARNESS", "codex")
        .env("ARC_SESSION", "sess-proposer")
        .args([
            "journal",
            "position",
            &todo,
            "--actor",
            "proposer",
            "--model",
            "model-a",
            "--stance",
            "for",
            "--body-file",
            "-",
        ])
        .write_stdin("Adopt strategy X.\n")
        .assert()
        .success();
    let pos1 = journal_events(&dir)
        .into_iter()
        .find(|e| e["event"] == "position")
        .unwrap()["position_id"]
        .as_str()
        .unwrap()
        .to_string();

    repo.arc(&repo.root)
        .args(["journal", "transition", &todo, "--to", "discussion"])
        .assert()
        .success();
    let disc_file = journal_events(&dir)
        .into_iter()
        .find(|e| e["event"] == "transition" && e["supersedes"] == todo)
        .unwrap()["file"]
        .as_str()
        .unwrap()
        .to_string();

    repo.arc(&repo.root)
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", "sess-accepter")
        .args([
            "journal",
            "position",
            &disc_file,
            "--actor",
            "accepter",
            "--model",
            "model-b",
            "--stance",
            "for",
            "--accepts",
            &pos1,
            "--body-file",
            "-",
        ])
        .write_stdin("Agreed with strategy X.\n")
        .assert()
        .success();

    let doctor = json_stdout(repo.arc(&repo.root).args(["journal", "doctor", "--json"]));
    assert_eq!(doctor["problems"], serde_json::json!([]), "{doctor}");

    let disc =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &disc_file, "--json"]),
        );
    assert_eq!(disc["unplaced"], 0, "{disc}");
    assert_eq!(disc["convergence"]["state"], "agreed", "{disc}");
    assert_eq!(
        disc["convergence"]["accepted_position"]["id"], pos1,
        "{disc}"
    );
}

#[test]
fn position_author_stays_visible_when_model_is_missing_and_never_uses_planned_route() {
    use crate::model_resolution::{acting, assistant, prompt, recording};
    use std::os::unix::fs::PermissionsExt;

    let repo = Repo::new();
    // Negative control: a plan artifact naming an explicit planned route.
    let plan_path = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "plan",
                "routed-plan",
                "--planned-by",
                r#"{"harness":"codex","model":"gpt-planned-route#xhigh"}"#,
                "--body-file",
                "-",
            ])
            .write_stdin("# Routed Plan\n\nPlanned executor: codex:gpt-planned-route#xhigh.\n"),
    );
    let plan_file = PathBuf::from(plan_path.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_string();

    // Unfinished Claude subagent withholds lead model attribution.
    let claude_path = recording(
        &repo,
        &[
            prompt("u1", "2026-01-01T10:00:00Z"),
            assistant("a1", "2026-01-01T10:00:01Z", "high"),
        ],
    );
    let subagents = claude_path.with_extension("").join("subagents");
    fs::create_dir_all(&subagents).unwrap();
    fs::write(
        subagents.join("agent-child1.meta.json"),
        serde_json::json!({"agentType": "Explore"}).to_string(),
    )
    .unwrap();
    fs::write(
        subagents.join("agent-child1.jsonl"),
        format!(
            "{}\n",
            serde_json::json!({
                "type": "assistant",
                "uuid": "child-a1",
                "timestamp": "2026-01-01T10:00:02Z",
                "message": {"role": "assistant", "model": "child-m", "content": "working"}
            })
        ),
    )
    .unwrap();

    // 1. Lead position on the plan with missing model due to subagent-activity
    //    and NO declared actor: must show claude/<session> + subagent-activity
    //    and NEVER show the planned route `gpt-planned-route#xhigh`.
    acting(&repo)
        .env_remove("ARC_ACTOR")
        .args([
            "journal",
            "position",
            &plan_file,
            "--stance",
            "for",
            "--body-file",
            "-",
        ])
        .write_stdin("Lead position while subagent is active.\n")
        .assert()
        .success();

    let plan_body = artifact_body(&repo, &plan_file);
    let plan_heading = plan_body
        .lines()
        .find(|line| line.starts_with("### Position "))
        .expect("position heading written");
    assert!(
        plan_heading.contains("claude/") && plan_heading.contains("subagent-activity"),
        "{plan_heading}"
    );
    assert!(
        !plan_heading.contains("gpt-planned-route"),
        "{plan_heading}"
    );

    let plan_disc_json = discussion_summary_json(&repo, &plan_file);
    let plan_participant = plan_disc_json["participants"][0].as_str().unwrap();
    assert!(
        plan_participant.contains("claude/") && plan_participant.contains("subagent-activity"),
        "{plan_disc_json}"
    );
    assert!(
        !plan_participant.contains("gpt-planned-route"),
        "{plan_disc_json}"
    );
    assert_eq!(
        plan_disc_json["rounds"][0]["positions"][0]["model_unavailable"]["kind"],
        "subagent-activity",
        "{plan_disc_json}"
    );
    assert_eq!(
        plan_disc_json["rounds"][0]["positions"][0]["session_resolution"], "corroborated",
        "{plan_disc_json}"
    );

    // 2. Full discussion exercising:
    //    - lead with unreadable recording (lookup-unresolved, path sanitized in heading)
    //    - delegated `--on-behalf-of claude:sess-worker` with missing model
    //    - delegated `--on-behalf-of codex:sess-sub:gpt-6.1-sol#xhigh` (model present;
    //      heading keeps filer identity without mixing harnesses)
    //    - genuinely absent identity (no actor, no harness, no session, no model)
    //    - parked then closed/archived discussion + archived position
    let disc = discussion_fixture(&repo, "missing-model-authors");
    let codex_session = "019f0000-0000-7000-8000-000000000002";
    let codex_home = repo.home.join("codex-state");
    let codex_path = codex_recording(&repo, codex_session, "gpt-fixture");
    fs::set_permissions(&codex_path, fs::Permissions::from_mode(0o000)).unwrap();

    repo.arc(&repo.root)
        .env("ARC_ACTOR", "lead-alice")
        .env("ARC_HARNESS", "codex")
        .env("ARC_SESSION", codex_session)
        .env("CODEX_HOME", &codex_home)
        .args([
            "journal",
            "position",
            &disc,
            "--stance",
            "for",
            "--body-file",
            "-",
        ])
        .write_stdin("Lead with unreadable recording.\n")
        .assert()
        .success();
    fs::set_permissions(&codex_path, fs::Permissions::from_mode(0o644)).unwrap();

    // Delegated missing-model position.
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "lead-alice")
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", "sess-lead")
        .args([
            "journal",
            "position",
            &disc,
            "--on-behalf-of",
            "claude:sess-worker",
            "--stance",
            "amend",
            "--body-file",
            "-",
        ])
        .write_stdin("Delegated worker whose recording is absent.\n")
        .assert()
        .success();

    // Delegated position WITH valid model coordinate; lead is on `claude` while
    // subject is on `codex` — heading must never write `gpt-6.1-sol#xhigh via claude`.
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "lead-alice")
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", "sess-lead")
        .args([
            "journal",
            "position",
            &disc,
            "--on-behalf-of",
            "codex:sess-sub:gpt-6.1-sol#xhigh",
            "--stance",
            "against",
            "--body-file",
            "-",
        ])
        .write_stdin("Delegated codex model.\n")
        .assert()
        .success();

    // Genuinely absent identity (no actor, no harness, no session, no model).
    repo.arc(&repo.root)
        .env_remove("ARC_ACTOR")
        .env_remove("ARC_HARNESS")
        .env_remove("ARC_SESSION")
        .args([
            "journal",
            "position",
            &disc,
            "--stance",
            "for",
            "--body-file",
            "-",
        ])
        .write_stdin("Genuinely absent identity.\n")
        .assert()
        .success();

    let disc_body = artifact_body(&repo, &disc);
    let headings: Vec<&str> = disc_body
        .lines()
        .filter(|line| line.starts_with("### Position "))
        .collect();
    assert_eq!(headings.len(), 4, "{disc_body}");
    assert!(
        headings[0].contains("lead-alice via codex/") && headings[0].contains("lookup-unresolved"),
        "{}",
        headings[0]
    );
    assert!(
        headings[1].contains("claude:sess-worker (filed by lead-alice via claude/sess-lead)"),
        "heading must show represented subject and filer: {}",
        headings[1]
    );
    assert!(
        headings[2]
            .contains("gpt-6.1-sol#xhigh via codex (filed by lead-alice via claude/sess-lead)")
            && !headings[2].contains("gpt-6.1-sol#xhigh via claude"),
        "heading must show subject with subject harness and filer without mixing: {}",
        headings[2]
    );
    assert!(
        headings[3].contains("(unattributed, 20"),
        "absent identity must never collapse to a bare timestamp: {}",
        headings[3]
    );

    // Park/shelve the discussion in cold archive first and verify `journal discussion`
    // keeps all authors visible on a parked discussion.
    repo.arc(&repo.root)
        .args([
            "journal",
            "archive",
            &disc,
            "--unresolved",
            "--note",
            "parked for review",
        ])
        .assert()
        .success();

    let parked_text = stdout(repo.arc(&repo.root).args(["journal", "discussion", &disc]));
    assert!(
        parked_text.contains("lead-alice via codex/"),
        "{parked_text}"
    );
    assert!(parked_text.contains("lookup-unresolved"), "{parked_text}");
    assert!(
        parked_text.contains("claude:sess-worker (filed by lead-alice via claude/sess-lead)"),
        "{parked_text}"
    );
    assert!(
        parked_text.contains("gpt-6.1-sol#xhigh via codex"),
        "{parked_text}"
    );
    assert!(
        parked_text.contains("unattributed (model not recorded)"),
        "{parked_text}"
    );

    // Add an archived position on the parked discussion, then unarchive and close
    // (`consume --outcome done`) to verify closed discussions and resolver identity.
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "archivist")
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", "sess-arch")
        .args([
            "journal",
            "position",
            &disc,
            "--archived",
            "--stance",
            "amend",
            "--body-file",
            "-",
        ])
        .write_stdin("Post-park note.\n")
        .assert()
        .success();

    repo.arc(&repo.root)
        .args(["journal", "unarchive", &disc])
        .assert()
        .success();
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "resolver-bob")
        .env("ARC_HARNESS", "codex")
        .env("ARC_SESSION", "sess-resolver")
        .env("CODEX_HOME", &codex_home)
        .args(["journal", "consume", &disc, "--outcome", "done"])
        .assert()
        .success();

    let closed_text = stdout(repo.arc(&repo.root).args(["journal", "discussion", &disc]));
    assert!(
        closed_text.contains("resolution: done by resolver-bob via codex/sess-resolver"),
        "{closed_text}"
    );
    let closed_json = discussion_summary_json(&repo, &disc);
    let participants: Vec<&str> = closed_json["participants"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(
        participants
            .iter()
            .any(|p| p.contains("archivist via claude/sess-arch") && p.contains("no-recording")),
        "{closed_json}"
    );
}

/// Claim: `journal park` and `journal unpark` move amended discussions,
/// feature-requests, and todos between their home queue tiers and the later
/// tier over the same file, kind, entry IDs, claims, positions, evidence, and
/// history, while interpreting historical `-later.md` artifacts consistently
/// across open, filed, list, catchup, workspace, pins, archive, show,
/// discussion, reconcile, and doctor views.
#[test]
fn park_and_unpark_preserve_file_kind_ids_claims_and_history_across_all_views() {
    use std::collections::BTreeSet;
    let repo = Repo::new();
    // Register the repository in the workspace registry so `workspace backlog`
    // and `workspace report --library` include it.
    repo.arc(&repo.root)
        .args(["begin", "seed-workspace"])
        .assert()
        .success();

    let disc_out = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "ui-stack",
                "--kind",
                "discussion",
                "--body-file",
                "-",
            ])
            .write_stdin("# Reusable UI stack\n\nShould we unify the stack?\n"),
    );
    let disc = Path::new(disc_out.lines().last().unwrap().trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let fr = filed_artifact(
        &repo,
        "feature-request",
        "fast-search",
        "# Fast search\n\nAdd indexed search.\n",
    );
    let todo = filed_artifact(
        &repo,
        "todo",
        "trim-logs",
        "# Trim logs\n\nBound log retention.\n",
    );
    let legacy_later = filed_artifact(
        &repo,
        "later",
        "old-sketch",
        "# Old sketch\n\nFiled as later.\n",
    );

    // Amend the discussion with a position and evidence.
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &disc,
            "--stance",
            "for",
            "--body-file",
            "-",
        ])
        .write_stdin("Unifying saves maintenance.\n")
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["journal", "evidence", &disc, "--body-file", "-"])
        .write_stdin("Measured 3 duplicated modules.\n")
        .assert()
        .success();
    let show_disc_before = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "show", &disc, "--json"]),
    );
    let disc_pos_id = show_disc_before["positions"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let disc_evd_id = show_disc_before["evidence"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(disc_pos_id.starts_with("pos-"), "{show_disc_before}");
    assert!(disc_evd_id.starts_with("evd-"), "{show_disc_before}");

    // Amend the feature-request with a position and evidence.
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &fr,
            "--stance",
            "amend",
            "--body-file",
            "-",
        ])
        .write_stdin("Start with prefix index.\n")
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["journal", "evidence", &fr, "--body-file", "-"])
        .write_stdin("Corpus has 2k files.\n")
        .assert()
        .success();
    let show_fr_before = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "show", &fr, "--json"]),
    );
    let fr_pos_id = show_fr_before["positions"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let fr_evd_id = show_fr_before["evidence"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Claim the todo and attach evidence.
    repo.arc(&repo.root)
        .args(["claim", &todo, "--ttl", "1h"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["journal", "evidence", &todo, "--body-file", "-"])
        .write_stdin("Current logs take 400 MB.\n")
        .assert()
        .success();
    let show_todo_before = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "show", &todo, "--json"]),
    );
    let todo_evd_id = show_todo_before["evidence"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let jdir = journal_dir(&repo);
    let log_path = jdir.join("events.jsonl");
    let before_park_log = fs::read_to_string(&log_path).unwrap();
    let files_before: BTreeSet<String> = fs::read_dir(&jdir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();

    // Dry-run park validates and writes nothing.
    let dry_park = stdout(repo.arc(&repo.root).args([
        "journal",
        "park",
        &disc,
        "--reason",
        "wait for Q4",
        "--dry-run",
    ]));
    assert!(dry_park.contains("would park:"), "{dry_park}");
    assert!(dry_park.contains("nothing written"), "{dry_park}");
    assert_eq!(fs::read_to_string(&log_path).unwrap(), before_park_log);

    // Park discussion (--reason), feature-request (--note alias), and todo (no reason).
    let park_disc_out =
        stdout(
            repo.arc(&repo.root)
                .args(["journal", "park", &disc, "--reason", "wait for Q4"]),
        );
    assert!(
        park_disc_out.contains(&format!("parked: {disc} (prk-")),
        "{park_disc_out}"
    );
    let park_fr_out = stdout(repo.arc(&repo.root).args([
        "journal",
        "park",
        &fr,
        "--note",
        "after indexing refactor",
    ]));
    assert!(
        park_fr_out.contains(&format!("parked: {fr} (prk-")),
        "{park_fr_out}"
    );
    let park_todo_out = stdout(repo.arc(&repo.root).args(["journal", "park", &todo]));
    assert!(
        park_todo_out.contains(&format!("parked: {todo} (prk-")),
        "{park_todo_out}"
    );

    // Strict append-only log, no successor `-later.md` files created.
    let after_park_log = fs::read_to_string(&log_path).unwrap();
    assert!(after_park_log.starts_with(&before_park_log));
    let files_after: BTreeSet<String> = fs::read_dir(&jdir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        files_before, files_after,
        "parking must not create or rename files"
    );

    // 1. `journal open --json` and text: all parked items move to `later`, keeping original kind.
    let open_parked = json_stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    assert!(
        open_parked["open"].as_array().unwrap().is_empty(),
        "{open_parked}"
    );
    assert!(
        open_parked["feature_requests"]
            .as_array()
            .unwrap()
            .is_empty(),
        "{open_parked}"
    );
    let later_rows = open_parked["later"].as_array().unwrap();
    assert_eq!(later_rows.len(), 4, "{open_parked}");
    let find_later = |file: &str| {
        later_rows
            .iter()
            .find(|r| r["file"] == file)
            .unwrap_or_else(|| panic!("missing {file} in later: {open_parked}"))
    };
    assert_eq!(find_later(&disc)["kind"], "discussion");
    assert_eq!(find_later(&disc)["tier"], "later");
    assert_eq!(find_later(&disc)["parked"]["basis"], "event");
    assert_eq!(find_later(&disc)["parked"]["reason"], "wait for Q4");
    assert_eq!(find_later(&fr)["kind"], "feature-request");
    assert_eq!(find_later(&fr)["amendments"], 1);
    assert_eq!(
        find_later(&fr)["parked"]["reason"],
        "after indexing refactor"
    );
    assert_eq!(find_later(&todo)["kind"], "todo");
    assert_eq!(find_later(&todo)["availability"], "occupied");
    assert_eq!(find_later(&todo)["claims"].as_array().unwrap().len(), 1);
    assert_eq!(find_later(&legacy_later)["kind"], "later");
    assert_eq!(find_later(&legacy_later)["parked"]["basis"], "kind");
    assert_eq!(find_later(&legacy_later)["parked"]["park_id"], "kind:later");

    // `--kind` still selects by original kind while preserving the later tier.
    let open_disc_only = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "open",
        "--kind",
        "discussion",
        "--json",
    ]));
    assert!(open_disc_only["open"].as_array().unwrap().is_empty());
    assert_eq!(open_disc_only["later"].as_array().unwrap().len(), 1);
    assert_eq!(open_disc_only["later"][0]["file"], disc);

    let open_text = stdout(repo.arc(&repo.root).args(["journal", "open"]));
    assert!(open_text.contains("parked: wait for Q4"), "{open_text}");

    // 2. `journal filed --json`: all four show `fate: "parked"` and are never stale.
    let filed_parked = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "list", "--filed", "--stale", "0", "--json"]),
    );
    assert_eq!(filed_parked["stale_count"], 0, "{filed_parked}");
    assert_eq!(filed_parked["counts"]["parked"], 4, "{filed_parked}");
    let filed_items: Vec<&serde_json::Value> = filed_parked["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|s| s["items"].as_array().unwrap())
        .collect();
    for file in [&disc, &fr, &todo, &legacy_later] {
        let row = filed_items
            .iter()
            .find(|i| i["file"] == file.as_str())
            .unwrap();
        assert_eq!(row["fate"], "parked", "{row}");
        assert!(row["parked"]["park_id"].is_string(), "{row}");
    }

    // 3. `journal list` and `journal catchup`: surface parked state cleanly.
    let list_text = stdout(repo.arc(&repo.root).args(["journal", "list"]));
    assert!(list_text.contains("[parked: wait for Q4]"), "{list_text}");
    let catchup = json_stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--journal", "--json"]),
    );
    assert!(catchup["journal_tail"]
        .as_array()
        .unwrap()
        .iter()
        .any(|line| line.as_str().unwrap_or_default().contains("parked")));

    // 4. `workspace backlog` and `workspace report --library`: parked items appear in later/parked.
    let backlog =
        json_stdout(
            repo.arc(&repo.root)
                .args(["workspace", "backlog", "--items", "--json"]),
        );
    assert_eq!(backlog["summary"]["open_items"], 0, "{backlog}");
    assert_eq!(backlog["summary"]["later_items"], 4, "{backlog}");
    assert_eq!(backlog["summary"]["feature_requests"], 0, "{backlog}");

    let report =
        json_stdout(
            repo.arc(&repo.root)
                .args(["workspace", "report", "--library", "--json"]),
        );
    let parked_section = report["sections"]["parked"].as_array().unwrap();
    assert_eq!(parked_section.len(), 4, "{report}");
    assert_eq!(
        parked_section.iter().find(|r| r["file"] == disc).unwrap()["kind"],
        "discussion"
    );
    assert_eq!(
        parked_section.iter().find(|r| r["file"] == disc).unwrap()["status"],
        "parked"
    );
    assert_eq!(
        parked_section.iter().find(|r| r["file"] == todo).unwrap()["status"],
        "claimed"
    );
    let lib_rows = report["projects"][0]["library"].as_array().unwrap();
    for file in [&disc, &fr, &todo, &legacy_later] {
        let row = lib_rows
            .iter()
            .find(|r| r["file"] == file.as_str())
            .unwrap();
        assert_eq!(row["parked"], true, "{row}");
    }

    // 5. `journal show --json` and `journal discussion --json`: retain IDs, positions, evidence, and parked info.
    let show_disc = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "show", &disc, "--json"]),
    );
    assert_eq!(show_disc["file"], disc);
    assert_eq!(show_disc["parked"]["reason"], "wait for Q4");
    assert_eq!(show_disc["positions"][0]["id"], disc_pos_id);
    assert_eq!(show_disc["evidence"][0]["id"], disc_evd_id);

    // Argue on the parked discussion while parked (must still work!).
    repo.arc(&repo.root)
        .args([
            "journal",
            "position",
            &disc,
            "--stance",
            "amend",
            "--body-file",
            "-",
        ])
        .write_stdin("Keep theme tokens separate.\n")
        .assert()
        .success();
    let show_disc_mid = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "show", &disc, "--json"]),
    );
    let disc_pos2_id = show_disc_mid["positions"][1]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let disc_view =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &disc, "--json"]),
        );
    assert_eq!(disc_view["positions"], 2, "{disc_view}");
    assert_eq!(disc_view["parked"]["reason"], "wait for Q4", "{disc_view}");
    let disc_text = stdout(repo.arc(&repo.root).args(["journal", "discussion", &disc]));
    assert!(disc_text.contains("parked: wait for Q4"), "{disc_text}");

    // 6. `pins` interaction: pin a parked item -> leaves `open.later`, shows `parked: true` in `pins`;
    // unpin returns it to `open.later`.
    repo.arc(&repo.root)
        .args(["journal", "pin", &fr, "--reason", "reference proposal"])
        .assert()
        .success();
    let pins_json = json_stdout(repo.arc(&repo.root).args(["journal", "pins", "--json"]));
    assert_eq!(pins_json["pins"][0]["file"], fr, "{pins_json}");
    assert_eq!(pins_json["pins"][0]["parked"], true, "{pins_json}");
    let pins_text = stdout(repo.arc(&repo.root).args(["journal", "pins"]));
    assert!(pins_text.contains("parked"), "{pins_text}");
    let open_while_pinned = json_stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    assert!(
        !open_while_pinned["later"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["file"] == fr),
        "pinned parked item must stay out of open.later: {open_while_pinned}"
    );
    repo.arc(&repo.root)
        .args(["journal", "unpin", &fr])
        .assert()
        .success();
    let open_after_unpin = json_stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    assert!(
        open_after_unpin["later"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["file"] == fr),
        "unpinned parked item must return to open.later: {open_after_unpin}"
    );

    // 7. `archive` interaction: ordinary archive refuses unconsumed parked item;
    // `archive --unresolved` works on the parked discussion (kind is still `discussion`!);
    // while archived, `park`/`unpark` refuse; `unarchive` restores it still parked!
    repo.arc(&repo.root)
        .args(["journal", "archive", &todo])
        .assert()
        .failure();
    repo.arc(&repo.root)
        .args([
            "journal",
            "archive",
            &disc,
            "--unresolved",
            "--note",
            "shelving temporarily",
        ])
        .assert()
        .success();
    let unpark_archived = repo
        .arc(&repo.root)
        .args(["journal", "unpark", &disc])
        .output()
        .unwrap();
    assert!(!unpark_archived.status.success());
    assert!(
        String::from_utf8_lossy(&unpark_archived.stderr).contains("is archived"),
        "{unpark_archived:?}"
    );
    repo.arc(&repo.root)
        .args(["journal", "unarchive", &disc])
        .assert()
        .success();
    let open_after_unarchive =
        json_stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    assert!(
        open_after_unarchive["later"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["file"] == disc),
        "unarchived parked discussion must remain parked in later tier"
    );

    // 8. `reconcile --history`: shows parked event as active.
    let hist_parked = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "reconcile",
        &disc,
        "--history",
        "--json",
    ]));
    assert!(
        hist_parked["history"]["artifacts"][&disc]["records"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["event"] == "parked" && r["active"] == true),
        "{hist_parked}"
    );

    // 9. `journal doctor`: zero problems while parked.
    let doc_parked = json_stdout(repo.arc(&repo.root).args(["journal", "doctor", "--json"]));
    assert!(
        doc_parked["problems"].as_array().unwrap().is_empty(),
        "{doc_parked}"
    );

    // 10. Unpark all four (including historical `-later.md`!).
    let dry_unpark = stdout(
        repo.arc(&repo.root)
            .args(["journal", "unpark", &disc, "--dry-run"]),
    );
    assert!(dry_unpark.contains("would unpark:"), "{dry_unpark}");
    assert!(dry_unpark.contains("nothing written"), "{dry_unpark}");

    for (file, expected_tier) in [
        (&disc, "primary"),
        (&fr, "feature-request"),
        (&todo, "primary"),
        (&legacy_later, "primary"),
    ] {
        let out =
            stdout(
                repo.arc(&repo.root)
                    .args(["journal", "unpark", file, "--reason", "ready now"]),
            );
        assert!(
            out.contains(&format!("unparked: {file} -> {expected_tier}")),
            "{out}"
        );
    }

    // Verify restored to exact home tiers (`open` and `feature_requests`), `later` now empty.
    let open_restored = json_stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    assert!(
        open_restored["later"].as_array().unwrap().is_empty(),
        "{open_restored}"
    );
    let open_files: BTreeSet<&str> = open_restored["open"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["file"].as_str().unwrap())
        .collect();
    assert_eq!(
        open_files,
        BTreeSet::from([disc.as_str(), todo.as_str(), legacy_later.as_str()]),
        "{open_restored}"
    );
    assert_eq!(
        open_restored["feature_requests"].as_array().unwrap().len(),
        1
    );
    assert_eq!(open_restored["feature_requests"][0]["file"], fr);
    assert!(open_restored["feature_requests"][0]["parked"].is_null());

    // Original file, kind, entry IDs, positions, evidence, and claims are 100% intact.
    let todo_row = open_restored["open"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["file"] == todo)
        .unwrap();
    assert_eq!(todo_row["kind"], "todo");
    assert_eq!(todo_row["availability"], "occupied");
    assert_eq!(todo_row["claims"].as_array().unwrap().len(), 1);
    assert!(todo_row["parked"].is_null());

    let show_disc_after = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "show", &disc, "--json"]),
    );
    assert!(show_disc_after["parked"].is_null(), "{show_disc_after}");
    assert_eq!(show_disc_after["positions"][0]["id"], disc_pos_id);
    assert_eq!(show_disc_after["positions"][1]["id"], disc_pos2_id);
    assert_eq!(show_disc_after["evidence"][0]["id"], disc_evd_id);

    let show_fr_after = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "show", &fr, "--json"]),
    );
    assert!(show_fr_after["parked"].is_null());
    assert_eq!(show_fr_after["positions"][0]["id"], fr_pos_id);
    assert_eq!(show_fr_after["evidence"][0]["id"], fr_evd_id);

    let show_todo_after = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "show", &todo, "--json"]),
    );
    assert!(show_todo_after["parked"].is_null());
    assert_eq!(show_todo_after["evidence"][0]["id"], todo_evd_id);

    let disc_after =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "discussion", &disc, "--json"]),
        );
    assert!(disc_after["parked"].is_null(), "{disc_after}");
    assert_eq!(disc_after["positions"], 2);

    let hist_unparked = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "reconcile",
        &disc,
        "--history",
        "--json",
    ]));
    let hist_records = hist_unparked["history"]["artifacts"][&disc]["records"]
        .as_array()
        .unwrap();
    assert!(
        hist_records
            .iter()
            .any(|r| r["event"] == "parked" && r["active"] == false),
        "{hist_unparked}"
    );
    assert!(
        hist_records.iter().any(|r| r["event"] == "unparked"
            && r["unparks"]
                .as_str()
                .is_some_and(|id| id.starts_with("prk-"))),
        "{hist_unparked}"
    );

    // Re-park and unpark the historical `-later.md` in rapid succession (same second)
    // and verify distinct `prk-` IDs and clean state transitions.
    let repark_1 = stdout(
        repo.arc(&repo.root)
            .args(["journal", "park", &legacy_later]),
    );
    assert!(repark_1.contains("prk-"), "{repark_1}");
    repo.arc(&repo.root)
        .args(["journal", "unpark", &legacy_later])
        .assert()
        .success();
    let repark_2 = stdout(
        repo.arc(&repo.root)
            .args(["journal", "park", &legacy_later]),
    );
    assert!(repark_2.contains("prk-"), "{repark_2}");
    assert_ne!(
        repark_1, repark_2,
        "repeated parks within one second must get distinct IDs"
    );
    let open_reparked = json_stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    assert_eq!(open_reparked["later"].as_array().unwrap().len(), 1);
    assert_eq!(open_reparked["later"][0]["file"], legacy_later);
    assert_eq!(open_reparked["later"][0]["parked"]["basis"], "event");

    // Global operator journal supports park and unpark too.
    let global_todo = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "--global",
                "todo",
                "global-park-test",
                "--body-file",
                "-",
            ])
            .write_stdin("# Global todo\n\nWork.\n"),
    );
    let global_file = Path::new(global_todo.lines().last().unwrap().trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    repo.arc(&repo.root)
        .args([
            "journal",
            "--global",
            "park",
            &global_file,
            "--reason",
            "later globally",
        ])
        .assert()
        .success();
    let global_open = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "--global", "open", "--json"]),
    );
    assert!(global_open["later"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["file"] == global_file));
    repo.arc(&repo.root)
        .args(["journal", "--global", "unpark", &global_file])
        .assert()
        .success();
    let global_open_after = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "--global", "open", "--json"]),
    );
    assert!(global_open_after["open"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["file"] == global_file));

    let doc_final = json_stdout(repo.arc(&repo.root).args(["journal", "doctor", "--json"]));
    assert!(
        doc_final["problems"].as_array().unwrap().is_empty(),
        "{doc_final}"
    );
}

/// Claim: lifecycle guards prevent reviving consumed items via `unpark`, refuse
/// double `park` / `unpark` on active items / non-actionable kinds, reject stale
/// `--park-id` and concurrent racing transitions cleanly with unchanged state,
/// invalidate the journal projection cache immediately on `park` and `unpark`,
/// and surface dangling/malformed park events in `journal doctor`.
#[test]
fn park_and_unpark_negative_controls_concurrency_and_cache_invalidation() {
    let repo = Repo::new();
    repo.arc(&repo.root)
        .args(["begin", "seed-cache"])
        .assert()
        .success();

    let todo_done = filed_artifact(&repo, "todo", "done-item", "# Done\n\nWork.\n");
    let todo_discarded = filed_artifact(&repo, "todo", "drop-item", "# Drop\n\nWork.\n");
    let later_superseded = filed_artifact(&repo, "later", "old-later", "# Old later\n\nWork.\n");
    let parked_then_done = filed_artifact(
        &repo,
        "todo",
        "park-then-done",
        "# Parked then done\n\nWork.\n",
    );
    let active_todo = filed_artifact(&repo, "todo", "active-item", "# Active\n\nWork.\n");
    let note_file = filed_artifact(&repo, "note", "plain-note", "# Note\n\nReference.\n");
    let jdir = journal_dir(&repo);
    let log_path = jdir.join("events.jsonl");

    // Park `parked_then_done`, then consume all closed test fixtures under distinct outcomes.
    repo.arc(&repo.root)
        .args(["journal", "park", &parked_then_done, "--reason", "hold"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["journal", "consume", &todo_done, "--outcome", "done"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "journal",
            "consume",
            &todo_discarded,
            "--outcome",
            "discarded",
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "journal",
            "consume",
            &later_superseded,
            "--outcome",
            "superseded",
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["journal", "consume", &parked_then_done, "--outcome", "done"])
        .assert()
        .success();
    // Also archive one consumed item to verify consumed check fires even in cold archive.
    repo.arc(&repo.root)
        .args(["journal", "archive", &todo_done])
        .assert()
        .success();

    let snapshot_log = fs::read_to_string(&log_path).unwrap();

    // 1. Prevent revival of consumed items (`done`, `discarded`, `superseded`, parked+done, archived+done).
    for (file, outcome) in [
        (&todo_done, "done"),
        (&todo_discarded, "discarded"),
        (&later_superseded, "superseded"),
        (&parked_then_done, "done"),
    ] {
        let out = repo
            .arc(&repo.root)
            .args(["journal", "unpark", file])
            .output()
            .unwrap();
        assert!(!out.status.success(), "unpark must refuse consumed {file}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            err.contains(&format!("is consumed [{outcome}]")) && err.contains("cannot be unparked"),
            "{file}: {err}"
        );

        let park_out = repo
            .arc(&repo.root)
            .args(["journal", "park", file])
            .output()
            .unwrap();
        assert!(
            !park_out.status.success(),
            "park must refuse consumed {file}"
        );
        let park_err = String::from_utf8_lossy(&park_out.stderr);
        assert!(
            park_err.contains(&format!("is consumed [{outcome}]")),
            "{file}: {park_err}"
        );
    }

    // 2. Refuse unpark on non-parked active item, park on non-actionable note, empty/multiline reason.
    let unpark_active = repo
        .arc(&repo.root)
        .args(["journal", "unpark", &active_todo])
        .output()
        .unwrap();
    assert!(!unpark_active.status.success());
    assert!(
        String::from_utf8_lossy(&unpark_active.stderr).contains("is not parked"),
        "{unpark_active:?}"
    );

    let park_note = repo
        .arc(&repo.root)
        .args(["journal", "park", &note_file])
        .output()
        .unwrap();
    assert!(!park_note.status.success());
    assert!(
        String::from_utf8_lossy(&park_note.stderr).contains("not an actionable item"),
        "{park_note:?}"
    );

    for bad_reason in ["   ", "line1\nline2"] {
        let bad = repo
            .arc(&repo.root)
            .args(["journal", "park", &active_todo, "--reason", bad_reason])
            .output()
            .unwrap();
        assert!(
            !bad.status.success(),
            "reason {bad_reason:?} must be refused"
        );
    }

    // Every refusal above must have left `events.jsonl` byte-identical.
    assert_eq!(fs::read_to_string(&log_path).unwrap(), snapshot_log);

    // 3. Reopening a consumed-while-parked item returns it to the parked (`later`) tier, not `open`.
    repo.arc(&repo.root)
        .args([
            "journal",
            "reopen",
            &parked_then_done,
            "--reason",
            "reopen parked item",
        ])
        .assert()
        .success();
    let open_reopened = json_stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    assert!(
        open_reopened["later"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["file"] == parked_then_done),
        "reopened item that was parked before consumption stays parked: {open_reopened}"
    );
    repo.arc(&repo.root)
        .args(["journal", "unpark", &parked_then_done])
        .assert()
        .success();

    // 4. Double park refused, and stale `--park-id` rejected cleanly.
    let p1_out = stdout(repo.arc(&repo.root).args([
        "journal",
        "park",
        &active_todo,
        "--reason",
        "first park",
    ]));
    let p1_id = p1_out
        .split('(')
        .nth(1)
        .unwrap()
        .trim()
        .trim_end_matches(')')
        .to_string();
    assert!(p1_id.starts_with("prk-"), "{p1_out}");

    let before_double = fs::read_to_string(&log_path).unwrap();
    let double_park = repo
        .arc(&repo.root)
        .args(["journal", "park", &active_todo])
        .output()
        .unwrap();
    assert!(!double_park.status.success());
    assert!(
        String::from_utf8_lossy(&double_park.stderr).contains("is already parked"),
        "{double_park:?}"
    );
    assert_eq!(fs::read_to_string(&log_path).unwrap(), before_double);

    // Unpark p1, re-park as p2, then attempt stale `unpark --park-id p1`.
    repo.arc(&repo.root)
        .args(["journal", "unpark", &active_todo, "--park-id", &p1_id])
        .assert()
        .success();
    let p2_out = stdout(repo.arc(&repo.root).args([
        "journal",
        "park",
        &active_todo,
        "--reason",
        "second park",
    ]));
    let p2_id = p2_out
        .split('(')
        .nth(1)
        .unwrap()
        .trim()
        .trim_end_matches(')')
        .to_string();
    assert_ne!(p1_id, p2_id);

    let before_stale = fs::read_to_string(&log_path).unwrap();
    let stale_unpark = repo
        .arc(&repo.root)
        .args(["journal", "unpark", &active_todo, "--park-id", &p1_id])
        .output()
        .unwrap();
    assert!(!stale_unpark.status.success());
    assert!(
        String::from_utf8_lossy(&stale_unpark.stderr).contains("stale --park-id"),
        "{stale_unpark:?}"
    );
    assert_eq!(fs::read_to_string(&log_path).unwrap(), before_stale);
    repo.arc(&repo.root)
        .args(["journal", "unpark", &active_todo, "--park-id", &p2_id])
        .assert()
        .success();

    // 5. Concurrent racing `park` and concurrent racing `unpark` under `lock_journal_transition`:
    // exactly one racer wins and the other is refused cleanly with zero corruption.
    let race_todo = filed_artifact(&repo, "todo", "race-item", "# Race\n\nWork.\n");
    let barrier = std::sync::Barrier::new(2);
    let park_results: Vec<std::process::Output> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..2)
            .map(|i| {
                let repo_ref = &repo;
                let file_ref = &race_todo;
                let barrier_ref = &barrier;
                scope.spawn(move || {
                    let mut cmd = repo_ref.arc(&repo_ref.root);
                    cmd.args([
                        "journal",
                        "park",
                        file_ref,
                        "--reason",
                        &format!("racer-{i}"),
                    ]);
                    barrier_ref.wait();
                    cmd.output().unwrap()
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let park_wins = park_results.iter().filter(|o| o.status.success()).count();
    let park_losses = park_results.iter().filter(|o| !o.status.success()).count();
    assert_eq!((park_wins, park_losses), (1, 1), "{park_results:?}");
    let park_loser_err = park_results
        .iter()
        .find(|o| !o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stderr).into_owned())
        .unwrap();
    assert!(
        park_loser_err.contains("is already parked"),
        "{park_loser_err}"
    );

    let unpark_barrier = std::sync::Barrier::new(2);
    let unpark_results: Vec<std::process::Output> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..2)
            .map(|_| {
                let repo_ref = &repo;
                let file_ref = &race_todo;
                let barrier_ref = &unpark_barrier;
                scope.spawn(move || {
                    let mut cmd = repo_ref.arc(&repo_ref.root);
                    cmd.args(["journal", "unpark", file_ref]);
                    barrier_ref.wait();
                    cmd.output().unwrap()
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let unpark_wins = unpark_results.iter().filter(|o| o.status.success()).count();
    let unpark_losses = unpark_results
        .iter()
        .filter(|o| !o.status.success())
        .count();
    assert_eq!((unpark_wins, unpark_losses), (1, 1), "{unpark_results:?}");
    let unpark_loser_err = unpark_results
        .iter()
        .find(|o| !o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stderr).into_owned())
        .unwrap();
    assert!(
        unpark_loser_err.contains("is not parked"),
        "{unpark_loser_err}"
    );

    // 6. Projection cache invalidates immediately on `park` and `unpark` (even within one second),
    // and cold vs warm reads match.
    let cache_file = repo.root.join(".git/arc/cache/journal-projection-v1.json");
    let _ = fs::remove_file(&cache_file);
    let open_before_cache = json_stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    assert!(
        cache_file.is_file(),
        "expected projection cache to be populated"
    );
    assert!(open_before_cache["open"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["file"] == active_todo));

    repo.arc(&repo.root)
        .args(["journal", "park", &active_todo, "--reason", "cache-check"])
        .assert()
        .success();
    let open_after_park_1 = json_stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    let open_after_park_2 = json_stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    assert!(
        !open_after_park_1["open"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["file"] == active_todo),
        "cache must invalidate immediately on park: {open_after_park_1}"
    );
    assert!(
        open_after_park_1["later"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["file"] == active_todo && r["parked"]["reason"] == "cache-check"),
        "{open_after_park_1}"
    );
    assert_eq!(
        open_after_park_1["later"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["file"] == active_todo)
            .unwrap()["parked"],
        open_after_park_2["later"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["file"] == active_todo)
            .unwrap()["parked"],
        "warm cached read must preserve parked metadata"
    );

    repo.arc(&repo.root)
        .args(["journal", "unpark", &active_todo])
        .assert()
        .success();
    let open_after_unpark = json_stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    assert!(
        open_after_unpark["open"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["file"] == active_todo && r["parked"].is_null()),
        "cache must invalidate immediately on unpark: {open_after_unpark}"
    );
    assert!(!open_after_unpark["later"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["file"] == active_todo));

    let doc_clean = json_stdout(repo.arc(&repo.root).args(["journal", "doctor", "--json"]));
    assert!(
        doc_clean["problems"].as_array().unwrap().is_empty(),
        "{doc_clean}"
    );

    // 7. Doctor catches dangling `parked` reference and malformed `parked` event.
    let mut raw_log = fs::read_to_string(&log_path).unwrap();
    raw_log.push_str(
        "{\"schema\":\"journal-events/2\",\"ts\":\"2026-10-20T08:00:00Z\",\"topic\":\"ghost\",\"event\":\"parked\",\"file\":\"20261020T080000Z-ghost-todo.md\",\"park_id\":\"prk-01j90000000000000000000000\"}\n",
    );
    raw_log.push_str(
        "{\"schema\":\"journal-events/2\",\"ts\":\"2026-10-20T08:00:01Z\",\"topic\":\"bad\",\"event\":\"parked\",\"file\":\"20261020T080000Z-ghost-todo.md\",\"park_id\":\"not-a-valid-id\"}\n",
    );
    fs::write(&log_path, raw_log).unwrap();
    let doc_bad_out = repo
        .arc(&repo.root)
        .args(["journal", "doctor", "--json"])
        .output()
        .unwrap();
    assert!(!doc_bad_out.status.success(), "{doc_bad_out:?}");
    let doc_bad: serde_json::Value = serde_json::from_slice(&doc_bad_out.stdout).unwrap();
    let codes: Vec<&str> = doc_bad["problems"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|p| p["code"].as_str())
        .collect();
    assert!(codes.contains(&"dangling-artifact-reference"), "{doc_bad}");
    assert!(codes.contains(&"unknown-jsonl-event"), "{doc_bad}");
}

#[test]
fn catchup_surfaces_workbench_activity_on_recent_sessions_and_clears_unfiled() {
    let repo = Repo::new();
    repo.arc(&repo.root)
        .env("ARC_HARNESS", "codex")
        .env("ARC_SESSION", "wb-sess-01")
        .env("ARC_MODEL", "gpt-6.3-astra#xhigh")
        .args([
            "journal",
            "workbench",
            "audit-scratch",
            "--purpose",
            "Compare parser traces",
        ])
        .assert()
        .success();

    let json = json_stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--sessions", "10", "--json"]),
    );
    let session = json["recent_sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["session"] == "wb-sess-01")
        .unwrap_or_else(|| panic!("workbench session missing: {json}"));
    assert_eq!(session["unfiled"], false, "{session}");
    assert_eq!(session["workbench_acts"], 1, "{session}");
    let workbenches = session["workbenches"].as_array().unwrap();
    assert_eq!(workbenches.len(), 1, "{session}");
    let wb_name = workbenches[0].as_str().unwrap();
    assert!(
        wb_name.starts_with("audit-scratch-"),
        "unexpected workbench name: {session}"
    );

    let text = stdout(repo.arc(&repo.root).args(["catchup", "--sessions", "10"]));
    assert!(
        text.contains(&format!("workbench {wb_name}")),
        "expected workbench slug in recent sessions output:\n{text}"
    );
    let session_line = text
        .lines()
        .find(|line| line.contains("wb-sess-"))
        .unwrap_or_else(|| panic!("missing session line:\n{text}"));
    assert!(
        !session_line.contains("[unfiled]"),
        "workbench session must not be marked unfiled: {session_line}"
    );
}

#[test]
fn on_behalf_of_headings_match_subject_and_filer_across_position_and_evidence() {
    let repo = Repo::new();
    let claude = repo.home.join(".claude/projects/-fixture");
    fs::create_dir_all(&claude).unwrap();
    let lead_session = "22222222-3333-4444-5555-666666666666";
    let ts = chrono::Utc::now().to_rfc3339();
    let lead_rec = serde_json::json!({
        "type": "assistant",
        "sessionId": lead_session,
        "cwd": repo.root,
        "timestamp": ts,
        "message": {"role": "assistant", "model": "claude-opus-5-5#high", "content": "lead"}
    });
    fs::write(
        claude.join(format!("{lead_session}.jsonl")),
        format!("{lead_rec}\n"),
    )
    .unwrap();

    let disc = discussion_named(&repo, "behalf-headings", "# Debate\n\n## Positions\n");
    repo.arc(&repo.root)
        .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
        .env("ARC_ACTOR", "lead-alice")
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", lead_session)
        .args([
            "journal",
            "position",
            &disc,
            "--on-behalf-of",
            "codex:sess-sub:gpt-6.3-astra#xhigh",
            "--stance",
            "for",
            "--body-file",
            "-",
        ])
        .write_stdin("Represented codex position.\n")
        .assert()
        .success();

    repo.arc(&repo.root)
        .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
        .env("ARC_ACTOR", "lead-alice")
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", lead_session)
        .args([
            "journal",
            "evidence",
            &disc,
            "--on-behalf-of",
            "codex:sess-sub:gpt-6.3-astra#xhigh",
            "--body-file",
            "-",
        ])
        .write_stdin("Represented codex evidence.\n")
        .assert()
        .success();

    let body = artifact_body(&repo, &disc);
    let pos_heading = body
        .lines()
        .find(|line| line.starts_with("### Position "))
        .unwrap_or_else(|| panic!("missing position heading:\n{body}"));
    let evd_heading = body
        .lines()
        .find(|line| line.starts_with("### Evidence "))
        .unwrap_or_else(|| panic!("missing evidence heading:\n{body}"));

    for heading in [pos_heading, evd_heading] {
        assert!(
            heading.contains(
                "gpt-6.3-astra#xhigh via codex (filed by claude-opus-5-5#high via claude)"
            ),
            "expected subject via subject harness and filer model via filer harness: {heading}"
        );
        assert!(
            !heading.contains("gpt-6.3-astra#xhigh via claude"),
            "must never mix subject model with filer harness: {heading}"
        );
    }
}

#[test]
fn rebind_and_doctor_allow_compatibility_symlink_to_relocated_repo() {
    let repo = Repo::new();
    let old_root = repo.home.join("old-place/demo");
    let new_root = repo.home.join("new-place/demo");
    fs::create_dir_all(&old_root).unwrap();
    git(&old_root, &["init", "-b", "master"]);
    git(&old_root, &["config", "user.name", "Tester"]);
    git(&old_root, &["config", "user.email", "tester@example.test"]);
    fs::write(old_root.join("README.md"), "init\n").unwrap();
    git(&old_root, &["add", "README.md"]);
    git(&old_root, &["commit", "-m", "init"]);

    let old_note = stdout(repo.arc(&old_root).args([
        "journal",
        "todo",
        "keep-history",
        "--title",
        "Keep history",
    ]));
    let old_journal = Path::new(old_note.trim()).parent().unwrap().to_path_buf();

    // Relocate repository and leave a compatibility symlink `old_root -> new_root`.
    fs::create_dir_all(new_root.parent().unwrap()).unwrap();
    fs::rename(&old_root, &new_root).unwrap();
    std::os::unix::fs::symlink(&new_root, &old_root).unwrap();

    // `journal doctor` from `new_root` detects the split journal across the
    // compatibility symlink.
    let doctor_json = json_stdout(repo.arc(&new_root).args(["journal", "doctor", "--json"]));
    assert!(
        doctor_json
            .to_string()
            .contains(&old_journal.display().to_string()),
        "expected split journal candidate in doctor output:\n{doctor_json}"
    );

    // `journal rebind` adopts the old journal cleanly across the compatibility
    // symlink.
    let rebind_out =
        stdout(
            repo.arc(&new_root)
                .args(["journal", "rebind", old_journal.to_str().unwrap()]),
        );
    assert!(rebind_out.contains("rebound:"), "{rebind_out}");
    let open_after = stdout(repo.arc(&new_root).args(["journal", "open"]));
    assert!(open_after.contains("keep-history"), "{open_after}");

    // Negative control: a genuinely separate live repository's journal is still
    // refused by `rebind`.
    let other_root = repo.home.join("other-place/other");
    fs::create_dir_all(&other_root).unwrap();
    git(&other_root, &["init", "-b", "master"]);
    git(&other_root, &["config", "user.name", "Tester"]);
    git(
        &other_root,
        &["config", "user.email", "tester@example.test"],
    );
    fs::write(other_root.join("README.md"), "other\n").unwrap();
    git(&other_root, &["add", "README.md"]);
    git(&other_root, &["commit", "-m", "init"]);
    let other_note = stdout(repo.arc(&other_root).args([
        "journal",
        "todo",
        "other-work",
        "--title",
        "Other work",
    ]));
    let other_journal = Path::new(other_note.trim()).parent().unwrap().to_path_buf();

    let empty_root = repo.home.join("empty-place/empty");
    fs::create_dir_all(&empty_root).unwrap();
    git(&empty_root, &["init", "-b", "master"]);
    git(&empty_root, &["config", "user.name", "Tester"]);
    git(
        &empty_root,
        &["config", "user.email", "tester@example.test"],
    );
    fs::write(empty_root.join("README.md"), "empty\n").unwrap();
    git(&empty_root, &["add", "README.md"]);
    git(&empty_root, &["commit", "-m", "init"]);

    repo.arc(&empty_root)
        .args(["journal", "rebind", other_journal.to_str().unwrap()])
        .assert()
        .failure()
        .stderr(predicates::str::contains("which still exists"));
}

#[test]
fn scaffolded_discussion_hoists_leading_supersedes_line_above_template() {
    let repo = Repo::new();

    // Case 1: leading `> supersedes` without an authored H1 stays above the
    // scaffold (never buried under `## The question`).
    let no_h1 = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "revisit-cache",
                "--kind",
                "discussion",
                "--body-file",
                "-",
            ])
            .write_stdin(
                "> supersedes 20260101T000000Z-old-discussion.md: new latency data\n\nBody question.\n",
            ),
    );
    let no_h1_text = fs::read_to_string(no_h1.trim()).unwrap();
    let sup_pos = no_h1_text
        .find("> supersedes 20260101T000000Z-old-discussion.md: new latency data")
        .expect("supersedes line missing");
    let question_pos = no_h1_text
        .find("## The question")
        .expect("scaffold heading missing");
    let body_pos = no_h1_text.find("Body question.").expect("body missing");
    assert!(
        sup_pos < question_pos && question_pos < body_pos,
        "supersedes must sit above scaffold while body sits under ## The question:\n{no_h1_text}"
    );

    // Case 2: `# H1` followed by `> supersedes` keeps `# H1` on line 1 and
    // hoists `> supersedes` directly beneath it, above the template.
    let h1_then_sup = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "note",
                "revisit-order",
                "--kind",
                "discussion",
                "--body-file",
                "-",
            ])
            .write_stdin(
                "# Revisit order\n\n> supersedes 20260101T000000Z-old-discussion.md: updated facts\n\nQuestion text.\n",
            ),
    );
    let h1_then_sup_text = fs::read_to_string(h1_then_sup.trim()).unwrap();
    assert!(
        h1_then_sup_text.starts_with(
            "# Revisit order\n\n> supersedes 20260101T000000Z-old-discussion.md: updated facts\n\n> "
        ),
        "{h1_then_sup_text}"
    );
    assert_eq!(
        h1_then_sup_text
            .lines()
            .filter(|line| line.starts_with("# "))
            .count(),
        1,
        "{h1_then_sup_text}"
    );

    // Case 3: `> supersedes` on line 1 followed by `# H1` keeps `> supersedes`
    // on line 1 and does not derive a duplicate H1.
    let sup_then_h1 = repo
        .arc(&repo.root)
        .args([
            "journal",
            "note",
            "revisit-first",
            "--kind",
            "discussion",
            "--body-file",
            "-",
        ])
        .write_stdin(
            "> supersedes 20260101T000000Z-old-discussion.md: fresh measurements\n\n# Fresh take\n\nBody details.\n",
        )
        .assert()
        .success();
    let sup_then_h1_stderr = String::from_utf8_lossy(&sup_then_h1.get_output().stderr);
    assert!(
        !sup_then_h1_stderr.contains("heading derived"),
        "{sup_then_h1_stderr}"
    );
    let sup_then_h1_path = String::from_utf8_lossy(&sup_then_h1.get_output().stdout);
    let sup_then_h1_text = fs::read_to_string(sup_then_h1_path.trim()).unwrap();
    assert!(
        sup_then_h1_text.starts_with(
            "> supersedes 20260101T000000Z-old-discussion.md: fresh measurements\n\n# Fresh take\n\n> "
        ),
        "{sup_then_h1_text}"
    );
    assert_eq!(
        sup_then_h1_text
            .lines()
            .filter(|line| line.starts_with("# "))
            .count(),
        1,
        "{sup_then_h1_text}"
    );

    // `arc journal discussion --help` points authors to `journal note --kind discussion`.
    let help = stdout(
        repo.arc(&repo.root)
            .args(["journal", "discussion", "--help"]),
    );
    assert!(
        help.contains("arc journal note <topic> --kind discussion"),
        "{help}"
    );
}

#[test]
fn conclusion_advises_open_same_topic_plan_and_surfaces_closure_hints() {
    let repo = Repo::new();
    let plan = plan_named(&repo, "migration");
    promoted_change(&repo, "mig-one", &plan);
    repo.arc(&repo.root)
        .args(["land", "mig-one"])
        .assert()
        .success();

    // Open plan with all linked changes closed surfaces the closure hint in
    // both `journal open` and `catchup` preview.
    let open_before_conc = stdout(repo.arc(&repo.root).args(["journal", "open"]));
    assert!(
        open_before_conc
            .contains("[all linked changes closed; arc journal conclusion migration / consume]"),
        "{open_before_conc}"
    );
    let catchup_before_conc = stdout(repo.arc(&repo.root).args(["catchup", "--sessions", "0"]));
    assert!(
        catchup_before_conc
            .contains("[all linked changes closed; arc journal conclusion migration / consume]"),
        "{catchup_before_conc}"
    );

    // Filing a same-topic conclusion prints an advisory naming the open plan
    // and exact consume command.
    let conc_out = repo
        .arc(&repo.root)
        .args([
            "journal",
            "conclusion",
            "migration",
            "--title",
            "Migration done",
        ])
        .assert()
        .success()
        .get_output()
        .clone();
    let conc_path = String::from_utf8_lossy(&conc_out.stdout);
    let conc_file = Path::new(conc_path.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let conc_stderr = String::from_utf8_lossy(&conc_out.stderr);
    assert!(
        conc_stderr.contains(&format!(
            "advice: open plan {plan} shares topic migration; close it with `arc journal consume {plan} --outcome done --decision {conc_file}`"
        )),
        "expected same-topic plan advisory on stderr:\n{conc_stderr}"
    );

    // Both cold and warm projection reads expose `concluded_by` in JSON and
    // annotate the open plan in `journal open` and `catchup`.
    for pass in ["cold", "warm"] {
        let row = open_row(&repo, &plan);
        assert_eq!(row["concluded_by"], conc_file, "{pass}: {row}");
        let open_text = stdout(repo.arc(&repo.root).args(["journal", "open"]));
        assert!(
            open_text.contains(&format!(
                "[concluded: {conc_file}; arc journal consume {plan} --outcome done --decision {conc_file}]"
            )),
            "{pass}: {open_text}"
        );
        let catchup_text = stdout(repo.arc(&repo.root).args(["catchup", "--sessions", "0"]));
        assert!(
            catchup_text.contains(&format!(
                "[concluded: {conc_file}; arc journal consume {plan} --outcome done --decision {conc_file}]"
            )),
            "{pass}: {catchup_text}"
        );
    }

    // Closing the last promoted change of an already-consumed plan does NOT
    // emit the stale consume advisory.
    let late_plan = plan_named(&repo, "late-wave");
    promoted_change(&repo, "late-one", &late_plan);
    promoted_change(&repo, "late-two", &late_plan);
    repo.arc(&repo.root)
        .args(["land", "late-one"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["journal", "consume", &late_plan, "--outcome", "done"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["land", "--shape", "no-ff", "late-two"])
        .assert()
        .success()
        .stderr(predicates::str::contains("every promotion").not())
        .stderr(predicates::str::contains("arc journal consume").not());
}

#[test]
fn journal_discussion_dispatches_by_argument_shape_and_enforces_i12() {
    let repo = Repo::new();
    let dir = PathBuf::from(stdout(repo.arc(&repo.root).args(["journal", "dir"])).trim());

    // Create mode: topic slug without `.md` opens a discussion with default scaffold.
    let created = stdout(
        repo.arc(&repo.root)
            .args(["journal", "discussion", "shape-debate", "--body-file", "-"])
            .write_stdin("# Shape debate\n\nShould we split it?\n"),
    );
    let created_path = PathBuf::from(created.trim());
    let created_file = created_path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(
        created_file.ends_with("-shape-debate-discussion.md"),
        "{created_file}"
    );
    let body = fs::read_to_string(&created_path).unwrap();
    assert!(body.contains("## The question"), "{body}");
    assert!(body.contains("## Positions"), "{body}");
    assert!(body.contains("Should we split it?"), "{body}");

    // Create mode supports --no-scaffold, --title, --source, --item-key, --attach, and --spool.
    let spec = "harness=test session=sess-disc ts=2026-12-20T12:00:00Z";
    let png = repo.home.join("tiny.png");
    fs::write(
        &png,
        [
            0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1f, 0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9c, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
        ],
    )
    .unwrap();
    let sourced = stdout(
        repo.arc(&repo.root)
            .args([
                "journal",
                "discussion",
                "sourced-debate",
                "--title",
                "Sourced debate",
                "--no-scaffold",
                "--source",
                spec,
                "--item-key",
                "disc-1",
                "--attach",
            ])
            .arg(&png),
    );
    let sourced_file = Path::new(sourced.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let sourced_body = fs::read_to_string(sourced.trim()).unwrap();
    assert!(
        sourced_body.starts_with("# Sourced debate\n"),
        "{sourced_body}"
    );
    assert!(!sourced_body.contains("## Positions"), "{sourced_body}");
    assert!(sourced_body.contains("attachments/"), "{sourced_body}");

    let repeat = stdout(repo.arc(&repo.root).args([
        "journal",
        "discussion",
        "sourced-debate",
        "--title",
        "Sourced debate",
        "--source",
        spec,
        "--item-key",
        "disc-1",
    ]));
    assert!(repeat.contains(&sourced_file), "{repeat}");
    assert!(repeat.contains("existing:"), "{repeat}");

    let spooled = repo
        .arc(&repo.root)
        .args([
            "journal",
            "discussion",
            "spooled-debate",
            "--title",
            "Spooled debate",
            "--spool",
        ])
        .assert()
        .success()
        .get_output()
        .clone();
    let spooled_out = String::from_utf8_lossy(&spooled.stdout);
    let spooled_err = String::from_utf8_lossy(&spooled.stderr);
    assert!(
        spooled_out.contains("spool") || spooled_err.contains("spool"),
        "expected spool message:\nstdout={spooled_out}\nstderr={spooled_err}"
    );
    let spool_list = stdout(repo.arc(&repo.root).args(["journal", "spool"]));
    assert!(spool_list.contains("spooled-debate"), "{spool_list}");

    // Create mode refuses --json with exit 2.
    repo.arc(&repo.root)
        .args([
            "journal",
            "discussion",
            "json-debate",
            "--title",
            "No JSON",
            "--json",
        ])
        .assert()
        .code(2)
        .stderr(predicates::str::contains("does not accept --json"));

    // Read mode works inside the journal directory; create mode refuses there.
    let inside_summary = stdout(
        repo.arc(&dir)
            .args(["journal", "discussion", &created_file]),
    );
    assert!(inside_summary.contains(&created_file), "{inside_summary}");
    repo.arc(&dir)
        .args([
            "journal",
            "discussion",
            "inside-debate",
            "--title",
            "Refuse",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("project checkout"));

    // I12: without an actor, reading `.md` succeeds while creating `<topic>` refuses.
    git(&repo.root, &["config", "--unset", "user.name"]);
    let before_count = fs::read_dir(&dir).unwrap().count();
    let refusal = super::absent_actor::without_actor(&repo, &repo.root)
        .args([
            "journal",
            "discussion",
            "no-actor-debate",
            "--title",
            "Blocked",
        ])
        .assert()
        .failure()
        .get_output()
        .stderr
        .clone();
    let refusal = String::from_utf8_lossy(&refusal);
    assert!(refusal.contains("ARC_ACTOR"), "{refusal}");
    assert_eq!(fs::read_dir(&dir).unwrap().count(), before_count);

    let summary_text = stdout(super::absent_actor::without_actor(&repo, &repo.root).args([
        "journal",
        "discussion",
        &created_file,
    ]));
    assert!(summary_text.contains(&created_file), "{summary_text}");
    let summary_json = json_stdout(super::absent_actor::without_actor(&repo, &repo.root).args([
        "journal",
        "discussion",
        &created_file,
        "--json",
    ]));
    assert_eq!(summary_json["file"], created_file);
    assert_eq!(summary_json["topic"], "shape-debate");

    // Summary mode refuses write-only flags with exit 2 (with or without actor).
    let write_cases: Vec<(Vec<String>, &str)> = vec![
        (vec!["--title".into(), "X".into()], "--title"),
        (vec!["--body-file".into(), "-".into()], "--body-file"),
        (vec!["--scaffold".into(), "bounded".into()], "--scaffold"),
        (vec!["--no-scaffold".into()], "--no-scaffold"),
        (vec!["--source".into(), spec.into()], "--source"),
        (
            vec![
                "--source".into(),
                spec.into(),
                "--item-key".into(),
                "k".into(),
            ],
            "--item-key",
        ),
        (vec!["--spool".into()], "--spool"),
        (vec!["--no-planner".into()], "--no-planner"),
        (
            vec!["--planned-by".into(), r#"{"actor":"a"}"#.into()],
            "--planned-by",
        ),
        (
            vec!["--attach".into(), png.display().to_string()],
            "--attach",
        ),
    ];
    for (extra, expected_flag) in write_cases {
        let mut args = vec![
            "journal".to_string(),
            "discussion".into(),
            created_file.clone(),
        ];
        args.extend(extra);
        super::absent_actor::without_actor(&repo, &repo.root)
            .args(&args)
            .assert()
            .code(2)
            .stderr(predicates::str::contains(expected_flag));
        repo.arc(&repo.root)
            .args(&args)
            .assert()
            .code(2)
            .stderr(predicates::str::contains(expected_flag));
    }
}

#[test]
fn journal_note_kind_parity_for_later_incident_review_and_log_stays_separate() {
    let repo = Repo::new();
    let dir = PathBuf::from(stdout(repo.arc(&repo.root).args(["journal", "dir"])).trim());
    let spec = "harness=test session=sess-kind ts=2026-12-20T12:00:00Z";
    let png = repo.home.join("kind.png");
    fs::write(
        &png,
        [
            0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1f, 0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9c, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
        ],
    )
    .unwrap();

    for kind in ["later", "incident", "review"] {
        let note_topic = format!("via-note-{kind}");
        let direct_topic = format!("via-verb-{kind}");
        let via_note = stdout(
            repo.arc(&repo.root)
                .args([
                    "journal",
                    "note",
                    &note_topic,
                    "--kind",
                    kind,
                    "--title",
                    "Shared title",
                    "--body-file",
                    "-",
                    "--source",
                    spec,
                    "--item-key",
                    &format!("note-{kind}"),
                    "--attach",
                ])
                .arg(&png)
                .write_stdin("Body content\n"),
        );
        let via_verb = repo
            .arc(&repo.root)
            .args([
                "journal",
                kind,
                &direct_topic,
                "--title",
                "Shared title",
                "--body-file",
                "-",
                "--source",
                spec,
                "--item-key",
                &format!("verb-{kind}"),
                "--attach",
            ])
            .arg(&png)
            .write_stdin("Body content\n")
            .output()
            .unwrap();
        assert_eq!(via_verb.status.code(), Some(2), "{via_verb:?}");
        assert!(
            String::from_utf8_lossy(&via_verb.stderr)
                .contains(&format!("arc journal note --kind {kind}")),
            "{via_verb:?}"
        );
        let note_path = PathBuf::from(via_note.trim());
        assert!(note_path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .ends_with(&format!("-{note_topic}-{kind}.md")));
        assert!(note_path.is_file(), "{note_path:?}");

        let spooled = stdout(repo.arc(&repo.root).args([
            "journal",
            "note",
            &format!("spooled-{kind}"),
            "--kind",
            kind,
            "--title",
            "Spooled",
            "--spool",
        ]));
        assert!(spooled.contains("spool") || !spooled.is_empty());
        let spool_queue = stdout(repo.arc(&repo.root).args(["journal", "spool"]));
        assert!(
            spool_queue.contains(&format!("spooled-{kind}")),
            "{spool_queue}"
        );
    }

    // `log` is a distinct log-only event contract, not a file artifact kind in `JournalKind`.
    let before_files = fs::read_dir(&dir).unwrap().count();
    repo.arc(&repo.root)
        .args([
            "journal",
            "note",
            "log-check",
            "--kind",
            "log",
            "--title",
            "Not a note kind",
        ])
        .assert()
        .failure();
    repo.arc(&repo.root)
        .args([
            "journal",
            "log",
            "log-check",
            "no action needed",
            "--source",
            spec,
            "--item-key",
            "log-1",
            "--outcome",
            "no-action",
        ])
        .assert()
        .success();
    // Only events.jsonl may be created; no `log-check` artifact file is written.
    let log_artifacts: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains("log-check"))
        .collect();
    assert!(log_artifacts.is_empty(), "{log_artifacts:?}");
    assert!(fs::read_dir(&dir).unwrap().count() >= before_files);
}

#[test]
fn journal_show_latest_matches_latest_and_requires_latest_for_kind() {
    let repo = Repo::new();
    let (_dir, old_note) = journal_artifact(&repo, "tail-topic", "note", "# Old note\n\nfirst\n");
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let (_dir, new_note) = journal_artifact(&repo, "tail-topic", "note", "# New note\n\nsecond\n");
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let (_dir, new_plan) = journal_artifact(&repo, "tail-topic", "plan", "# New plan\n\nthird\n");

    let (_dir, cold_only) =
        journal_artifact(&repo, "cold-topic", "note", "# Cold note\n\narchived\n");
    repo.arc(&repo.root)
        .args(["journal", "consume", &cold_only, "--outcome", "done"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["journal", "archive", &cold_only])
        .assert()
        .success();

    // Hot beats cold, and `--kind` narrows resolution.
    assert!(!stdout(
        repo.arc(&repo.root)
            .args(["journal", "show", "--latest", "tail-topic"])
    )
    .is_empty());
    let plan_json = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "show",
        "--latest",
        "tail-topic",
        "--json",
    ]));
    assert_eq!(plan_json["schema"], "arc-journal-latest/1");
    assert_eq!(plan_json["file"], new_plan);

    let note_text = stdout(repo.arc(&repo.root).args([
        "journal",
        "show",
        "--latest",
        "tail-topic",
        "--kind",
        "note",
    ]));
    assert!(
        note_text.contains("second") && !note_text.contains("first"),
        "{note_text}"
    );
    assert_ne!(old_note, new_note);

    let cold_json = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "show",
        "--latest",
        "cold-topic",
        "--json",
    ]));
    assert_eq!(cold_json["storage"], "cold");
    assert_eq!(cold_json["file"], cold_only);

    // `--kind` without `--latest` refuses with exit 2.
    repo.arc(&repo.root)
        .args(["journal", "show", "tail-topic", "--kind", "note"])
        .assert()
        .code(2)
        .stderr(predicates::str::contains("--latest"));
}

#[test]
fn journal_list_filters_match_memories_filed_and_inventory() {
    let repo = Repo::new();
    let live_mem = Path::new(
        stdout(repo.arc(&repo.root).args([
            "journal",
            "memory",
            "keep-fact",
            "--title",
            "Keep fact",
        ]))
        .trim(),
    )
    .file_name()
    .unwrap()
    .to_string_lossy()
    .into_owned();
    let done_mem = Path::new(
        stdout(
            repo.arc(&repo.root)
                .args(["journal", "memory", "old-fact", "--title", "Old fact"]),
        )
        .trim(),
    )
    .file_name()
    .unwrap()
    .to_string_lossy()
    .into_owned();
    repo.arc(&repo.root)
        .args(["journal", "consume", &done_mem, "--outcome", "done"])
        .assert()
        .success();

    let (_dir, arch_note) = journal_artifact(&repo, "archived-item", "note", "# Archived note\n");
    repo.arc(&repo.root)
        .args(["journal", "consume", &arch_note, "--outcome", "done"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["journal", "archive", &arch_note])
        .assert()
        .success();

    let todo_file = Path::new(
        stdout(
            repo.arc(&repo.root)
                .env("ARC_SESSION", "sess-writer-a")
                .args(["journal", "todo", "work-item", "--title", "Work item"]),
        )
        .trim(),
    )
    .file_name()
    .unwrap()
    .to_string_lossy()
    .into_owned();

    // `--kind memory --active` excludes consumed memories; plain `--kind memory` keeps them.
    let mem_active_json = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "list", "--kind", "memory", "--active", "--json"]),
    );
    let mem_active_files: Vec<_> = mem_active_json["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["file"].as_str().unwrap())
        .collect();
    assert_eq!(mem_active_files, vec![live_mem.as_str()]);

    let mem_all_json = json_stdout(
        repo.arc(&repo.root)
            .args(["journal", "list", "--kind", "memory", "--json"]),
    );
    let mem_all_files: Vec<_> = mem_all_json["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["file"].as_str().unwrap())
        .collect();
    assert!(mem_all_files.contains(&live_mem.as_str()));
    assert!(mem_all_files.contains(&done_mem.as_str()));

    let mem_active_text = stdout(
        repo.arc(&repo.root)
            .args(["journal", "list", "--kind", "memory", "--active"]),
    );
    assert!(mem_active_text.contains(&live_mem));
    assert!(!mem_active_text.contains(&done_mem));

    // `--archived` lists cold archive artifacts only.
    let arch_json =
        json_stdout(
            repo.arc(&repo.root)
                .args(["journal", "list", "--archived", "--json"]),
        );
    let arch_files: Vec<_> = arch_json["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["file"].as_str().unwrap())
        .collect();
    assert_eq!(arch_files, vec![arch_note.as_str()]);
    let arch_text = stdout(repo.arc(&repo.root).args(["journal", "list", "--archived"]));
    assert!(
        arch_text.contains("archived artifacts (newest first):"),
        "{arch_text}"
    );
    assert!(arch_text.contains(&arch_note), "{arch_text}");

    // Ambient ARC_SESSION does not restrict `list` or `list --filed`.
    let filed_all_text = stdout(
        repo.arc(&repo.root)
            .env("ARC_SESSION", "sess-unrelated")
            .args(["journal", "list", "--filed", "--stale", "7"]),
    );
    assert!(filed_all_text.contains(&todo_file), "{filed_all_text}");
    let filed_all_json = json_stdout(
        repo.arc(&repo.root)
            .env("ARC_SESSION", "sess-unrelated")
            .args(["journal", "list", "--filed", "--stale", "7", "--json"]),
    );
    assert_eq!(filed_all_json["schema"], "arc-journal-filed/1");
    assert!(filed_all_json.to_string().contains(&todo_file));
    let filed_sess_json = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "list",
        "--filed",
        "--session",
        "sess-writer-a",
        "--json",
    ]));
    assert_eq!(filed_sess_json["sessions"].as_array().unwrap().len(), 1);

    // `--inventory`, `--file`, `--archived`, and `--kind` filter inventory output.
    let inv_list_json = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "list",
        "--inventory",
        "--kind",
        "todo",
        "--json",
    ]));
    assert_eq!(inv_list_json["schema"], "arc-journal-inventory/6");
    assert_eq!(inv_list_json["items"][0]["file"], todo_file);

    let inv_file_json = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "list",
        "--inventory",
        "--file",
        &todo_file,
        "--json",
    ]));
    assert_eq!(inv_file_json["items"][0]["file"], todo_file);
    let inv_file_text =
        stdout(
            repo.arc(&repo.root)
                .args(["journal", "list", "--inventory", "--file", &todo_file]),
        );
    assert!(inv_file_text.contains(&todo_file), "{inv_file_text}");

    let inv_arch_json = json_stdout(repo.arc(&repo.root).args([
        "journal",
        "list",
        "--inventory",
        "--archived",
        "--json",
    ]));
    assert_eq!(inv_arch_json["schema"], "arc-journal-inventory/6");
    assert!(
        inv_arch_json["items"].as_array().unwrap().is_empty(),
        "{inv_arch_json}"
    );

    // Invalid flag combinations fail cleanly with exit 2.
    repo.arc(&repo.root)
        .args(["journal", "list", "--session", "sess-writer-a"])
        .assert()
        .code(2)
        .stderr(predicates::str::contains("--session requires --filed"));
    repo.arc(&repo.root)
        .args(["journal", "list", "--file", &todo_file])
        .assert()
        .code(2);
    repo.arc(&repo.root)
        .args(["journal", "list", "--filed", "--inventory"])
        .assert()
        .code(2);
}

/// Claim: `arc journal handoff --derive --release-claims` releases every live
/// claim held by the acting session on open ledger changes and open journal
/// artifacts (with outcome `paused`), leaves other sessions' claims untouched,
/// and succeeds with `released claims: none` when zero claims are held.
#[test]
fn journal_handoff_release_claims_releases_only_acting_session_claims() {
    let repo = Repo::new();
    let body = repo.home.join("handoff-release.md");
    fs::write(&body, "stopping midstream\n").unwrap();

    let chg_a = opened_change_id(&stdout(repo.arc(&repo.root).args(["begin", "rel-a"])));
    let chg_b = opened_change_id(&stdout(repo.arc(&repo.root).args(["begin", "rel-b"])));

    let todo_a_path = PathBuf::from(
        stdout(repo.arc(&repo.root).args([
            "journal",
            "todo",
            "rel-todo-a",
            "--body-file",
            body.to_str().unwrap(),
        ]))
        .trim()
        .to_string(),
    );
    let todo_b_path = PathBuf::from(
        stdout(repo.arc(&repo.root).args([
            "journal",
            "todo",
            "rel-todo-b",
            "--body-file",
            body.to_str().unwrap(),
        ]))
        .trim()
        .to_string(),
    );
    let todo_a = todo_a_path
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let todo_b = todo_b_path
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    // Session A claims chg_a and todo_a; Session B (same actor, different session)
    // claims chg_b and todo_b.
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "alice")
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", "sess-a")
        .args(["claim", &chg_a])
        .assert()
        .success();
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "alice")
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", "sess-a")
        .args(["claim", &todo_a])
        .assert()
        .success();
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "alice")
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", "sess-b")
        .args(["claim", &chg_b])
        .assert()
        .success();
    repo.arc(&repo.root)
        .env("ARC_ACTOR", "alice")
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", "sess-b")
        .args(["claim", &todo_b])
        .assert()
        .success();

    let out = stdout(
        repo.arc(&repo.root)
            .env("ARC_ACTOR", "alice")
            .env("ARC_HARNESS", "claude")
            .env("ARC_SESSION", "sess-a")
            .args([
                "journal",
                "handoff",
                "pause-a",
                "--derive",
                "--release-claims",
                "--body-file",
                body.to_str().unwrap(),
            ]),
    );
    assert!(out.contains(&format!("released claim: {chg_a}")), "{out}");
    assert!(out.contains(&format!("released claim: {todo_a}")), "{out}");
    assert!(!out.contains(&chg_b), "{out}");
    assert!(!out.contains(&todo_b), "{out}");

    // Change A claim released; Change B claim still held by sess-b.
    let show_a = json_stdout(repo.arc(&repo.root).args(["show", &chg_a, "--json"]));
    assert!(show_a["claim"].is_null(), "{show_a}");
    let show_b = json_stdout(repo.arc(&repo.root).args(["show", &chg_b, "--json"]));
    assert_eq!(show_b["claim"]["owner"]["session"], "sess-b", "{show_b}");

    // Artifact todo_a released with outcome paused; todo_b stays claimed by sess-b.
    let jdir = PathBuf::from(stdout(repo.arc(&repo.root).args(["journal", "dir"])).trim());
    let events: Vec<serde_json::Value> = fs::read_to_string(jdir.join("events.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(
        events.iter().any(|ev| {
            ev["event"] == "claim-released" && ev["file"] == todo_a && ev["outcome"] == "paused"
        }),
        "{events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|ev| { ev["event"] == "claim-released" && ev["file"] == todo_b }),
        "{events:?}"
    );

    // Repeating closeout when session A holds zero claims succeeds cleanly.
    let second = stdout(
        repo.arc(&repo.root)
            .env("ARC_ACTOR", "alice")
            .env("ARC_HARNESS", "claude")
            .env("ARC_SESSION", "sess-a")
            .args([
                "journal",
                "handoff",
                "pause-a-again",
                "--release-claims",
                "--body-file",
                body.to_str().unwrap(),
            ]),
    );
    assert!(second.contains("released claims: none"), "{second}");
}
