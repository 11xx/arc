use super::common::*;

fn integrated_debt_touching(repo: &Repo, slug: &str, files: &[(&str, &str)]) -> String {
    debt_with_reason(repo, slug, files, "no reviewer reachable")
}

fn debt_with_reason(repo: &Repo, slug: &str, files: &[(&str, &str)], reason: &str) -> String {
    let opened = stdout(repo.arc(&repo.root).args(["begin", slug]));
    let change_id = opened_change_id(&opened);
    let worktree = repo.home.join(".worktrees").join(format!("repo-{slug}"));
    for (path, content) in files {
        let full = worktree.join(path);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&full, content).unwrap();
        git(&worktree, &["add", path]);
    }
    git(&worktree, &["commit", "-m", &format!("feat: {slug}")]);
    stdout(repo.arc(&worktree).args(["snapshot", slug]));
    repo.arc(&repo.root)
        .args(["debt", slug, "--reason", reason, "--kind", "nothing-read"])
        .assert()
        .success();
    repo.arc(&repo.root).args(["land", slug]).assert().success();
    git(
        &repo.root,
        &["worktree", "remove", worktree.to_str().unwrap()],
    );
    git(&repo.root, &["branch", "-d", &format!("arc/{slug}")]);
    change_id
}

fn section_body_lines<'a>(output: &'a str, header_prefix: &str) -> Vec<&'a str> {
    let mut lines = output.lines();
    lines
        .find(|line| line.starts_with(header_prefix))
        .unwrap_or_else(|| panic!("missing section starting with {header_prefix:?}:\n{output}"));
    lines.take_while(|line| line.starts_with("  ")).collect()
}

/// Claim: `catchup` text output caps the debt summary header's inline touched
/// surfaces to the top 8 with `(+N more)` and caps the `debt-owed` listing by
/// `--limit` with an explicit `+N more — arc debt-list` drill-down footer,
/// while `arc-catchup/12` JSON retains the full uncapped lists and surfaces.
#[test]
fn catchup_caps_debt_surfaces_header_and_debt_owed_bucket_while_keeping_json_full() {
    let repo = Repo::new();
    for index in 1..=12 {
        let slug = format!("owed-{index:02}");
        let unique = format!("surface-{index:02}.rs");
        let body = format!("// change {index}\n");
        if index <= 2 {
            integrated_debt_touching(&repo, &slug, &[(&unique, &body), ("hot-shared.rs", &body)]);
        } else {
            integrated_debt_touching(&repo, &slug, &[(&unique, &body)]);
        }
    }

    // Default limit is 10: 12 owed debts -> 10 listed + drill-down footer;
    // 13 unique surfaces -> top 8 listed (`hot-shared.rs` first by frequency) + `(+5 more)`.
    let default_text = stdout(repo.arc(&repo.root).args(["catchup", "--sessions", "0"]));
    let summary_line = default_text
        .lines()
        .find(|line| line.starts_with("debt-owed (12):"))
        .unwrap_or_else(|| panic!("missing debt-owed header:\n{default_text}"));
    assert!(summary_line.contains("12 outstanding"), "{summary_line}");
    assert!(summary_line.contains("by age: <=7d 12;"), "{summary_line}");
    assert!(
        summary_line.contains(
            "surfaces (13): hot-shared.rs, surface-01.rs, surface-02.rs, surface-03.rs, \
             surface-04.rs, surface-05.rs, surface-06.rs, surface-07.rs (+5 more);"
        ),
        "{summary_line}"
    );
    for hidden in [
        "surface-08.rs",
        "surface-09.rs",
        "surface-10.rs",
        "surface-11.rs",
        "surface-12.rs",
    ] {
        assert!(
            !summary_line.contains(hidden),
            "surface {hidden} should be capped from summary line: {summary_line}"
        );
    }

    assert!(!default_text.contains("review subject:"), "{default_text}");
    assert!(default_text.contains("arc catchup --all"));
    let expanded = stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--sessions", "0", "--all"]),
    );
    assert!(expanded.contains("review subject:"), "{expanded}");
    let default_body = section_body_lines(&default_text, "debt-owed (12):");
    assert_eq!(default_body.len(), 11, "{default_body:#?}");
    assert_eq!(
        *default_body.last().unwrap(),
        "  +2 more: arc list --debt",
        "{default_body:#?}"
    );

    // Explicit tighter limit caps entries and updates the drill-down count.
    let limited_text =
        stdout(
            repo.arc(&repo.root)
                .args(["catchup", "--sessions", "0", "--limit", "3"]),
        );
    let limited_body = section_body_lines(&limited_text, "debt-owed (12):");
    assert_eq!(limited_body.len(), 4, "{limited_body:#?}");
    assert_eq!(
        *limited_body.last().unwrap(),
        "  +9 more: arc list --debt",
        "{limited_body:#?}"
    );

    // Wider limit shows every debt without a truncation footer.
    let full_text =
        stdout(
            repo.arc(&repo.root)
                .args(["catchup", "--sessions", "0", "--limit", "20"]),
        );
    let full_body = section_body_lines(&full_text, "debt-owed (12):");
    assert_eq!(full_body.len(), 12, "{full_body:#?}");
    assert!(
        !full_body
            .iter()
            .any(|line| line.contains("arc list --debt")),
        "{full_body:#?}"
    );

    // JSON keeps `arc-catchup/12`, all 12 debt-owed rows, and all 13 surfaces
    // even when `--limit` is small.
    let json = json_stdout(repo.arc(&repo.root).args([
        "catchup",
        "--sessions",
        "0",
        "--limit",
        "3",
        "--json",
    ]));
    assert_eq!(json["schema"], "arc-catchup/12", "{json}");
    assert_eq!(
        json["ledger"]["debt-owed"].as_array().unwrap().len(),
        12,
        "{json}"
    );
    let summary = &json["debt_summary"];
    assert_eq!(summary["total"], 12, "{summary}");
    assert_eq!(summary["age_buckets"]["<=7d"], 12, "{summary}");
    assert_eq!(summary["age_buckets"]["8-30d"], 0, "{summary}");
    assert_eq!(summary["age_buckets"][">30d"], 0, "{summary}");
    assert_eq!(
        summary["by_kind"], json["ledger"]["debt-owed-by-kind"],
        "{summary}"
    );
    assert_eq!(
        summary["by_importance"], json["ledger"]["debt-owed-by-importance"],
        "{summary}"
    );
    let surfaces: Vec<&str> = summary["surfaces"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap())
        .collect();
    assert_eq!(surfaces.len(), 13, "{surfaces:?}");
    assert_eq!(surfaces[0], "hot-shared.rs", "{surfaces:?}");
    assert!(surfaces.contains(&"surface-12.rs"), "{surfaces:?}");
}

fn open_edit(repo: &Repo, slug: &str, path: &str) -> String {
    let id = opened_change_id(&stdout(repo.arc(&repo.root).args(["begin", slug])));
    let worktree = repo.home.join(format!(".worktrees/repo-{slug}"));
    repo.commit(&worktree, path, "candidate\n", "feat: edit");
    stdout(repo.arc(&worktree).args(["snapshot", slug]));
    id
}

/// Shared obligations must not bury session handoffs or the journal queue.
/// Each visible change retains its own risk, count and route to full evidence.
#[test]
fn catchup_bounds_shared_debt_before_sessions_and_journal() {
    let repo = Repo::new();
    let reason = "Inspect the shared parser and every caller. ".repeat(300) + "End.";
    let directory = format!("{}/", "nested".repeat(30)).repeat(14);
    let mut debts = Vec::new();
    for i in 0..5 {
        let path = format!("{directory}source-{i}.rs");
        debts.push(debt_with_reason(
            &repo,
            &format!("owed-{i}"),
            &[
                ("shared.rs", &format!("revision {i}\n")),
                (&path, "source\n"),
            ],
            &reason,
        ));
    }
    let critical = &debts[4];
    stdout(
        repo.arc(&repo.root)
            .args(["debt", critical, "--importance", "critical"]),
    );
    let edits: Vec<_> = (0..4)
        .map(|i| open_edit(&repo, &format!("edit-{i}"), "shared.rs"))
        .collect();
    open_edit(&repo, "unrelated", "other.rs");
    for (kind, slug) in [("todo", "inspect-queue"), ("handoff", "resume-parser")] {
        stdout(
            repo.arc(&repo.root)
                .args(["journal", kind, slug, "--body-file", "-"])
                .write_stdin("# Inspect parser\n\nContinue here.\n"),
        );
    }

    for (args, shown, omitted) in [(&["--limit", "1"][..], 1, 4), (&[][..], 4, 2)] {
        let text = stdout(repo.arc(&repo.root).arg("catchup").args(args));
        let handoff = text.find("resume-parser-handoff.md").unwrap();
        let queue = text.find("journal:").unwrap();
        assert!(
            handoff < 4096 && handoff < queue && text.len() < 8192,
            "{args:?}: handoff at {handoff}, queue at {queue}, {} bytes",
            text.len()
        );
        assert!(text[..handoff].contains("recent sessions ("));
        assert!(queue < text.find("    touched debt").unwrap(), "{text}");
        assert!(
            text[queue..].contains("2 open")
                && text[queue..].contains("full queue: arc journal open")
        );
        assert!(text[queue..].contains("-handoff.md") || text[queue..].contains("-todo.md"));
        assert!(text.contains("debt-owed (5): 5 outstanding"));
        assert!(text.contains("surfaces (6): shared.rs (+5 more)"));
        assert!(!text.contains(&directory) && !text.contains(&reason));
        assert_eq!(text.matches("    touched debt").count(), shown);
        for id in &edits[..shown] {
            let row = text.split_once(&format!("  {id}  ")).unwrap().1;
            let summary = row
                .lines()
                .skip(1)
                .take_while(|line| line.starts_with("    "))
                .find(|line| line.starts_with("    touched debt"))
                .unwrap();
            assert!(
                summary.starts_with(&format!(
                    "    touched debt (5, highest critical): {critical}"
                )),
                "{summary}"
            );
            assert_eq!(
                debts.iter().filter(|id| summary.contains(*id)).count(),
                5 - omitted
            );
            assert!(summary.contains(&format!("(+{omitted} more)")), "{summary}");
            assert!(summary.ends_with(&format!("arc check {id}")), "{summary}");
        }
    }

    let expanded = stdout(repo.arc(&repo.root).args(["catchup", "--all"]));
    assert_eq!(expanded.matches(&reason).count(), 20);
    assert!(expanded.contains(&directory));
    let one = stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--limit", "1", "--all"]),
    );
    assert_eq!(one.matches(&reason).count(), 5);
    let no_sessions = stdout(repo.arc(&repo.root).args(["catchup", "--sessions", "0"]));
    assert!(no_sessions.len() < 8192 && no_sessions.contains("inspect-queue-todo.md"));
    assert_eq!(no_sessions.matches("    touched debt").count(), edits.len());
    let check = stdout_any_status(repo.arc(&repo.root).args(["check", &edits[0]]));
    assert_eq!(check.matches(&reason).count(), 5);
    assert!(check.contains(&directory));
    let json = json_stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--limit", "1", "--json"]),
    );
    let owed = json["ledger"]["debt-owed"].as_array().unwrap();
    assert_eq!(owed.len(), 5);
    assert!(owed.iter().all(|row| row["debt"]["reason"] == reason));
    assert_eq!(
        json["debt_summary"]["surfaces"].as_array().unwrap().len(),
        6
    );
    assert!(json["debt_summary"]["surfaces"]
        .to_string()
        .contains(&directory));
}

#[test]
fn catchup_expands_a_short_touch_once_and_summarizes_even_one_oversized_touch() {
    let repo = Repo::new();
    let reason = "Review the parser. ".repeat(500) + "End.";
    let path = format!("{}file.rs", format!("{}/", "nested".repeat(30)).repeat(14));
    debt_with_reason(&repo, "verbose", &[("parser.rs", "parse")], &reason);
    integrated_debt_touching(&repo, "deep", &[(&path, "deep")]);
    let small = integrated_debt_touching(&repo, "small", &[("tiny.rs", "small")]);
    let parser = open_edit(&repo, "edit-parser", "parser.rs");
    let deep = open_edit(&repo, "edit-deep", &path);
    open_edit(&repo, "tiny-a", "tiny.rs");
    open_edit(&repo, "tiny-b", "tiny.rs");
    let text = stdout(repo.arc(&repo.root).arg("catchup"));
    assert!(text.len() < 8192, "{} bytes", text.len());
    assert!(!text.contains(&reason) && !text.contains(&path));
    assert!(text.contains(&format!("arc check {parser}")));
    assert!(text.contains(&format!("arc check {deep}")));
    assert_eq!(text.matches(&format!("    debt {small} ")).count(), 1);
    assert_eq!(text.matches("no reviewer reachable").count(), 1);
    assert!(text.contains(&format!("    touched debt (1, highest normal): {small}")));
}

/// Claim: `catchup` reports debt age buckets (`<=7d`, `8-30d`, `>30d`) on the
/// debt summary line and as optional `debt_summary.age_buckets` in
/// `arc-catchup/12` JSON, omitting `debt_summary` when no debt is owed.
#[test]
fn catchup_reports_debt_age_buckets_in_text_and_json() {
    let repo = Repo::new();

    // No debt owed: `debt_summary` is omitted under `arc-catchup/12`.
    let empty_json =
        json_stdout(
            repo.arc(&repo.root)
                .args(["catchup", "--sessions", "0", "--json"]),
        );
    assert_eq!(empty_json["schema"], "arc-catchup/12", "{empty_json}");
    assert!(
        empty_json.get("debt_summary").is_none(),
        "empty debt ledger should omit optional debt_summary: {empty_json}"
    );

    const DAY: i64 = 86_400;
    let fresh_now = integrated_debt_touching(&repo, "age-0d", &[("a0.txt", "0\n")]);
    let fresh_7d = integrated_debt_touching(&repo, "age-7d", &[("a7.txt", "7\n")]);
    let mid_8d = integrated_debt_touching(&repo, "age-8d", &[("a8.txt", "8\n")]);
    let mid_30d = integrated_debt_touching(&repo, "age-30d", &[("a30.txt", "30\n")]);
    let stale_31d = integrated_debt_touching(&repo, "age-31d", &[("a31.txt", "31\n")]);

    let _ = fresh_now;
    age_event(&repo, &fresh_7d, "debt-declared", 7 * DAY + 60);
    age_event(&repo, &mid_8d, "debt-declared", 8 * DAY + 60);
    age_event(&repo, &mid_30d, "debt-declared", 30 * DAY + 60);
    age_event(&repo, &stale_31d, "debt-declared", 31 * DAY + 60);

    let text = stdout(repo.arc(&repo.root).args(["catchup", "--sessions", "0"]));
    let summary_line = text
        .lines()
        .find(|line| line.starts_with("debt-owed (5):"))
        .unwrap_or_else(|| panic!("missing debt-owed header:\n{text}"));
    assert!(
        summary_line.contains("by age: <=7d 2, 8-30d 2, >30d 1; oldest 31d;"),
        "{summary_line}"
    );

    let json = json_stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--sessions", "0", "--json"]),
    );
    assert_eq!(json["schema"], "arc-catchup/12", "{json}");
    assert_eq!(json["debt_summary"]["total"], 5, "{json}");
    assert_eq!(
        json["debt_summary"]["age_buckets"],
        serde_json::json!({
            "<=7d": 2,
            "8-30d": 2,
            ">30d": 1,
        }),
        "{json}"
    );
}

/// Claim: `catchup` applies `--limit` consistently to `unowned branches`,
/// `merged branches with no owner`, and `unowned worktrees` with `(+N more)`
/// notes in text, while keeping JSON and `arc inbox` uncapped.
#[test]
fn catchup_caps_unowned_branches_merged_branches_and_worktrees_by_limit() {
    let repo = Repo::new();
    let target = git_out(&repo.root, &["rev-parse", "--abbrev-ref", "HEAD"]);
    assert_eq!(target, "master");

    let mut worktrees = Vec::new();
    for index in 1..=4 {
        // Unowned unmerged branch checked out in an unowned worktree.
        let branch = format!("work/loose-{index}");
        git(&repo.root, &["branch", &branch]);
        let wt = repo.home.join(format!("loose-wt-{index}"));
        git(
            &repo.root,
            &["worktree", "add", wt.to_str().unwrap(), &branch],
        );
        repo.commit(
            &wt,
            &format!("loose-{index}.txt"),
            &format!("loose {index}\n"),
            &format!("feat: loose {index}"),
        );
        worktrees.push(wt);

        // Merged branch with no owner.
        git(&repo.root, &["branch", &format!("merged-cleanup-{index}")]);
    }

    let capped = stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--sessions", "0", "--limit", "2"]),
    );
    for header in [
        "unowned branches (4):",
        "merged branches with no owner (4 cleanup candidate(s)):",
        "unowned worktrees (4):",
    ] {
        let body = section_body_lines(&capped, header);
        assert_eq!(body.len(), 3, "section {header} body:\n{body:#?}");
        assert_eq!(
            *body.last().unwrap(),
            "  (+2 more)",
            "section {header} body:\n{body:#?}"
        );
    }

    let uncapped =
        stdout(
            repo.arc(&repo.root)
                .args(["catchup", "--sessions", "0", "--limit", "10"]),
        );
    for header in [
        "unowned branches (4):",
        "merged branches with no owner (4 cleanup candidate(s)):",
        "unowned worktrees (4):",
    ] {
        let body = section_body_lines(&uncapped, header);
        assert_eq!(body.len(), 4, "section {header} body:\n{body:#?}");
        assert!(
            !body.iter().any(|line| line.contains("(+")),
            "section {header} should not truncate:\n{body:#?}"
        );
    }

    // JSON stays uncapped even with `--limit 2`.
    let json = json_stdout(repo.arc(&repo.root).args([
        "catchup",
        "--sessions",
        "0",
        "--limit",
        "2",
        "--json",
    ]));
    assert_eq!(json["schema"], "arc-catchup/12", "{json}");
    for field in ["unowned_branches", "merged_branches", "unowned_worktrees"] {
        assert_eq!(
            json["ledger"][field].as_array().unwrap().len(),
            4,
            "{field} should stay uncapped in JSON: {json}"
        );
    }

    // `arc catchup --all` lists all unowned entries without `--limit` capping.
    let inbox_text = stdout(repo.arc(&repo.root).args(["catchup", "--all"]));
    for header in [
        "unowned branches (4):",
        "merged branches with no owner (4 cleanup candidate(s)):",
        "unowned worktrees (4):",
    ] {
        let body = section_body_lines(&inbox_text, header);
        assert_eq!(body.len(), 4, "inbox section {header} body:\n{body:#?}");
    }

    for wt in worktrees {
        git(
            &repo.root,
            &["worktree", "remove", "--force", wt.to_str().unwrap()],
        );
    }
}

/// Claim: default `arc catchup` text output caps the journal queue to exact
/// tier counts plus a compact preview of up to 3 primary open items (bounded by
/// `--limit`) and a `full queue: arc journal open` pointer, expands in full
/// with `--all`, updates `--limit` help text cleanly, and keeps `arc-catchup/12`
/// JSON full and unchanged.
#[test]
fn catchup_caps_journal_queue_in_default_text_and_keeps_json_full() {
    let repo = Repo::new();
    for index in 1..=5 {
        repo.arc(&repo.root)
            .args(["journal", "todo", &format!("open-item-{index:02}")])
            .write_stdin(format!(
                "# Open item {index:02}\n\nDetails for item {index:02}.\n"
            ))
            .args(["--body-file", "-"])
            .assert()
            .success();
    }
    for index in 1..=2 {
        repo.arc(&repo.root)
            .args(["fr", &format!("feature-idea-{index:02}")])
            .write_stdin(format!(
                "# Feature idea {index:02}\n\nProposal {index:02}.\n"
            ))
            .args(["--body-file", "-"])
            .assert()
            .success();
    }

    // Default text output shows exact tier counts, a compact preview of 3 open
    // items, the omitted count, and `full queue: arc journal open` (no inline
    // feature-request dump).
    let default_text = stdout(repo.arc(&repo.root).args(["catchup", "--sessions", "0"]));
    let journal_body = section_body_lines(&default_text, "journal:");
    assert_eq!(
        journal_body[0], "  5 open, 0 later, 2 feature-request",
        "{journal_body:#?}"
    );
    assert_eq!(
        journal_body
            .iter()
            .filter(|line| line.contains("-todo.md"))
            .count(),
        3,
        "default preview should cap to 3 open items:\n{journal_body:#?}"
    );
    assert!(
        journal_body.contains(&"  (+2 more open)"),
        "{journal_body:#?}"
    );
    assert_eq!(
        *journal_body.last().unwrap(),
        "  full queue: arc journal open",
        "{journal_body:#?}"
    );
    assert!(
        !default_text.contains("Feature idea 01") && !default_text.contains("Feature idea 02"),
        "default text should not dump feature-request entries inline:\n{default_text}"
    );

    // Explicit tighter `--limit` bounds the preview further.
    let limited_text =
        stdout(
            repo.arc(&repo.root)
                .args(["catchup", "--sessions", "0", "--limit", "1"]),
        );
    let limited_body = section_body_lines(&limited_text, "journal:");
    assert_eq!(
        limited_body
            .iter()
            .filter(|line| line.contains("-todo.md"))
            .count(),
        1,
        "{limited_body:#?}"
    );
    assert!(
        limited_body.contains(&"  (+4 more open)"),
        "{limited_body:#?}"
    );

    // `--all` expands the full journal queue across all tiers.
    let full_text = stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--sessions", "0", "--all"]),
    );
    for expected in [
        "open (5):",
        "feature-request (2):",
        "Open item 01",
        "Open item 05",
        "Feature idea 01",
        "Feature idea 02",
    ] {
        assert!(
            full_text.contains(expected),
            "missing {expected}:\n{full_text}"
        );
    }

    // `--limit` help no longer claims the journal queue is always rendered in full.
    let help = stdout(repo.arc(&repo.root).args(["catchup", "--help"]));
    assert!(
        !help.contains("always rendered in full"),
        "stale --limit help remains:\n{help}"
    );
    assert!(help.contains("arc journal open"), "{help}");
    assert!(help.contains("--all"), "{help}");

    // `arc-catchup/12` JSON remains full and unchanged even with small `--limit`.
    let json = json_stdout(repo.arc(&repo.root).args([
        "catchup",
        "--sessions",
        "0",
        "--limit",
        "1",
        "--json",
    ]));
    assert_eq!(json["schema"], "arc-catchup/12", "{json}");
    assert_eq!(
        json["journal"]["open"].as_array().unwrap().len(),
        5,
        "{json}"
    );
    assert_eq!(
        json["journal"]["feature_requests"]
            .as_array()
            .unwrap()
            .len(),
        2,
        "{json}"
    );
}

/// Claim: `arc catchup` bounds per-backend session discovery deterministically,
/// reports truncation honestly when a store exceeds the ceiling, caches
/// validated per-backend listings under `.git/arc/cache/`, invalidates on new
/// recordings, and falls back cleanly when `.git/arc/cache/` is read-only.
#[test]
fn catchup_session_discovery_bounds_caches_and_falls_back_when_readonly() {
    use std::os::unix::fs::PermissionsExt;

    let repo = Repo::new();
    let claude = repo.home.join(".claude/projects/-fixture");
    fs::create_dir_all(&claude).unwrap();
    let base = chrono::Utc::now() - chrono::Duration::minutes(10);
    for index in 0..5usize {
        let id = format!("11111111-2222-3333-4444-{index:012}");
        let ts = (base + chrono::Duration::seconds(index as i64 * 10)).to_rfc3339();
        let row = serde_json::json!({
            "type": "assistant",
            "sessionId": id,
            "cwd": repo.root,
            "timestamp": ts,
            "message": {"role": "assistant", "model": "claude-opus-5-5", "content": "ok"}
        });
        let path = claude.join(format!("{id}.jsonl"));
        fs::write(&path, format!("{row}\n")).unwrap();
        let mtime = std::time::SystemTime::now()
            - std::time::Duration::from_secs(((5 - index) * 10) as u64);
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(mtime))
            .unwrap();
    }

    // First run with ceiling=2: returns newest 2 candidates and reports
    // incomplete coverage honestly while populating the local cache.
    let first = json_stdout(
        repo.arc(&repo.root)
            .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
            .env("ARC_TEST_SESSION_DISCOVERY_CEILING", "2")
            .args(["catchup", "--sessions", "2", "--json"]),
    );
    let sessions = first["recent_sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 2, "{first}");
    assert_eq!(
        sessions[0]["session"],
        "11111111-2222-3333-4444-000000000004"
    );
    assert_eq!(
        sessions[1]["session"],
        "11111111-2222-3333-4444-000000000003"
    );
    let errors = first["session_discovery_errors"].as_array().unwrap();
    assert!(
        errors.iter().any(|entry| {
            entry
                .as_str()
                .is_some_and(|line| line.contains("incomplete session coverage after 2 candidates"))
        }),
        "expected honest truncation notice: {first}"
    );
    let cache_file = repo.root.join(".git/arc/cache/session-discovery-v1.json");
    assert!(
        cache_file.is_file(),
        "expected cache at {}",
        cache_file.display()
    );

    // Second run with unchanged store hits the validated cache without
    // re-running backend listings, preserving the truncation error.
    let traced = repo
        .arc(&repo.root)
        .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
        .env("ARC_TEST_SESSION_DISCOVERY_CEILING", "2")
        .env("ARC_TRACE", "1")
        .args(["catchup", "--sessions", "2", "--json"])
        .output()
        .unwrap();
    assert!(traced.status.success(), "{traced:?}");
    let stderr = String::from_utf8_lossy(&traced.stderr);
    let record: serde_json::Value = stderr
        .lines()
        .find(|line| line.contains("\"arc-perf/1\""))
        .map(|line| serde_json::from_str(line).unwrap())
        .unwrap_or_else(|| panic!("missing trace record: {stderr}"));
    assert!(
        record["cache"]["session_discovery"]["hits"]
            .as_u64()
            .unwrap_or(0)
            >= 1,
        "expected session_discovery cache hit: {record}"
    );
    assert_eq!(
        record["phases"]["listing"]["calls"].as_u64().unwrap_or(0),
        0,
        "cached run should not re-list unchanged store: {record}"
    );
    let cached_payload: serde_json::Value = serde_json::from_slice(&traced.stdout).unwrap();
    assert_eq!(
        cached_payload["recent_sessions"][0]["session"],
        "11111111-2222-3333-4444-000000000004"
    );
    assert!(
        cached_payload["session_discovery_errors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| {
                entry.as_str().is_some_and(|line| {
                    line.contains("incomplete session coverage after 2 candidates")
                })
            }),
        "cached run must preserve truncation notice: {cached_payload}"
    );

    // Adding a newer recording invalidates the cache immediately.
    let newest_id = "11111111-2222-3333-4444-000000000009";
    let newest_ts = chrono::Utc::now().to_rfc3339();
    let newest_row = serde_json::json!({
        "type": "assistant",
        "sessionId": newest_id,
        "cwd": repo.root,
        "timestamp": newest_ts,
        "message": {"role": "assistant", "model": "claude-opus-5-5", "content": "fresh"}
    });
    fs::write(
        claude.join(format!("{newest_id}.jsonl")),
        format!("{newest_row}\n"),
    )
    .unwrap();
    let refreshed = json_stdout(
        repo.arc(&repo.root)
            .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
            .env("ARC_TEST_SESSION_DISCOVERY_CEILING", "2")
            .args(["catchup", "--sessions", "2", "--json"]),
    );
    assert_eq!(refreshed["recent_sessions"][0]["session"], newest_id);

    // Read-only `.git/arc/cache` (simulating Landlock confinement) falls back
    // cleanly to a live bounded scan without failing.
    let cache_dir = cache_file.parent().unwrap();
    fs::remove_file(&cache_file).unwrap();
    fs::set_permissions(cache_dir, fs::Permissions::from_mode(0o555)).unwrap();
    let readonly_out = repo
        .arc(&repo.root)
        .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
        .env("ARC_TEST_SESSION_DISCOVERY_CEILING", "2")
        .args(["catchup", "--sessions", "2", "--json"])
        .output()
        .unwrap();
    fs::set_permissions(cache_dir, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        readonly_out.status.success(),
        "readonly cache dir must not fail catchup: {}",
        String::from_utf8_lossy(&readonly_out.stderr)
    );
    let readonly_json: serde_json::Value = serde_json::from_slice(&readonly_out.stdout).unwrap();
    assert_eq!(readonly_json["recent_sessions"][0]["session"], newest_id);
    assert!(!cache_file.exists());
}

#[test]
fn catchup_previews_large_memory_lists_with_an_explicit_expansion() {
    let repo = Repo::new();
    for i in 0..6 {
        journal_artifact(
            &repo,
            &format!("guidance-{i}"),
            "memory",
            "# Memory title\n",
        );
    }
    let compact = stdout(repo.arc(&repo.root).args(["catchup", "--sessions", "0"]));
    assert_eq!(compact.matches("Memory title").count(), 2, "{compact}");
    assert!(compact.contains("+4 more") && compact.contains("arc catchup --all"));
    let expanded = stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--sessions", "0", "--all"]),
    );
    assert_eq!(expanded.matches("Memory title").count(), 6, "{expanded}");
}

#[test]
fn unsnapshotted_changes_land_in_opened_not_needs_review() {
    let repo = Repo::new();
    let opened = stdout(repo.arc(&repo.root).args(["begin", "fresh-open"]));
    let change_id = opened
        .lines()
        .find_map(|line| line.strip_prefix("change: "))
        .unwrap()
        .to_string();
    let worktree = repo.home.join(".worktrees/repo-fresh-open");

    let inbox = json_stdout(repo.arc(&repo.root).args(["catchup", "--json"]));
    let inbox = &inbox["ledger"];
    assert!(
        inbox["needs-review"].as_array().unwrap().is_empty(),
        "unsnapshotted change must not enter needs-review: {inbox}"
    );
    assert!(
        inbox["unclassified"].as_array().unwrap().is_empty(),
        "unsnapshotted change must not be unclassified: {inbox}"
    );
    let opened_rows = inbox["opened"].as_array().unwrap();
    assert_eq!(opened_rows.len(), 1, "{inbox}");
    assert_eq!(opened_rows[0]["change_id"], change_id);
    assert_eq!(opened_rows[0]["next_actor"], "implementer");

    let catchup_text = stdout(repo.arc(&repo.root).args(["catchup", "--sessions", "0"]));
    assert!(catchup_text.contains("opened (1):"), "{catchup_text}");
    assert!(!catchup_text.contains("needs-review ("), "{catchup_text}");

    // Active claim on an unsnapshotted change keeps it in `in-progress` without duplicating into `opened` or `needs-review`.
    repo.arc(&worktree)
        .args(["claim", &change_id])
        .assert()
        .success();
    let claimed_inbox = json_stdout(repo.arc(&repo.root).args(["catchup", "--json"]));
    let claimed_inbox = &claimed_inbox["ledger"];
    assert_eq!(claimed_inbox["in-progress"].as_array().unwrap().len(), 1);
    assert!(claimed_inbox["opened"].as_array().unwrap().is_empty());
    assert!(claimed_inbox["needs-review"].as_array().unwrap().is_empty());

    // Once snapshotted, the change leaves `opened` and enters `needs-review`.
    repo.commit(&worktree, "work.txt", "hello\n", "feat: work");
    stdout(repo.arc(&worktree).args(["snapshot", &change_id]));
    let snap_inbox = json_stdout(repo.arc(&repo.root).args(["catchup", "--json"]));
    let snap_inbox = &snap_inbox["ledger"];
    assert!(snap_inbox["opened"].as_array().unwrap().is_empty());
    assert_eq!(snap_inbox["needs-review"].as_array().unwrap().len(), 1);
    assert_eq!(snap_inbox["needs-review"][0]["change_id"], change_id);
}

#[test]
fn catchup_surfaces_active_series_summary_and_omits_when_none() {
    let repo = Repo::new();
    let empty_json =
        json_stdout(
            repo.arc(&repo.root)
                .args(["catchup", "--sessions", "0", "--json"]),
        );
    assert!(empty_json.get("active_series").is_none(), "{empty_json}");
    let empty_text = stdout(repo.arc(&repo.root).args(["catchup", "--sessions", "0"]));
    assert!(!empty_text.contains("active series"), "{empty_text}");

    for index in 1..=6 {
        let slug = format!("series-{index:02}");
        repo.arc(&repo.root)
            .args([
                "progress",
                "start",
                &slug,
                "--title",
                &format!("Series {index:02}"),
                "--item",
                "First step",
                "--item",
                "Second step",
            ])
            .assert()
            .success();
    }
    // Mark one item done on series-06 and link another item to an open change.
    repo.arc(&repo.root)
        .args(["progress", "done", "series-06", "i1"])
        .assert()
        .success();
    let change_out = stdout(repo.arc(&repo.root).args(["begin", "linked-step"]));
    let change_id = change_out
        .lines()
        .find_map(|line| line.strip_prefix("change: "))
        .unwrap()
        .to_string();
    repo.arc(&repo.root)
        .args(["progress", "link", "series-06", "i2", &change_id])
        .assert()
        .success();

    let default_text = stdout(repo.arc(&repo.root).args(["catchup", "--sessions", "0"]));
    assert!(
        default_text.contains("active series (6):"),
        "expected active series header:\n{default_text}"
    );
    assert!(
        default_text.contains("series-06  1/2 complete (1 in flight)"),
        "expected series-06 counts:\n{default_text}"
    );
    assert!(
        default_text.contains("(+1 more — arc progress)"),
        "expected default cap at 5:\n{default_text}"
    );

    let all_text = stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--sessions", "0", "--all"]),
    );
    assert!(all_text.contains("series-01"), "{all_text}");
    assert!(!all_text.contains("(+1 more — arc progress)"), "{all_text}");

    let json = json_stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--sessions", "0", "--json"]),
    );
    let active = json["active_series"].as_array().unwrap();
    assert_eq!(active.len(), 6, "{json}");
    assert_eq!(active[0]["topic"], "series-06", "{active:?}");
    assert_eq!(active[0]["complete"], 1);
    assert_eq!(active[0]["in_flight"], 1);
    assert_eq!(active[0]["open"], 0);
    assert_eq!(active[0]["total"], 2);
}

#[test]
fn catchup_surfaces_sibling_activity_when_current_repo_has_no_open_changes() {
    let fixture = Repo::new();
    let workspace = fixture.home.join("work");
    let current_root = workspace.join("repo-idle");
    let sibling_root = workspace.join("sibling-active");
    for root in [&current_root, &sibling_root] {
        fs::create_dir_all(root).unwrap();
        git(root, &["init", "-b", "master"]);
        git(root, &["config", "user.name", "Tester"]);
        git(root, &["config", "user.email", "tester@example.test"]);
        fs::write(root.join("README.md"), "init\n").unwrap();
        git(root, &["add", "README.md"]);
        git(root, &["commit", "-m", "init"]);
    }

    // Open two changes in the sibling repo under the same parent directory and sandbox.
    fixture
        .arc(&sibling_root)
        .args(["begin", "sib-one", "--no-worktree"])
        .assert()
        .success();
    git(&sibling_root, &["checkout", "master"]);
    fixture
        .arc(&sibling_root)
        .args(["begin", "sib-two", "--no-worktree"])
        .assert()
        .success();
    git(&sibling_root, &["checkout", "master"]);

    let text = stdout(
        fixture
            .arc(&current_root)
            .args(["catchup", "--sessions", "0"]),
    );
    assert!(
        text.contains(
            "sibling activity (2 open across 1 sibling project — arc workspace backlog --here):"
        ),
        "{text}"
    );
    assert!(text.contains("sibling-active: 2 open changes"), "{text}");

    let json =
        json_stdout(
            fixture
                .arc(&current_root)
                .args(["catchup", "--sessions", "0", "--json"]),
        );
    let siblings = json["sibling_activity"].as_array().unwrap();
    assert_eq!(siblings.len(), 1, "{json}");
    assert_eq!(siblings[0]["project"], "sibling-active");
    assert_eq!(siblings[0]["open_changes"], 2);

    // Once current_root has its own open change, sibling_activity is omitted.
    fixture
        .arc(&current_root)
        .args(["begin", "own-work", "--no-worktree"])
        .assert()
        .success();
    let own_json =
        json_stdout(
            fixture
                .arc(&current_root)
                .args(["catchup", "--sessions", "0", "--json"]),
        );
    assert!(own_json.get("sibling_activity").is_none(), "{own_json}");
}

#[test]
fn catchup_prefers_newer_open_plan_over_older_handoff_and_collapses_scan_bounds() {
    let repo = Repo::new();
    let sess = "33333333-4444-5555-6666-777777777777";

    // Older handoff created first, then newer open plan created by the same session.
    let handoff = stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "codex")
            .env("ARC_SESSION", sess)
            .env("ARC_MODEL", "gpt-6.3-astra#xhigh")
            .args([
                "journal",
                "handoff",
                "old-handoff",
                "--title",
                "Old handoff",
            ]),
    );
    let handoff_file = Path::new(handoff.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    std::thread::sleep(std::time::Duration::from_millis(20));
    let plan = stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "codex")
            .env("ARC_SESSION", sess)
            .env("ARC_MODEL", "gpt-6.3-astra#xhigh")
            .args(["journal", "plan", "fresh-plan", "--title", "Fresh plan"]),
    );
    let plan_file = Path::new(plan.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();

    // Populate older codex recordings first, then write `sess`'s newer codex
    // recording with NO model (model: None) last so it stays inside ceiling=2
    // and exercises B4 backfill from the earlier journal event.
    let codex_dir = repo.home.join(".codex/sessions/2026/12/17");
    fs::create_dir_all(&codex_dir).unwrap();
    for i in 0..3 {
        let id = format!("55555555-6666-7777-8888-00000000000{i}");
        let ts = (chrono::Utc::now() - chrono::Duration::seconds(60 + i)).to_rfc3339();
        let meta = serde_json::json!({
            "type": "session_meta",
            "timestamp": ts,
            "payload": {"id": id, "cwd": repo.root}
        });
        let path = codex_dir.join(format!("rollout-2026-12-16T00-00-0{i}-{id}.jsonl"));
        fs::write(&path, format!("{meta}\n")).unwrap();
        let older = std::time::SystemTime::now() - std::time::Duration::from_secs(60 + i as u64);
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(older))
            .unwrap();
    }
    let future_ts = (chrono::Utc::now() + chrono::Duration::seconds(5)).to_rfc3339();
    let meta = serde_json::json!({
        "type": "session_meta",
        "timestamp": future_ts,
        "payload": {"id": sess, "cwd": repo.root}
    });
    fs::write(
        codex_dir.join(format!("rollout-2026-12-17T00-00-00-{sess}.jsonl")),
        format!("{meta}\n"),
    )
    .unwrap();

    // And populate 4 claude recordings with ceiling=2 so both claude and codex hit the scan bound.
    let claude = repo.home.join(".claude/projects/-fixture");
    fs::create_dir_all(&claude).unwrap();
    for i in 0..4 {
        let id = format!("44444444-5555-6666-7777-00000000000{i}");
        let ts = chrono::Utc::now().to_rfc3339();
        let row = serde_json::json!({
            "type": "assistant",
            "sessionId": id,
            "cwd": repo.root,
            "timestamp": ts,
            "message": {"role": "assistant", "model": "claude-opus-5-5", "content": "ok"}
        });
        fs::write(claude.join(format!("{id}.jsonl")), format!("{row}\n")).unwrap();
    }

    let default_text = stdout(
        repo.arc(&repo.root)
            .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
            .env("CODEX_HOME", repo.home.join(".codex"))
            .env("ARC_TEST_SESSION_DISCOVERY_CEILING", "2")
            .args(["catchup", "--sessions", "10"]),
    );
    // Fresh open plan surfaces under the session instead of the older handoff.
    let sessions_section = default_text
        .split("journal:")
        .next()
        .unwrap_or(&default_text);
    assert!(
        sessions_section.contains(&plan_file),
        "expected newer open plan in session summary:\n{sessions_section}"
    );
    assert!(
        !sessions_section.contains(&handoff_file),
        "stale older handoff should be suppressed in default view when newer open plan exists:\n{sessions_section}"
    );
    // Multiple scan-bound warnings collapse into one compact line.
    let bound_lines: Vec<&str> = default_text
        .lines()
        .filter(|line| line.contains("scan bound reached"))
        .collect();
    assert_eq!(bound_lines.len(), 1, "{default_text}");
    assert!(
        bound_lines[0].contains("claude: 2") && bound_lines[0].contains("codex: 2"),
        "{bound_lines:?}"
    );

    // `--all` retains both the plan, the older handoff, and verbose scan-bound errors.
    let all_text = stdout(
        repo.arc(&repo.root)
            .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
            .env("CODEX_HOME", repo.home.join(".codex"))
            .env("ARC_TEST_SESSION_DISCOVERY_CEILING", "2")
            .args(["catchup", "--sessions", "10", "--all"]),
    );
    assert!(all_text.contains(&plan_file), "{all_text}");
    assert!(all_text.contains(&handoff_file), "{all_text}");
    assert_eq!(
        all_text
            .lines()
            .filter(|line| line.contains("incomplete session coverage after 2 candidates"))
            .count(),
        2,
        "{all_text}"
    );

    // JSON carries backfilled model (B4) and `recent_artifacts` (A5).
    let json = json_stdout(
        repo.arc(&repo.root)
            .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
            .env("CODEX_HOME", repo.home.join(".codex"))
            .env("ARC_TEST_SESSION_DISCOVERY_CEILING", "2")
            .args(["catchup", "--sessions", "10", "--json"]),
    );
    let row = json["recent_sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["session"] == sess)
        .unwrap_or_else(|| panic!("session missing: {json}"));
    assert_eq!(
        row["model"], "gpt-6.3-astra#xhigh",
        "newer recording with model: None must backfill from earlier journal event: {row}"
    );
    assert_eq!(
        row["recent_artifacts"],
        serde_json::json!([plan_file]),
        "{row}"
    );
}

#[test]
fn catchup_folds_unreadable_change_warnings_with_sibling_prefix_and_deduplicates_stderr() {
    let fixture = Repo::new();
    let workspace = fixture.home.join("work");
    let current_root = workspace.join("repo-main");
    let sibling_root = workspace.join("sibling-broken");
    for root in [&current_root, &sibling_root] {
        fs::create_dir_all(root).unwrap();
        git(root, &["init", "-b", "master"]);
        git(root, &["config", "user.name", "Tester"]);
        git(root, &["config", "user.email", "tester@example.test"]);
        fs::write(root.join("README.md"), "init\n").unwrap();
        git(root, &["add", "README.md"]);
        git(root, &["commit", "-m", "init"]);
    }

    let local_bad =
        stdout(
            fixture
                .arc(&current_root)
                .args(["begin", "local-bad", "--no-worktree"]),
        );
    let local_bad_id = local_bad
        .lines()
        .find_map(|line| line.strip_prefix("change: "))
        .unwrap_or_else(|| panic!("missing change id in begin output:\n{local_bad}"))
        .to_string();
    git(&current_root, &["checkout", "master"]);
    let local_events = current_root
        .join(".git/arc/changes")
        .join(&local_bad_id)
        .join("events");
    let first_local = fs::read_dir(&local_events)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    fs::write(first_local, b"corrupt json\n").unwrap();

    let sib_bad = stdout(
        fixture
            .arc(&sibling_root)
            .args(["begin", "sib-bad", "--no-worktree"]),
    );
    let sib_bad_id = sib_bad
        .lines()
        .find_map(|line| line.strip_prefix("change: "))
        .unwrap_or_else(|| panic!("missing change id in begin output:\n{sib_bad}"))
        .to_string();
    git(&sibling_root, &["checkout", "master"]);
    let sib_events = sibling_root
        .join(".git/arc/changes")
        .join(&sib_bad_id)
        .join("events");
    let first_sib = fs::read_dir(&sib_events)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    fs::write(first_sib, b"corrupt json\n").unwrap();

    // Default text output emits no raw stderr warnings and folds both repos
    // into one summary line at the end.
    let default_out = fixture
        .arc(&current_root)
        .args(["catchup", "--sessions", "0"])
        .assert()
        .success()
        .get_output()
        .clone();
    let default_stdout = String::from_utf8_lossy(&default_out.stdout);
    let default_stderr = String::from_utf8_lossy(&default_out.stderr);
    assert!(
        !default_stderr.contains("unreadable change"),
        "default catchup text must not dump raw warnings to stderr:\n{default_stderr}"
    );
    let last_line = default_stdout.lines().last().unwrap_or("");
    assert_eq!(
        last_line,
        "warnings: 2 unreadable change(s) (this repo: 1; sibling sibling-broken: 1); pass --all or run arc doctor",
        "unexpected folded warning summary:\n{default_stdout}"
    );

    // `--all` prints every full warning at the end with the sibling slug prefix.
    let all_out = fixture
        .arc(&current_root)
        .args(["catchup", "--sessions", "0", "--all"])
        .assert()
        .success()
        .get_output()
        .clone();
    let all_stdout = String::from_utf8_lossy(&all_out.stdout);
    let all_stderr = String::from_utf8_lossy(&all_out.stderr);
    assert!(
        !all_stderr.contains("unreadable change"),
        "catchup --all text must not dump raw warnings to stderr:\n{all_stderr}"
    );
    assert!(
        all_stdout.contains("warnings (2 unreadable change(s)):"),
        "{all_stdout}"
    );
    assert!(
        all_stdout.contains(&format!("  unreadable change {local_bad_id}:")),
        "{all_stdout}"
    );
    assert!(
        all_stdout.contains(&format!(
            "  sibling-broken: unreadable change {sib_bad_id}:"
        )),
        "{all_stdout}"
    );

    // `--json` keeps stdout valid JSON and deduplicates stderr warnings to
    // once per unreadable change.
    let json_out = fixture
        .arc(&current_root)
        .args(["catchup", "--sessions", "0", "--json"])
        .assert()
        .success()
        .get_output()
        .clone();
    let _: serde_json::Value = serde_json::from_slice(&json_out.stdout).unwrap();
    let json_stderr = String::from_utf8_lossy(&json_out.stderr);
    assert_eq!(
        json_stderr
            .matches(&format!("unreadable change {local_bad_id}:"))
            .count(),
        1,
        "expected local unreadable warning once on stderr:\n{json_stderr}"
    );
    assert_eq!(
        json_stderr
            .matches(&format!("sibling-broken: unreadable change {sib_bad_id}:"))
            .count(),
        1,
        "expected sibling unreadable warning once on stderr:\n{json_stderr}"
    );
}

#[test]
fn catchup_omits_brand_new_recording_only_invoking_session_in_default_text() {
    let repo = Repo::new();
    let claude = repo.home.join(".claude/projects/-fixture");
    fs::create_dir_all(&claude).unwrap();
    let pred = "aaaaaaaa-1111-2222-3333-444444444444";
    let cur = "bbbbbbbb-1111-2222-3333-444444444444";
    let older_ts = (chrono::Utc::now() - chrono::Duration::minutes(10)).to_rfc3339();
    let newer_ts = chrono::Utc::now().to_rfc3339();
    for (id, ts, model) in [
        (pred, &older_ts, "claude-opus-5-5#high"),
        (cur, &newer_ts, "gemini-4-neon#high"),
    ] {
        let row = serde_json::json!({
            "type": "assistant",
            "sessionId": id,
            "cwd": repo.root,
            "timestamp": ts,
            "message": {"role": "assistant", "model": model, "content": "hi"}
        });
        fs::write(claude.join(format!("{id}.jsonl")), format!("{row}\n")).unwrap();
    }

    // Default text omits the brand-new recording-only invoking session so the
    // predecessor takes slot #1.
    let text = stdout(
        repo.arc(&repo.root)
            .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
            .env("ARC_HARNESS", "claude")
            .env("ARC_SESSION", cur)
            .args(["catchup", "--sessions", "5"]),
    );
    assert!(text.contains("recent sessions (1):"), "{text}");
    assert!(text.contains(pred), "{text}");
    assert!(!text.contains(cur), "{text}");

    // `--all` shows it marked `[current]`.
    let all_text = stdout(
        repo.arc(&repo.root)
            .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
            .env("ARC_HARNESS", "claude")
            .env("ARC_SESSION", cur)
            .args(["catchup", "--sessions", "5", "--all"]),
    );
    assert!(all_text.contains("recent sessions (2):"), "{all_text}");
    let cur_line = all_text
        .lines()
        .find(|line| line.contains(&cur[..8]))
        .unwrap_or_else(|| panic!("missing current session under --all:\n{all_text}"));
    assert!(cur_line.contains("[current]"), "{cur_line}");

    // JSON tags `current: true` on the invoking session and omits it on others.
    let json = json_stdout(
        repo.arc(&repo.root)
            .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
            .env("ARC_HARNESS", "claude")
            .env("ARC_SESSION", cur)
            .args(["catchup", "--sessions", "5", "--json"]),
    );
    let rows = json["recent_sessions"].as_array().unwrap();
    let cur_json = rows.iter().find(|r| r["session"] == cur).unwrap();
    let pred_json = rows.iter().find(|r| r["session"] == pred).unwrap();
    assert_eq!(cur_json["current"], true, "{cur_json}");
    assert!(pred_json.get("current").is_none(), "{pred_json}");

    // Default text still hides the invoking session even after journal writes
    // so prior lead sessions stay visible; `--all` includes it with `[current]`.
    repo.arc(&repo.root)
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", cur)
        .env("ARC_MODEL", "gemini-4-neon#high")
        .args(["journal", "todo", "started-work", "--title", "Started work"])
        .assert()
        .success();
    let after_write = stdout(
        repo.arc(&repo.root)
            .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
            .env("ARC_HARNESS", "claude")
            .env("ARC_SESSION", cur)
            .args(["catchup", "--sessions", "5"]),
    );
    assert!(
        after_write.contains("recent sessions (1):"),
        "{after_write}"
    );
    assert!(!after_write.contains(cur), "{after_write}");
    assert!(after_write.contains(pred), "{after_write}");
    let after_write_all = stdout(
        repo.arc(&repo.root)
            .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
            .env("ARC_HARNESS", "claude")
            .env("ARC_SESSION", cur)
            .args(["catchup", "--sessions", "5", "--all"]),
    );
    assert!(
        after_write_all.contains("recent sessions (2):"),
        "{after_write_all}"
    );
    assert!(after_write_all.contains(cur), "{after_write_all}");
}

#[test]
fn catchup_flags_tail_unfiled_when_activity_postdates_last_journal_write() {
    let repo = Repo::new();
    let claude = repo.home.join(".claude/projects/-fixture");
    fs::create_dir_all(&claude).unwrap();
    let tail_sess = "cccccccc-1111-2222-3333-444444444444";
    let clean_sess = "dddddddd-1111-2222-3333-444444444444";

    for (sess, topic) in [(tail_sess, "tail-work"), (clean_sess, "clean-work")] {
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "claude")
            .env("ARC_SESSION", sess)
            .env("ARC_MODEL", "claude-opus-5-5#high")
            .args(["journal", "plan", topic, "--title", "Session work"])
            .assert()
            .success();
    }

    let now = chrono::Utc::now();
    let tail_ts = (now + chrono::Duration::seconds(180)).to_rfc3339();
    let clean_ts = (now + chrono::Duration::seconds(10)).to_rfc3339();
    for (id, ts) in [(tail_sess, &tail_ts), (clean_sess, &clean_ts)] {
        let row = serde_json::json!({
            "type": "assistant",
            "sessionId": id,
            "cwd": repo.root,
            "timestamp": ts,
            "message": {"role": "assistant", "model": "claude-opus-5-5#high", "content": "later"}
        });
        fs::write(claude.join(format!("{id}.jsonl")), format!("{row}\n")).unwrap();
    }

    let json = json_stdout(
        repo.arc(&repo.root)
            .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
            .args(["catchup", "--sessions", "10", "--json"]),
    );
    let rows = json["recent_sessions"].as_array().unwrap();
    let tail_json = rows.iter().find(|r| r["session"] == tail_sess).unwrap();
    let clean_json = rows.iter().find(|r| r["session"] == clean_sess).unwrap();
    assert_eq!(tail_json["unfiled"], false, "{tail_json}");
    assert!(
        tail_json["tail_unfiled_since"].as_str().is_some(),
        "expected tail_unfiled_since on tail_sess: {tail_json}"
    );
    assert_eq!(clean_json["unfiled"], false, "{clean_json}");
    assert!(
        clean_json.get("tail_unfiled_since").is_none(),
        "jitter within 60s must not trigger tail_unfiled_since: {clean_json}"
    );

    let text = stdout(
        repo.arc(&repo.root)
            .env("CLAUDE_CONFIG_DIR", repo.home.join(".claude"))
            .args(["catchup", "--sessions", "10"]),
    );
    let tail_line = text
        .lines()
        .find(|line| line.contains(&tail_sess[..8]))
        .unwrap_or_else(|| panic!("missing tail_sess:\n{text}"));
    let clean_line = text
        .lines()
        .find(|line| line.contains(&clean_sess[..8]))
        .unwrap_or_else(|| panic!("missing clean_sess:\n{text}"));
    assert!(
        tail_line.contains("[tail unfiled since "),
        "expected tail unfiled tag: {tail_line}"
    );
    assert!(
        !clean_line.contains("[tail unfiled since "),
        "clean session must not show tail unfiled tag: {clean_line}"
    );
}

#[test]
fn catchup_tracks_mixed_model_session_history_and_annotates_artifacts() {
    let repo = Repo::new();
    let mix_sess = "eeeeeeee-1111-2222-3333-444444444444";
    let single_sess = "ffffffff-1111-2222-3333-444444444444";

    let plan_path = stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "antigravity")
            .env("ARC_SESSION", mix_sess)
            .env("ARC_MODEL", "gemini-4-neon#high")
            .args(["journal", "plan", "mixed-plan", "--title", "Mixed plan"]),
    );
    let plan_file = Path::new(plan_path.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let handoff_path = stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "antigravity")
            .env("ARC_SESSION", mix_sess)
            .env("ARC_MODEL", "claude-opus-5-5#high")
            .args([
                "journal",
                "handoff",
                "mixed-handoff",
                "--title",
                "Mixed handoff",
            ]),
    );
    let handoff_file = Path::new(handoff_path.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();

    let single_path = stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "antigravity")
            .env("ARC_SESSION", single_sess)
            .env("ARC_MODEL", "gemini-4-neon#high")
            .args(["journal", "plan", "single-plan", "--title", "Single plan"]),
    );
    let single_file = Path::new(single_path.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();

    let json = json_stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--sessions", "10", "--json"]),
    );
    let rows = json["recent_sessions"].as_array().unwrap();
    let mix_json = rows.iter().find(|r| r["session"] == mix_sess).unwrap();
    let single_json = rows.iter().find(|r| r["session"] == single_sess).unwrap();
    assert_eq!(mix_json["model"], "claude-opus-5-5#high", "{mix_json}");
    assert_eq!(
        mix_json["models"],
        serde_json::json!(["gemini-4-neon#high", "claude-opus-5-5#high"]),
        "{mix_json}"
    );
    assert!(
        single_json.get("models").is_none(),
        "single-model session must omit models array: {single_json}"
    );

    let all_text = stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--sessions", "10", "--all"]),
    );
    assert!(
        all_text.contains("antigravity:claude-opus-5-5#high (earlier: gemini-4-neon#high)"),
        "expected earlier model on mixed session header:\n{all_text}"
    );
    assert!(
        all_text.contains(&format!("    {plan_file} (gemini-4-neon#high)")),
        "expected earlier-model annotation on plan line:\n{all_text}"
    );
    assert!(
        all_text.contains(&format!("    {handoff_file}\n")),
        "artifact written by latest model must not repeat model suffix:\n{all_text}"
    );
    assert!(
        all_text.contains(&format!("    {single_file}\n")),
        "single-model session artifact must remain unannotated:\n{all_text}"
    );
}

#[test]
fn catchup_marks_debt_surfaces_missing_at_head() {
    let repo = Repo::new();
    let slug = "surface-gone";
    let wt = repo.home.join(".worktrees").join(format!("repo-{slug}"));
    repo.arc(&repo.root)
        .args(["begin", slug])
        .assert()
        .success();
    repo.commit(&wt, "removed.txt", "temporary\n", "feat: add removed");
    repo.commit(&wt, "kept.txt", "permanent\n", "feat: add kept");
    repo.arc(&wt).args(["snapshot"]).assert().success();
    repo.arc(&repo.root)
        .args([
            "debt",
            slug,
            "--reason",
            "deferred review",
            "--kind",
            "nothing-read",
        ])
        .assert()
        .success();
    repo.arc(&repo.root).args(["land", slug]).assert().success();

    // Remove `removed.txt` at HEAD while keeping `kept.txt`.
    fs::remove_file(repo.root.join("removed.txt")).unwrap();
    git(&repo.root, &["add", "-A"]);
    git(&repo.root, &["commit", "-m", "chore: remove obsolete file"]);

    let text = stdout(repo.arc(&repo.root).args(["catchup", "--sessions", "0"]));
    assert!(
        text.contains("removed.txt (missing at HEAD)"),
        "expected missing-at-HEAD annotation:\n{text}"
    );
    assert!(
        text.contains("kept.txt") && !text.contains("kept.txt (missing at HEAD)"),
        "existing surface must not be marked missing:\n{text}"
    );

    let json = json_stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--sessions", "0", "--json"]),
    );
    let surfaces = json["debt_summary"]["surfaces"].as_array().unwrap();
    assert!(surfaces.iter().any(|s| s == "removed.txt"), "{json}");
    assert!(surfaces.iter().any(|s| s == "kept.txt"), "{json}");
    assert_eq!(
        json["debt_summary"]["missing_surfaces"],
        serde_json::json!(["removed.txt"]),
        "{json}"
    );
}

#[test]
fn catchup_bare_keeps_project_view_and_emits_worktree_hint_without_creating_arc_dir() {
    let repo = Repo::new();
    let arc_dir = repo.root.join(".git/arc");
    assert!(!arc_dir.exists());

    repo.arc(&repo.root)
        .args(["catchup", "--sessions", "0"])
        .assert()
        .success()
        .stdout(predicates::str::contains("no arc ledger initialized"));
    assert!(
        !arc_dir.exists(),
        "bare arc catchup must not create .git/arc"
    );

    let wt = repo.home.join(".worktrees/repo-hint-check");
    let opened = stdout(repo.arc(&repo.root).args(["begin", "hint-check"]));
    let change_id = opened_change_id(&opened);

    let text = stdout(repo.arc(&wt).args(["catchup", "--sessions", "0"]));
    assert!(
        text.contains("ledger:"),
        "bare catchup inside change worktree must still render project view:\n{text}"
    );
    assert!(
        text.contains(&format!(
            "hint: this worktree holds {change_id}; run `arc catchup {change_id}` for change summary"
        )),
        "bare catchup inside change worktree must emit one-line change hint:\n{text}"
    );
}

#[test]
fn catchup_change_renders_four_part_summary_and_json_selectors() {
    let repo = Repo::new();
    let wt = repo.home.join(".worktrees/repo-four-part");
    let opened = stdout(repo.arc(&repo.root).args(["begin", "four-part"]));
    let change_id = opened_change_id(&opened);
    repo.arc(&wt)
        .args([
            "brief",
            &change_id,
            "--title",
            "Four-part summary",
            "--body",
            "Check orientation",
        ])
        .assert()
        .success();
    repo.commit(&wt, "work.txt", "hello\n", "feat: add work");
    repo.arc(&wt).args(["snapshot"]).assert().success();
    repo.arc(&wt)
        .args([
            "keep",
            &change_id,
            "--kind",
            "constraint",
            "--body",
            "stay read-only",
        ])
        .assert()
        .success();

    let text = stdout(repo.arc(&repo.root).args(["catchup", &change_id]));
    for label in [
        "What:",
        "Where:",
        "Blockers:",
        "Next step:",
        "Kept context:",
    ] {
        assert!(text.contains(label), "missing {label} in:\n{text}");
    }
    assert!(text.contains("stay read-only"), "{text}");
    assert!(text.contains(&change_id), "{text}");
    assert!(!text.contains('—'), "unexpected em dash in:\n{text}");
    assert!(!text.contains('·'), "unexpected middle dot in:\n{text}");

    let json = json_stdout(repo.arc(&repo.root).args(["catchup", &change_id, "--json"]));
    assert_eq!(json["schema"], "arc-resume/8", "{json}");
    assert_eq!(json["mode"], "change", "{json}");
    assert_eq!(json["status"]["change_id"], change_id, "{json}");

    let selected_id =
        stdout(
            repo.arc(&repo.root)
                .args(["catchup", &change_id, "--get", "status.change_id"]),
        );
    assert_eq!(selected_id.trim(), change_id);

    let fields = json_stdout(repo.arc(&repo.root).args([
        "catchup",
        &change_id,
        "--json",
        "--fields",
        "schema,mode",
    ]));
    assert_eq!(
        fields,
        serde_json::json!({"schema": "arc-resume/8", "mode": "change"})
    );
}

#[test]
fn catchup_journal_and_workspace_views_work_read_only() {
    let repo = Repo::new();
    repo.arc(&repo.root)
        .args(["journal", "memory", "orient-note", "--body-file", "-"])
        .write_stdin("Remember the read-only boundary.\n")
        .assert()
        .success();

    let journal_json = json_stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--journal", "--json"]),
    );
    assert_eq!(
        journal_json["schema"], "arc-journal-catchup/9",
        "{journal_json}"
    );
    let journal_text = stdout(repo.arc(&repo.root).args(["catchup", "--journal"]));
    assert!(journal_text.contains("orient-note"), "{journal_text}");

    let ws_json = json_stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--workspace", "--json"]),
    );
    assert_eq!(ws_json["schema"], "arc-workspace/2", "{ws_json}");

    let here_json = json_stdout(repo.arc(&repo.root).args(["catchup", "--here", "--json"]));
    assert_eq!(here_json["schema"], "arc-workspace/2", "{here_json}");

    let ws_all =
        json_stdout(
            repo.arc(&repo.root)
                .args(["catchup", "--workspace", "--all", "--json"]),
        );
    assert_eq!(ws_all["schema"], "arc-workspace-backlog/19", "{ws_all}");
}

#[test]
fn duplicate_folds_cover_status_line_is_blocked_list_and_message_list() {
    let repo = Repo::new();
    let wt_a = repo.home.join(".worktrees/repo-fold-a");
    let opened_a = stdout(repo.arc(&repo.root).args(["begin", "fold-a"]));
    let id_a = opened_change_id(&opened_a);
    repo.arc(&repo.root)
        .args(["metadata", &id_a, "--tag", "alpha"])
        .assert()
        .success();
    repo.commit(&wt_a, "a.txt", "a\n", "feat: a");
    repo.arc(&wt_a).args(["snapshot"]).assert().success();

    let opened_b = stdout(
        repo.arc(&repo.root)
            .args(["begin", "fold-b", "--blocked-by", &id_a]),
    );
    let id_b = opened_change_id(&opened_b);

    // status --line refuses --get
    let line = stdout(repo.arc(&wt_a).args(["status", "--line"]));
    assert!(!line.trim().is_empty(), "{line}");
    repo.arc(&wt_a)
        .args(["status", "--line", "--get", "slug"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("JSON"));

    // is-blocked --json emits arc-blocker-status/1 with exit 1 while blocked, 0 once integrated
    let blocked_out = repo
        .arc(&repo.root)
        .args(["is-blocked", &id_b, "--json"])
        .assert()
        .code(1)
        .get_output()
        .stdout
        .clone();
    let blocked_json: serde_json::Value = serde_json::from_slice(&blocked_out).unwrap();
    assert_eq!(
        blocked_json["schema"], "arc-blocker-status/1",
        "{blocked_json}"
    );
    assert_eq!(blocked_json["blocked"], true, "{blocked_json}");

    // list filters like query and --debt emits arc-debt-list/1
    let queried = stdout(
        repo.arc(&repo.root)
            .args(["list", "--status", "open", "--tag", "alpha"]),
    );
    assert_eq!(queried.trim(), id_a);

    repo.arc(&repo.root)
        .args([
            "debt",
            &id_a,
            "--reason",
            "audit later",
            "--kind",
            "nothing-read",
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["land", &id_a])
        .assert()
        .success();

    let debt_json = json_stdout(repo.arc(&repo.root).args(["list", "--debt", "--json"]));
    assert_eq!(debt_json["schema"], "arc-debt-list/1", "{debt_json}");
    assert_eq!(debt_json["items"][0]["change_id"], id_a, "{debt_json}");

    let ready_out = repo
        .arc(&repo.root)
        .args(["is-blocked", &id_b, "--json"])
        .assert()
        .code(0)
        .get_output()
        .stdout
        .clone();
    let ready_json: serde_json::Value = serde_json::from_slice(&ready_out).unwrap();
    assert_eq!(ready_json["blocked"], false, "{ready_json}");

    // message --list works read-only without actor/harness/session and refuses write flags
    repo.arc(&repo.root)
        .args([
            "message",
            &id_b,
            "--type",
            "note",
            "--summary",
            "ready to roll",
            "--severity",
            "info",
        ])
        .assert()
        .success();
    let msg_json_bytes = repo
        .arc(&repo.root)
        .env_remove("ARC_ACTOR")
        .env_remove("ARC_HARNESS")
        .env_remove("ARC_SESSION")
        .args(["message", &id_b, "--list", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let msgs: serde_json::Value = serde_json::from_slice(&msg_json_bytes).unwrap();
    assert_eq!(msgs[0]["summary"], "ready to roll", "{msgs}");
    let msg_text = stdout(
        repo.arc(&repo.root)
            .env_remove("ARC_ACTOR")
            .env_remove("ARC_HARNESS")
            .env_remove("ARC_SESSION")
            .args(["message", &id_b, "--list"]),
    );
    assert!(msg_text.contains("ready to roll"), "{msg_text}");
    let filtered_msg = json_stdout(
        repo.arc(&repo.root)
            .env_remove("ARC_ACTOR")
            .env_remove("ARC_HARNESS")
            .env_remove("ARC_SESSION")
            .args(["message", &id_b, "--list", "--type", "note", "--json"]),
    );
    assert_eq!(filtered_msg.as_array().unwrap().len(), 1, "{filtered_msg}");
    for bad in [
        vec!["message", id_b.as_str(), "--list", "--summary", "nope"],
        vec!["message", id_b.as_str(), "--list", "--detail", "nope"],
    ] {
        repo.arc(&repo.root).args(bad).assert().failure();
    }
}

/// Claim: `catchup` emits non-authoritative disposition evidence (`authoritative:
/// false`) for drifted/superseded open changes and stale (>14d) open journal
/// todos and handoffs with copyable commands, caps text rows at 5 unless `--all`
/// is passed, and mutates neither ledger nor journal state.
#[test]
fn catchup_reports_non_authoritative_disposition_evidence_for_changes_and_artifacts() {
    let repo = Repo::new();
    let worktree_of = |out: &str| {
        PathBuf::from(
            out.lines()
                .find_map(|line| line.strip_prefix("worktree: "))
                .unwrap_or_else(|| panic!("no worktree line in {out}")),
        )
    };
    let jdir = PathBuf::from(stdout(repo.arc(&repo.root).args(["journal", "dir"])).trim());

    // Write a stale (>14d) todo and handoff by backdating their filename stamp
    // and events.jsonl records inside the isolated fixture journal.
    let body = repo.home.join("disp-body.md");
    fs::write(&body, "aged item body\n").unwrap();
    let todo_path = PathBuf::from(
        stdout(repo.arc(&repo.root).args([
            "journal",
            "todo",
            "aged-todo",
            "--body-file",
            body.to_str().unwrap(),
        ]))
        .trim()
        .to_string(),
    );
    let handoff_path = PathBuf::from(
        stdout(repo.arc(&repo.root).args([
            "journal",
            "handoff",
            "aged-handoff",
            "--body-file",
            body.to_str().unwrap(),
        ]))
        .trim()
        .to_string(),
    );
    let orig_todo = todo_path.file_name().unwrap().to_str().unwrap().to_string();
    let orig_handoff = handoff_path
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let old_dt = chrono::Utc::now() - chrono::Duration::days(20);
    let old_stamp = old_dt.format("%Y%m%dT%H%M%SZ").to_string();
    let old_rfc3339 = old_dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let aged_todo = format!("{old_stamp}-aged-todo-todo.md");
    let aged_handoff = format!("{old_stamp}-aged-handoff-handoff.md");
    fs::rename(&todo_path, jdir.join(&aged_todo)).unwrap();
    fs::rename(&handoff_path, jdir.join(&aged_handoff)).unwrap();
    let events_file = jdir.join("events.jsonl");
    let updated_events: String = fs::read_to_string(&events_file)
        .unwrap()
        .lines()
        .map(|line| {
            let mut value: serde_json::Value = serde_json::from_str(line).unwrap();
            if value["file"] == orig_todo {
                value["file"] = serde_json::json!(aged_todo);
                value["ts"] = serde_json::json!(old_rfc3339);
            } else if value["file"] == orig_handoff {
                value["file"] = serde_json::json!(aged_handoff);
                value["ts"] = serde_json::json!(old_rfc3339);
            }
            serde_json::to_string(&value).unwrap()
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    fs::write(&events_file, updated_events).unwrap();

    // Open a winner change that modifies shared.rs and cites the aged todo,
    // snapshot it, and close it as integrated on master so master drifts ahead.
    let winner_out = stdout(repo.arc(&repo.root).args(["begin", "winner"]));
    let winner_id = opened_change_id(&winner_out);
    let winner_wt = worktree_of(&winner_out);
    fs::write(winner_wt.join("shared.rs"), "winner v1\n").unwrap();
    git(&winner_wt, &["add", "shared.rs"]);
    git(&winner_wt, &["commit", "-m", "feat: winner updates shared"]);
    repo.arc(&winner_wt)
        .args(["snapshot", &winner_id, "--journal-ref", &aged_todo])
        .assert()
        .success();
    let winner_head = repo.head(&winner_wt);

    // Open drifted-dup BEFORE master advances, also touching shared.rs and
    // citing the same aged todo via snapshot --journal-ref.
    let dup_out = stdout(repo.arc(&repo.root).args(["begin", "drifted-dup"]));
    let dup_id = opened_change_id(&dup_out);
    let dup_wt = worktree_of(&dup_out);
    fs::write(dup_wt.join("shared.rs"), "dup v1\n").unwrap();
    git(&dup_wt, &["add", "shared.rs"]);
    git(&dup_wt, &["commit", "-m", "feat: dup updates shared"]);
    repo.arc(&dup_wt)
        .args(["snapshot", &dup_id, "--journal-ref", &aged_todo])
        .assert()
        .success();

    // Open four extra drifted changes so total disposition rows exceed 5.
    for idx in 0..4 {
        let slug = format!("extra-drift-{idx}");
        let out = stdout(repo.arc(&repo.root).args(["begin", &slug]));
        let wt = worktree_of(&out);
        fs::write(wt.join(format!("extra-{idx}.txt")), "x\n").unwrap();
        git(&wt, &["add", "."]);
        git(&wt, &["commit", "-m", "feat: extra"]);
    }

    // Fast-forward master to winner_head and assert winner integrated.
    git(&repo.root, &["merge", "--ff-only", &winner_head]);
    repo.arc(&repo.root)
        .args(["close", &winner_id, "--assert-integrated", &winner_head])
        .assert()
        .success();

    let events_before = fs::read_to_string(&events_file).unwrap();
    let dup_before = json_stdout(repo.arc(&repo.root).args(["show", &dup_id, "--json"]));

    let json = json_stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--sessions", "0", "--json"]),
    );
    assert_eq!(json["schema"], "arc-catchup/12", "{json}");
    let disp = &json["disposition"];
    assert_eq!(disp["authoritative"], false, "{disp}");

    let dup_row = disp["changes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["change_id"] == dup_id)
        .unwrap_or_else(|| panic!("missing {dup_id} in {disp}"));
    assert!(
        dup_row["base_drift_commits"].as_u64().unwrap_or(0) >= 1,
        "{dup_row}"
    );
    assert!(
        dup_row["target_path_overlap"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p == "shared.rs"),
        "{dup_row}"
    );
    assert!(
        dup_row["supersession_candidates"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["change_id"] == winner_id),
        "{dup_row}"
    );
    assert!(
        dup_row["range_diff_hint"]
            .as_str()
            .is_some_and(|hint| hint.contains("git range-diff")),
        "{dup_row}"
    );
    assert!(
        dup_row["suggested_commands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|cmd| cmd.as_str().is_some_and(|c| c.contains(&format!(
                "arc close {dup_id} --abandoned --cleanup --superseded-by {winner_id}"
            )))),
        "{dup_row}"
    );

    let artifacts = disp["artifacts"].as_array().unwrap();
    let todo_row = artifacts
        .iter()
        .find(|row| row["file"] == aged_todo)
        .unwrap_or_else(|| panic!("missing {aged_todo} in {disp}"));
    assert!(todo_row["age_days"].as_u64().unwrap() >= 14, "{todo_row}");
    assert_eq!(todo_row["claimed"], false, "{todo_row}");
    assert!(
        todo_row["supersession_candidates"]
            .as_array()
            .unwrap()
            .iter()
            .any(|id| id == &winner_id),
        "{todo_row}"
    );
    assert!(
        todo_row["suggested_commands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|cmd| cmd
                .as_str()
                .is_some_and(|c| c.contains("arc journal consume") && c.contains("superseded"))),
        "{todo_row}"
    );

    let handoff_row = artifacts
        .iter()
        .find(|row| row["file"] == aged_handoff)
        .unwrap_or_else(|| panic!("missing {aged_handoff} in {disp}"));
    assert!(
        handoff_row["age_days"].as_u64().unwrap() >= 14,
        "{handoff_row}"
    );
    assert_eq!(handoff_row["claimed"], false, "{handoff_row}");
    assert!(
        handoff_row["suggested_commands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|cmd| cmd
                .as_str()
                .is_some_and(|c| c == format!("arc claim {aged_handoff}"))),
        "{handoff_row}"
    );

    // Default text output caps disposition rows at 5; --all shows all 7.
    let capped = stdout(repo.arc(&repo.root).args(["catchup", "--sessions", "0"]));
    assert!(
        capped.contains("disposition evidence (non-authoritative, 5 change(s), 2 artifact(s)):"),
        "{capped}"
    );
    assert!(capped.contains("(+2 more: arc catchup --all)"), "{capped}");
    let expanded = stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--sessions", "0", "--all"]),
    );
    assert!(expanded.contains(&aged_todo), "{expanded}");
    assert!(expanded.contains(&aged_handoff), "{expanded}");
    assert!(
        !expanded.contains("(+2 more: arc catchup --all)"),
        "{expanded}"
    );

    // Read-only guarantee: neither journal events nor ledger state changed.
    assert_eq!(fs::read_to_string(&events_file).unwrap(), events_before);
    let dup_after = json_stdout(repo.arc(&repo.root).args(["show", &dup_id, "--json"]));
    assert_eq!(dup_after["closure"], dup_before["closure"]);
    assert_eq!(dup_after["claim"], dup_before["claim"]);
}

fn find_real_sqlite3() -> PathBuf {
    for dir in std::env::var_os("PATH")
        .into_iter()
        .flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
    {
        let candidate = dir.join("sqlite3");
        if candidate.is_file() {
            return candidate;
        }
    }
    panic!("sqlite3 must be installed on PATH for T3 thread tests");
}

fn create_sqlite3_trap(dir: &Path) -> (String, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let trap_bin = dir.join("sqlite3-trap-bin");
    fs::create_dir_all(&trap_bin).unwrap();
    let marker = dir.join("sqlite3-invoked");
    let script = trap_bin.join("sqlite3");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\necho called >> \"{}\"\nexit 99\n",
            marker.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}",
        trap_bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    (path, marker)
}

fn create_sqlite3_counter(dir: &Path) -> (String, PathBuf) {
    use std::os::unix::fs::PermissionsExt;
    let real = find_real_sqlite3();
    let wrap_bin = dir.join("sqlite3-wrap-bin");
    fs::create_dir_all(&wrap_bin).unwrap();
    let count_file = dir.join("sqlite3-count");
    let script = wrap_bin.join("sqlite3");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\nprintf 'x' >> \"{}\"\nexec \"{}\" \"$@\"\n",
            count_file.display(),
            real.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}",
        wrap_bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    (path, count_file)
}

fn write_t3_thread_db(t3_home: &Path, env_id: &str, inserts: &str) -> PathBuf {
    let userdata = t3_home.join("userdata");
    fs::create_dir_all(&userdata).unwrap();
    fs::write(userdata.join("environment-id"), format!("{env_id}\n")).unwrap();
    let db = userdata.join("statev2.sqlite");
    let _ = fs::remove_file(&db);
    let schema = "CREATE TABLE orchestration_v2_projection_threads (
        thread_id TEXT PRIMARY KEY,
        title TEXT NOT NULL,
        default_provider TEXT,
        active_provider_thread_id TEXT,
        deleted_at TEXT,
        updated_at TEXT NOT NULL,
        payload_json TEXT NOT NULL
    );
    CREATE TABLE orchestration_v2_projection_provider_threads (
        provider_thread_id TEXT PRIMARY KEY,
        thread_id TEXT NOT NULL,
        last_run_ordinal INTEGER,
        payload_json TEXT NOT NULL
    );
    CREATE TABLE orchestration_v2_projection_messages (
        message_id TEXT PRIMARY KEY,
        thread_id TEXT NOT NULL,
        role TEXT NOT NULL,
        created_at TEXT NOT NULL,
        payload_json TEXT NOT NULL
    );
    CREATE TABLE orchestration_v2_projection_subagents (
        subagent_id TEXT PRIMARY KEY,
        thread_id TEXT NOT NULL,
        run_id TEXT,
        provider_thread_id TEXT,
        child_thread_id TEXT,
        origin TEXT NOT NULL,
        status TEXT NOT NULL,
        started_at TEXT,
        completed_at TEXT,
        updated_at TEXT NOT NULL,
        driver TEXT,
        provider_instance_id TEXT,
        completion_delivery_state TEXT
    );\n";
    let sql = format!("{schema}{inserts}");
    let status = std::process::Command::new(find_real_sqlite3())
        .arg(&db)
        .arg(&sql)
        .status()
        .unwrap();
    assert!(status.success(), "failed to seed T3 fixture db");
    db
}

#[test]
fn catchup_thread_refuses_bare_ids_and_missing_current_thread() {
    let repo = Repo::new();

    // Missing current thread: exit 2 and never falls back to project view.
    let missing = repo
        .arc(&repo.root)
        .env_remove("ARC_SESSION_LINK")
        .env_remove("T3CODE_THREAD_ID")
        .args(["catchup", "--thread"])
        .assert()
        .code(2)
        .get_output()
        .clone();
    let missing_out = String::from_utf8_lossy(&missing.stdout);
    let missing_err = String::from_utf8_lossy(&missing.stderr);
    assert!(
        !missing_out.contains("recent sessions") && !missing_out.contains("ledger:"),
        "must not fall back to project view:\n{missing_out}"
    );
    assert!(
        missing_err.contains("t3-thread://v2/<env>/<thread>") && missing_err.contains("t3:<id>"),
        "{missing_err}"
    );

    // Bare IDs, web URLs, empty shorthand, and invalid scheme versions refuse with exit 2.
    for bad in [
        "bare-thread-id",
        "https://claude.ai/code/session_01abc",
        "t3:",
        "t3-thread://v3/env/t1",
        "t3-thread://v2/env-only",
    ] {
        let out = repo
            .arc(&repo.root)
            .args(["catchup", "--thread", bad])
            .assert()
            .code(2)
            .get_output()
            .clone();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            err.contains("t3-thread://v2/<env>/<thread>") && err.contains("t3:<id>"),
            "bad={bad} err={err}"
        );
    }

    // T3CODE_THREAD_ID set without userdata/environment-id refuses with exit 2.
    let empty_t3 = repo.home.join("empty-t3");
    fs::create_dir_all(&empty_t3).unwrap();
    repo.arc(&repo.root)
        .env("T3CODE_HOME", &empty_t3)
        .env_remove("ARC_SESSION_LINK")
        .env("T3CODE_THREAD_ID", "t3-no-env")
        .args(["catchup", "--thread"])
        .assert()
        .code(2)
        .stderr(predicates::str::contains("t3-thread://v2/<env>/<thread>"));

    // Flag conflicts and requires.
    for bad_args in [
        vec!["catchup", "--thread", "t3:abc", "--startup"],
        vec!["catchup", "--thread", "t3:abc", "--session", "s1"],
        vec!["catchup", "--thread", "t3:abc", "--journal"],
        vec!["catchup", "--with-delegates"],
    ] {
        repo.arc(&repo.root).args(bad_args).assert().failure();
    }
}

#[test]
fn catchup_thread_matches_declared_recorded_and_inferred_single_query_with_delegates() {
    let repo = Repo::new();
    let env_id = "11111111-2222-4333-8444-555555555555";
    // Verbatim delegated child thread id containing colons and literal `%3A`.
    let thread_id = "thread:delegated-task:command%3Amcp%3A111%3Adelegate-task%3A222";
    let link = format!("t3-thread://v2/{env_id}/{thread_id}");
    let codex_lead = "sess-codex-lead";
    let claude_lead = "sess-claude-lead";
    let agy_child = "sess-agy-child";

    let t3_home = repo.home.join(".t3");
    let thread_payload = serde_json::json!({
        "branch": "feat/thread-ctx",
        "worktreePath": "/work/wt-thread-ctx"
    })
    .to_string()
    .replace('\'', "''");
    write_t3_thread_db(
        &t3_home,
        env_id,
        &format!(
            "INSERT INTO orchestration_v2_projection_threads VALUES
               ('{thread_id}', 'Multi-Model Lead', 'codex', 'pt-codex', NULL, '2026-12-20T12:00:00Z', '{thread_payload}'),
               ('child-t1', 'Delegate Antigravity', 'antigravity', 'pt-agy', NULL, '2026-12-20T12:01:00Z', '{{}}');
             INSERT INTO orchestration_v2_projection_provider_threads VALUES
               ('pt-codex', '{thread_id}', 1, '{{\"nativeThreadRef\":{{\"driver\":\"codex\",\"nativeId\":\"{codex_lead}\"}}}}'),
               ('pt-claude', '{thread_id}', 2, '{{\"nativeThreadRef\":{{\"driver\":\"claudeAgent\",\"nativeId\":\"{claude_lead}\"}}}}'),
               ('pt-agy', 'child-t1', 1, '{{\"nativeThreadRef\":{{\"driver\":\"antigravity\",\"nativeId\":\"{agy_child}\"}}}}');
             INSERT INTO orchestration_v2_projection_subagents VALUES
               ('sub-run', '{thread_id}', 'r1', 'pt-codex', 'child-t1', 'app_owned', 'running', '2026-12-20T12:01:00Z', NULL, '2026-12-20T12:01:00Z', 'antigravity', 'inst-1', 'pending'),
               ('sub-fail', '{thread_id}', 'r1', 'pt-codex', NULL, 'app_owned', 'failed', '2026-12-20T12:00:30Z', '2026-12-20T12:00:45Z', '2026-12-20T12:00:45Z', 'codex', 'inst-1', 'delivered'),
               ('sub-done', '{thread_id}', 'r1', 'pt-codex', NULL, 'app_owned', 'completed', '2026-12-20T12:00:10Z', '2026-12-20T12:00:20Z', '2026-12-20T12:00:20Z', 'claudeAgent', 'inst-1', 'delivered');"
        ),
    );

    // Change A: declared via PatchsetAdded.thread (different harness/session, no session_link).
    let out_a = stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "opencode")
            .env("ARC_SESSION", "sess-declared-only")
            .env_remove("ARC_SESSION_LINK")
            .args(["begin", "ch-declared", "--no-worktree"]),
    );
    let id_a = opened_change_id(&out_a);
    fs::write(repo.root.join("a.txt"), "a\n").unwrap();
    git(&repo.root, &["add", "a.txt"]);
    git(&repo.root, &["commit", "-m", "feat: declared"]);
    repo.arc(&repo.root)
        .env("ARC_HARNESS", "opencode")
        .env("ARC_SESSION", "sess-declared-only")
        .env_remove("ARC_SESSION_LINK")
        .args(["snapshot", &id_a, "--thread", &format!("t3:{thread_id}")])
        .assert()
        .success();
    git(&repo.root, &["checkout", "master"]);

    // Change B: recorded via opened_session_link (different harness/session).
    let out_b = stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "opencode")
            .env("ARC_SESSION", "sess-recorded-only")
            .env("ARC_SESSION_LINK", &link)
            .args(["begin", "ch-recorded", "--no-worktree"]),
    );
    let id_b = opened_change_id(&out_b);
    git(&repo.root, &["checkout", "master"]);

    // Change C: inferred via thread's Claude session (no session_link).
    let out_c = stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "claude")
            .env("ARC_SESSION", claude_lead)
            .env_remove("ARC_SESSION_LINK")
            .args(["begin", "ch-inferred-thread", "--no-worktree"]),
    );
    let id_c = opened_change_id(&out_c);
    git(&repo.root, &["checkout", "master"]);

    // Change D: inferred via delegate child's Antigravity session (no session_link).
    let out_d = stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "antigravity")
            .env("ARC_SESSION", agy_child)
            .env_remove("ARC_SESSION_LINK")
            .args(["begin", "ch-inferred-delegate", "--no-worktree"]),
    );
    let id_d = opened_change_id(&out_d);
    git(&repo.root, &["checkout", "master"]);

    // Change E: unrelated.
    let _out_e = stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "codex")
            .env("ARC_SESSION", "sess-unrelated")
            .env_remove("ARC_SESSION_LINK")
            .args(["begin", "ch-unrelated", "--no-worktree"]),
    );
    git(&repo.root, &["checkout", "master"]);

    // Journal artifacts (recorded, inferred thread, inferred delegate), workbench, and progress series.
    let art_rec = stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "opencode")
            .env("ARC_SESSION", "sess-recorded-only")
            .env("ARC_SESSION_LINK", &link)
            .args(["journal", "note", "art-rec", "--title", "Recorded Note"]),
    );
    let art_rec_file = Path::new(art_rec.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();

    let art_inf = stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "codex")
            .env("ARC_SESSION", codex_lead)
            .env_remove("ARC_SESSION_LINK")
            .args([
                "journal",
                "note",
                "art-inf",
                "--title",
                "Inferred Lead Note",
            ]),
    );
    let art_inf_file = Path::new(art_inf.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();

    let art_del = stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "antigravity")
            .env("ARC_SESSION", agy_child)
            .env_remove("ARC_SESSION_LINK")
            .args([
                "journal",
                "note",
                "art-del",
                "--title",
                "Inferred Delegate Note",
            ]),
    );
    let art_del_file = Path::new(art_del.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();

    repo.arc(&repo.root)
        .env("ARC_HARNESS", "opencode")
        .env("ARC_SESSION", "sess-recorded-only")
        .env("ARC_SESSION_LINK", &link)
        .args([
            "journal",
            "workbench",
            "wb-thread",
            "--purpose",
            "thread scratch",
        ])
        .assert()
        .success();

    repo.arc(&repo.root)
        .env("ARC_HARNESS", "claude")
        .env("ARC_SESSION", claude_lead)
        .env_remove("ARC_SESSION_LINK")
        .args([
            "progress",
            "start",
            "thread-series",
            "--title",
            "Thread Series",
        ])
        .assert()
        .success();

    let (wrap_path, count_file) = create_sqlite3_counter(&repo.home);
    let shorthand = format!("t3:{thread_id}");
    let json = json_stdout(
        repo.arc(&repo.root)
            .env("T3CODE_HOME", &t3_home)
            .env("PATH", &wrap_path)
            .args(["catchup", "--thread", &shorthand, "--json"]),
    );
    assert_eq!(
        fs::read_to_string(&count_file).unwrap_or_default().len(),
        1,
        "catchup --thread must execute exactly ONE sqlite3 projection query"
    );
    assert_eq!(json["schema"], "arc-catchup-thread/1", "{json}");
    assert_eq!(json["thread"]["thread_id"], thread_id, "{json}");

    let ctx = &json["t3_context"];
    assert_eq!(ctx["basis"], "t3-projection", "{json}");
    assert_eq!(ctx["authoritative"], false, "{json}");
    assert_eq!(ctx["title"], "Multi-Model Lead", "{json}");
    assert_eq!(ctx["branch"], "feat/thread-ctx", "{json}");
    assert_eq!(ctx["worktree_path"], "/work/wt-thread-ctx", "{json}");
    assert_eq!(ctx["delegate_counts"]["total"], 3, "{json}");
    assert_eq!(ctx["delegate_counts"]["active"], 1, "{json}");
    assert_eq!(ctx["delegate_counts"]["failed"], 1, "{json}");
    assert_eq!(
        ctx["drill_down_command"],
        format!("tapes exchange --delegates {link}"),
        "{json}"
    );

    let declared_ids: Vec<&str> = json["declared"]["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["change_id"].as_str().unwrap())
        .collect();
    assert_eq!(declared_ids, vec![id_a.as_str()], "{json}");

    let recorded_ids: Vec<&str> = json["recorded"]["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["change_id"].as_str().unwrap())
        .collect();
    assert_eq!(recorded_ids, vec![id_b.as_str()], "{json}");
    assert!(json["recorded"]["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a["id"] == art_rec_file));
    assert!(
        json["recorded"]["workbenches"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["id"]
                .as_str()
                .is_some_and(|id| id.starts_with("wb-thread-"))),
        "{json}"
    );

    assert_eq!(json["inferred"]["basis"], "t3-projection");
    assert_eq!(json["inferred"]["authoritative"], false);
    assert_eq!(json["inferred"]["include_delegates"], false);
    let inferred_ids: Vec<&str> = json["inferred"]["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["change_id"].as_str().unwrap())
        .collect();
    assert_eq!(
        inferred_ids,
        vec![id_c.as_str()],
        "without --with-delegates, delegate change D must not match: {json}"
    );
    let inf_art_ids: Vec<&str> = json["inferred"]["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["id"].as_str().unwrap())
        .collect();
    assert_eq!(inf_art_ids, vec![art_inf_file.as_str()], "{json}");
    assert!(json["inferred"]["progress_series"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["id"].as_str().unwrap().contains("thread-series")));

    // Now with --with-delegates: still exactly ONE sqlite3 call, and delegate items join inferred.
    let _ = fs::remove_file(&count_file);
    let del_json = json_stdout(
        repo.arc(&repo.root)
            .env("T3CODE_HOME", &t3_home)
            .env("PATH", &wrap_path)
            .args([
                "catchup",
                "--thread",
                &shorthand,
                "--with-delegates",
                "--json",
            ]),
    );
    assert_eq!(
        fs::read_to_string(&count_file).unwrap_or_default().len(),
        1,
        "catchup --thread --with-delegates must still execute exactly ONE sqlite3 query"
    );
    assert_eq!(del_json["inferred"]["include_delegates"], true);
    let del_change_ids: Vec<&str> = del_json["inferred"]["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["change_id"].as_str().unwrap())
        .collect();
    assert!(
        del_change_ids.contains(&id_c.as_str()) && del_change_ids.contains(&id_d.as_str()),
        "{del_json}"
    );
    assert!(
        del_json["inferred"]["artifacts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["id"] == art_del_file),
        "{del_json}"
    );

    // Bare `--thread` resolves from ARC_SESSION_LINK, and text output carries all labels cleanly.
    let text = stdout(
        repo.arc(&repo.root)
            .env("T3CODE_HOME", &t3_home)
            .env("ARC_SESSION_LINK", &link)
            .args(["catchup", "--thread"]),
    );
    assert!(text.contains(&format!("thread: {link}")), "{text}");
    assert!(
        text.contains("t3 context (advisory, t3-projection):"),
        "{text}"
    );
    assert!(text.contains("declared (1):"), "{text}");
    assert!(text.contains("recorded (3):"), "{text}");
    assert!(text.contains("inferred ("), "{text}");
    assert!(
        !text.contains('\u{2014}') && !text.contains('\u{00b7}'),
        "{text}"
    );

    // A change opened under the link and written to under it again is
    // printed once.
    stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "opencode")
            .env("ARC_SESSION", "sess-recorded-only")
            .env("ARC_SESSION_LINK", &link)
            .args(["rounds", "comment", &id_a, "--body", "seen again"]),
    );
    let text = stdout(
        repo.arc(&repo.root)
            .env("T3CODE_HOME", &t3_home)
            .args(["catchup", "--thread", &shorthand]),
    );
    assert_eq!(text.matches(&id_a).count(), 1, "{text}");
    assert!(
        text.contains("  1 change(s) listed above also recorded this thread"),
        "{text}"
    );

    // A row both recorded under the link and matched by a projected session
    // is printed once, and the other match is counted. JSON keeps both.
    let twice = stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "codex")
            .env("ARC_SESSION", codex_lead)
            .env("ARC_SESSION_LINK", &link)
            .args(["journal", "note", "art-twice", "--title", "Matched Twice"]),
    );
    let twice = Path::new(twice.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let read = |extra: &[&str]| {
        stdout(
            repo.arc(&repo.root)
                .env("T3CODE_HOME", &t3_home)
                .args(["catchup", "--thread", &shorthand])
                .args(extra),
        )
    };
    let text = read(&[]);
    assert_eq!(text.matches(&twice).count(), 1, "{text}");
    assert!(
        text.contains("  1 item(s) listed above also match a projected session"),
        "{text}"
    );
    assert!(text.contains(&art_inf_file), "{text}");
    let json: serde_json::Value = serde_json::from_str(&read(&["--json"])).unwrap();
    for group in ["recorded", "inferred"] {
        assert!(
            json[group]["artifacts"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["id"] == twice.as_str()),
            "{group}: {json}"
        );
    }
}

/// Work left uncommitted in an open change's own worktree is in no patchset,
/// so the worktree row is the one place a takeover can see it.
#[test]
fn catchup_names_uncommitted_work_in_an_open_change_worktree() {
    let repo = Repo::new();
    repo.commit(&repo.root, "kept.txt", "kept\n", "feat: base");
    stdout(repo.arc(&repo.root).args(["begin", "unfinished"]));
    let worktree = repo.home.join(".worktrees/repo-unfinished");
    let clean = stdout(repo.arc(&repo.root).args(["catchup", "--sessions", "0"]));
    assert!(!clean.contains("uncommitted"), "{clean}");

    fs::write(worktree.join("kept.txt"), "half a repair\n").unwrap();
    fs::write(worktree.join("new.txt"), "new\n").unwrap();
    let text = stdout(repo.arc(&repo.root).args(["catchup", "--sessions", "0"]));
    assert!(
        text.contains("repo-unfinished  1 uncommitted, 1 untracked"),
        "{text}"
    );
    let json = json_stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--sessions", "0", "--json"]),
    );
    let usage = &json["worktrees"]["changes"][0];
    assert_eq!(usage["dirty_files"], 1, "{json}");
    assert_eq!(usage["untracked_files"], 1, "{json}");

    // A directory Git cannot open may hold work, so the row says so.
    use std::os::unix::fs::PermissionsExt;
    let private = worktree.join("private");
    fs::create_dir(&private).unwrap();
    fs::write(private.join("work.txt"), "work\n").unwrap();
    fs::set_permissions(&private, fs::Permissions::from_mode(0o000)).unwrap();
    let readable = fs::read_dir(&private).is_ok();
    let text = stdout(repo.arc(&repo.root).args(["catchup", "--sessions", "0"]));
    fs::set_permissions(&private, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(
        !text.contains("uncommitted work unread"),
        readable,
        "{text}"
    );
}

fn absorbed_worktree(repo: &Repo) -> (PathBuf, String) {
    let opened = stdout(repo.arc(&repo.root).args(["begin", "absorbed"]));
    let id = opened_change_id(&opened);
    let worktree = repo.home.join(".worktrees/repo-absorbed");
    repo.commit(&worktree, "feature", "same\n", "feat: original");
    repo.commit(&repo.root, "feature", "same\n", "feat: equivalent");
    (worktree, format!("arc close {id} --abandoned --cleanup"))
}

/// An absorbed branch can still hold edits behind an inaccessible parent.
#[test]
fn catchup_withholds_cleanup_when_the_worktree_cannot_be_reached() {
    use std::os::unix::fs::PermissionsExt;
    let uid = std::process::Command::new("id").arg("-u").output().unwrap();
    assert!(uid.status.success(), "{uid:?}");
    if String::from_utf8_lossy(&uid.stdout).trim() == "0" {
        eprintln!("skipping unreachable worktree: root bypasses directory permissions");
        return;
    }

    struct Restore<'a>(&'a Path, fs::Permissions);
    impl Drop for Restore<'_> {
        fn drop(&mut self) {
            fs::set_permissions(self.0, self.1.clone()).unwrap();
        }
    }

    let repo = Repo::new();
    let (worktree, cleanup) = absorbed_worktree(&repo);
    fs::write(worktree.join("feature"), "unfinished\n").unwrap();
    let parent = worktree.parent().unwrap();
    let _restore = Restore(parent, fs::metadata(parent).unwrap().permissions());
    fs::set_permissions(parent, fs::Permissions::from_mode(0o000)).unwrap();
    let text = stdout(repo.arc(&repo.root).args(["catchup", "--sessions", "0"]));
    assert!(!text.contains(&cleanup), "{text}");
    assert!(text.contains("uncommitted work unread"), "{text}");
}

/// A missing directory permits cleanup advice. A file at the recorded path
/// needs inspection, even when Git has forgotten the checkout.
#[test]
fn catchup_distinguishes_a_removed_worktree_from_a_replaced_one() {
    let repo = Repo::new();
    let (worktree, cleanup) = absorbed_worktree(&repo);
    git(
        &repo.root,
        &["worktree", "remove", worktree.to_str().unwrap()],
    );
    let catchup = || stdout(repo.arc(&repo.root).args(["catchup", "--sessions", "0"]));
    let missing = catchup();
    assert!(missing.contains(&cleanup), "{missing}");
    assert!(!missing.contains("uncommitted work unread"), "{missing}");

    fs::write(&worktree, "unexpected content\n").unwrap();
    let replaced = catchup();
    assert!(!replaced.contains(&cleanup), "{replaced}");
    assert!(replaced.contains("uncommitted work unread"), "{replaced}");

    let parent = worktree.parent().unwrap();
    fs::remove_file(&worktree).unwrap();
    fs::remove_dir(parent).unwrap();
    fs::write(parent, "a file in place of the parent\n").unwrap();
    let absent = catchup();
    assert!(absent.contains(&cleanup), "{absent}");
    assert!(!absent.contains("uncommitted work unread"), "{absent}");
}

#[test]
fn catchup_thread_refuses_explicit_projection_failures() {
    let repo = Repo::new();
    let missing_home = repo.home.join("missing-t3-home");
    fs::create_dir_all(&missing_home).unwrap();

    // 1. Missing store for t3:<id>
    repo.arc(&repo.root)
        .env("T3CODE_HOME", &missing_home)
        .args(["catchup", "--thread", "t3:any-thread"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("no T3 store found"));

    // Seed a real store with local env.
    let t3_home = repo.home.join(".t3");
    let local_env = "aaaaaaaa-1111-4111-8111-111111111111";
    let remote_env = "bbbbbbbb-2222-4222-8222-222222222222";
    write_t3_thread_db(
        &t3_home,
        local_env,
        "INSERT INTO orchestration_v2_projection_threads VALUES
           ('known-t', 'Known', 'codex', 'pt-1', NULL, '2026-12-20T12:00:00Z', '{}');",
    );

    // 2. sqlite3 missing from PATH
    let empty_bin = repo.home.join("empty-bin");
    fs::create_dir_all(&empty_bin).unwrap();
    repo.arc(&repo.root)
        .env("T3CODE_HOME", &t3_home)
        .env("PATH", &empty_bin)
        .args(["catchup", "--thread", "t3:known-t"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("sqlite3 not found on PATH"));

    // 3. Thread not found
    repo.arc(&repo.root)
        .env("T3CODE_HOME", &t3_home)
        .args(["catchup", "--thread", "t3:missing-t"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("T3 thread not found"));

    // 4. Environment mismatch with --with-delegates (must never invoke sqlite3)
    let (trap_path, marker) = create_sqlite3_trap(&repo.home);
    repo.arc(&repo.root)
        .env("T3CODE_HOME", &t3_home)
        .env("PATH", &trap_path)
        .args([
            "catchup",
            "--thread",
            &format!("t3-thread://v2/{remote_env}/known-t"),
            "--with-delegates",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("environment mismatch"));
    assert!(
        !marker.exists(),
        "environment mismatch must never query sqlite3"
    );
}

#[test]
fn catchup_thread_matches_remote_v2_link_by_exact_equality_without_querying_local_store() {
    let repo = Repo::new();
    let local_env = "aaaaaaaa-1111-4111-8111-111111111111";
    let remote_env = "bbbbbbbb-2222-4222-8222-222222222222";
    let shared_tid = "shared-thread-id";
    let remote_link = format!("t3-thread://v2/{remote_env}/{shared_tid}");
    let local_link = format!("t3-thread://v2/{local_env}/{shared_tid}");

    let t3_home = repo.home.join(".t3");
    write_t3_thread_db(
        &t3_home,
        local_env,
        &format!(
            "INSERT INTO orchestration_v2_projection_threads VALUES
               ('{shared_tid}', 'Local Thread', 'codex', 'pt-1', NULL, '2026-12-20T12:00:00Z', '{{}}');
             INSERT INTO orchestration_v2_projection_provider_threads VALUES
               ('pt-1', '{shared_tid}', 1, '{{\"nativeThreadRef\":{{\"driver\":\"codex\",\"nativeId\":\"local-sess\"}}}}');"
        ),
    );

    let out_remote = stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "codex")
            .env("ARC_SESSION", "remote-sess")
            .env("ARC_SESSION_LINK", &remote_link)
            .args(["begin", "ch-remote", "--no-worktree"]),
    );
    let id_remote = opened_change_id(&out_remote);
    git(&repo.root, &["checkout", "master"]);

    let _out_local = stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "codex")
            .env("ARC_SESSION", "other-local-sess")
            .env("ARC_SESSION_LINK", &local_link)
            .args(["begin", "ch-local", "--no-worktree"]),
    );
    git(&repo.root, &["checkout", "master"]);

    let _out_native = stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "codex")
            .env("ARC_SESSION", "local-sess")
            .env_remove("ARC_SESSION_LINK")
            .args(["begin", "ch-local-native", "--no-worktree"]),
    );
    git(&repo.root, &["checkout", "master"]);

    let art_remote = stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "codex")
            .env("ARC_SESSION", "remote-sess")
            .env("ARC_SESSION_LINK", &remote_link)
            .args(["journal", "note", "remote-note", "--title", "Remote Note"]),
    );
    let art_remote_file = Path::new(art_remote.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let _art_local = stdout(
        repo.arc(&repo.root)
            .env("ARC_HARNESS", "codex")
            .env("ARC_SESSION", "other-local-sess")
            .env("ARC_SESSION_LINK", &local_link)
            .args(["journal", "note", "local-note", "--title", "Local Note"]),
    );

    let (trap_path, marker) = create_sqlite3_trap(&repo.home);
    let json = json_stdout(
        repo.arc(&repo.root)
            .env("T3CODE_HOME", &t3_home)
            .env("PATH", &trap_path)
            .args(["catchup", "--thread", &remote_link, "--json"]),
    );
    assert!(
        !marker.exists(),
        "remote v2 link must never query local sqlite3"
    );
    assert_eq!(json["thread"]["remote_only"], true, "{json}");
    assert_eq!(json["thread"]["env_matches_local"], false, "{json}");
    assert_eq!(json["inferred"]["queried"], false, "{json}");
    assert!(json["inferred"]["changes"].as_array().unwrap().is_empty());

    let recorded_ids: Vec<&str> = json["recorded"]["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["change_id"].as_str().unwrap())
        .collect();
    assert_eq!(recorded_ids, vec![id_remote.as_str()], "{json}");

    let rec_art_ids: Vec<&str> = json["recorded"]["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["id"].as_str().unwrap())
        .collect();
    assert_eq!(rec_art_ids, vec![art_remote_file.as_str()], "{json}");
}

#[test]
fn catchup_marks_current_thread_first_without_sqlite_and_keeps_other_work() {
    let repo = Repo::new();
    let env_id = "cccccccc-3333-4333-8333-333333333333";
    let thread_id = "t3-current-thread";
    let link = format!("t3-thread://v2/{env_id}/{thread_id}");
    let t3_home = repo.home.join(".t3");
    write_t3_thread_db(
        &t3_home,
        env_id,
        &format!(
            "INSERT INTO orchestration_v2_projection_threads VALUES
               ('{thread_id}', 'Current', 'codex', 'pt-1', NULL, '2026-12-20T12:00:00Z', '{{}}');"
        ),
    );

    let out_other = stdout(repo.arc(&repo.root).env_remove("ARC_SESSION_LINK").args([
        "begin",
        "aaa-other",
        "--no-worktree",
    ]));
    let id_other = opened_change_id(&out_other);
    git(&repo.root, &["checkout", "master"]);

    let out_mine = stdout(repo.arc(&repo.root).env("ARC_SESSION_LINK", &link).args([
        "begin",
        "zzz-mine",
        "--no-worktree",
    ]));
    let id_mine = opened_change_id(&out_mine);
    git(&repo.root, &["checkout", "master"]);

    // File one matching plan first, then 3 newer unrelated plans so the matching
    // item would fall past the 3-item preview without current-thread sorting.
    let mine_plan = stdout(repo.arc(&repo.root).env("ARC_SESSION_LINK", &link).args([
        "journal",
        "plan",
        "mine-plan",
        "--title",
        "My Thread Plan",
    ]));
    let mine_file = Path::new(mine_plan.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    std::thread::sleep(std::time::Duration::from_millis(20));
    for i in 1..=3 {
        repo.arc(&repo.root)
            .env_remove("ARC_SESSION_LINK")
            .args([
                "journal",
                "plan",
                &format!("other-plan-{i}"),
                "--title",
                &format!("Other Plan {i}"),
            ])
            .assert()
            .success();
    }

    let (trap_path, marker) = create_sqlite3_trap(&repo.home);
    let text = stdout(
        repo.arc(&repo.root)
            .env("T3CODE_HOME", &t3_home)
            .env("ARC_SESSION_LINK", &link)
            .env("PATH", &trap_path)
            .args(["catchup", "--sessions", "0"]),
    );
    assert!(
        !marker.exists(),
        "bare catchup --sessions 0 must perform ZERO sqlite3 reads"
    );
    let opened_block = text.split("opened (2):").nth(1).expect(&text);
    let mine_pos = opened_block.find(&id_mine).expect(opened_block);
    let other_pos = opened_block.find(&id_other).expect(opened_block);
    assert!(
        mine_pos < other_pos,
        "current-thread change must sort first:\n{opened_block}"
    );
    assert!(opened_block.contains("[this thread]"), "{opened_block}");

    let journal_block = text.split("journal:").nth(1).expect(&text);
    assert!(
        journal_block.contains(&format!(
            "{mine_file}  plan  # My Thread Plan [this thread]"
        )),
        "matching journal item must surface first in preview:\n{journal_block}"
    );
    assert!(
        journal_block.contains("other-plan-"),
        "other journal items stay visible:\n{journal_block}"
    );

    let json = json_stdout(
        repo.arc(&repo.root)
            .env("T3CODE_HOME", &t3_home)
            .env("ARC_SESSION_LINK", &link)
            .env("PATH", &trap_path)
            .args(["catchup", "--sessions", "0", "--json"]),
    );
    assert!(
        !marker.exists(),
        "bare catchup --json must perform ZERO sqlite3 reads"
    );
    assert_eq!(json["schema"], "arc-catchup/12", "{json}");
    let opened_json = json["ledger"]["opened"].as_array().unwrap();
    assert_eq!(opened_json.len(), 2, "{json}");
    assert_eq!(opened_json[0]["change_id"], id_mine, "{json}");
    assert_eq!(opened_json[0]["current_thread"], true, "{json}");
    assert_eq!(opened_json[1]["change_id"], id_other, "{json}");
    assert!(opened_json[1].get("current_thread").is_none(), "{json}");

    let journal_open = json["journal"]["open"].as_array().unwrap();
    assert_eq!(journal_open.len(), 4, "{json}");
    assert_eq!(journal_open[0]["file"], mine_file, "{json}");
    assert_eq!(journal_open[0]["current_thread"], true, "{json}");
}

#[test]
fn catchup_reports_and_clears_t3_checkout_residue() {
    let repo = Repo::new();
    let t3_home = repo.home.join(".t3");
    let t3_wt = t3_home.join("worktrees/proj/wt-residue");
    fs::create_dir_all(t3_wt.parent().unwrap()).unwrap();
    git(
        &repo.root,
        &[
            "worktree",
            "add",
            "-b",
            "feat/t3-res",
            t3_wt.to_str().unwrap(),
            "master",
        ],
    );

    let out = stdout(
        repo.arc(&t3_wt)
            .env("T3CODE_HOME", &t3_home)
            .args(["begin", "t3-residue-item"]),
    );
    let change_id = opened_change_id(&out);
    fs::write(t3_wt.join("res.txt"), "residue\n").unwrap();
    git(&t3_wt, &["add", "res.txt"]);
    git(&t3_wt, &["commit", "-m", "feat: residue"]);
    repo.arc(&t3_wt)
        .env("T3CODE_HOME", &t3_home)
        .args(["snapshot", &change_id])
        .assert()
        .success();
    repo.arc(&t3_wt)
        .env("T3CODE_HOME", &t3_home)
        .args([
            "debt",
            &change_id,
            "--reason",
            "residue fixture",
            "--kind",
            "nothing-read",
        ])
        .assert()
        .success();
    repo.arc(&t3_wt)
        .env("T3CODE_HOME", &t3_home)
        .args(["land", &change_id])
        .assert()
        .success();
    assert!(
        t3_wt.is_dir(),
        "host-owned T3 worktree remains after integrate"
    );

    let (trap_path, marker) = create_sqlite3_trap(&repo.home);
    let text = stdout(
        repo.arc(&repo.root)
            .env("T3CODE_HOME", &t3_home)
            .env("PATH", &trap_path)
            .args(["catchup", "--sessions", "0"]),
    );
    assert!(
        !marker.exists(),
        "residue scan must perform ZERO sqlite3 reads"
    );
    assert!(text.contains("t3 checkout residue (1):"), "{text}");
    assert!(
        text.contains(&change_id)
            && text.contains("feat/t3-res")
            && text.contains("settle the T3 thread to release"),
        "{text}"
    );

    let json = json_stdout(
        repo.arc(&repo.root)
            .env("T3CODE_HOME", &t3_home)
            .env("PATH", &trap_path)
            .args(["catchup", "--sessions", "0", "--json"]),
    );
    let residue = json["t3_checkout_residue"].as_array().unwrap();
    assert_eq!(residue.len(), 1, "{json}");
    assert_eq!(residue[0]["change_id"], change_id, "{json}");
    assert_eq!(residue[0]["branch"], "feat/t3-res", "{json}");
    assert_eq!(
        residue[0]["hint"], "settle the T3 thread to release",
        "{json}"
    );

    // Removing the worktree directory clears the residue entry.
    git(
        &repo.root,
        &["worktree", "remove", "--force", t3_wt.to_str().unwrap()],
    );
    let clean_text = stdout(repo.arc(&repo.root).env("T3CODE_HOME", &t3_home).args([
        "catchup",
        "--sessions",
        "0",
    ]));
    assert!(!clean_text.contains("t3 checkout residue"), "{clean_text}");
    let clean_json = json_stdout(repo.arc(&repo.root).env("T3CODE_HOME", &t3_home).args([
        "catchup",
        "--sessions",
        "0",
        "--json",
    ]));
    assert!(
        clean_json.get("t3_checkout_residue").is_none(),
        "{clean_json}"
    );
}

#[test]
fn catchup_journal_archived_matches_journal_catchup_archived() {
    let repo = Repo::new();
    let note_out = stdout(repo.arc(&repo.root).args([
        "journal",
        "note",
        "cold-entry",
        "--title",
        "Cold Entry",
    ]));
    let file = Path::new(note_out.trim())
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    repo.arc(&repo.root)
        .args(["journal", "archive", &file])
        .assert()
        .success();

    let canonical_json =
        json_stdout(
            repo.arc(&repo.root)
                .args(["catchup", "--journal", "--archived", "--json"]),
        );
    assert_eq!(canonical_json["schema"], "arc-journal-catchup/9");
    assert!(
        canonical_json["files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["file"] == file),
        "{canonical_json}"
    );
    let canonical_text = stdout(
        repo.arc(&repo.root)
            .args(["catchup", "--journal", "--archived"]),
    );
    assert!(canonical_text.contains(&file), "{canonical_text}");
}

#[test]
fn catchup_assigned_to_filters_ledger_buckets_like_inbox() {
    let repo = Repo::new();
    let id_codex = opened_change_id(&stdout(
        repo.arc(&repo.root).args(["begin", "assigned-codex"]),
    ));
    let id_claude = opened_change_id(&stdout(
        repo.arc(&repo.root).args(["begin", "assigned-claude"]),
    ));
    repo.arc(&repo.root)
        .args(["metadata", &id_codex, "--assign", "codex"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["metadata", &id_claude, "--assign", "claude"])
        .assert()
        .success();

    let catchup_json = json_stdout(repo.arc(&repo.root).args([
        "catchup",
        "--sessions",
        "0",
        "--assigned-to",
        "codex",
        "--json",
    ]));
    assert_eq!(catchup_json["ledger"]["assigned_to"], "codex");
    assert!(
        catchup_json["ledger"]["opened"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["change_id"] == id_codex)),
        "{catchup_json}"
    );
    let rendered = catchup_json["ledger"].to_string();
    assert!(rendered.contains(&id_codex), "{rendered}");
    assert!(!rendered.contains(&id_claude), "{rendered}");

    let catchup_text =
        stdout(
            repo.arc(&repo.root)
                .args(["catchup", "--sessions", "0", "--assigned-to", "codex"]),
        );
    let ledger_section = catchup_text
        .split("worktrees:")
        .next()
        .unwrap_or(&catchup_text);
    assert!(ledger_section.contains(&id_codex), "{catchup_text}");
    assert!(!ledger_section.contains(&id_claude), "{catchup_text}");
}

#[test]
fn message_list_global_and_filtered_matches_messages() {
    let repo = Repo::new();
    let id_a = opened_change_id(&stdout(repo.arc(&repo.root).args(["begin", "msg-a"])));
    let id_b = opened_change_id(&stdout(repo.arc(&repo.root).args(["begin", "msg-b"])));
    repo.arc(&repo.root)
        .args([
            "message",
            &id_a,
            "--type",
            "note",
            "--severity",
            "info",
            "--summary",
            "alpha note",
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "message",
            &id_b,
            "--type",
            "discovery",
            "--severity",
            "warning",
            "--summary",
            "beta warning",
        ])
        .assert()
        .success();

    let all_via_message = json_stdout(
        repo.arc(&repo.root)
            .env_remove("ARC_ACTOR")
            .env_remove("ARC_HARNESS")
            .env_remove("ARC_SESSION")
            .args(["message", "--list", "--json"]),
    );
    assert_eq!(all_via_message.as_array().unwrap().len(), 2);

    let filtered_global = json_stdout(
        repo.arc(&repo.root)
            .env_remove("ARC_ACTOR")
            .env_remove("ARC_HARNESS")
            .env_remove("ARC_SESSION")
            .args([
                "message",
                "--list",
                "--type",
                "discovery",
                "--severity",
                "warning",
                "--json",
            ]),
    );
    assert_eq!(filtered_global.as_array().unwrap().len(), 1);
    assert_eq!(filtered_global[0]["summary"], "beta warning");

    let filtered_change = json_stdout(repo.arc(&repo.root).args([
        "message",
        &id_a,
        "--list",
        "--type",
        "note",
        "--severity",
        "info",
        "--json",
    ]));
    assert_eq!(filtered_change.as_array().unwrap().len(), 1);
    assert_eq!(filtered_change[0]["summary"], "alpha note");

    let since_future = json_stdout(repo.arc(&repo.root).args([
        "message",
        "--list",
        "--since",
        "2099-01-01T00:00:00Z",
        "--json",
    ]));
    assert_eq!(since_future.as_array().unwrap().len(), 0);

    let text = stdout(
        repo.arc(&repo.root)
            .env_remove("ARC_ACTOR")
            .env_remove("ARC_HARNESS")
            .env_remove("ARC_SESSION")
            .args(["message", "--list", "--type", "discovery"]),
    );
    assert!(text.contains("beta warning"), "{text}");
    assert!(!text.contains("alpha note"), "{text}");
}

#[test]
fn catchup_thread_exposes_advisory_native_sessions_with_zero_arc_writes_round_trip() {
    let repo = Repo::new();
    let env_id = "dddddddd-4444-4444-8444-444444444444";
    let parent_tid = "parent-lead-thread";
    let delegate_tid = "failed-delegate-thread";
    let delegate_native_id = "ae74cc12-04b8-4eae-8024-66843a24e2c9";
    let parent_native_id = "codex-parent-session";
    let t3_home = repo.home.join(".t3");

    write_t3_thread_db(
        &t3_home,
        env_id,
        &format!(
            "INSERT INTO orchestration_v2_projection_threads VALUES
               ('{parent_tid}', 'Parent Lead', 'codex', 'pt-parent', NULL, '2026-12-25T07:00:00Z', '{{}}'),
               ('{delegate_tid}', 'Clearing Delegate', 'claudeAgent', 'pt-delegate', NULL, '2026-12-25T07:05:00Z', '{{}}');
             INSERT INTO orchestration_v2_projection_provider_threads VALUES
               ('pt-parent', '{parent_tid}', 1, '{{\"nativeThreadRef\":{{\"driver\":\"codex\",\"nativeId\":\"{parent_native_id}\"}}}}'),
               ('pt-delegate', '{delegate_tid}', 1, '{{\"nativeThreadRef\":{{\"driver\":\"claudeAgent\",\"nativeId\":\"{delegate_native_id}\"}}}}');
             INSERT INTO orchestration_v2_projection_subagents VALUES
               ('sa-failed', '{parent_tid}', 'run-1', 'pt-delegate', '{delegate_tid}', 'app-owned', 'failed', '2026-12-25T07:01:00Z', '2026-12-25T07:05:00Z', '2026-12-25T07:05:00Z', 'claudeAgent', NULL, NULL);"
        ),
    );

    // Zero Arc ledger or journal writes exist for `delegate_native_id`.
    // Forward direction: `--session <native_id>` resolves `t3_context.link`.
    let session_json = json_stdout(repo.arc(&repo.root).env("T3CODE_HOME", &t3_home).args([
        "catchup",
        "--session",
        delegate_native_id,
        "--json",
    ]));
    let link = session_json["t3_context"]["link"]
        .as_str()
        .expect("catchup --session should resolve t3_context.link");
    assert_eq!(
        session_json["t3_context"]["thread_id"], delegate_tid,
        "{session_json}"
    );
    assert_eq!(session_json["t3_context"]["authoritative"], false);

    // Reverse direction: `--thread <link>` exposes the T3-projected native
    // `(harness, session)` pair as advisory evidence while keeping
    // `inferred.matched_sessions` empty (zero Arc writes, no inferred authorship).
    let thread_json = json_stdout(
        repo.arc(&repo.root)
            .env("T3CODE_HOME", &t3_home)
            .args(["catchup", "--thread", link, "--json"]),
    );
    assert_eq!(
        thread_json["schema"], "arc-catchup-thread/1",
        "{thread_json}"
    );
    assert_eq!(thread_json["t3_context"]["thread_id"], delegate_tid);
    assert_eq!(thread_json["t3_context"]["authoritative"], false);
    assert_eq!(
        thread_json["t3_context"]["native_sessions"],
        serde_json::json!([{
            "harness": "claude",
            "session": delegate_native_id,
            "role": "thread",
        }]),
        "{thread_json}"
    );
    assert_eq!(thread_json["inferred"]["authoritative"], false);
    assert_eq!(thread_json["inferred"]["queried"], true);
    assert_eq!(
        thread_json["inferred"]["native_sessions"],
        serde_json::json!([{
            "harness": "claude",
            "session": delegate_native_id,
            "role": "thread",
        }]),
        "{thread_json}"
    );
    assert_eq!(
        thread_json["inferred"]["matched_sessions"],
        serde_json::json!([]),
        "{thread_json}"
    );
    assert_eq!(
        thread_json["inferred"]["changes"],
        serde_json::json!([]),
        "{thread_json}"
    );

    let thread_text = stdout(
        repo.arc(&repo.root)
            .env("T3CODE_HOME", &t3_home)
            .args(["catchup", "--thread", link]),
    );
    assert!(
        thread_text.contains(&format!(
            "Native sessions (projected, advisory): claude:{delegate_native_id} (thread)"
        )),
        "{thread_text}"
    );
    assert!(
        thread_text.contains(&format!(
            "no Arc ledger or journal writes recorded for projected session(s): claude:{delegate_native_id} (thread)"
        )),
        "{thread_text}"
    );
    assert!(
        !thread_text.contains('\u{2014}') && !thread_text.contains('\u{00b7}'),
        "{thread_text}"
    );

    // Parent thread with `--with-delegates` also surfaces the zero-write child
    // delegate's native session alongside its own native session.
    let parent_json = json_stdout(repo.arc(&repo.root).env("T3CODE_HOME", &t3_home).args([
        "catchup",
        "--thread",
        &format!("t3:{parent_tid}"),
        "--with-delegates",
        "--json",
    ]));
    assert_eq!(
        parent_json["inferred"]["native_sessions"],
        serde_json::json!([
            {
                "harness": "claude",
                "session": delegate_native_id,
                "role": "delegate",
            },
            {
                "harness": "codex",
                "session": parent_native_id,
                "role": "thread",
            }
        ]),
        "{parent_json}"
    );
    assert_eq!(
        parent_json["inferred"]["matched_sessions"],
        serde_json::json!([]),
        "{parent_json}"
    );
}
