//! One-release teaching refusals for the 25 retired top-level verbs and
//! 8 retired `arc journal` subcommands.
use crate::common::*;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::os::unix::io::AsRawFd;

const RETIRED_TOP_LEVEL: &[(&str, &str)] = &[
    ("resume", "arc catchup [CHANGE]"),
    ("rescue", "arc catchup --session [ID] [--transcript]"),
    ("inbox", "arc catchup"),
    ("prompt", "arc status [CHANGE] --line"),
    ("blocker-status", "arc is-blocked <CHANGE> --json"),
    ("debt-list", "arc list --debt"),
    ("query", "arc list"),
    ("messages", "arc message [CHANGE] --list"),
    ("release-claim", "arc claim <TARGET> --release"),
    ("release-hold", "arc hold <CHANGE> --release <HOLD>"),
    ("export", "arc replica bundle export"),
    ("import", "arc replica bundle import"),
    ("accept", "arc replica accept"),
    ("rewrite", "arc history rewrite"),
    ("cost", "arc run cost"),
    ("integrate", "arc land"),
    ("squash", "arc snapshot <CHANGE> --squash -m <MSG>"),
    ("review-rounds", "arc rounds limit"),
    ("review-ladder", "arc rounds ladder"),
    ("guard-decision", "arc rounds guard"),
    ("external", "arc rounds external"),
    ("finding", "arc rounds finding"),
    ("comment", "arc rounds comment"),
    ("reply", "arc rounds reply"),
    ("pass", "arc rounds pass"),
];

const RETIRED_JOURNAL: &[(&str, &str)] = &[
    ("catchup", "arc catchup --journal"),
    ("later", "arc journal note --kind later"),
    ("incident", "arc journal note --kind incident"),
    ("review", "arc journal note --kind review"),
    ("latest", "arc journal show --latest <TOPIC>"),
    ("memories", "arc journal list --kind memory --active"),
    ("filed", "arc journal list --filed"),
    ("inventory", "arc journal list --inventory"),
];

fn snapshot_tree(root: &Path) -> BTreeMap<PathBuf, String> {
    fn walk(dir: &Path, out: &mut BTreeMap<PathBuf, String>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                walk(&path, out);
            } else if kind.is_file() {
                out.insert(
                    path.clone(),
                    hex::encode(Sha256::digest(fs::read(&path).unwrap())),
                );
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, &mut out);
    out
}

fn flock_exclusive(path: &Path) -> fs::File {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
        .unwrap();
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    assert_eq!(rc, 0, "failed to acquire exclusive test lock on {path:?}");
    file
}

/// Claim: every retired top-level verb and every retired `arc journal`
/// subcommand exits 2 with empty stdout and prints its canonical replacement
/// on stderr before clap parsing, repository discovery, locks, or actor checks.
#[test]
fn retired_verbs_return_teaching_refusals_with_flags_and_help() {
    let repo = Repo::new();
    let outside = repo.home.join("no-git-here");
    fs::create_dir_all(&outside).unwrap();

    for &(verb, replacement) in RETIRED_TOP_LEVEL {
        for args in [
            vec![verb],
            vec![verb, "--help"],
            vec![verb, "-h"],
            vec![verb, "some-change", "--bogus-flag", "val"],
            vec!["--actor", "alice", "--harness", "codex", verb, "--json"],
            vec!["--sandbox=/tmp/ignored", "--session", "s1", verb],
        ] {
            let out = repo
                .arc(&outside)
                .env_remove("ARC_ACTOR")
                .env_remove("ARC_HARNESS")
                .env_remove("ARC_SESSION")
                .args(&args)
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(2), "{args:?}: {out:?}");
            assert!(
                out.stdout.is_empty(),
                "{args:?} stdout: {}",
                String::from_utf8_lossy(&out.stdout)
            );
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                stderr.contains(&format!("`arc {verb}` was retired"))
                    && stderr.contains(replacement),
                "{args:?} stderr: {stderr}"
            );
        }
    }

    for &(sub, replacement) in RETIRED_JOURNAL {
        for args in [
            vec!["journal", sub],
            vec!["journal", sub, "--help"],
            vec!["journal", sub, "-h"],
            vec!["journal", "--global", sub, "--json"],
            vec!["--global", "journal", sub, "--json"],
            vec!["--actor", "alice", "journal", "--global", sub, "topic"],
            vec!["journal", "--session=s1", sub],
        ] {
            let out = repo
                .arc(&outside)
                .env_remove("ARC_ACTOR")
                .env_remove("ARC_HARNESS")
                .env_remove("ARC_SESSION")
                .args(&args)
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(2), "{args:?}: {out:?}");
            assert!(
                out.stdout.is_empty(),
                "{args:?} stdout: {}",
                String::from_utf8_lossy(&out.stdout)
            );
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(
                stderr.contains(&format!("`arc journal {sub}` was retired"))
                    && stderr.contains(replacement),
                "{args:?} stderr: {stderr}"
            );
        }
    }
}

/// Claim: retired verbs and journal subcommands are absent from `arc -h`,
/// `arc --help`, bare `arc journal`, and `arc journal --help`.
#[test]
fn retired_verbs_are_hidden_from_help_and_journal_map() {
    let repo = Repo::new();
    let short_help = stdout(repo.arc(&repo.root).arg("-h"));
    let long_help = stdout(repo.arc(&repo.root).arg("--help"));
    for (verb, _) in RETIRED_TOP_LEVEL {
        let needle = format!("  {verb} ");
        assert!(
            !short_help.lines().any(|line| line.starts_with(&needle)),
            "arc -h still lists {verb}:\n{short_help}"
        );
        assert!(
            !long_help.lines().any(|line| line.starts_with(&needle)),
            "arc --help still lists {verb}:\n{long_help}"
        );
    }

    let journal_map = stdout(repo.arc(&repo.root).arg("journal"));
    let journal_help = stdout(repo.arc(&repo.root).args(["journal", "--help"]));
    for (sub, _) in RETIRED_JOURNAL {
        assert!(
            !journal_map
                .split(|ch: char| ch.is_whitespace() || ch == ',')
                .any(|tok| tok == *sub),
            "arc journal map still lists {sub}:\n{journal_map}"
        );
        let needle = format!("  {sub} ");
        assert!(
            !journal_help.lines().any(|line| line.starts_with(&needle)),
            "arc journal --help still lists {sub}:\n{journal_help}"
        );
    }
}

/// Claim: `arc integrate` refuses before opening the ledger, acquiring locks, or
/// mutating refs or events, in both an uninitialized repo and an initialized
/// repo with ready changes under held exclusive locks.
#[test]
fn retired_integrate_takes_no_locks_and_writes_nothing() {
    // (a) Uninitialized Git repo: `.git/arc` must not be created.
    let uninit = Repo::new();
    assert!(!uninit.root.join(".git/arc").exists());
    let before_master = uninit.head(&uninit.root);
    let out = uninit
        .arc(&uninit.root)
        .args(["integrate", "c1"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(out.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("arc land") && stderr.contains("arc land --together"),
        "{stderr}"
    );
    assert!(!uninit.root.join(".git/arc").exists());
    assert_eq!(uninit.head(&uninit.root), before_master);

    // (b) Initialized repo with two ready changes and held exclusive locks.
    let repo = Repo::new();
    repo.declare_gates_locally("[gates.smoke]\ncommand='true'\n");
    let c1 = {
        let id = opened_change_id(&stdout(repo.arc(&repo.root).args(["begin", "first"])));
        let wt = repo.home.join(".worktrees/repo-first");
        repo.commit(&wt, "first.txt", "first", "feat: first");
        stdout(repo.arc(&wt).args(["snapshot", &id]));
        stdout(repo.arc(&wt).args(["review", &id, "--verdict", "approved"]));
        stdout(repo.arc(&wt).args(["verify", &id, "--all"]));
        id
    };
    let c2 = {
        let id = opened_change_id(&stdout(repo.arc(&repo.root).args(["begin", "second"])));
        let wt = repo.home.join(".worktrees/repo-second");
        repo.commit(&wt, "second.txt", "second", "feat: second");
        stdout(repo.arc(&wt).args(["snapshot", &id]));
        stdout(repo.arc(&wt).args(["review", &id, "--verdict", "approved"]));
        stdout(repo.arc(&wt).args(["verify", &id, "--all"]));
        id
    };
    let before_master = repo.head(&repo.root);
    let before_refs = git_out(&repo.root, &["for-each-ref"]);
    let before_arc = snapshot_tree(&repo.root.join(".git/arc"));
    let _locks = [
        flock_exclusive(&repo.root.join(".git/arc/locks/graph.lock")),
        flock_exclusive(&repo.root.join(format!(".git/arc/locks/{c1}.lock"))),
        flock_exclusive(&repo.root.join(format!(".git/arc/locks/{c2}.lock"))),
    ];
    let after_lock_arc = snapshot_tree(&repo.root.join(".git/arc"));

    let out = repo
        .arc(&repo.root)
        .args(["integrate", &c1])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(out.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("arc land") && stderr.contains("arc land --together"),
        "{stderr}"
    );

    assert_eq!(repo.head(&repo.root), before_master);
    assert_eq!(git_out(&repo.root, &["for-each-ref"]), before_refs);
    assert_eq!(snapshot_tree(&repo.root.join(".git/arc")), after_lock_arc);
    assert_eq!(
        before_arc
            .keys()
            .filter(|p| !p.to_string_lossy().contains("/locks/"))
            .count(),
        after_lock_arc
            .keys()
            .filter(|p| !p.to_string_lossy().contains("/locks/"))
            .count()
    );
}

/// Claim: `arc land` refuses foreign flags `--onto`, `--keep-branch`, and
/// `--squash` with exit 2, zero writes, and the corresponding teaching tip.
#[test]
fn land_refuses_foreign_flags_with_teaching_tips() {
    let repo = Repo::new();
    let before_master = repo.head(&repo.root);
    let before_refs = git_out(&repo.root, &["for-each-ref"]);
    assert!(!repo.root.join(".git/arc").exists());

    for (args, needle) in [
        (vec!["land", "--onto", "master", "c1"], "--into <BRANCH>"),
        (vec!["land", "--onto=master", "c1"], "--into <BRANCH>"),
        (vec!["land", "--keep-branch", "c1"], "--no-cleanup"),
        (
            vec!["land", "--squash", "c1"],
            "arc snapshot <CHANGE> --squash -m <MSG>",
        ),
    ] {
        let out = repo.arc(&repo.root).args(&args).output().unwrap();
        assert_eq!(out.status.code(), Some(2), "{args:?}: {out:?}");
        assert!(out.stdout.is_empty(), "{args:?} stdout non-empty");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains(needle),
            "{args:?}: expected {needle:?} in:\n{stderr}"
        );
        assert!(
            !repo.root.join(".git/arc").exists(),
            "{args:?} created .git/arc"
        );
        assert_eq!(repo.head(&repo.root), before_master);
        assert_eq!(git_out(&repo.root, &["for-each-ref"]), before_refs);
    }
}
