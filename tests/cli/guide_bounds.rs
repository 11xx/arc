use super::common::*;

/// Claim: printed entry instructions fit their published size ceilings.
/// Rejects a capability map or root help exceeding the reader's bounded input.
#[test]
fn entry_instructions_fit_their_size_ceilings() {
    let repo = Repo::new();
    let map = stdout(&mut repo.arc(&repo.home));
    assert!(map.lines().count() <= 80);
    assert!(map.len() <= 6_144);
    let opening = map.lines().take(8).collect::<Vec<_>>().join("\n");
    assert!(
        opening.contains("read all of it"),
        "map opening omits whole-map notice:\n{opening}"
    );
    assert!(
        opening.contains("arc guide"),
        "map opening omits guide route:\n{opening}"
    );
    assert!(
        opening.contains("--help"),
        "map opening omits --help route:\n{opening}"
    );
    for flag in ["-h", "--help"] {
        let help = stdout(repo.arc(&repo.home).arg(flag));
        assert!(help.len() <= 12_288);
    }
}

/// Claim: a lane starting a gate round reaches its topic from the guide index,
/// the topic names the command or declaration for each step arc performs, each
/// journal write it prints records something as printed, and the order of work
/// has one home that the other gate topics point at.
/// Rejects an unindexed topic, a step left as handwork where a command does it,
/// a journal example without a body source, and the order of work restated in
/// a second topic.
#[test]
fn gate_round_method_is_indexed_and_names_its_commands() {
    let repo = Repo::new();
    let index = stdout(repo.arc(&repo.home).arg("guide"));
    assert!(
        index
            .lines()
            .any(|line| line.trim_start().starts_with("arc guide gate-rounds ")),
        "{index}"
    );
    let topic = stdout(repo.arc(&repo.home).args(["guide", "gate-rounds"]));
    for named in [
        "`arc gates measure`",
        "`arc gates`",
        "`arc gates init`",
        "`arc gates measure --runs 6`",
        "`.arc/gates.toml`",
        "`budget`",
        "`paths`",
        "`exclusive`",
        "`[selection]`",
        "`arc workspace gates`",
    ] {
        assert!(topic.contains(named), "gate-rounds omits {named}");
    }
    let journal_writes: Vec<&str> = topic
        .split('`')
        .skip(1)
        .step_by(2)
        .filter(|span| span.starts_with("arc journal "))
        .collect();
    for prefix in [
        "arc journal conclusion ",
        "arc journal note --kind incident ",
        "arc journal todo ",
    ] {
        assert!(
            journal_writes.iter().any(|span| span.starts_with(prefix)),
            "gate-rounds omits {prefix}"
        );
    }
    for span in journal_writes {
        assert!(
            span.contains("--body-file"),
            "`{span}` records nothing as printed"
        );
    }
    for referring in ["gates", "gate-costs"] {
        let text = stdout(repo.arc(&repo.home).args(["guide", referring]));
        assert!(
            text.contains("`arc guide gate-rounds`"),
            "{referring} does not point at the method"
        );
    }
    let all = stdout(repo.arc(&repo.home).args(["guide", "--all"]));
    assert_eq!(
        all.matches("Get the number first").count(),
        1,
        "the order of work has more than one home"
    );
}

/// Claim: `arc guide bounded-plans` is indexed without enlarging the 80-line
/// capability map, fits the 16,384-byte topic ceiling, maps each bounded-plan
/// mechanism to its owning Arc topic, and receives back-references from cited
/// topics whose ceilings allow.
#[test]
fn bounded_plans_topic_is_indexed_within_ceiling_and_back_referenced() {
    let repo = Repo::new();
    let index = stdout(repo.arc(&repo.home).arg("guide"));
    assert!(
        index
            .lines()
            .any(|line| line.trim_start().starts_with("arc guide bounded-plans ")),
        "{index}"
    );
    let topic = stdout(repo.arc(&repo.home).args(["guide", "bounded-plans"]));
    assert!(
        topic.len() <= 16_384,
        "bounded-plans exceeds 16,384 bytes: {}",
        topic.len()
    );
    for needle in [
        "`arc guide progress`",
        "`arc guide milestones`",
        "`arc guide questions`",
        "`arc guide probes`",
        "`arc guide gates`",
        "`arc guide gate-rounds`",
        "`arc guide exit-codes`",
        "`arc guide debt-review`",
        "`arc guide debt-clearance`",
        "--from-tsv",
        "--after-question",
        "--brief-scaffold",
        "--must-read",
        "--scaffold bounded",
        "siblings-unchanged",
        "items-unproved",
    ] {
        assert!(topic.contains(needle), "bounded-plans omits {needle}");
    }
    for referring in [
        "milestones",
        "probes",
        "questions",
        "gate-rounds",
        "exit-codes",
        "change-commands",
    ] {
        let text = stdout(repo.arc(&repo.home).args(["guide", referring]));
        assert!(
            text.len() <= 16_384,
            "{referring} exceeds 16,384 bytes: {}",
            text.len()
        );
        assert!(
            text.contains("`arc guide bounded-plans`"),
            "{referring} does not point at `arc guide bounded-plans`"
        );
    }
}

/// Claim: `arc guide --search onboard` matches `arc guide orient`, `orient`
/// stays within the 16,384-byte topic ceiling while documenting planning
/// resume fallback and startup planning signals, and the map stays within
/// its 80-line / 6,144-byte ceiling.
#[test]
fn orient_guide_matches_onboard_search_and_stays_within_ceiling() {
    let repo = Repo::new();
    let search = stdout(repo.arc(&repo.home).args(["guide", "--search", "onboard"]));
    assert!(
        search.contains("arc guide orient:"),
        "expected `arc guide --search onboard` to match `orient`:\n{search}"
    );
    let orient = stdout(repo.arc(&repo.home).args(["guide", "orient"]));
    assert!(
        orient.len() <= 16_384,
        "orient exceeds 16,384 bytes: {}",
        orient.len()
    );
    for needle in [
        "onboarding",
        "`arc catchup`",
        "open_items",
        "open_questions",
        "active_lanes",
        "recent_session",
        "`arc catchup --session <id>`",
    ] {
        assert!(orient.contains(needle), "orient omits {needle}");
    }
    let map = stdout(&mut repo.arc(&repo.home));
    assert!(map.lines().count() <= 80);
    assert!(map.len() <= 6_144);
}

/// Claim: onboarding guide fixes keep MAP within its 80-line / 6,144-byte
/// ceiling while naming ARC_ROLE values and discussion creation, keep
/// `questions`, `ending`, and `journal-resolution` within 16,384 bytes, and
/// make opening a discussion discoverable via `arc guide --search`.
#[test]
fn onboarding_guide_contracts_are_searchable_and_within_ceilings() {
    let repo = Repo::new();

    let map = stdout(&mut repo.arc(&repo.home));
    assert!(
        map.lines().count() <= 80,
        "MAP exceeds 80 lines: {}",
        map.lines().count()
    );
    assert!(map.len() <= 6_144, "MAP exceeds 6,144 bytes: {}", map.len());
    let role_line = map
        .lines()
        .find(|line| line.contains("ARC_ROLE"))
        .expect("MAP must mention ARC_ROLE");
    for role in ["implementer", "reviewer", "lead"] {
        assert!(
            role_line.contains(role),
            "ARC_ROLE line omits {role}: {role_line}"
        );
    }
    assert!(
        map.contains("arc journal note --kind discussion"),
        "MAP must name how to open a discussion:\n{map}"
    );

    let search = stdout(
        repo.arc(&repo.home)
            .args(["guide", "--search", "open a discussion"]),
    );
    assert!(
        search.contains("arc guide questions:"),
        "expected `arc guide --search \"open a discussion\"` to match `questions`:\n{search}"
    );
    assert!(
        search.contains("arc journal note"),
        "expected search hit to name `arc journal note`:\n{search}"
    );

    let questions = stdout(repo.arc(&repo.home).args(["guide", "questions"]));
    assert!(
        questions.len() <= 16_384,
        "questions exceeds 16,384 bytes: {}",
        questions.len()
    );
    assert!(
        questions.contains("Open a discussion with `arc journal note <topic> --kind discussion`."),
        "questions omits explicit open-discussion command"
    );

    let ending = stdout(repo.arc(&repo.home).args(["guide", "ending"]));
    assert!(
        ending.len() <= 16_384,
        "ending exceeds 16,384 bytes: {}",
        ending.len()
    );
    for needle in ["triage", "recommendation", "before yielding"] {
        assert!(ending.contains(needle), "ending omits {needle}");
    }

    let resolution = stdout(repo.arc(&repo.home).args(["guide", "journal-resolution"]));
    assert!(
        resolution.len() <= 16_384,
        "journal-resolution exceeds 16,384 bytes: {}",
        resolution.len()
    );
    for needle in [
        "Symlink canonicalization",
        "rebind",
        ".git/arc",
        "git worktree repair",
    ] {
        assert!(
            resolution.contains(needle),
            "journal-resolution omits {needle}"
        );
    }
}

/// Claim: W1.1 short help hides repeated global flags, clap usage errors omit
/// misleading `-- --flag` tips, bare command groups print concise maps with no
/// actor or writes, and global `--get`/`--fields` project JSON uniformly.
#[test]
fn phase1_teaching_surface_works_end_to_end() {
    let repo = Repo::new();

    // 1. Short help hides global identity flags and selectors; long help keeps them,
    //    and `arc guide identity-options` documents both selectors.
    let short_help = stdout(repo.arc(&repo.root).arg("-h"));
    let long_help = stdout(repo.arc(&repo.root).arg("--help"));
    assert!(short_help.contains("arc guide identity-options"));
    for flag in ["--actor", "--harness", "--session", "--get", "--fields"] {
        assert!(!short_help.contains(&format!("  {flag}")), "{flag}");
        assert!(long_help.contains(&format!("  {flag}")), "{flag}");
    }
    let id_guide = stdout(repo.arc(&repo.root).args(["guide", "identity-options"]));
    assert!(
        id_guide.len() <= 16_384,
        "identity-options: {}",
        id_guide.len()
    );
    for needle in ["--get <PATH>", "--fields <LIST>", "NDJSON", "exit 2"] {
        assert!(id_guide.contains(needle), "identity-options omits {needle}");
    }

    // Empty NDJSON streams exit 0 with empty stdout under --get.
    let empty_events = stdout(repo.arc(&repo.root).args(["events", "--get", "event_type"]));
    assert!(empty_events.is_empty(), "{empty_events:?}");

    // 2. Clap usage errors strip `-- --flag` and keep exit code 2.
    let err = repo
        .arc(&repo.root)
        .args(["begin", "--bogus"])
        .assert()
        .code(2);
    let stderr = String::from_utf8(err.get_output().stderr.clone()).unwrap();
    assert!(stderr.contains("error: unexpected argument '--bogus' found"));
    assert!(!stderr.contains("use '-- --bogus'"), "{stderr}");
    assert!(stderr.contains("Usage: arc begin"), "{stderr}");
    assert!(
        stderr.contains("Run `arc begin --help` or `arc guide`."),
        "{stderr}"
    );

    // 3. Bare `arc journal` works with no actor and creates neither ledger nor journal.
    let empty_home = repo.home.join("bare-journal-home");
    std::fs::create_dir_all(&empty_home).unwrap();
    let bare = stdout(
        repo.arc(&empty_home)
            .env_remove("ARC_ACTOR")
            .env_remove("ARC_HARNESS")
            .env_remove("ARC_SESSION")
            .arg("journal"),
    );
    assert!(bare.lines().count() <= 30, "{bare}");
    assert!(
        bare.contains("Run `arc journal <command> -h` for usage."),
        "{bare}"
    );
    assert!(!repo.root.join(".git/arc").exists());
    assert!(!empty_home.join("arc/journals").exists());

    // 4. Unflagged write with --get refuses before creating ledger state.
    repo.arc(&repo.root)
        .args(["begin", "refused-sel", "--get", "schema"])
        .assert()
        .code(2)
        .stderr(predicates::str::contains("pass --json"));
    assert!(!repo.root.join(".git/arc").exists());

    // Unflagged read with --get refuses non-JSON output with exit 2.
    repo.arc(&repo.root)
        .args(["list", "--get", "0.change_id"])
        .assert()
        .code(2)
        .stderr(predicates::str::contains("pass --json"));

    // Uniform JSON selectors work on JSON-by-default, array --json, and NDJSON views.
    let schema = stdout(repo.arc(&repo.root).args(["config", "--get", "schema"]));
    assert_eq!(schema.trim(), "arc-config/1");

    let change_id = begin_change(&repo, "selector-demo", None);
    let projected_list: serde_json::Value =
        json_stdout(
            repo.arc(&repo.root)
                .args(["list", "--json", "--fields", "change_id,status"]),
        );
    let rows = projected_list.as_array().expect("projected list array");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["change_id"], change_id);
    assert_eq!(rows[0]["status"], "open");
    assert!(rows[0].get("title").is_none());

    let status_id = stdout(
        repo.arc(&repo.root)
            .args(["status", &change_id, "--get", "change_id"]),
    );
    assert_eq!(status_id.trim(), change_id);

    let event_types = stdout(repo.arc(&repo.root).args([
        "events",
        "--change",
        &change_id,
        "--get",
        "event_type",
    ]));
    assert!(event_types.lines().any(|line| !line.trim().is_empty()));

    // 5. Selector stdout capture sets O_CLOEXEC so detached child processes
    //    cannot inherit the caller's stdout pipe and hang command substitution.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let real_git = String::from_utf8(
            std::process::Command::new("which")
                .arg("git")
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap();
        let bin = repo.home.join("cloexec-bin");
        std::fs::create_dir_all(&bin).unwrap();
        let wrapper = bin.join("git");
        std::fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\n( sleep 2 </dev/null >/dev/null 2>&1 & )\nexec '{}' \"$@\"\n",
                real_git.trim()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path_env = format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let started = std::time::Instant::now();
        let got = stdout(repo.arc(&repo.root).env("PATH", path_env).args([
            "status",
            &change_id,
            "--get",
            "change_id",
        ]));
        let elapsed = started.elapsed();
        assert_eq!(got.trim(), change_id);
        assert!(
            elapsed < std::time::Duration::from_millis(1500),
            "selector capture hung on detached grandchild ({elapsed:?})"
        );
    }
}

/// Claim: Phase 5 guide updates for `integrate --together`, `snapshot --squash`,
/// and `arc rounds` stay within the map, topic, and root-help ceilings.
#[test]
fn phase5_guide_and_rounds_surfaces_stay_within_ceilings() {
    let repo = Repo::new();
    let map = stdout(&mut repo.arc(&repo.home));
    assert!(
        map.lines().count() <= 80,
        "MAP lines: {}",
        map.lines().count()
    );
    assert!(map.len() <= 6_144, "MAP bytes: {}", map.len());
    for needle in ["--together", "--squash", "arc rounds"] {
        assert!(map.contains(needle), "MAP omits {needle}:\n{map}");
    }
    for (topic, needle) in [
        ("change-commands", "--squash --message"),
        ("change-integration", "--together"),
        ("change-landing", "arc integrate --together"),
        ("repair", "arc rounds"),
    ] {
        let body = stdout(repo.arc(&repo.home).args(["guide", topic]));
        assert!(
            body.len() <= 16_384,
            "{topic} exceeds 16,384 bytes: {}",
            body.len()
        );
        assert!(body.contains(needle), "{topic} omits {needle}");
    }
    let root_help = stdout(repo.arc(&repo.home).arg("--help"));
    assert!(
        root_help.len() <= 12_288,
        "root --help exceeds 12,288 bytes: {}",
        root_help.len()
    );
    assert!(root_help.contains("rounds"), "root --help omits rounds");
}
