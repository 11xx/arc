//! Each batched answer is the one the read it stands in for gives on its
//! own: `merge-tree`, `merge-base --is-ancestor`, `rev-list --reverse` and
//! `status --porcelain`, run per question.

use super::*;
use crate::gitio::{self, git};

struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
}

impl Fixture {
    /// A repository whose `master` holds `shared.txt`.
    fn new() -> Fixture {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        for args in [
            &["init", "-q", "-b", "master"][..],
            &["config", "user.name", "Tester"],
            &["config", "user.email", "tester@example.invalid"],
            &["config", "commit.gpgsign", "false"],
        ] {
            git(&root, args).unwrap();
        }
        let fixture = Fixture { _tmp: tmp, root };
        fixture.commit("shared.txt", "base\n");
        fixture
    }

    fn commit(&self, file: &str, text: &str) -> String {
        std::fs::write(self.root.join(file), text).unwrap();
        git(&self.root, &["add", "."]).unwrap();
        git(&self.root, &["commit", "-q", "-m", &format!("edit {file}")]).unwrap();
        gitio::head(&self.root).unwrap()
    }

    fn switch(&self, args: &[&str]) {
        let mut command = vec!["switch", "-q"];
        command.extend_from_slice(args);
        git(&self.root, &command).unwrap();
    }

    fn merge(&self, branch: &str) -> String {
        git(&self.root, &["merge", "-q", "--no-ff", "--no-edit", branch]).unwrap();
        gitio::head(&self.root).unwrap()
    }
}

/// A `master` that moved on, and branches cut from its first commit: one
/// that merges cleanly, one that conflicts, one that holds a merge, and one
/// `master` already contains.
struct History {
    fixture: Fixture,
    master: String,
    clean: String,
    conflicting: String,
    merged: String,
    contained: String,
}

fn history() -> History {
    let fixture = Fixture::new();
    let first = gitio::head(&fixture.root).unwrap();
    fixture.switch(&["-c", "contained"]);
    let contained = fixture.commit("contained.txt", "contained\n");
    fixture.switch(&["master"]);
    fixture.merge("contained");
    let master = fixture.commit("shared.txt", "master\n");
    fixture.switch(&["-c", "clean", &first]);
    fixture.commit("clean-1.txt", "one\n");
    let clean = fixture.commit("clean-2.txt", "two\n");
    fixture.switch(&["-c", "conflicting", &first]);
    let conflicting = fixture.commit("shared.txt", "conflicting\n");
    fixture.switch(&["-c", "side", &first]);
    fixture.commit("side.txt", "side\n");
    fixture.switch(&["-c", "merged", &first]);
    fixture.commit("merged.txt", "merged\n");
    let merged = fixture.merge("side");
    fixture.switch(&["master"]);
    History {
        fixture,
        master,
        clean,
        conflicting,
        merged,
        contained,
    }
}

impl History {
    fn heads(&self) -> [&str; 5] {
        [
            &self.clean,
            &self.conflicting,
            &self.merged,
            &self.contained,
            &self.master,
        ]
        .map(String::as_str)
    }
}

/// Rejects a batch that reads a conflicted merge's entries as the next
/// merge's status, or names a tree for a conflict.
#[test]
fn batched_merge_outcomes_are_each_merge_tree_answer() {
    let history = history();
    let root = &history.fixture.root;
    let merges: Vec<Pair> = history
        .heads()
        .into_iter()
        .map(|head| pair(&history.master, head))
        .collect();
    let batched = merge_outcomes(root, merges.iter());
    assert_eq!(batched.len(), merges.len());
    for merge in &merges {
        let alone = gitio::merge_outcome(root, &merge.0, &merge.1).unwrap();
        assert_eq!(batched[merge], alone, "{merge:?}");
    }
    assert!(batched[&pair(&history.master, &history.conflicting)].conflicts);
}

/// Rejects ancestry read from the walk's boundary rather than from what
/// each head reaches, or a contained head taken for one the target lacks.
#[test]
fn walked_ancestry_is_each_merge_base_answer() {
    let history = history();
    let root = &history.fixture.root;
    let heads: BTreeSet<&str> = history.heads().into_iter().collect();
    let walk = Walk::from(root, &history.master, &heads).unwrap();
    for head in heads {
        let alone = (
            gitio::is_ancestor(root, &history.master, head).unwrap(),
            gitio::is_ancestor(root, head, &history.master).unwrap(),
        );
        assert_eq!(walk.ancestry(head), alone, "{head}");
        let base = gitio::merge_base(root, &history.master, head).unwrap();
        assert_eq!(walk.merge_base(head), Some(base), "{head}");
    }
    let behind = gitio::rev_parse(root, "master~1").unwrap();
    let walk = Walk::from(root, &behind, &BTreeSet::from([history.master.as_str()])).unwrap();
    assert_eq!(walk.ancestry(&history.master), (true, false));
    // A head that merged the target twice leaves two candidates to Git.
    let twice = Walk {
        target: "t2".into(),
        parents: HashMap::from([
            ("head".into(), vec!["mid".into(), "t2".into()]),
            ("mid".into(), vec!["t1".into()]),
        ]),
    };
    assert_eq!(twice.merge_base("head"), None);
}

/// Rejects a range ordered other than `rev-list --reverse` orders it, and a
/// range holding a merge answered from the walk instead of left to Git.
#[test]
fn a_walked_range_is_rev_list_or_left_to_git() {
    let history = history();
    let root = &history.fixture.root;
    let heads: BTreeSet<&str> = history.heads().into_iter().collect();
    let walk = Walk::from(root, &history.master, &heads).unwrap();
    for head in [&history.clean, &history.conflicting, &history.contained] {
        let listed = git(
            root,
            &[
                "rev-list",
                "--reverse",
                &format!("{}..{head}", history.master),
            ],
        )
        .unwrap();
        let listed: Vec<String> = listed.lines().map(str::to_string).collect();
        assert_eq!(walk.range(head), Some(listed), "{head}");
    }
    assert_eq!(walk.range(&history.contained), Some(Vec::new()));
    assert_eq!(walk.range(&history.merged), None);
}

/// Rejects cleanliness attributed to the wrong worktree, untracked or
/// modified files read as clean, and an answer for any worktree once one of
/// them cannot be read.
#[test]
fn batched_cleanliness_is_each_status_answer() {
    let fixture = Fixture::new();
    let root = &fixture.root;
    let worktrees: Vec<PathBuf> = ["clean", "untracked", "modified"]
        .into_iter()
        .map(|name| {
            let path = fixture._tmp.path().join(name);
            git(
                root,
                &["worktree", "add", "-q", "-b", name, path.to_str().unwrap()],
            )
            .unwrap();
            path
        })
        .collect();
    std::fs::write(worktrees[1].join("new.txt"), "new\n").unwrap();
    std::fs::write(worktrees[2].join("shared.txt"), "edited\n").unwrap();
    let batched = worktree_dirt(root, &worktrees);
    assert_eq!(batched.len(), worktrees.len());
    for worktree in &worktrees {
        assert_eq!(
            batched[worktree],
            gitio::worktree_dirt(worktree).unwrap(),
            "{}",
            worktree.display()
        );
    }
    assert_eq!(batched[&worktrees[0]], (0, 0));

    let mut unreadable = worktrees.clone();
    unreadable.insert(1, fixture._tmp.path().join("gone"));
    assert_eq!(worktree_dirt(root, &unreadable), batched);
}

/// Claim: a worktree holding a directory Git cannot open, or one it can list
/// but not enter, has no answer, and the others keep theirs. Rejects reporting work inside that directory as a
/// clean worktree, which Git's exit 0 invites.
#[test]
fn an_unreadable_directory_leaves_only_its_worktree_unanswered() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new();
    let root = &fixture.root;
    let worktrees: Vec<PathBuf> = ["closed", "open"]
        .into_iter()
        .map(|name| {
            let path = fixture._tmp.path().join(name);
            let at = path.to_str().unwrap();
            git(root, &["worktree", "add", "-q", "-b", name, at]).unwrap();
            path
        })
        .collect();
    let private = worktrees[0].join("private");
    std::fs::create_dir(&private).unwrap();
    std::fs::write(private.join("work.txt"), "work\n").unwrap();
    std::fs::write(worktrees[1].join("new.txt"), "new\n").unwrap();
    let answers = |mode| {
        let set = |mode| std::fs::set_permissions(&private, std::fs::Permissions::from_mode(mode));
        set(mode).unwrap();
        let batched = worktree_dirt(root, &worktrees);
        let alone = gitio::worktree_dirt(&worktrees[0]);
        // A privileged reader is refused nothing.
        let readable = std::fs::read(private.join("work.txt")).is_ok();
        set(0o700).unwrap();
        assert_eq!(batched[&worktrees[1]], (0, 1), "{mode:o}");
        assert_eq!(batched.contains_key(&worktrees[0]), readable, "{mode:o}");
        assert_eq!(alone.is_ok(), readable, "{mode:o}");
    };
    answers(0o000);
    git(&worktrees[0], &["add", "private"]).unwrap();
    git(&worktrees[0], &["commit", "-q", "-m", "track it"]).unwrap();
    std::fs::write(private.join("work.txt"), "edited\n").unwrap();
    answers(0o400);
}

/// A literal backslash and the next escape occupy separate pairs in Git's
/// quoted path. Removing a tab must preserve the literal t that follows it.
#[test]
fn drift_preserves_absorption_across_a_tab_after_a_backslash() {
    let fixture = Fixture::new();
    let root = &fixture.root;
    let base = gitio::head(root).unwrap();
    let (left, right) = ("a\\\tt", "a\\t");
    fixture.switch(&["-c", "side"]);
    let head = fixture.commit(left, "same\n");
    fixture.switch(&["master"]);
    let target = fixture.commit(right, "same\n");

    // Git cherry computes patch IDs with raw paths. The patch-id command
    // hashes the spelling it receives, so supply those same raw paths.
    let patch_id = |name: &str| {
        let patch = format!(
            "diff --git a/{name} b/{name}\nnew file mode 100644\n--- /dev/null\n+++ b/{name}\n@@ -0,0 +1 @@\n+same\n"
        );
        let id = git_piped(root, &["patch-id", "--stable"], patch.as_bytes()).unwrap();
        assert!(!id.is_empty());
        id
    };
    assert_eq!(patch_id(left), patch_id(right));
    assert_eq!(
        git(root, &["cherry", &target, &head]).unwrap(),
        format!("- {head}")
    );
    let range = pair(&base, &head);
    assert!(drifts(root, &target, &BTreeSet::from([range.clone()]))[&range].shares_a_path);
}

/// Claim: each drift answers what `rev-list --count` answers for its base,
/// and `shares_a_path` is true wherever `git cherry` finds an absorbed
/// commit, whatever either side did to the paths afterwards. Rejects judging
/// absorption from the paths the two ends differ in, which a rename on the
/// target or a revert on the head hides.
#[test]
fn drifts_count_like_git_and_never_hide_an_absorbed_commit() {
    let fixture = Fixture::new();
    let root = &fixture.root;
    let pick = |commit: &str| {
        git(root, &["cherry-pick", "--allow-empty", commit]).unwrap();
        gitio::head(root).unwrap()
    };
    let first = gitio::head(root).unwrap();
    fixture.switch(&["-c", "renamed"]);
    let renamed = fixture.commit("added.txt", "added\n");
    fixture.switch(&["-c", "reverted", &first]);
    let absorbed = fixture.commit("brief.txt", "brief\n");
    git(root, &["revert", "--no-edit", &absorbed]).unwrap();
    let reverted = fixture.commit("own.txt", "own\n");
    fixture.switch(&["-c", "empty", &first]);
    git(root, &["commit", "-q", "--allow-empty", "-m", "empty"]).unwrap();
    let empty = gitio::head(root).unwrap();
    fixture.switch(&["-c", "spaced", &first]);
    let spaced = fixture.commit("foo bar", "same\n");
    fixture.switch(&["master"]);
    fixture.commit("foobar", "same\n");
    let second = fixture.commit("master.txt", "one\n");
    fixture.switch(&["-c", "apart", &second]);
    let apart = fixture.commit("apart.txt", "apart\n");
    fixture.switch(&["master"]);
    pick(&renamed);
    git(root, &["mv", "added.txt", "moved.txt"]).unwrap();
    git(root, &["commit", "-q", "-m", "move"]).unwrap();
    pick(&absorbed);
    pick(&empty);
    fixture.switch(&["-c", "side", &second]);
    fixture.commit("side.txt", "side\n");
    fixture.switch(&["master"]);
    let target = fixture.merge("side");

    let cases = [
        (&first, &renamed, true),
        (&first, &reverted, true),
        (&first, &empty, true),
        (&first, &spaced, true),
        (&second, &apart, false),
    ];
    let pairs: BTreeSet<Pair> = cases
        .iter()
        .map(|(base, head, _)| pair(base, head))
        .chain([pair("0123456789012345678901234567890123456789", &apart)])
        .collect();
    let answers = drifts(root, &target, &pairs);
    assert_eq!(answers.len(), cases.len(), "{answers:?}");
    for (base, head, shares) in cases {
        let drift = answers[&pair(base, head)];
        let ahead = gitio::ahead_count(root, base, &target).unwrap();
        assert_eq!(drift.ahead, ahead, "{head}");
        assert_eq!(drift.shares_a_path, shares, "{head}");
        let cherry = git(root, &["cherry", &target, head]).unwrap();
        let found = cherry.lines().any(|line| line.starts_with("- "));
        assert!(drift.shares_a_path || !found, "{head}: {cherry}");
    }
}

/// Claim: batched identity prefetch returns raw author and committer emails
/// without following Git replacement refs, answers both `target..head` and
/// `base..head` when `target` moved ahead of `base` with the same commits,
/// and leaves `base..head` unanswered when `base` is ahead of `target` so the
/// per-change raw read answers the narrower range.
/// Rejects batched reads that trust replacement refs or conflate distinct
/// `base..head` and `target..head` ranges.
#[test]
fn batched_identities_read_raw_objects_and_distinguish_base_from_target() {
    if !gitio::shared_read_child() {
        return;
    }
    let fixture = Fixture::new();
    let root = &fixture.root;
    let initial = gitio::head(root).unwrap();

    let commit_as = |file: &str, text: &str, author: &str, committer: &str| -> String {
        std::fs::write(root.join(file), text).unwrap();
        git(root, &["add", file]).unwrap();
        git(
            root,
            &[
                "-c",
                &format!("user.email={committer}"),
                "commit",
                "-q",
                "--author",
                &format!("Author <{author}>"),
                "-m",
                &format!("edit {file}"),
            ],
        )
        .unwrap();
        gitio::head(root).unwrap()
    };

    // Branch 1: diverged from master (base == initial != moved master); raw
    // commit carries a reserved domain, replaced with a clean email via git replace.
    fixture.switch(&["-c", "masked-bad", &initial]);
    let bad_raw = commit_as(
        "bad.txt",
        "bad\n",
        "raw@example.invalid",
        "committer@company.org",
    );
    fixture.switch(&["-c", "replacement-clean", &initial]);
    let bad_replacement = commit_as("bad.txt", "bad\n", "clean@company.org", "clean@company.org");
    git(root, &["replace", &bad_raw, &bad_replacement]).unwrap();

    // Branch 2: raw commit is clean, replaced with a reserved email via git replace.
    fixture.switch(&["-c", "masked-good", &initial]);
    let good_raw = commit_as("good.txt", "good\n", "alice@company.org", "bob@company.org");
    fixture.switch(&["-c", "replacement-bad", &initial]);
    let good_replacement = commit_as(
        "good.txt",
        "good\n",
        "masked@example.invalid",
        "masked@example.invalid",
    );
    git(root, &["replace", &good_raw, &good_replacement]).unwrap();

    // Advance master past initial so base != target for branches 1 and 2.
    fixture.switch(&["master"]);
    let moved_master = commit_as(
        "master.txt",
        "advance\n",
        "lead@company.org",
        "lead@company.org",
    );

    // Branch 3: stacked ahead of moved_master so base != target and base..head != target..head.
    fixture.switch(&["-c", "stacked", &moved_master]);
    let stacked_base = commit_as(
        "stacked-1.txt",
        "one\n",
        "parent@company.org",
        "parent@company.org",
    );
    let stacked_head = commit_as(
        "stacked-2.txt",
        "two\n",
        "child@company.org",
        "child@company.org",
    );
    fixture.switch(&["master"]);

    forget();
    prefetch(
        root,
        &Wanted {
            identities: vec![
                (moved_master.clone(), initial.clone(), bad_raw.clone()),
                (moved_master.clone(), initial.clone(), good_raw.clone()),
                (
                    moved_master.clone(),
                    stacked_base.clone(),
                    stacked_head.clone(),
                ),
            ],
            ..Wanted::default()
        },
    );

    let expected_bad = vec![(
        bad_raw.clone(),
        "raw@example.invalid".to_string(),
        "committer@company.org".to_string(),
    )];
    assert_eq!(
        range_identities(root, &moved_master, &bad_raw),
        Some(expected_bad.clone())
    );
    assert_eq!(
        range_identities(root, &initial, &bad_raw),
        Some(expected_bad)
    );

    let expected_good = vec![(
        good_raw.clone(),
        "alice@company.org".to_string(),
        "bob@company.org".to_string(),
    )];
    assert_eq!(
        range_identities(root, &moved_master, &good_raw),
        Some(expected_good.clone())
    );
    assert_eq!(
        range_identities(root, &initial, &good_raw),
        Some(expected_good)
    );

    let stacked_target_range = range_identities(root, &moved_master, &stacked_head)
        .expect("target..head answered for stacked branch");
    assert_eq!(
        stacked_target_range,
        vec![
            (
                stacked_head.clone(),
                "child@company.org".to_string(),
                "child@company.org".to_string(),
            ),
            (
                stacked_base.clone(),
                "parent@company.org".to_string(),
                "parent@company.org".to_string(),
            ),
        ]
    );
    assert_eq!(
        range_identities(root, &stacked_base, &stacked_head),
        None,
        "base..head differs from target..head and must fall back to per-change raw read"
    );
}
