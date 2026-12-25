use super::*;

/// A repository holding one commit, with the machine's own configuration
/// out of scope.
fn fixture(tmp: &tempfile::TempDir, config: &[&str]) -> PathBuf {
    let root = tmp.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    let mut setup: Vec<Vec<&str>> = vec![
        vec!["init", "-b", "master"],
        vec!["config", "user.name", "Tester"],
        vec!["config", "user.email", "tester@example.invalid"],
        vec!["config", "commit.gpgsign", "false"],
    ];
    if !config.is_empty() {
        let mut line = vec!["config"];
        line.extend_from_slice(config);
        setup.push(line);
    }
    for args in setup {
        git(&root, &args).unwrap();
    }
    std::fs::write(root.join("one.txt"), "one\n").unwrap();
    git(&root, &["add", "."]).unwrap();
    git(
        &root,
        &[
            "commit",
            "--cleanup=verbatim",
            "-m",
            "feat: one  \n\nbody\n",
        ],
    )
    .unwrap();
    root
}

/// A linked SHA-256 worktree uses its own admin directory and hook path
/// from every subdirectory. Snapshot identities and statistics must match
/// separate Git reads, even for empty changes and binary or unusual paths.
#[test]
fn linked_checkout_paths_and_snapshot_match_independent_git_reads() {
    // The object stream is deliberately unavailable during any concurrent
    // write. Exercise the combined read in a harness with no other writers.
    const CHILD: &str = "ARC_TEST_CHILD_LINKED_SNAPSHOT";
    if !crate::harness_entry::in_child_mode(CHILD) {
        let (switch, token) = crate::harness_entry::child_switch(CHILD);
        let test = std::thread::current();
        let output = crate::child_command::command(std::env::current_exe().unwrap())
            .env(switch, token)
            .args(["--exact", test.name().unwrap(), "--nocapture"])
            .output()
            .unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("main");
    let linked = tmp.path().join("linked");
    fs::create_dir(&root).unwrap();
    git(&root, &["init", "-b", "master", "--object-format=sha256"]).unwrap();
    git(&root, &["config", "user.name", "Committer"]).unwrap();
    git(
        &root,
        &["config", "user.email", "committer@arc-fixture.dev"],
    )
    .unwrap();
    git(&root, &["config", "core.hooksPath", "custom-hooks"]).unwrap();
    git(&root, &["commit", "--allow-empty", "-m", "root"]).unwrap();
    let base = head(&root).unwrap();
    add_worktree_new_branch(&root, &linked, "topic", &base).unwrap();
    let sub = linked.join("nested");
    fs::create_dir(&sub).unwrap();
    let admin = PathBuf::from(git(&sub, &["rev-parse", "--absolute-git-dir"]).unwrap());
    assert_eq!(common_dir(&sub).unwrap(), root.join(".git"));
    assert_eq!(worktree_admin_dir(&linked).unwrap(), admin);
    assert_eq!(toplevel(&sub).unwrap(), linked);
    assert_eq!(
        checkout_paths(&linked).unwrap().hooks,
        linked.join("custom-hooks")
    );
    assert_eq!(common_dir(&admin).unwrap(), root.join(".git"));
    assert_eq!(worktree_admin_dir(&root).unwrap(), root.join(".git"));
    let mut parent = base.clone();
    for empty in [false, true] {
        if !empty {
            fs::write(linked.join("binary"), b"a\0b").unwrap();
            fs::write(sub.join("line\nbreak"), b"row\n").unwrap();
            git(&linked, &["add", "."]).unwrap();
        }
        git(
            &linked,
            &[
                "commit",
                "--allow-empty",
                "--author=Writer <writer@arc-fixture.dev>",
                "-m",
                "tip",
            ],
        )
        .unwrap();
        let tip = head(&linked).unwrap();
        assert_eq!(tip.len(), 64);
        assert_eq!(
            single_commit_snapshot(&sub, &parent, &tip).unwrap(),
            (
                commit_identity(&sub, &tip).unwrap(),
                diff_footprint_between(&sub, &parent, &tip).unwrap()
            )
        );
        if empty {
            assert!(single_commit_snapshot(&sub, &base, &tip).is_none());
        }
        parent = tip;
    }
}

/// A new observation must honor a new shallow boundary, even for the
/// same two immutable commit IDs. A missing parent cannot prove ancestry.
#[test]
fn fresh_walk_honors_shallow_boundaries() {
    let tmp = tempfile::tempdir().unwrap();
    let root = fixture(&tmp, &[]);
    let base = head(&root).unwrap();
    git(&root, &["commit", "--allow-empty", "-m", "tip"]).unwrap();
    let tip = head(&root).unwrap();
    assert_eq!(merge_base(&root, &base, &tip).unwrap(), base);
    assert_eq!(range_messages(&root, &tip, &base).unwrap().len(), 0);
    fs::write(root.join(".git/shallow"), format!("{tip}\n")).unwrap();
    assert!(fresh_read(|| merge_base(&root, &base, &tip)).is_err());
    assert_eq!(range_messages(&root, &tip, &base).unwrap().len(), 1);
    assert!(single_commit_snapshot(&root, &base, &tip).is_none());
}

/// Claim: `ancestry` answers yes and no for held commits and reports a
/// commit missing from the repository as unanswered, naming it. Rejects:
/// a missing object read as "not an ancestor", which `is_ancestor`
/// returns for every failed walk.
#[test]
fn ancestry_tells_a_missing_commit_from_a_negative_answer() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = fixture(&tmp, &[]);
    let base = head(&root).unwrap();
    std::fs::write(root.join("two.txt"), "two\n").unwrap();
    git(&root, &["add", "."]).unwrap();
    git(&root, &["commit", "-m", "two"]).unwrap();
    let tip = head(&root).unwrap();
    assert_eq!(ancestry(&root, &base, &tip).unwrap(), Ancestry::Ancestor);
    assert_eq!(ancestry(&root, &tip, &base).unwrap(), Ancestry::NotAncestor);
    let tree = git(&root, &["rev-parse", "HEAD^{tree}"]).unwrap();
    let loose = git(
        &root,
        &["commit-tree", tree.trim(), "-p", &tip, "-m", "loose"],
    )
    .unwrap();
    let loose = loose.trim().to_string();
    let object = root
        .join(".git/objects")
        .join(&loose[..2])
        .join(&loose[2..]);
    std::fs::remove_file(object).unwrap();
    assert!(!is_ancestor(&root, &tip, &loose).unwrap());
    for (ancestor, descendant) in [
        (tip.as_str(), loose.as_str()),
        (loose.as_str(), tip.as_str()),
    ] {
        match ancestry(&root, ancestor, descendant).unwrap() {
            Ancestry::Unanswered(reason) => assert!(reason.contains(&loose), "{reason}"),
            answer => panic!("a missing commit answered {answer:?}"),
        }
    }
}

#[test]
fn a_held_commit_is_the_raw_commit_a_lowercase_full_id_names() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = fixture(&tmp, &[]);
    let commit = git(&root, &["rev-parse", "HEAD"]).unwrap();
    git(&root, &["tag", "-a", "-m", "annotated", "v1"]).unwrap();
    let tag = git(&root, &["rev-parse", "v1"]).unwrap();
    let blob = git(&root, &["rev-parse", "HEAD:one.txt"]).unwrap();
    assert!(held_commit(&root, &commit).unwrap());
    for refused in [
        tag,
        blob,
        commit.to_uppercase(),
        commit[..12].to_string(),
        "HEAD".to_string(),
        "b".repeat(40),
    ] {
        assert!(!held_commit(&root, &refused).unwrap(), "{refused}");
    }
    assert!(is_full_object_id(&"0".repeat(64)));
    assert!(!is_full_object_id(&"A".repeat(40)));
}

#[test]
fn batched_commits_match_individual_reads_across_a_merge() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = fixture(&tmp, &[]);
    let base = git(&root, &["rev-parse", "HEAD"]).unwrap();
    git(&root, &["checkout", "-b", "side"]).unwrap();
    git(
        &root,
        &[
            "commit",
            "--allow-empty",
            "-m",
            "side\n\nmultiple lines\nbody",
        ],
    )
    .unwrap();
    git(&root, &["checkout", "master"]).unwrap();
    git(&root, &["commit", "--allow-empty", "-m", "main"]).unwrap();
    git(
        &root,
        &["merge", "--no-ff", "side", "-m", "merge\n\nmerge body"],
    )
    .unwrap();
    let range = git(&root, &["rev-list", "--reverse", &format!("{base}..HEAD")]).unwrap();
    let revisions: Vec<_> = range.lines().collect();
    let batched = read_commits(&root, &revisions).unwrap();
    assert_eq!(batched.len(), 3);
    assert_eq!(batched.last().unwrap().parents.len(), 2);
    for (revision, commit) in revisions.iter().zip(batched) {
        let individual = read_commit(&root, revision).unwrap();
        assert_eq!(commit.tree, individual.tree);
        assert_eq!(commit.parents, individual.parents);
        assert_eq!(commit.author, individual.author);
        assert_eq!(commit.committer, individual.committer);
        assert_eq!(commit.encoding, individual.encoding);
        assert_eq!(commit.headers, individual.headers);
        assert_eq!(commit.message, individual.message);
    }
    assert!(read_commits(&root, &[]).unwrap().is_empty());
    assert!(read_commits(&root, &["absent"]).is_err());
    assert!(read_commits(&root, &["HEAD^{tree}"]).is_err());
    assert!(read_commits(&root, &["HEAD\nHEAD"]).is_err());
    git(&root, &["tag", "-a", "fixture-tag", "-m", "fixture"]).unwrap();
    let tagged = read_commits(&root, &["fixture-tag"]).unwrap();
    assert_eq!(
        tagged[0].message,
        read_commit(&root, "fixture-tag").unwrap().message
    );
    let bound = crate::process_group::test_support::HANG_BOUND;
    with_deadline(Some(Instant::now() + bound), || {
        let repeated = read_commits(&root, &vec!["HEAD"; 20_000])?;
        assert_eq!(repeated.len(), 20_000);
        assert!(repeated
            .iter()
            .all(|commit| commit.message == tagged[0].message));
        Ok(())
    })
    .unwrap();
}

/// A Git command that wants a message must take the one it already has
/// rather than reach for an editor, whatever the repository or the
/// environment names as one. `git commit --amend` is the shortest command
/// that asks: without a message on the line, it opens an editor.
#[test]
fn a_git_command_never_reaches_an_editor() {
    let tmp = tempfile::TempDir::new().unwrap();
    // An editor that fails is how an editor being consulted at all is
    // made visible; a windowed one would instead block until somebody
    // closed it.
    let root = fixture(&tmp, &["core.editor", "false"]);
    git(&root, &["commit", "--amend"]).expect("an amend must not consult an editor");
}

/// Assembling a commit object here has to agree with `commit-tree` on
/// every byte, or the header order, the identity lines or the message
/// boundary are wrong and a carried header would come with a silent
/// change to something else.
#[test]
fn a_hand_built_commit_is_the_one_commit_tree_writes() {
    let tmp = tempfile::TempDir::new().unwrap();
    // The fixture's message carries an interior blank line and trailing
    // whitespace, so the boundary between the headers and the message is
    // checked rather than assumed.
    let root = fixture(&tmp, &[]);

    let head = git(&root, &["rev-parse", "HEAD"]).unwrap();
    let commit = read_commit(&root, &head).unwrap();
    assert!(commit.extra_header_fields().is_empty());
    assert!(commit.commit_tree_writes_it_back());
    assert_eq!(write_commit_object(&root, &commit, None).unwrap(), head);
    assert_eq!(commit_tree_as(&root, &commit, None).unwrap(), head);
}

/// Git's own order is the common one, not the only one. A header before
/// `encoding`, or an identity line with whitespace of its own, is part of
/// the object: reassembling it in a canonical order, or from parsed name
/// and email, yields a different commit presented as the same one
/// re-signed. `commit-tree` cannot write either back, and must say so
/// rather than produce the tidier object.
#[test]
fn a_header_order_and_identity_spelling_are_the_object_s_own() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = fixture(&tmp, &[]);
    let raw = b"tree 4b825dc642cb6eb9a060e54bf8d69288fbee4904\n\
                    author A  <a@example.invalid> 1700000000 +0000\n\
                    committer C <c@example.invalid> 1700000001 +0000\n\
                    mergetag object 2222222222222222222222222222222222222222\n\
                    \x20type commit\n\
                    encoding ISO-8859-1\n\
                    \nthe message\n";
    let commit = parse_commit_object(raw).unwrap();
    // The author's name ends where the email begins, so the second space
    // belongs to neither part and only the raw line still holds it.
    assert_eq!(commit.author.name, "A");
    assert_eq!(
        commit
            .headers
            .iter()
            .map(|h| h.field.as_str())
            .collect::<Vec<_>>(),
        ["tree", "author", "committer", "mergetag", "encoding"]
    );
    assert!(!commit.commit_tree_writes_it_back());
    assert!(commit_tree_as(&root, &commit, None).is_err());
    assert_eq!(
        String::from_utf8_lossy(&commit_object_text(&commit, None)),
        String::from_utf8_lossy(raw)
    );

    // Whitespace alone is enough: a commit carrying no unusual header is
    // still not one `commit-tree` can write back.
    let plain = parse_commit_object(
        b"tree 4b825dc642cb6eb9a060e54bf8d69288fbee4904\n\
              author A  <a@example.invalid> 1700000000 +0000\n\
              committer C <c@example.invalid> 1700000001 +0000\n\
              \nthe message\n",
    )
    .unwrap();
    assert!(plain.extra_header_fields().is_empty());
    assert!(!plain.commit_tree_writes_it_back());

    // A rewrite replaces the parents and nothing else, and a commit that
    // had none takes them where Git writes the first one.
    let mut reparented = commit.clone();
    reparented.parents = vec!["1".repeat(40)];
    assert_eq!(
        String::from_utf8_lossy(&commit_object_text(&reparented, None)),
        String::from_utf8_lossy(raw).replace(
            "author A ",
            &format!("parent {}\nauthor A ", "1".repeat(40))
        )
    );
}

/// A header outside the set `commit-tree` has flags for is carried, and
/// carrying it is the only difference: recreating the commit unsigned
/// reproduces its object id.
#[test]
fn an_uninterpreted_header_is_carried_verbatim() {
    let raw = b"tree 0000000000000000000000000000000000000000\n\
                    parent 1111111111111111111111111111111111111111\n\
                    author A <a@example.invalid> 1700000000 +0000\n\
                    committer C <c@example.invalid> 1700000001 +0000\n\
                    mergetag object 2222222222222222222222222222222222222222\n\
                    \x20type commit\n\
                    \x20tag v1\n\
                    \x20\n\
                    \x20a release\n\
                    gpgsig -----BEGIN PGP SIGNATURE-----\n\
                    \x20\n\
                    \x20abc\n\
                    \x20-----END PGP SIGNATURE-----\n\
                    \nthe message\n";
    let commit = parse_commit_object(raw).unwrap();
    assert_eq!(commit.extra_header_fields(), vec!["mergetag".to_string()]);
    assert_eq!(
        commit
            .headers
            .iter()
            .find(|header| header.field == "mergetag")
            .unwrap()
            .block,
        "mergetag object 2222222222222222222222222222222222222222\n type commit\n tag v1\n \n a release"
    );
    assert_eq!(commit.message, b"the message\n");
    // The signature covered the object it was read from, so a recreation
    // carries everything but that.
    let rebuilt = commit_object_text(&commit, None);
    assert_eq!(
        String::from_utf8_lossy(&rebuilt),
        String::from_utf8_lossy(raw).replace(
            "gpgsig -----BEGIN PGP SIGNATURE-----\n \n abc\n -----END PGP SIGNATURE-----\n",
            ""
        )
    );
    // Signing writes the header Git writes: the first line after the
    // field name, the rest indented by one space.
    let signed = commit_object_text(&commit, Some(b"-----BEGIN PGP SIGNATURE-----\n\nabc\n"));
    assert!(String::from_utf8_lossy(&signed)
        .contains("gpgsig -----BEGIN PGP SIGNATURE-----\n \n abc\n\nthe message\n"));
}

#[cfg(unix)]
#[test]
fn inherited_probe_pipes_obey_the_deadline() {
    use crate::process_group::test_support::{HANG_BOUND, OUTLIVING_SECS};
    for script in [
        format!("sleep {OUTLIVING_SECS} & wait"),
        format!("sleep {OUTLIVING_SECS} & exit 0"),
    ] {
        let started = Instant::now();
        with_deadline(Some(started + Duration::from_millis(100)), || {
            let mut command = Command::new("sh");
            command.args(["-c", &script]);
            let result = command_output(&mut command);
            assert!(started.elapsed() < HANG_BOUND);
            assert!(format!("{:#}", result.unwrap_err()).contains("timed out"));
            Ok(())
        })
        .unwrap();
    }
}

#[cfg(unix)]
#[test]
fn inherited_piped_probe_streams_obey_the_deadline() {
    use crate::process_group::test_support::{HANG_BOUND, OUTLIVING_SECS};
    for script in [
        format!("sleep {OUTLIVING_SECS} & wait"),
        format!("sleep {OUTLIVING_SECS} <&0 >/dev/null 2>/dev/null & exit 0"),
    ] {
        let started = Instant::now();
        with_deadline(Some(started + Duration::from_millis(100)), || {
            let result = piped_output(
                "sh",
                &["-c".into(), script.clone()],
                &vec![b'x'; 1024 * 1024],
                |_| {},
            );
            assert!(started.elapsed() < HANG_BOUND);
            assert!(format!("{:#}", result.unwrap_err()).contains("timed out"));
            Ok(())
        })
        .unwrap();
    }
}

/// A deadline-bound probe killed while arc is still writing its input
/// times out as an error arc reports. Rejects the writer meeting the
/// killed probe's closed pipe and raising SIGPIPE, which under the
/// disposition `main` restores ends arc by the signal, so a watch whose
/// deadline lands there prints nothing and never exits 2.
#[test]
fn a_probe_killed_mid_input_times_out_without_a_signal() {
    crate::process_group::test_support::under_default_sigpipe(
        "gitio::tests::a_probe_killed_mid_input_times_out_without_a_signal",
        || {
            use crate::process_group::test_support::{HANG_BOUND, OUTLIVING_SECS};
            let started = Instant::now();
            let result = with_deadline(Some(started + Duration::from_millis(100)), || {
                piped_output(
                    "sh",
                    &["-c".into(), format!("exec sleep {OUTLIVING_SECS}")],
                    &vec![b'x'; 1024 * 1024],
                    |_| {},
                )
            });
            assert!(format!("{:#}", result.unwrap_err()).contains("timed out"));
            // A writer left running after the probe's kill raises its
            // signal on its own schedule; give it the time to.
            thread::sleep(Duration::from_millis(200));
            assert!(started.elapsed() < HANG_BOUND);
        },
    );
}

/// A piped child that fails without reading its input is reported by its
/// own diagnostic. Rejects reporting the broken pipe its early exit left
/// the input write, which names no reason the child failed.
#[test]
fn a_piped_child_that_refuses_its_input_reports_its_own_failure() {
    let bound = crate::process_group::test_support::HANG_BOUND;
    for deadline in [None, Some(Instant::now() + bound)] {
        let error = with_deadline(deadline, || {
            piped_output(
                "sh",
                &["-c".into(), "echo refused >&2; exit 3".into()],
                &vec![b'x'; 1024 * 1024],
                |_| {},
            )
        })
        .unwrap_err();
        assert!(
            format!("{error:#}").contains("refused"),
            "deadline {deadline:?}: {error:#}"
        );
    }
}

/// A deadline-bound probe's group ID stays reserved by its unreaped
/// leader until arc has signalled the group. Rejects reaping the leader
/// as soon as it exits: with the group's only other member escaped into
/// its own session, the reaped ID is free for reuse, and a later kill of
/// the group would reach whatever process group next takes that number.
#[test]
fn a_probe_leader_stays_reserved_until_its_group_is_stopped() {
    use crate::process_group::test_support::{leader_script, LeaderObservation, HANG_BOUND};
    for piped in [false, true] {
        let cwd = tempfile::tempdir().unwrap();
        let path = cwd.path().to_owned();
        let probe = thread::spawn(move || {
            let script = leader_script();
            with_deadline(Some(Instant::now() + HANG_BOUND), || {
                if piped {
                    piped_output("sh", &["-c".into(), script], b"input", |command| {
                        command.current_dir(&path);
                    })
                    .map(drop)
                } else {
                    let mut command = Command::new("sh");
                    command.args(["-c", &script]).current_dir(&path);
                    command_output(&mut command).map(drop)
                }
            })
        });
        let observation = LeaderObservation::new(cwd.path());
        let reserved = observation.reserved_after_exit();
        observation.kill_escaped();
        let result = probe.join().unwrap();
        assert!(
            reserved,
            "probe leader (piped: {piped}) was reaped while its group could still be signalled"
        );
        result.unwrap();
    }
}

/// A child run to completion through `counted_output` under a deadline
/// is killed when the deadline passes. Rejects a read made outside
/// `git()` running unbounded, which keeps a watch waiting on it for as
/// long as the child takes.
#[test]
fn a_counted_child_obeys_the_deadline() {
    use crate::process_group::test_support::{HANG_BOUND, OUTLIVING_SECS};
    let started = Instant::now();
    let result = with_deadline(Some(started + Duration::from_millis(100)), || {
        Ok(Command::new("sleep")
            .arg(OUTLIVING_SECS.to_string())
            .counted_output())
    })
    .unwrap();
    assert!(format!("{}", result.unwrap_err()).contains("timed out"));
    assert!(started.elapsed() < HANG_BOUND);
}

#[test]
fn piped_probe_respects_the_git_deadline() {
    use crate::process_group::test_support::{HANG_BOUND, OUTLIVING_SECS};
    let started = Instant::now();
    with_deadline(Some(started + Duration::from_millis(50)), || {
        let error = piped_output("sleep", &[OUTLIVING_SECS.to_string()], &[], |_| {}).unwrap_err();
        assert!(format!("{error:#}").contains("timed out"));
        Ok(())
    })
    .unwrap();
    assert!(started.elapsed() < HANG_BOUND);
}

#[test]
fn deadline_kills_and_reaps_a_slow_probe() {
    use crate::process_group::test_support::{HANG_BOUND, OUTLIVING_SECS};
    let started = Instant::now();
    with_deadline(Some(started + Duration::from_millis(50)), || {
        let mut command = Command::new("sleep");
        command.arg(OUTLIVING_SECS.to_string());
        let error = command_output(&mut command).unwrap_err();
        assert!(error.to_string().contains("timed out"));
        Ok(())
    })
    .unwrap();
    assert!(started.elapsed() < HANG_BOUND);
}

/// A query larger than the pipe buffers on both sides must still answer.
///
/// Sending the whole query before reading any of it deadlocks: `cat-file`
/// sleeps writing answers into a full pipe while the caller sleeps writing
/// queries into another one. Twenty thousand revisions puts both sides well
/// past the 64 KiB a pipe holds, so this fails by timing out rather than by
/// hanging the suite.
#[test]
fn a_query_larger_than_the_pipe_buffer_still_answers() {
    let revisions: Vec<String> = (0..20_000).map(|n| format!("{n:040x}")).collect();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let answered = missing_objects(Path::new("."), revisions.iter().map(String::as_str))
            .map(|missing| missing.len());
        let _ = sender.send(answered);
    });
    let answered = receiver
        .recv_timeout(crate::process_group::test_support::HANG_BOUND)
        .expect("missing_objects deadlocked against git cat-file")
        .expect("missing_objects failed");
    // Every one of them is fabricated, so every one is unresolvable.
    assert_eq!(answered, 20_000);
}

/// The sources of `reference` as `remote → source` strings.
fn sources(map: &FetchMap, reference: &str) -> Vec<String> {
    map.sources(reference)
        .into_iter()
        .map(|(remote, source)| format!("{remote} → {source}"))
        .collect()
}

#[test]
fn a_fetch_refspec_maps_a_tracking_ref_to_its_source() {
    let map = FetchMap::from_refspecs([
        ("origin", "+refs/heads/*:refs/remotes/origin/*"),
        ("pinned", "refs/heads/main:refs/remotes/pinned/trunk"),
        ("alias", "+refs/heads/develop:refs/remotes/alias/delivery"),
        ("mirror", "+refs/heads/*:refs/remotes/shadow/*"),
        ("suffixed", "+refs/heads/f*o:refs/remotes/suffixed/f*o"),
    ]);
    let cases = [
        ("refs/remotes/origin/main", vec!["origin → refs/heads/main"]),
        (
            "refs/remotes/origin/arc/alpha",
            vec!["origin → refs/heads/arc/alpha"],
        ),
        (
            "refs/remotes/pinned/trunk",
            vec!["pinned → refs/heads/main"],
        ),
        ("refs/remotes/pinned/main", vec![]),
        (
            "refs/remotes/alias/delivery",
            vec!["alias → refs/heads/develop"],
        ),
        (
            "refs/remotes/shadow/arc/alpha",
            vec!["mirror → refs/heads/arc/alpha"],
        ),
        (
            "refs/remotes/suffixed/fizzo",
            vec!["suffixed → refs/heads/fizzo"],
        ),
        ("refs/remotes/suffixed/fizz", vec![]),
        ("refs/remotes/unknown/main", vec![]),
    ];
    for (reference, expected) in cases {
        assert_eq!(sources(&map, reference), expected, "{reference}");
    }
}

#[test]
fn several_fetch_lines_and_nested_remote_names_each_contribute() {
    let map = FetchMap::from_refspecs([
        ("origin", "+refs/heads/*:refs/remotes/origin/*"),
        ("origin", "+refs/heads/develop:refs/remotes/origin/x/foo"),
        ("origin/x", "+refs/heads/*:refs/remotes/origin/x/*"),
    ]);
    assert_eq!(
        sources(&map, "refs/remotes/origin/main"),
        ["origin → refs/heads/main"]
    );
    assert_eq!(
        sources(&map, "refs/remotes/origin/x/foo"),
        [
            "origin → refs/heads/develop",
            "origin → refs/heads/x/foo",
            "origin/x → refs/heads/foo",
        ]
    );
    assert_eq!(
        sources(&map, "refs/remotes/origin/x/bar"),
        ["origin → refs/heads/x/bar", "origin/x → refs/heads/bar"]
    );
}

#[test]
fn a_negative_refspec_excludes_its_own_remotes_sources() {
    let map = FetchMap::from_refspecs([
        ("origin", "+refs/heads/*:refs/remotes/origin/*"),
        ("origin", "^refs/heads/secret"),
        ("origin", "^refs/heads/wip/*"),
        ("backup", "+refs/heads/*:refs/remotes/backup/*"),
    ]);
    assert!(map.sources("refs/remotes/origin/secret").is_empty());
    assert!(map.sources("refs/remotes/origin/wip/a/b").is_empty());
    assert_eq!(
        sources(&map, "refs/remotes/origin/secrets"),
        ["origin → refs/heads/secrets"]
    );
    assert_eq!(
        sources(&map, "refs/remotes/backup/secret"),
        ["backup → refs/heads/secret"]
    );
}

#[test]
fn a_refspec_git_would_reject_or_that_fetches_nowhere_maps_nothing() {
    let map = FetchMap::from_refspecs([
        ("origin", "refs/heads/main"),
        ("origin", "refs/heads/main:"),
        ("origin", ":refs/remotes/origin/main"),
        ("origin", "refs/heads/*:refs/remotes/origin/fixed"),
        ("origin", "refs/heads/fixed:refs/remotes/origin/*"),
        ("origin", "refs/heads/*/*:refs/remotes/origin/*/*"),
        ("origin", "^refs/heads/a:refs/remotes/origin/a"),
        ("origin", ""),
    ]);
    for reference in [
        "refs/remotes/origin/main",
        "refs/remotes/origin/fixed",
        "refs/remotes/origin/a",
        "refs/remotes/origin/x/y",
    ] {
        assert!(map.sources(reference).is_empty(), "{reference}");
    }
}

#[test]
fn the_fetch_map_reads_every_remotes_configured_refspecs() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = fixture(&tmp, &[]);
    for remote in ["origin", "nested/mirror"] {
        git(
            &root,
            &["remote", "add", remote, "https://example.invalid/r"],
        )
        .unwrap();
    }
    git(
        &root,
        &[
            "config",
            "--add",
            "remote.origin.fetch",
            "^refs/heads/hidden",
        ],
    )
    .unwrap();
    git(
        &root,
        &[
            "config",
            "--add",
            "remote.origin.fetch",
            "+refs/heads/x:refs/remotes/origin/y",
        ],
    )
    .unwrap();
    let map = FetchMap::read(&root).unwrap();
    assert_eq!(
        sources(&map, "refs/remotes/origin/main"),
        ["origin → refs/heads/main"]
    );
    assert!(map.sources("refs/remotes/origin/hidden").is_empty());
    assert_eq!(
        sources(&map, "refs/remotes/origin/y"),
        ["origin → refs/heads/x", "origin → refs/heads/y"]
    );
    assert_eq!(
        sources(&map, "refs/remotes/nested/mirror/main"),
        ["nested/mirror → refs/heads/main"]
    );
}

#[test]
fn proven_namespaced_fetch_aliases_admit_only_unambiguous_non_protected_branches() {
    let protected: BTreeSet<String> = ["master", "main"].into_iter().map(str::to_string).collect();

    // Positive 1: namespace-stripping tracking refspec +refs/heads/agent/*:refs/remotes/gak/*
    let ns_tracking = FetchMap::from_refspecs([("gak", "+refs/heads/agent/*:refs/remotes/gak/*")]);
    assert_eq!(
        ns_tracking.classify_remote_ref("refs/remotes/gak/arc/alpha", "arc/alpha", &protected),
        RemoteRefOwnership::ProvenNamespacedOwn {
            remote: "gak".into(),
            source: "refs/heads/agent/arc/alpha".into(),
        }
    );

    // Positive 2: tracking ref refs/remotes/gak/agent/arc/alpha backed by proven +refs/heads/agent/*:refs/heads/*
    let ns_head_glob = FetchMap::from_refspecs([
        ("gak", "+refs/heads/*:refs/remotes/gak/*"),
        ("gak", "+refs/heads/agent/*:refs/heads/*"),
    ]);
    assert_eq!(
        ns_head_glob.classify_remote_ref(
            "refs/remotes/gak/agent/arc/alpha",
            "arc/alpha",
            &protected
        ),
        RemoteRefOwnership::ProvenNamespacedOwn {
            remote: "gak".into(),
            source: "refs/heads/agent/arc/alpha".into(),
        }
    );

    // Positive 3: explicit single-branch local-head mapping +refs/heads/agent/arc/alpha:refs/heads/arc/alpha
    let ns_head_exact = FetchMap::from_refspecs([
        ("gak", "+refs/heads/*:refs/remotes/gak/*"),
        ("gak", "+refs/heads/agent/arc/alpha:refs/heads/arc/alpha"),
    ]);
    assert_eq!(
        ns_head_exact.classify_remote_ref(
            "refs/remotes/gak/agent/arc/alpha",
            "arc/alpha",
            &protected
        ),
        RemoteRefOwnership::ProvenNamespacedOwn {
            remote: "gak".into(),
            source: "refs/heads/agent/arc/alpha".into(),
        }
    );

    // Negative 1: unproven tracking ref under default +refs/heads/*:refs/remotes/gak/* alone
    let unproven = FetchMap::from_refspecs([("gak", "+refs/heads/*:refs/remotes/gak/*")]);
    assert!(matches!(
        unproven.classify_remote_ref("refs/remotes/gak/agent/arc/alpha", "arc/alpha", &protected),
        RemoteRefOwnership::Other { .. }
    ));

    // Negative 2: identity-preserving agent/*:refs/remotes/gak/agent/* does not prove stripping
    let no_strip =
        FetchMap::from_refspecs([("gak", "+refs/heads/agent/*:refs/remotes/gak/agent/*")]);
    assert!(matches!(
        no_strip.classify_remote_ref("refs/remotes/gak/agent/arc/alpha", "arc/alpha", &protected),
        RemoteRefOwnership::Other { .. }
    ));

    // Negative 3: ambiguous overlapping tracking destination
    let overlap_tracking = FetchMap::from_refspecs([
        ("gak", "+refs/heads/*:refs/remotes/gak/*"),
        ("gak", "+refs/heads/agent/*:refs/remotes/gak/*"),
    ]);
    assert!(matches!(
        overlap_tracking.classify_remote_ref("refs/remotes/gak/arc/alpha", "arc/alpha", &protected),
        RemoteRefOwnership::Other { .. }
    ));

    // Negative 4: ambiguous competing namespaces mapping to the same local branch
    let competing_ns = FetchMap::from_refspecs([
        ("gak", "+refs/heads/*:refs/remotes/gak/*"),
        ("gak", "+refs/heads/agent/*:refs/heads/*"),
        ("gak", "+refs/heads/bot/*:refs/heads/*"),
    ]);
    assert!(matches!(
        competing_ns.classify_remote_ref(
            "refs/remotes/gak/agent/arc/alpha",
            "arc/alpha",
            &protected
        ),
        RemoteRefOwnership::Other { .. }
    ));

    // Negative 5: ambiguous nested namespaces mapping one source to two local branches
    let nested_ns = FetchMap::from_refspecs([
        ("gak", "+refs/heads/*:refs/remotes/gak/*"),
        ("gak", "+refs/heads/agent/*:refs/heads/*"),
        ("gak", "+refs/heads/agent/arc/*:refs/heads/*"),
    ]);
    assert!(matches!(
        nested_ns.classify_remote_ref("refs/remotes/gak/agent/arc/alpha", "arc/alpha", &protected),
        RemoteRefOwnership::Other { .. }
    ));

    // Negative 6: unrelated branch under proven namespace refspec
    assert!(matches!(
        ns_tracking.classify_remote_ref("refs/remotes/gak/arc/other", "arc/alpha", &protected),
        RemoteRefOwnership::Other { .. }
    ));

    // Negative 7: protected target ref under proven namespace refspec (reports mapped target)
    match ns_tracking.classify_remote_ref("refs/remotes/gak/master", "arc/alpha", &protected) {
        RemoteRefOwnership::Other { mapped_branches } => {
            assert!(mapped_branches.contains("master"));
        }
        other => panic!("expected Other with master mapped, got {other:?}"),
    }
    assert!(matches!(
        ns_tracking.classify_remote_ref("refs/remotes/gak/master", "master", &protected),
        RemoteRefOwnership::Other { .. }
    ));

    // Negative 8: excluded by negative refspec
    let excluded = FetchMap::from_refspecs([
        ("gak", "+refs/heads/agent/*:refs/remotes/gak/*"),
        ("gak", "^refs/heads/agent/arc/alpha"),
    ]);
    assert!(matches!(
        excluded.classify_remote_ref("refs/remotes/gak/arc/alpha", "arc/alpha", &protected),
        RemoteRefOwnership::Other { .. }
    ));

    // Negative 9: non-namespace alias (+refs/heads/develop:refs/remotes/origin/arc/alpha)
    let non_ns = FetchMap::from_refspecs([(
        "origin",
        "+refs/heads/develop:refs/remotes/origin/arc/alpha",
    )]);
    assert!(matches!(
        non_ns.classify_remote_ref("refs/remotes/origin/arc/alpha", "arc/alpha", &protected),
        RemoteRefOwnership::Other { .. }
    ));
}

#[test]
fn write_git_bundle_packs_commits_raw_trees_and_blobs_read_only() {
    let tmp = tempfile::TempDir::new().unwrap();
    let src = fixture(&tmp, &[]);
    let head = rev_parse(&src, "HEAD").unwrap();
    fs::write(src.join("b.txt"), "beta\n").unwrap();
    git(&src, &["add", "b.txt"]).unwrap();
    let tree = git(&src, &["write-tree"]).unwrap();
    git(&src, &["reset", "--hard", "HEAD"]).unwrap();
    let blob = run_git_piped(
        &src,
        &["hash-object", "-w", "--stdin"],
        b"orphan\n".to_vec(),
    )
    .unwrap();
    let blob = String::from_utf8(blob).unwrap().trim().to_string();

    let refs_before = git(&src, &["for-each-ref"]).unwrap();
    let bytes = write_git_bundle(
        &src,
        &[
            ("refs/heads/master".into(), head.clone()),
            ("refs/arc/tree/c1/ev1".into(), tree.clone()),
            (format!("refs/arc/delivery/c1/objects/{blob}"), blob.clone()),
        ],
    )
    .unwrap();
    assert_eq!(git(&src, &["for-each-ref"]).unwrap(), refs_before);

    let bundle_file = tmp.path().join("objects.bundle");
    fs::write(&bundle_file, &bytes).unwrap();
    git(&src, &["bundle", "verify", bundle_file.to_str().unwrap()]).unwrap();

    let dst = tmp.path().join("dst");
    fs::create_dir_all(&dst).unwrap();
    git(&dst, &["init", "-q"]).unwrap();
    git(&dst, &["bundle", "unbundle", bundle_file.to_str().unwrap()]).unwrap();
    assert_eq!(object_type(&dst, &head).unwrap().as_deref(), Some("commit"));
    assert_eq!(object_type(&dst, &tree).unwrap().as_deref(), Some("tree"));
    assert_eq!(object_type(&dst, &blob).unwrap().as_deref(), Some("blob"));
}

/// Claim: the batched `cat-file --batch-command -Z` reader preserves exact
/// Git semantics for missing objects, annotated tag peeling, non-blob paths,
/// spaces and raw non-UTF-8 paths, and repo/worktree isolation while
/// reusing one process across queries.
#[test]
fn batched_object_reader_preserves_git_semantics_and_reuses_one_process() {
    const CHILD: &str = "ARC_TEST_BATCHED_READER_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = crate::child_command::command(std::env::current_exe().unwrap())
            .env(CHILD, "1")
            .args([
                "--exact",
                "gitio::tests::batched_object_reader_preserves_git_semantics_and_reuses_one_process",
                "--nocapture",
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    use std::os::unix::ffi::OsStrExt;

    let tmp = tempfile::TempDir::new().unwrap();
    let root = fixture(&tmp, &[]);
    std::fs::write(root.join("hello world.txt"), "spaced\n").unwrap();
    std::fs::create_dir(root.join("subdir")).unwrap();
    std::fs::write(root.join("subdir/nested.txt"), "nested\n").unwrap();
    let raw_name = std::ffi::OsStr::from_bytes(b"raw_\xff_name.txt");
    std::fs::write(root.join(raw_name), b"non-utf8 path\n").unwrap();
    git(&root, &["add", "."]).unwrap();
    git(&root, &["commit", "-m", "feat: edge paths"]).unwrap();

    let commit = head(&root).unwrap();
    git(&root, &["tag", "-a", "-m", "annotated", "v-batch"]).unwrap();
    let tag_oid = ref_value(&root, "refs/tags/v-batch").unwrap().unwrap();
    let tree_oid = commit_tree(&root, &commit).unwrap();
    let blob = blob_oid(&root, &commit, "hello world.txt").unwrap();

    // Warm one reader, then run many distinct metadata and content queries
    // and verify no extra Git processes are spawned.
    assert_eq!(rev_parse(&root, "v-batch").unwrap(), commit);
    let baseline = processes();
    assert_eq!(rev_parse(&root, &tag_oid).unwrap(), commit);
    assert!(rev_parse(&root, &blob).is_err());
    assert!(rev_parse(&root, &tree_oid).is_err());
    assert!(rev_parse(&root, &"c".repeat(40)).is_err());
    assert_eq!(
        object_type(&root, &commit).unwrap().as_deref(),
        Some("commit")
    );
    assert_eq!(
        object_type(&root, &tag_oid).unwrap().as_deref(),
        Some("tag")
    );
    assert_eq!(
        object_type(&root, &tree_oid).unwrap().as_deref(),
        Some("tree")
    );
    assert_eq!(object_type(&root, &blob).unwrap().as_deref(), Some("blob"));
    assert_eq!(object_type(&root, &"d".repeat(40)).unwrap(), None);
    assert!(commit_exists(&root, &commit).unwrap());
    assert!(commit_exists(&root, &tag_oid).unwrap());
    assert!(!commit_exists(&root, &blob).unwrap());
    assert!(!commit_exists(&root, &"e".repeat(40)).unwrap());
    assert!(held_commit(&root, &commit).unwrap());
    assert!(!held_commit(&root, &tag_oid).unwrap());
    assert_eq!(
        file_at(&root, &commit, "hello world.txt")
            .unwrap()
            .as_deref(),
        Some("spaced\n")
    );
    assert_eq!(file_at(&root, &commit, "no-such-file.txt").unwrap(), None);
    assert_eq!(blob_oid(&root, &commit, "no-such-file.txt"), None);
    assert_eq!(
        ref_value(&root, "refs/tags/v-batch").unwrap().as_deref(),
        Some(tag_oid.as_str())
    );

    let mut raw_spec = commit.as_bytes().to_vec();
    raw_spec.push(b':');
    raw_spec.extend_from_slice(b"raw_\xff_name.txt");
    match batch_contents(&root, &raw_spec) {
        Some(Object::Found { kind, bytes, .. }) => {
            assert_eq!(kind, "blob");
            assert_eq!(bytes, b"non-utf8 path\n");
        }
        _ => panic!("expected raw non-UTF-8 path blob from -Z reader"),
    }
    assert_eq!(
        processes(),
        baseline,
        "batched metadata and content queries must reuse the open reader"
    );

    // Missing refs fall back to `rev-parse --verify --quiet` to preserve
    // dangling-ref semantics.
    assert_eq!(ref_value(&root, "refs/heads/no-such-branch").unwrap(), None);
    // Directory path still errors rather than returning tree bytes as text.
    assert!(file_at(&root, &commit, "subdir").is_err());
    // Missing full OID still echoes under `ref_value` as `rev-parse --verify` does.
    let missing_oid = "f".repeat(40);
    assert_eq!(ref_value(&root, &missing_oid).unwrap(), Some(missing_oid));
    close_object_readers();
}

/// Claim: `branch_exists` and `branch_head` match exact `refs/heads/<name>`
/// entries only, rejecting DWIM matches from tags, remotes, or synthetic
/// describe names while still resolving a real branch shadowed by a tag.
#[test]
fn branch_lookup_rejects_dwim_matches_outside_refs_heads() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = fixture(&tmp, &[]);
    let initial = head(&root).unwrap();

    // A tag whose short name is `refs/heads/ghost` creates `refs/tags/refs/heads/ghost`.
    git(&root, &["tag", "refs/heads/ghost"]).unwrap();
    assert!(!branch_exists(&root, "ghost"));
    assert!(branch_head(&root, "ghost").is_err());

    // Synthetic `<describeOutput>` name must not match as a local branch.
    let synthetic = format!("arc/fix-0-g{}", &initial[..7]);
    assert!(!branch_exists(&root, &synthetic));
    assert!(branch_head(&root, &synthetic).is_err());

    // Creating a real branch `ghost` at a newer commit resolves the branch,
    // not the tag shadowing its refname.
    std::fs::write(root.join("ghost.txt"), "branch\n").unwrap();
    git(&root, &["add", "ghost.txt"]).unwrap();
    git(&root, &["commit", "-m", "feat: ghost commit"]).unwrap();
    let newer = head(&root).unwrap();
    assert_ne!(newer, initial);
    create_branch(&root, "ghost", &newer).unwrap();
    assert!(branch_exists(&root, "ghost"));
    assert_eq!(branch_head(&root, "ghost").unwrap(), newer);
    close_object_readers();
}

/// Claim: `head_if_present`, `ref_value`, and `blob_oid` preserve
/// `rev-parse --verify` OID resolution for dangling refs and tree entries
/// whose blob object is missing from the object database.
#[test]
fn metadata_lookups_preserve_dangling_refs_and_missing_blob_oids() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = fixture(&tmp, &[]);
    std::fs::create_dir(root.join("sub")).unwrap();
    std::fs::write(root.join("sub/tracked.txt"), "tracked-content\n").unwrap();
    git(&root, &["add", "sub/tracked.txt"]).unwrap();
    git(&root, &["commit", "-m", "feat: tracked"]).unwrap();
    let commit = head(&root).unwrap();
    let expected_blob = git(&root, &["rev-parse", "--verify", "HEAD:sub/tracked.txt"]).unwrap();

    // Remove the loose blob object while keeping the commit and trees intact.
    let loose_blob = root
        .join(".git/objects")
        .join(&expected_blob[..2])
        .join(&expected_blob[2..]);
    std::fs::remove_file(&loose_blob).unwrap();
    close_object_readers();
    assert_eq!(
        blob_oid(&root, &commit, "sub/tracked.txt").as_deref(),
        Some(expected_blob.as_str())
    );
    assert_eq!(
        blob_oid(&root, "HEAD", "sub/tracked.txt").as_deref(),
        Some(expected_blob.as_str())
    );

    // Create a dangling loose branch ref and point HEAD at it.
    let dead_oid = "a".repeat(40);
    std::fs::write(
        root.join(".git/refs/heads/dangling"),
        format!("{dead_oid}\n"),
    )
    .unwrap();
    std::fs::write(root.join(".git/HEAD"), "ref: refs/heads/dangling\n").unwrap();
    forget_answers();
    assert_eq!(
        ref_value(&root, "refs/heads/dangling").unwrap().as_deref(),
        Some(dead_oid.as_str())
    );
    assert_eq!(
        head_if_present(&root).unwrap().as_deref(),
        Some(dead_oid.as_str())
    );
    close_object_readers();
}

/// Claim: cwd-relative revision paths (`./`, `../`, `.`, `..`) resolve
/// relative to the caller's working directory regardless of where an
/// admin-keyed batch reader was warmed up.
#[test]
fn cwd_relative_revision_paths_follow_caller_directory() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = fixture(&tmp, &[]);
    let sub = root.join("sub");
    std::fs::create_dir(&sub).unwrap();
    std::fs::write(root.join("a.txt"), "root-file\n").unwrap();
    std::fs::write(sub.join("a.txt"), "sub-file\n").unwrap();
    git(&root, &["add", "."]).unwrap();
    git(&root, &["commit", "-m", "feat: root and sub"]).unwrap();

    let root_oid = git(&root, &["rev-parse", "--verify", "HEAD:a.txt"]).unwrap();
    let sub_oid = git(&root, &["rev-parse", "--verify", "HEAD:sub/a.txt"]).unwrap();
    let sub_tree = git(&root, &["rev-parse", "--verify", "HEAD:sub"]).unwrap();
    let root_tree = git(&root, &["rev-parse", "--verify", "HEAD^{tree}"]).unwrap();

    // Warm the shared admin-keyed reader from `root`, then query from `sub`
    // and vice versa.
    for warm_in in [&root, &sub] {
        forget_answers();
        assert_eq!(head(warm_in).unwrap(), head(&root).unwrap());
        assert_eq!(
            file_at(&root, "HEAD", "./a.txt").unwrap().as_deref(),
            Some("root-file\n")
        );
        assert_eq!(
            file_at(&sub, "HEAD", "./a.txt").unwrap().as_deref(),
            Some("sub-file\n")
        );
        assert_eq!(
            file_at(&sub, "HEAD", "../a.txt").unwrap().as_deref(),
            Some("root-file\n")
        );
        assert_eq!(
            blob_oid(&root, "HEAD", "./a.txt").as_deref(),
            Some(root_oid.as_str())
        );
        assert_eq!(
            blob_oid(&sub, "HEAD", "./a.txt").as_deref(),
            Some(sub_oid.as_str())
        );
        assert_eq!(
            blob_oid(&sub, "HEAD", "../a.txt").as_deref(),
            Some(root_oid.as_str())
        );
        assert_eq!(
            ref_value(&sub, "HEAD:./a.txt").unwrap().as_deref(),
            Some(sub_oid.as_str())
        );
        assert_eq!(
            ref_value(&sub, "HEAD:../a.txt").unwrap().as_deref(),
            Some(root_oid.as_str())
        );
        assert_eq!(blob_bytes(&sub, "HEAD:./a.txt").unwrap(), b"sub-file\n");
        assert_eq!(blob_bytes(&sub, "HEAD:../a.txt").unwrap(), b"root-file\n");
        assert_eq!(
            ref_value(&sub, "HEAD:./").unwrap().as_deref(),
            Some(sub_tree.as_str())
        );
        assert_eq!(
            ref_value(&sub, "HEAD:../").unwrap().as_deref(),
            Some(root_tree.as_str())
        );
        assert_eq!(
            object_type(&sub, "HEAD:./").unwrap().as_deref(),
            Some("tree")
        );
    }
    close_object_readers();
}

/// Claim: retiring a reader slot during `close_object_readers` prevents
/// spawning into detached slots and dropping `ObjectReader` reaps its child.
#[test]
fn closing_object_readers_retires_slots_and_reaps_children() {
    const CHILD: &str = "ARC_TEST_RETIRE_READER_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = crate::child_command::command(std::env::current_exe().unwrap())
            .env(CHILD, "1")
            .args([
                "--exact",
                "gitio::tests::closing_object_readers_retires_slots_and_reaps_children",
                "--nocapture",
            ])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let tmp = tempfile::TempDir::new().unwrap();
    let root = fixture(&tmp, &[]);
    let commit = head(&root).unwrap();

    // Dropping an ObjectReader directly reaps its child process without
    // leaving a zombie.
    let pid = {
        let mut reader = ObjectReader::spawn(&root).unwrap();
        assert_eq!(
            reader.info(commit.as_bytes()),
            Some(ObjectInfo::Found {
                id: commit.clone(),
                kind: "commit".to_string(),
            })
        );
        reader.child.id()
    };
    assert!(
        !std::path::Path::new(&format!("/proc/{pid}")).exists(),
        "ObjectReader::drop must reap child pid {pid}"
    );

    // Grab the live slot before closing, then verify close marks it retired
    // and concurrent queries + invalidations neither panic nor leak readers.
    let _ = batch_info(&root, commit.as_bytes());
    let repo = answers::repository(&root).unwrap();
    let detached = OBJECT_READERS
        .get()
        .unwrap()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&repo.admin)
        .cloned()
        .unwrap();
    close_object_readers();
    {
        let state = detached
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(state.retired);
        assert!(state.reader.is_none());
    }

    let root_a = root.clone();
    let commit_a = commit.clone();
    let reader_thread = thread::spawn(move || {
        for _ in 0..40 {
            let _ = batch_info(&root_a, commit_a.as_bytes());
        }
    });
    for _ in 0..40 {
        close_object_readers();
    }
    reader_thread.join().unwrap();
    close_object_readers();
}

/// Claim: a local branch whose raw refname contains invalid UTF-8 bytes
/// never matches a UTF-8 lookup spelling `U+FFFD`, including when a DWIM
/// tag forces `branch_exists` and `branch_head` through `local_branches`.
#[test]
fn non_utf8_branch_does_not_match_replacement_char_query() {
    use std::os::unix::ffi::OsStrExt;

    let tmp = tempfile::TempDir::new().unwrap();
    let root = fixture(&tmp, &[]);
    let commit = head(&root).unwrap();

    let raw_ref = std::ffi::OsStr::from_bytes(b"refs/heads/topic-\xff");
    assert!(git_command()
        .current_dir(&root)
        .arg("update-ref")
        .arg(raw_ref)
        .arg(&commit)
        .counted_output()
        .unwrap()
        .status
        .success());

    let fffd_branch = "topic-\u{FFFD}";
    assert!(!branch_exists(&root, fffd_branch));
    assert!(branch_head(&root, fffd_branch).is_err());

    // Add a tag shadowing `refs/heads/topic-U+FFFD` to force the
    // `local_branches` disambiguation path.
    git(&root, &["tag", &format!("refs/heads/{fffd_branch}")]).unwrap();
    assert!(!branch_exists(&root, fffd_branch));
    assert!(branch_head(&root, fffd_branch).is_err());
    close_object_readers();
}

/// Claim: a Git-readable zero-padded directory mode (`0040000`) in a raw
/// tree object is walked identically to canonical `40000`, so a missing
/// loose blob beneath it errors rather than caching false absence.
#[test]
fn zero_padded_tree_directory_mode_matches_canonical_mode() {
    let tmp = tempfile::TempDir::new().unwrap();
    let root = fixture(&tmp, &[]);
    let gate_blob = hash_object(&root, "blob", b"[budget]\ntotal = '2s'\n").unwrap();
    let gate_blob_bytes = hex::decode(&gate_blob).unwrap();

    let mut arc_tree_bytes = Vec::new();
    arc_tree_bytes.extend_from_slice(b"100644 gates.toml\0");
    arc_tree_bytes.extend_from_slice(&gate_blob_bytes);
    let arc_tree = hash_object(&root, "tree", &arc_tree_bytes).unwrap();
    let arc_tree_bytes_oid = hex::decode(&arc_tree).unwrap();

    let mut root_tree_bytes = Vec::new();
    root_tree_bytes.extend_from_slice(b"0040000 .arc\0");
    root_tree_bytes.extend_from_slice(&arc_tree_bytes_oid);
    let root_tree = String::from_utf8(
        git_piped(
            &root,
            &["hash-object", "-w", "-t", "tree", "--literally", "--stdin"],
            &root_tree_bytes,
        )
        .unwrap(),
    )
    .unwrap()
    .trim()
    .to_string();
    let commit = commit_tree_unsigned(&root, &root_tree, &[], "test: zero-padded dir").unwrap();

    // Remove only the loose gate blob; the tree entry remains present.
    let loose_blob = root
        .join(".git/objects")
        .join(&gate_blob[..2])
        .join(&gate_blob[2..]);
    let saved_blob = std::fs::read(&loose_blob).unwrap();
    std::fs::remove_file(&loose_blob).unwrap();
    close_object_readers();

    assert_eq!(
        blob_oid(&root, &commit, ".arc/gates.toml").as_deref(),
        Some(gate_blob.as_str())
    );
    assert!(
        file_at(&root, &commit, ".arc/gates.toml").is_err(),
        "missing blob under zero-padded 0040000 directory must error, not return absent"
    );

    // Restoring the loose blob directly without invalidation must succeed.
    std::fs::write(&loose_blob, &saved_blob).unwrap();
    assert_eq!(
        file_at(&root, &commit, ".arc/gates.toml")
            .unwrap()
            .as_deref(),
        Some("[budget]\ntotal = '2s'\n")
    );
    close_object_readers();
}

#[test]
fn parse_numstat_z_counts_text_binary_and_sorts_paths() {
    let raw = b"12\t3\tsrc/z.rs\x00-\t-\tassets/logo.bin\x004\t0\tsrc/a.rs\x00";
    let fp = parse_numstat_z(raw).unwrap();
    assert_eq!(fp.files, 3);
    assert_eq!(fp.insertions, 16);
    assert_eq!(fp.deletions, 3);
    assert_eq!(fp.total_lines(), 19);
    assert_eq!(fp.paths, vec!["assets/logo.bin", "src/a.rs", "src/z.rs"]);

    let empty = parse_numstat_z(b"").unwrap();
    assert_eq!(empty.files, 0);
    assert_eq!(empty.total_lines(), 0);
    assert!(empty.paths.is_empty());
}

#[test]
fn bare_worktree_tree_skips_untracked_sentinels_preserves_index_and_isolates_linked_admin() {
    use std::os::unix::fs::PermissionsExt;

    struct RestorePerm(PathBuf);
    impl Drop for RestorePerm {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
        }
    }
    struct RestoreBinding;
    impl Drop for RestoreBinding {
        fn drop(&mut self) {
            set_explicit_bare_checkout(None);
        }
    }

    let tmp = tempfile::TempDir::new().unwrap();
    let bare = tmp.path().join("bare.git");
    let fake_home = tmp.path().join("fake-home");
    fs::create_dir_all(fake_home.join(".config/codex")).unwrap();
    fs::create_dir_all(fake_home.join(".config/unrelated")).unwrap();
    fs::create_dir_all(fake_home.join("sentinel")).unwrap();
    fs::create_dir_all(fake_home.join("locked")).unwrap();

    let run_raw = |args: &[&str]| {
        let out = git_command().args(args).output().unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    let bare_str = bare.to_str().unwrap();
    let home_str = fake_home.to_str().unwrap();
    run_raw(&["init", "--bare", "-q", bare_str]);
    run_raw(&[
        "--git-dir",
        bare_str,
        "symbolic-ref",
        "HEAD",
        "refs/heads/arch-linux",
    ]);
    run_raw(&["--git-dir", bare_str, "config", "user.name", "Tester"]);
    run_raw(&[
        "--git-dir",
        bare_str,
        "config",
        "user.email",
        "tester@example.dev",
    ]);
    run_raw(&[
        "--git-dir",
        bare_str,
        "config",
        "status.showUntrackedFiles",
        "no",
    ]);

    fs::write(
        fake_home.join(".config/codex/config.toml"),
        "theme = \"dark\"\n",
    )
    .unwrap();
    fs::write(fake_home.join(".bashrc"), "export A=base\n").unwrap();
    fs::write(
        fake_home.join(".config/unrelated/other.txt"),
        "untracked sibling\n",
    )
    .unwrap();
    fs::write(
        fake_home.join("sentinel/secret.txt"),
        "SENTINEL-SECRET-UNIT\n",
    )
    .unwrap();
    fs::write(fake_home.join("locked/nope.txt"), "LOCKED-UNIT\n").unwrap();

    run_raw(&[
        "--git-dir",
        bare_str,
        "--work-tree",
        home_str,
        "add",
        ".config/codex/config.toml",
        ".bashrc",
    ]);
    run_raw(&[
        "--git-dir",
        bare_str,
        "--work-tree",
        home_str,
        "commit",
        "-qm",
        "init dotfiles",
    ]);
    let sentinel_oid = run_raw(&[
        "--git-dir",
        bare_str,
        "hash-object",
        fake_home.join("sentinel/secret.txt").to_str().unwrap(),
    ]);

    // Unrelated staged edit, unstaged edit, and newly staged file in fake home.
    fs::write(fake_home.join(".bashrc"), "export A=staged\n").unwrap();
    run_raw(&[
        "--git-dir",
        bare_str,
        "--work-tree",
        home_str,
        "add",
        ".bashrc",
    ]);
    fs::write(fake_home.join(".bashrc"), "export A=unstaged\n").unwrap();
    fs::write(fake_home.join(".profile"), "export P=staged\n").unwrap();
    run_raw(&[
        "--git-dir",
        bare_str,
        "--work-tree",
        home_str,
        "add",
        ".profile",
    ]);

    let locked_dir = fake_home.join("locked");
    fs::set_permissions(&locked_dir, fs::Permissions::from_mode(0o000)).unwrap();
    let _restore_perm = RestorePerm(locked_dir);

    let canonical_bare = fs::canonicalize(&bare).unwrap();
    let canonical_home = fs::canonicalize(&fake_home).unwrap();
    set_explicit_bare_checkout(Some(ExplicitBareCheckout {
        git_dir: canonical_bare.clone(),
        work_tree: canonical_home.clone(),
    }));
    let _restore_binding = RestoreBinding;

    let index_before = fs::read(bare.join("index")).unwrap();
    let tree = worktree_tree(&canonical_home).unwrap();
    let index_after = fs::read(bare.join("index")).unwrap();
    assert_eq!(
        index_before, index_after,
        "real bare index must be preserved byte-for-byte"
    );

    // Sentinel must never be stored in the object database or the captured tree.
    assert!(
        !git_command()
            .args(["--git-dir", bare_str, "cat-file", "-e", &sentinel_oid])
            .output()
            .unwrap()
            .status
            .success(),
        "untracked sentinel blob must not be imported into ODB"
    );
    let listed = run_raw(&["--git-dir", bare_str, "ls-tree", "-r", "--name-only", &tree]);
    let paths: Vec<&str> = listed.lines().collect();
    assert_eq!(
        paths,
        vec![".bashrc", ".config/codex/config.toml", ".profile"],
        "tracked-only snapshot must capture sparse tracked paths and staged additions only"
    );
    assert_eq!(
        run_raw(&["--git-dir", bare_str, "show", &format!("{tree}:.bashrc")]),
        "export A=unstaged"
    );
    assert_eq!(
        run_raw(&["--git-dir", bare_str, "show", ":.bashrc"]),
        "export A=staged",
        "real index staged content must stay intact"
    );
    assert_eq!(
        fs::read_to_string(fake_home.join(".bashrc")).unwrap(),
        "export A=unstaged\n",
        "unstaged working-tree edits must stay intact"
    );

    // Linked worktree nested inside fake-home must use its own administrative GIT_DIR
    // and index, never the common bare GIT_DIR.
    let linked = fake_home.join(".worktrees/dotfiles-feat");
    fs::create_dir_all(linked.parent().unwrap()).unwrap();
    run_raw(&["--git-dir", bare_str, "branch", "feat"]);
    run_raw(&[
        "--git-dir",
        bare_str,
        "worktree",
        "add",
        "-q",
        linked.to_str().unwrap(),
        "feat",
    ]);
    let canonical_linked = fs::canonicalize(&linked).unwrap();
    assert!(
        explicit_bare_checkout(&canonical_linked).is_none(),
        "linked worktree inside fake-home must not bind to common bare GIT_DIR"
    );
    let linked_admin = worktree_admin_dir(&canonical_linked).unwrap();
    assert_ne!(linked_admin, canonical_bare);
    assert!(linked_admin.starts_with(canonical_bare.join("worktrees")));

    fs::write(linked.join("linked-sentinel.txt"), "LINKED-SENTINEL-UNIT\n").unwrap();
    let linked_sentinel_oid = run_raw(&[
        "--git-dir",
        bare_str,
        "hash-object",
        linked.join("linked-sentinel.txt").to_str().unwrap(),
    ]);
    let linked_index_before = fs::read(linked_admin.join("index")).unwrap();
    let linked_tree = worktree_tree(&canonical_linked).unwrap();
    assert_eq!(
        linked_index_before,
        fs::read(linked_admin.join("index")).unwrap(),
        "linked worktree index must stay intact"
    );
    assert_eq!(
        linked_tree,
        commit_tree(&canonical_linked, "HEAD").unwrap(),
        "linked worktree snapshot must reflect its own clean index, not bare index"
    );
    assert!(
        !git_command()
            .args([
                "--git-dir",
                bare_str,
                "cat-file",
                "-e",
                &linked_sentinel_oid
            ])
            .output()
            .unwrap()
            .status
            .success(),
        "untracked sentinel in linked worktree must not enter ODB"
    );
}

#[test]
fn regular_blob_bytes_and_ls_tree_preserve_modes_and_refuse_symlinks() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let root = fixture(&tmp, &[]);

    let script = root.join("run.sh");
    fs::write(&script, "#!/bin/sh\necho hi\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    std::os::unix::fs::symlink("one.txt", root.join("link.txt")).unwrap();
    git(&root, &["add", "run.sh", "link.txt"]).unwrap();
    git(&root, &["commit", "-m", "add executable and symlink"]).unwrap();
    let head = rev_parse(&root, "HEAD").unwrap();

    let (plain_mode, plain_bytes) = regular_blob_bytes(&root, &head, "one.txt")
        .unwrap()
        .expect("plain file present");
    assert_eq!(plain_mode, 0o100644);
    assert_eq!(plain_bytes, b"one\n");

    let (exec_mode, exec_bytes) = regular_blob_bytes(&root, &head, "run.sh")
        .unwrap()
        .expect("executable file present");
    assert_eq!(exec_mode, 0o100755);
    assert_eq!(exec_bytes, b"#!/bin/sh\necho hi\n");

    let (ls_exec_mode, _) = ls_tree_entry(&root, &head, "run.sh")
        .unwrap()
        .expect("ls-tree finds executable");
    assert_eq!(ls_exec_mode, 0o100755);

    let (ls_link_mode, _) = ls_tree_entry(&root, &head, "link.txt")
        .unwrap()
        .expect("ls-tree finds symlink");
    assert_eq!(ls_link_mode, 0o120000);

    let err = regular_blob_bytes(&root, &head, "link.txt").unwrap_err();
    assert!(
        err.to_string().contains("120000"),
        "symlink must be refused with its mode: {err:#}"
    );
    assert!(regular_blob_bytes(&root, &head, "absent.txt")
        .unwrap()
        .is_none());
}

#[test]
fn with_deadline_readonly_git_preserves_answer_cache() {
    if !shared_read_child() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = fixture(&tmp, &[]);
    let head_oid = rev_parse(&root, "HEAD").unwrap();
    let expected_common = common_dir(&root).unwrap();

    let deadline = Some(Instant::now() + Duration::from_secs(30));
    with_deadline(deadline, || {
        // Execute an uncached read-only query under deadline and ensure it
        // neither wipes previously cached immutable/mutable answers nor
        // defeats caching of its own answer.
        let observed_branch = branch_head(&root, "master")?;
        assert_eq!(observed_branch, head_oid);

        let before_cached = processes();
        assert_eq!(common_dir(&root)?, expected_common);
        assert_eq!(rev_parse(&root, "HEAD")?, head_oid);
        assert_eq!(branch_head(&root, "master")?, head_oid);
        assert_eq!(
            processes(),
            before_cached,
            "deadline-bound read-only Git queries must reuse cached answers"
        );

        // A mutating Git command under deadline still expires mutable answers
        // while keeping immutable answers intact.
        create_branch(&root, "deadline-side", &head_oid)?;
        assert_eq!(branch_head(&root, "deadline-side")?, head_oid);
        let before_immutable = processes();
        assert_eq!(common_dir(&root)?, expected_common);
        assert_eq!(
            processes(),
            before_immutable,
            "immutable answers survive mutating Git commands under deadline"
        );
        Ok(())
    })
    .unwrap();
}
