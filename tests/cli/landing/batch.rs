use super::*;

/// Both approved members have to keep their own slot until the batch lands.
fn full_pool(gate: &str) -> (Repo, [String; 2]) {
    let repo = Repo::new();
    repo.redeclare_gates(&format!("[gates.smoke]\ncommand = {gate:?}\n"));
    repo.commit(
        &repo.root,
        ".arc/worktrees.toml",
        "[slots]\nsize = 2\nretain = [\"target\"]\n",
        "test: declare a slot pool",
    );
    let members = ["first", "second"].map(|slug| {
        let output = stdout(repo.arc(&repo.root).args(["begin", slug, "--slot"]));
        let id = opened_change_id(&output);
        let slot = slot_leased_to(&repo, &id).unwrap();
        let path = PathBuf::from(slot["path"].as_str().unwrap());
        repo.commit(&path, slug, slug, "test: add member file");
        stdout(repo.arc(&path).args(["snapshot", &id]));
        stdout(
            repo.arc(&path)
                .args(["review", &id, "--verdict", "approved"]),
        );
        id
    });
    (repo, members)
}

fn scratch(repo: &Repo) -> PathBuf {
    repo.home.join(format!(
        ".worktrees/repo-landing-{}",
        prepared_attempt(repo)
    ))
}

fn assert_removed(repo: &Repo, path: &std::path::Path) {
    assert!(!path.exists(), "left {}", path.display());
    assert!(
        !git_out(&repo.root, &["worktree", "list", "--porcelain"]).contains(path.to_str().unwrap())
    );
}

#[test]
fn members_holding_every_slot_land_with_evidence_at_the_composed_head() {
    let (repo, [first, second]) = full_pool("test -f first && test -f second");
    let out = stdout(
        repo.arc(&repo.root)
            .args(["land", "--together", &first, &second]),
    );
    let path = scratch(&repo);
    assert!(
        out.contains(&format!(
            "no free slot. Gates run in a disposable worktree that builds cold at {}",
            path.display()
        )),
        "{out}"
    );
    let runs: Vec<_> = change_events(&repo, &second)
        .into_iter()
        .filter(|event| event["event_type"] == "verification-recorded")
        .collect();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0]["landing"], prepared_attempt(&repo));
    assert_eq!(runs[0]["revision"], repo.head(&repo.root));
    for id in [first, second] {
        assert!(status(&repo, &id)["closure"].is_object());
    }
    assert_removed(&repo, &path);
}

#[test]
fn failed_cold_gate_preserves_member_leases_and_checkouts() {
    let (repo, [first, second]) = full_pool("false");
    let before = repo.head(&repo.root);
    let slots = slot_views(&repo);
    let failed = repo
        .arc(&repo.root)
        .args(["land", "--together", &first, &second])
        .output()
        .unwrap();
    assert_eq!(failed.status.code(), Some(5), "{}", stderr_of(&failed));
    assert!(stderr_of(&failed).contains("a required gate failed"));
    assert_eq!(repo.head(&repo.root), before);
    assert_eq!(slot_views(&repo), slots);
    for id in [first, second] {
        assert!(status(&repo, &id)["closure"].is_null());
    }
    assert_removed(&repo, &scratch(&repo));
}

#[test]
fn unreadable_slot_does_not_authorize_a_cold_gate() {
    let (repo, _, (first, second)) = slotted_landing("true");
    fs::write(repo.home.join(".worktrees/repo-slots/slot-02.json"), "{").unwrap();
    assert_lease_refusal(&repo, &first, &second, "slot-02  unreadable");
}

#[test]
fn identity_error_does_not_authorize_a_cold_gate() {
    let repo = gated_repo();
    repo.commit(
        &repo.root,
        ".arc/worktrees.toml",
        "[slots]\nsize = 1\nidentity = 'exit 23'\n",
        "test: failing slot identity",
    );
    let ((first, _, _), (second, _, _)) = independent(&repo);
    assert_lease_refusal(&repo, &first, &second, "slot identity command exited 23");
}

fn assert_lease_refusal(repo: &Repo, first: &str, second: &str, reason: &str) {
    let before = repo.head(&repo.root);
    let failed = repo
        .arc(&repo.root)
        .args(["land", "--together", first, second])
        .output()
        .unwrap();
    assert!(!failed.status.success());
    assert!(
        stderr_of(&failed).contains(reason),
        "{}",
        stderr_of(&failed)
    );
    assert_eq!(repo.head(&repo.root), before);
    assert_removed(repo, &scratch(repo));
}

#[test]
fn interrupted_scratch_is_removed_when_the_attempt_finishes() {
    let gate = "touch \"$HOME/gating\"; while ! test -e \"$HOME/go\"; do sleep 0.05; done";
    for (recover, full) in [(true, false), (true, true), (false, true)] {
        let (repo, [first, second]) = if !full {
            let repo = Repo::new();
            repo.redeclare_gates(&format!("[gates.smoke]\ncommand = {gate:?}\n"));
            let ((first, _, _), (second, _, _)) = independent(&repo);
            (repo, [first, second])
        } else {
            full_pool(gate)
        };
        let mut lander = spawn_arc(&repo, &repo.root, &["land", "--together", &first, &second]);
        let deadline = Instant::now() + HANG_BOUND;
        while !repo.home.join("gating").exists() {
            assert!(lander.try_wait().unwrap().is_none() && Instant::now() < deadline);
            thread::sleep(Duration::from_millis(20));
        }
        lander.kill().unwrap();
        lander.wait().unwrap();
        fs::write(repo.home.join("go"), "").unwrap();
        let attempt = prepared_attempt(&repo);
        let path = scratch(&repo);
        assert!(path.exists());
        if recover {
            stdout(repo.arc(&repo.root).args(["land", "--recover", &attempt]));
        } else {
            stdout(repo.arc(&repo.root).args([
                "land",
                "--abandon",
                &attempt,
                "--reason",
                "interrupted",
            ]));
        }
        if full {
            assert!(slot_leased_to(&repo, &first).is_some());
            assert!(slot_leased_to(&repo, &second).is_some());
        }
        assert_removed(&repo, &path);
    }
}

#[test]
fn replay_refusal_quotes_only_differing_paths_and_explains_shifted_lines() {
    let repo = gated_repo();
    let original = (1..=20).map(|i| format!("line {i}\n")).collect::<String>();
    let paths = ["z", "b", "a\n\x1b", "c", "d"];
    for path in paths {
        fs::write(repo.root.join(path), &original).unwrap();
    }
    git(&repo.root, &["add", "."]);
    git(&repo.root, &["commit", "-m", "test: shared files"]);
    let ((a, lower, _), (b, upper, _)) = independent(&repo);
    for (id, wt, line, edit) in [
        (&a, &lower, "line 1\n", "insert\nline 1\n"),
        (&b, &upper, "line 20\n", "edited\n"),
    ] {
        for path in paths {
            fs::write(wt.join(path), original.replace(line, edit)).unwrap();
        }
        git(wt, &["add", "."]);
        git(wt, &["commit", "-m", "test: distant edits"]);
        stdout(repo.arc(wt).args(["snapshot", id]));
        stdout(repo.arc(wt).args(["review", id, "--verdict", "approved"]));
    }
    let refused = repo
        .arc(&repo.root)
        .args(["land", "--together", &a, &b])
        .output()
        .unwrap();
    let message = stderr_of(&refused);
    assert_eq!(refused.status.code(), Some(3), "{message}");
    let reason = " (edit moved or its context changed)";
    assert_eq!(message.matches(reason).count(), 3, "{message}");
    assert!(
        message
            .replace(reason, "")
            .contains(r#""a\n\x1b", "b", "c" and 2 more"#),
        "{message}"
    );
    assert!(!message.contains("second.txt"), "{message}");
}
