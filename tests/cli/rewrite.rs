//! `arc rewrite sign` and `arc rewrite trailers`: rewriting a branch's
//! history without stranding anything the ledger recorded about it.

use crate::common::*;
use crate::role_carry::{raw_commit, write_commit};
use std::collections::BTreeMap;

/// A throwaway signing key in a keyring of its own, so the suite never reads
/// or writes the machine's.
pub(crate) struct Key {
    pub(crate) home: PathBuf,
    pub(crate) fingerprint: String,
}

pub(crate) fn signing_key(repo: &Repo) -> Option<Key> {
    let home = repo.home.join("gnupg");
    fs::create_dir_all(&home).unwrap();
    // gpg refuses a keyring directory anybody else can read.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let generated = Command::new("gpg")
        .args([
            "--batch",
            "--quiet",
            "--passphrase",
            "",
            "--quick-generate-key",
            "Arc Rewrite Fixture <fixture@example.invalid>",
            "default",
            "default",
            "never",
        ])
        .env("GNUPGHOME", &home)
        .output();
    let generated = match generated {
        Ok(generated) if generated.status.success() => generated,
        // A machine with no gpg, or one whose agent cannot start, cannot
        // demonstrate a signing rewrite at all: recreating commits without
        // signing them reproduces their exact ids, so there would be no
        // rewrite to check.
        _ => {
            eprintln!("skipped: no usable gpg in this environment");
            return None;
        }
    };
    drop(generated);
    let listed = Command::new("gpg")
        .args(["--list-secret-keys", "--with-colons"])
        .env("GNUPGHOME", &home)
        .output()
        .unwrap();
    let fingerprint = String::from_utf8_lossy(&listed.stdout)
        .lines()
        .find_map(|line| line.strip_prefix("fpr:"))
        .and_then(|line| line.split(':').find(|field| field.len() == 40))
        .map(str::to_string)?;
    Some(Key { home, fingerprint })
}

/// `arc`, with the fixture keyring in scope.
pub(crate) fn arc_signing(repo: &Repo, key: &Key, cwd: &Path) -> AssertCommand {
    let mut cmd = repo.arc(cwd);
    cmd.env("GNUPGHOME", &key.home);
    cmd
}

/// Git, with the fixture keyring in scope, for the reads that verify a
/// signature rather than merely notice one.
pub(crate) fn git_signing(cwd: &Path, key: &Key, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GNUPGHOME", &key.home)
        .output()
        .unwrap();
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn rewrite_safe_falsification_survives_a_signed_amendment_and_is_ready() {
    let repo = Repo::new();
    let key = signing_key(&repo).expect("signed amendment requires a sandbox signing key");
    repo.declare_gates_locally("[gates.value]\ncommand = 'test \"$(cat value)\" = fixed'\n");
    let change = opened_change_id(&stdout(repo.arc(&repo.root).args([
        "begin",
        "signed-failure",
        "--no-worktree",
    ])));
    repo.commit(&repo.root, "value", "broken", "feat: value");
    let old = repo.head(&repo.root);
    repo.arc(&repo.root)
        .args(["verify", "signed-failure", "--gate", "value"])
        .assert()
        .code(1);
    let events = stdout(repo.arc(&repo.root).args([
        "events",
        "--change",
        &change,
        "--type",
        "verification-recorded",
    ]));
    let failure: serde_json::Value =
        serde_json::from_str(events.lines().next_back().unwrap()).unwrap();
    let failure = failure["event_id"].as_str().unwrap();
    fs::write(repo.root.join("value"), "fixed").unwrap();
    git(&repo.root, &["add", "value"]);
    git_signing(
        &repo.root,
        &key,
        &[
            "-c",
            &format!("user.signingkey={}", key.fingerprint),
            "commit",
            "--amend",
            "-S",
            "--no-edit",
        ],
    );
    git_signing(&repo.root, &key, &["verify-commit", "HEAD"]);
    let new = repo.head(&repo.root);
    assert_ne!(old, new);
    let map = repo.home.join("signed-map");
    fs::write(&map, format!("{old} {new}\n")).unwrap();
    repo.arc(&repo.root)
        .args([
            "history",
            "rewrite",
            "--map",
            map.to_str().unwrap(),
            "--reason",
            "signed commit amendment",
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "verify",
            "signed-failure",
            "--gate",
            "value",
            "--falsified-by",
            failure,
            "--predicted",
            "broken value",
        ])
        .assert()
        .success();
    let events = stdout(repo.arc(&repo.root).args([
        "events",
        "--change",
        &change,
        "--type",
        "verification-recorded",
    ]));
    let pass: serde_json::Value =
        serde_json::from_str(events.lines().next_back().unwrap()).unwrap();
    assert_eq!(pass["revision"], new);
    assert_eq!(pass["falsification"]["revision"], old);
    repo.arc(&repo.root)
        .args(["status", "signed-failure"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["verify", "signed-failure", "--all"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["snapshot", "signed-failure"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args([
            "review",
            "signed-failure",
            "--verdict",
            "approved",
            "--actor",
            "fixture-reviewer",
        ])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["check", "signed-failure", "--json"])
        .assert()
        .success();
}

pub(crate) fn repo_with_gates() -> Repo {
    let repo = Repo::new();
    fs::create_dir_all(repo.root.join(".arc")).unwrap();
    fs::write(
        repo.root.join(".arc/gates.toml"),
        "[gates.build]\ncommand = \"true\"\n",
    )
    .unwrap();
    git(&repo.root, &["add", ".arc/gates.toml"]);
    git(&repo.root, &["commit", "-m", "test: declare gates"]);
    repo
}

fn opened_change_id(out: &str) -> String {
    out.lines()
        .find_map(|line| line.strip_prefix("change: "))
        .unwrap()
        .to_string()
}

/// Every distinct full object name in a text.
fn revisions_in(text: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let bytes: Vec<char> = text.chars().collect();
    let mut start = 0;
    while start < bytes.len() {
        let mut end = start;
        while end < bytes.len() && bytes[end].is_ascii_hexdigit() {
            end += 1;
        }
        if end - start == 40 {
            let candidate: String = bytes[start..end].iter().collect();
            if !found.contains(&candidate) {
                found.push(candidate);
            }
        }
        start = if end > start { end } else { start + 1 };
    }
    found
}

/// What the recorded rewrite says became of each of these revisions, read
/// back through arc's own resolver rather than from what the rewrite printed.
fn recorded_map(repo: &Repo, revisions: &[String]) -> BTreeMap<String, String> {
    revisions
        .iter()
        .filter_map(|revision| {
            let out =
                stdout_any_status(repo.arc(&repo.root).args(["history", "resolve", revision]));
            let successor = out.split('→').nth(1)?.trim().to_string();
            (successor.len() == 40).then(|| (revision.clone(), successor))
        })
        .collect()
}

fn apply_map(text: &str, map: &BTreeMap<String, String>) -> String {
    let mut mapped = text.to_string();
    for (old, new) in map {
        mapped = mapped.replace(old, new);
    }
    // How long ago something happened is a clock reading rather than a
    // recorded fact, and it moves between any two readings.
    mapped
        .lines()
        .map(|line| match line.split_once("\"age_seconds\":") {
            Some((before, _)) => format!("{before}\"age_seconds\": _"),
            None => line.to_string(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Everything the ledger says about every change, plus the journal queue,
/// one labelled reading at a time so a difference names where it is.
fn dump(repo: &Repo, changes: &[String]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for change_id in changes {
        for command in ["status", "show"] {
            let read = repo
                .arc(&repo.root)
                .args([command, change_id, "--json"])
                .output()
                .unwrap();
            assert!(
                read.status.success(),
                "arc {command} {change_id} failed: {}",
                String::from_utf8_lossy(&read.stderr)
            );
            out.push((
                format!("{command} {change_id}"),
                String::from_utf8_lossy(&read.stdout).into_owned(),
            ));
        }
    }
    out.push((
        "journal open".to_string(),
        stdout(repo.arc(&repo.root).args(["journal", "open", "--json"])),
    ));
    out
}

/// Assert two dumps agree, once every revision in the first is followed
/// through the recorded map.
fn assert_same(
    before: &[(String, String)],
    after: &[(String, String)],
    map: &BTreeMap<String, String>,
    why: &str,
) {
    assert_eq!(before.len(), after.len());
    for ((label, before), (_, after)) in before.iter().zip(after) {
        assert_eq!(
            apply_map(before, map),
            apply_map(after, &BTreeMap::new()),
            "{why}: {label}"
        );
    }
}

/// The benchmark: a repository holding every kind of recorded revision reads
/// exactly the same after its history is re-signed, once each revision is
/// followed through the recorded map.
#[test]
fn resigning_the_history_leaves_every_recorded_revision_resolvable() {
    let repo = repo_with_gates();
    let Some(key) = signing_key(&repo) else {
        return;
    };

    // An integrated change carrying gate evidence and a verdict.
    let alpha = opened_change_id(&stdout(repo.arc(&repo.root).args(["begin", "alpha"])));
    let alpha_tree = repo.home.join(".worktrees/repo-alpha");
    repo.commit(&alpha_tree, "alpha.txt", "alpha\n", "feat: alpha");
    stdout(repo.arc(&alpha_tree).args(["snapshot", "alpha"]));
    repo.arc(&alpha_tree)
        .args(["verify", "alpha", "--all"])
        .assert()
        .success();
    repo.arc(&alpha_tree)
        .args(["review", "alpha", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["integrate", "alpha"])
        .assert()
        .success();

    // A second integrated change, whose evidence includes a run against the
    // target and one a dirty-tree waiver let count.
    let beta = opened_change_id(&stdout(repo.arc(&repo.root).args(["begin", "beta"])));
    let beta_tree = repo.home.join(".worktrees/repo-beta");
    repo.commit(&beta_tree, "beta.txt", "beta\n", "feat: beta");
    stdout(repo.arc(&beta_tree).args(["snapshot", "beta"]));
    repo.arc(&repo.root)
        .args(["verify", &beta, "--against", "master"])
        .assert()
        .success();
    fs::write(beta_tree.join("scratch.txt"), "dirt\n").unwrap();
    repo.arc(&beta_tree)
        .args([
            "verify",
            "beta",
            "--all",
            "--waive-dirty",
            "the fixture leaves a scratch file behind",
        ])
        .assert()
        .success();
    fs::remove_file(beta_tree.join("scratch.txt")).unwrap();
    repo.arc(&beta_tree)
        .args(["review", "beta", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["integrate", "beta"])
        .assert()
        .success();

    // An open change, and a fork: both hold branches that point into the
    // history about to be rewritten.
    let gamma = opened_change_id(&stdout(repo.arc(&repo.root).args(["begin", "gamma"])));
    let gamma_tree = repo.home.join(".worktrees/repo-gamma");
    let gamma_base = repo.head(&repo.root);
    repo.commit(&gamma_tree, "gamma.txt", "gamma\n", "feat: gamma");
    stdout(repo.arc(&gamma_tree).args(["snapshot", "gamma"]));
    repo.arc(&repo.root)
        .args(["fork", "begin", "spike"])
        .assert()
        .success();

    // The dumps that must survive the rewrite unchanged belong to the
    // integrated changes: their commits are on the branch being rewritten, so
    // every revision they recorded is in the map. An open change's own commits
    // are not, which is a separate fact the rewrite reports rather than fixes.
    // A journal artifact checked at the project anchor: its stamp records a
    // revision on the branch about to be rewritten, and a reader must not
    // conclude the anchor moved when only its name did.
    let artifact = stdout(repo.arc(&repo.root).args(["journal", "open", "--json"]));
    let artifact: serde_json::Value = serde_json::from_str(&artifact).unwrap();
    let artifact = artifact["open"][0]["file"].as_str().unwrap().to_string();
    repo.arc(&repo.root)
        .args(["journal", "verified", &artifact])
        .assert()
        .success();

    let changes = vec![alpha.clone(), beta.clone()];
    let before = dump(&repo, &changes);
    assert_same(
        &before,
        &dump(&repo, &changes),
        &BTreeMap::new(),
        "the dump has to be stable before it can be compared across a rewrite",
    );

    let rewritten = stdout(arc_signing(&repo, &key, &repo.root).args([
        "history",
        "rewrite",
        "sign",
        "--include-shared",
        "--key",
        &key.fingerprint,
    ]));
    assert!(rewritten.contains("rewritten on master"), "{rewritten}");
    // A branch whose tip is one of the rewritten commits is carried across by
    // moving its ref, which is the fork's case: it holds no commit of its own
    // yet.
    assert_eq!(
        git_out(&repo.root, &["rev-parse", "fork/spike"]),
        git_out(&repo.root, &["rev-parse", "master"]),
        "a fork sitting on the branch tip moves with it"
    );
    // A branch with commits of its own on top of the replaced line has no
    // successor to move to, and the rewrite says which branches those are and
    // how to replay them rather than leaving them to be discovered.
    assert!(
        rewritten.lines().any(|line| line.starts_with("stranded: ")
            && line.contains("refs/heads/arc/gamma")
            && line.contains("git rebase --onto")),
        "{rewritten}"
    );

    // Every commit on the branch now carries the fixture's signature. Git
    // verifies it through gpg, which needs the fixture keyring to find the key
    // that made it.
    let signatures = git_signing(&repo.root, &key, &["log", "--format=%G? %GK", "master"]);
    for line in signatures.lines() {
        let (verification, signer) = line.split_once(' ').unwrap_or((line, ""));
        assert_eq!(verification, "G", "{signatures}");
        assert!(
            key.fingerprint.ends_with(signer),
            "signed by {signer}, not the fixture key: {signatures}"
        );
    }

    // Trees never change under a signing rewrite, so the content the branch
    // holds is the content it held.
    let after = dump(&repo, &changes);
    let mut recorded: Vec<String> = before
        .iter()
        .flat_map(|(_, text)| revisions_in(text))
        .collect();
    recorded.push(gamma_base.clone());
    let map = recorded_map(&repo, &recorded);
    assert!(!map.is_empty(), "the rewrite recorded no mapping");
    assert_same(
        &before,
        &after,
        &map,
        "a recorded revision reads differently than the map accounts for",
    );

    // Replaying the stranded branch onto the new line makes it a branch of
    // this history again, and the change it belongs to reads normally.
    git(
        &gamma_tree,
        &["rebase", "--onto", "master", &map[&gamma_base]],
    );
    repo.arc(&repo.root)
        .args(["status", &gamma, "--json"])
        .assert()
        .success();

    let doctor = stdout(repo.arc(&repo.root).args(["doctor", "--json"]));
    let doctor: serde_json::Value = serde_json::from_str(&doctor).unwrap();
    assert_eq!(
        doctor["problems"].as_array().map(Vec::len),
        Some(0),
        "{doctor}"
    );
}

/// A rewrite that only re-signs is idempotent. gpg signs differently every
/// time, so a second run that believed it had work to do would rewrite the
/// history again, and again, forever.
#[test]
fn a_history_already_signed_by_the_key_is_left_alone() {
    let repo = Repo::new();
    let Some(key) = signing_key(&repo) else {
        return;
    };
    repo.commit(&repo.root, "one.txt", "one\n", "feat: one");

    arc_signing(&repo, &key, &repo.root)
        .args(["history", "rewrite", "sign", "--key", &key.fingerprint])
        .assert()
        .success();
    let head = repo.head(&repo.root);

    let second = stdout(arc_signing(&repo, &key, &repo.root).args([
        "history",
        "rewrite",
        "sign",
        // A key id is a suffix of its fingerprint, and Git reports whichever
        // the signature carries.
        "--key",
        &key.fingerprint[24..],
    ]));
    assert!(second.contains("nothing to do"), "{second}");
    assert_eq!(repo.head(&repo.root), head, "nothing moved");
}

/// Recreating commits without signing them reproduces their exact ids: the
/// author, committer, dates, encoding and message bytes all travel through
/// unchanged, so nothing but a signature could have changed.
#[test]
fn recreating_a_commit_unsigned_reproduces_it_exactly() {
    let repo = Repo::new();
    fs::write(repo.root.join("odd.txt"), "odd\n").unwrap();
    git(&repo.root, &["add", "."]);
    // A message that would not survive being decoded, reformatted, or
    // stripped: non-ASCII, an interior blank line, and trailing whitespace.
    git(
        &repo.root,
        &[
            "-c",
            "i18n.commitEncoding=ISO-8859-1",
            "commit",
            "--cleanup=verbatim",
            "-m",
            "f\u{e9}at: caf\u{e9}   \n\n\nbody\n",
        ],
    );
    let before = git_out(&repo.root, &["log", "--format=%H", "master"]);

    let out = stdout(
        repo.arc(&repo.root)
            .args(["history", "rewrite", "sign", "--no-sign"]),
    );
    assert!(out.contains("changed none of them"), "{out}");
    assert_eq!(
        before,
        git_out(&repo.root, &["log", "--format=%H", "master"]),
        "an unsigned recreation is the commit it recreated"
    );
}

/// A dry run answers with the map and changes nothing.
#[test]
fn a_dry_run_moves_and_records_nothing() {
    let repo = Repo::new();
    let Some(key) = signing_key(&repo) else {
        return;
    };
    repo.commit(&repo.root, "one.txt", "one\n", "feat: one");
    git(
        &repo.root,
        &["tag", "-a", "-m", "the first release", "v0.1.0"],
    );
    let tag_object = git_out(&repo.root, &["rev-parse", "v0.1.0"]);
    let head = repo.head(&repo.root);

    let out = stdout(arc_signing(&repo, &key, &repo.root).args([
        "history",
        "rewrite",
        "sign",
        "--key",
        &key.fingerprint,
        "--dry-run",
        "--retag",
    ]));
    assert!(out.contains("nothing was moved or recorded"), "{out}");
    assert!(out.contains(&head), "the map names the head: {out}");
    assert_eq!(repo.head(&repo.root), head);
    assert!(
        !intent_path(&repo).exists(),
        "a dry run commits to nothing, so there is nothing to finish"
    );
    // What a rewrite does to a release is the half of it that is a decision,
    // so the preview says it — and says it without writing the tag object
    // that saying it the other way would need.
    assert!(
        out.lines()
            .any(|line| line.starts_with("would re-point refs/tags/v0.1.0:")),
        "{out}"
    );
    assert_eq!(git_out(&repo.root, &["rev-parse", "v0.1.0"]), tag_object);
    assert_eq!(
        git_out(
            &repo.root,
            &[
                "cat-file",
                "--batch-all-objects",
                "--batch-check=%(objecttype)"
            ]
        )
        .lines()
        .filter(|kind| *kind == "tag")
        .count(),
        1,
        "a dry run writes no tag object: {out}"
    );
    repo.arc(&repo.root)
        .args(["history", "resolve", &head])
        .assert()
        .code(2);
}

/// Refusals where carrying on would strand somebody's work or guess at it.
#[test]
fn a_dirty_worktree_and_a_detached_head_are_refused() {
    let repo = Repo::new();
    fs::write(repo.root.join("dirt.txt"), "dirt\n").unwrap();
    repo.arc(&repo.root)
        .args(["history", "rewrite", "sign", "--no-sign"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("uncommitted changes"))
        .stderr(predicates::str::contains("stash").not());
    fs::remove_file(repo.root.join("dirt.txt")).unwrap();

    git(&repo.root, &["checkout", "--detach", "HEAD"]);
    repo.arc(&repo.root)
        .args(["history", "rewrite", "sign", "--no-sign"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("detached"));
}

/// A recorded rewrite whose successor is not here either explains nothing.
/// Reporting it as a rewrite would suppress the warning while naming a commit
/// no reader can reach, so it is a problem rather than advice.
#[test]
fn a_rewrite_leading_to_a_missing_commit_is_a_problem() {
    let repo = Repo::new();
    let (_, worktree, recorded) = change_with_patchset(&repo, "stranded");

    // Amending and pruning is how a commit stops being here at all: the
    // retention refs arc pins it with are what keep it, so they go too.
    let amend_and_prune = |message: &str| {
        git(&worktree, &["commit", "--amend", "-m", message]);
        let head = repo.head(&worktree);
        for ref_name in git_out(
            &worktree,
            &["for-each-ref", "--format=%(refname)", "refs/arc/"],
        )
        .lines()
        .map(str::to_string)
        .collect::<Vec<_>>()
        {
            git(&worktree, &["update-ref", "-d", &ref_name]);
        }
        git(&worktree, &["reflog", "expire", "--expire=now", "--all"]);
        git(&worktree, &["gc", "--prune=now", "--quiet"]);
        head
    };
    let successor = amend_and_prune("test: add stranded, rewritten");

    let map = repo.root.join("commit-map");
    fs::write(&map, format!("{recorded} {successor}\n")).unwrap();
    repo.arc(&repo.root)
        .args([
            "history",
            "rewrite",
            "--map",
            map.to_str().unwrap(),
            "--reason",
            "amended the snapshot",
        ])
        .assert()
        .success();
    let advised = stdout(repo.arc(&repo.root).args(["doctor"]));
    assert!(
        advised.contains("revision-rewritten") && !advised.contains("unresolved-revision"),
        "a rewrite whose successor is present is advice: {advised}"
    );

    // The successor goes the same way as the revision it replaced.
    amend_and_prune("test: add stranded, rewritten again");

    let doctor = stdout_any_status(repo.arc(&repo.root).args(["doctor"]));
    assert!(doctor.contains("unresolved-revision"), "{doctor}");
    repo.arc(&repo.root).args(["doctor"]).assert().failure();
}

/// A merge of a signed tag carries a `mergetag` header holding the whole tag
/// object. Recreating the commit from a fixed set of headers would drop it,
/// so the rewrite assembles such a commit itself and says which ones it did
/// that for.
#[test]
fn a_commit_carrying_another_header_keeps_it() {
    let repo = Repo::new();
    let Some(key) = signing_key(&repo) else {
        return;
    };
    // A signed annotated tag on a side branch, merged with a merge commit, is
    // how Git writes a `mergetag`.
    git(&repo.root, &["checkout", "-q", "-b", "side"]);
    repo.commit(&repo.root, "side.txt", "side\n", "feat: side");
    let signed_tag = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(&repo.root)
            .env("GNUPGHOME", &key.home)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    signed_tag(&[
        "tag",
        "-a",
        "-s",
        "-u",
        &key.fingerprint,
        "-m",
        "the side release",
        "vside",
    ]);
    git(&repo.root, &["checkout", "-q", "master"]);
    signed_tag(&["merge", "--no-ff", "-q", "-m", "merge: side", "vside"]);

    let merge = repo.head(&repo.root);
    let before = git_out(&repo.root, &["cat-file", "commit", &merge]);
    assert!(before.contains("mergetag object "), "{before}");
    let tree = git_out(&repo.root, &["rev-parse", &format!("{merge}^{{tree}}")]);

    let out = stdout(arc_signing(&repo, &key, &repo.root).args([
        "history",
        "rewrite",
        "sign",
        "--include-shared",
        "--key",
        &key.fingerprint,
    ]));
    assert!(
        out.lines()
            .any(|line| line.starts_with("carried through on ") && line.contains("mergetag")),
        "the rewrite says which commits carried a header: {out}"
    );

    let after = repo.head(&repo.root);
    let rebuilt = git_out(&repo.root, &["cat-file", "commit", &after]);
    // The header travels byte for byte: it holds the tag object that was
    // merged, which is a fact about the merge rather than a reference the
    // rewrite could remap.
    let carried = |text: &str| {
        text.lines()
            .skip_while(|line| !line.starts_with("mergetag "))
            .take_while(|line| line.starts_with("mergetag ") || line.starts_with(' '))
            .collect::<Vec<_>>()
            .join("\n")
    };
    assert_eq!(carried(&before), carried(&rebuilt), "{rebuilt}");
    assert_eq!(
        tree,
        git_out(&repo.root, &["rev-parse", &format!("{after}^{{tree}}")]),
        "a signing rewrite never changes a tree"
    );
    // The signature the rewrite made covers the object it assembled, headers
    // and all.
    assert_eq!(
        git_signing(&repo.root, &key, &["log", "-1", "--format=%G?", &after]),
        "G",
        "{rebuilt}"
    );
    // Every object the rewrite wrote by hand has to satisfy Git itself.
    let fsck = Command::new("git")
        .args(["fsck", "--no-progress"])
        .current_dir(&repo.root)
        .output()
        .unwrap();
    assert!(
        fsck.status.success(),
        "git fsck rejected the rewritten objects: {}",
        String::from_utf8_lossy(&fsck.stderr)
    );
}

/// Recreating a commit unsigned spells a carried header back byte for byte,
/// a trailing carriage return included.
#[test]
fn recreating_a_header_ending_in_a_carriage_return_reproduces_it_exactly() {
    let repo = Repo::new();
    let raw = raw_commit(&repo.root, "HEAD");
    let at = raw.windows(2).position(|pair| pair == b"\n\n").unwrap() + 1;
    let odd = write_commit(
        &repo.root,
        &[&raw[..at], b"x-extra value\r\nx-tail end\n", &raw[at..]].concat(),
    );
    git(&repo.root, &["reset", "-q", "--hard", &odd]);

    stdout(
        repo.arc(&repo.root)
            .args(["history", "rewrite", "sign", "--no-sign"]),
    );
    assert_eq!(
        repo.head(&repo.root),
        odd,
        "an unsigned recreation is the commit it recreated"
    );
}

/// Git, with the fixture keyring in scope, for the writes that make a
/// signature rather than read one.
pub(crate) fn git_signing_write(repo: &Repo, key: &Key, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(&repo.root)
        .env("GNUPGHOME", &key.home)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A history whose second commit carries a signed annotated tag, with a
/// commit on top of it so the tag is not the branch tip.
fn repo_with_a_signed_tag(repo: &Repo, key: &Key) -> String {
    repo.commit(&repo.root, "one.txt", "one\n", "feat: one");
    git_signing_write(
        repo,
        key,
        &[
            "tag",
            "-a",
            "-s",
            "-u",
            &key.fingerprint,
            "-m",
            "the first release\n\nwith a body\n",
            "v0.1.0",
        ],
    );
    repo.commit(&repo.root, "two.txt", "two\n", "feat: two");
    git_out(&repo.root, &["rev-parse", "v0.1.0"])
}

/// An annotated tag names its commit through its own object, so a rewrite
/// that moves refs leaves it naming the commit it named. Reporting that has
/// to say what it costs, because a release boundary nothing on the branch
/// reaches is not a visible failure.
#[test]
fn an_annotated_tag_left_alone_is_reported_with_the_consequence() {
    let repo = Repo::new();
    let Some(key) = signing_key(&repo) else {
        return;
    };
    let old_tag = repo_with_a_signed_tag(&repo, &key);

    let left = stdout(arc_signing(&repo, &key, &repo.root).args([
        "history",
        "rewrite",
        "sign",
        "--key",
        &key.fingerprint,
    ]));
    let reported = left
        .lines()
        .find(|line| line.starts_with("left alone: ") && line.contains("refs/tags/v0.1.0"))
        .unwrap_or_else(|| panic!("{left}"));
    assert!(reported.contains("git describe"), "{reported}");
    assert!(reported.contains("--retag"), "{reported}");
    assert_eq!(git_out(&repo.root, &["rev-parse", "v0.1.0"]), old_tag);
    let describe = Command::new("git")
        .args(["describe", "--tags", "HEAD"])
        .current_dir(&repo.root)
        .output()
        .unwrap();
    assert!(
        !describe.status.success(),
        "a tag left on the replaced line describes nothing on this history: {}",
        String::from_utf8_lossy(&describe.stdout)
    );
}

/// `--retag` recreates the tag on the commit that replaced its target,
/// carrying everything else the tag said.
#[test]
fn an_annotated_tag_is_re_pointed_on_request() {
    let repo = Repo::new();
    let Some(key) = signing_key(&repo) else {
        return;
    };
    let old_tag = repo_with_a_signed_tag(&repo, &key);
    let tagger = git_out(
        &repo.root,
        &[
            "for-each-ref",
            "--format=%(taggerdate:raw) %(taggeremail)",
            "refs/tags/v0.1.0",
        ],
    );

    let retagged = stdout(arc_signing(&repo, &key, &repo.root).args([
        "history",
        "rewrite",
        "sign",
        "--key",
        &key.fingerprint,
        "--retag",
    ]));
    assert!(
        retagged
            .lines()
            .any(|line| line.starts_with("re-pointed refs/tags/v0.1.0:")),
        "{retagged}"
    );
    let new_tag = git_out(&repo.root, &["rev-parse", "v0.1.0"]);
    assert_ne!(new_tag, old_tag, "a re-pointed tag is a new object");
    assert!(
        retagged.contains(&new_tag[..8]) && retagged.contains(&old_tag[..8]),
        "the report names both tag objects: {retagged}"
    );
    // What the tag says is the tag's own: only the commit it names changed.
    assert_eq!(
        git_out(
            &repo.root,
            &["for-each-ref", "--format=%(contents)", "refs/tags/v0.1.0"]
        )
        .lines()
        .take_while(|line| !line.starts_with("-----BEGIN PGP SIGNATURE-----"))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string(),
        "the first release\n\nwith a body",
    );
    assert_eq!(
        git_out(
            &repo.root,
            &[
                "for-each-ref",
                "--format=%(taggerdate:raw) %(taggeremail)",
                "refs/tags/v0.1.0"
            ]
        ),
        tagger,
        "the tagger and the date are the original's"
    );
    assert_eq!(
        git_signing(
            &repo.root,
            &key,
            &["tag", "--format=%(objectname)", "--verify", "v0.1.0"]
        ),
        new_tag,
        "a tag that was signed is signed again"
    );
    // The point of re-pointing: the release boundary is on this history, so
    // `git describe` measures the branch from the tag again.
    assert_eq!(
        git_out(&repo.root, &["describe", "--tags", "HEAD"])
            .split('-')
            .next(),
        Some("v0.1.0")
    );
    let fsck = Command::new("git")
        .args(["fsck", "--no-progress"])
        .current_dir(&repo.root)
        .output()
        .unwrap();
    assert!(
        fsck.status.success(),
        "git fsck rejected the tag object: {}",
        String::from_utf8_lossy(&fsck.stderr)
    );
}

/// A tag signature covers the tag object, so a tag whose signature was lost
/// is signed anew when it is recreated, by the key the commits are signed
/// with, under the tagger and date it already had.
#[test]
fn a_recreated_tag_is_signed_even_when_the_original_was_not() {
    let repo = Repo::new();
    let Some(key) = signing_key(&repo) else {
        return;
    };
    repo.commit(&repo.root, "one.txt", "one\n", "feat: one");
    let tagged = repo.head(&repo.root);
    let dated = Command::new("git")
        .args(["tag", "-a", "-m", "the first release", "v0.1.0"])
        .current_dir(&repo.root)
        .env("GIT_COMMITTER_DATE", "2001-02-03T04:05:06 +0000")
        .output()
        .unwrap();
    assert!(dated.status.success());
    let tagger = || {
        git_out(
            &repo.root,
            &[
                "for-each-ref",
                "--format=%(taggerdate:raw) %(taggername) %(taggeremail)",
                "refs/tags/v0.1.0",
            ],
        )
    };
    let original = tagger();
    assert!(original.starts_with("981173106 "), "{original}");
    let old_tag = git_out(&repo.root, &["rev-parse", "v0.1.0"]);
    repo.commit(&repo.root, "two.txt", "two\n", "feat: two");

    let previewed = stdout(arc_signing(&repo, &key, &repo.root).args([
        "history",
        "rewrite",
        "sign",
        "--key",
        &key.fingerprint,
        "--from",
        &tagged,
        "--dry-run",
        "--retag",
    ]));
    assert!(
        previewed
            .lines()
            .any(|line| line.starts_with("would re-point refs/tags/v0.1.0:")
                && line.ends_with(", signed")),
        "{previewed}"
    );

    let retagged = stdout(arc_signing(&repo, &key, &repo.root).args([
        "history",
        "rewrite",
        "sign",
        "--key",
        &key.fingerprint,
        "--from",
        &tagged,
        "--retag",
    ]));
    assert!(
        retagged
            .lines()
            .any(|line| line.starts_with("re-pointed refs/tags/v0.1.0:")
                && line.ends_with(", signed")),
        "{retagged}"
    );
    let new_tag = git_out(&repo.root, &["rev-parse", "v0.1.0"]);
    assert_ne!(new_tag, old_tag);
    assert_eq!(
        git_signing(
            &repo.root,
            &key,
            &["tag", "--format=%(objectname)", "--verify", "v0.1.0"]
        ),
        new_tag,
        "the recreated tag carries a signature that verifies"
    );
    assert_eq!(tagger(), original, "the tagger and the date are kept");
    assert_eq!(
        git_out(
            &repo.root,
            &[
                "for-each-ref",
                "--format=%(contents:subject)",
                "refs/tags/v0.1.0"
            ]
        ),
        "the first release"
    );
}

/// `--no-sign` recreates a tag without a signature, and says so when the
/// original had one.
#[test]
fn no_sign_recreates_a_signed_tag_unsigned() {
    let repo = Repo::new();
    let Some(key) = signing_key(&repo) else {
        return;
    };
    let old_tag = repo_with_a_signed_tag(&repo, &key);
    let tagged = git_out(&repo.root, &["rev-parse", "v0.1.0^{commit}"]);

    let retagged = stdout(repo.arc(&repo.root).args([
        "history",
        "rewrite",
        "trailers",
        "--no-sign",
        "--append",
        "Assisted-by: a:b#c (lead)",
        "--from",
        &tagged,
        "--retag",
    ]));
    let reported = retagged
        .lines()
        .find(|line| line.starts_with("re-pointed refs/tags/v0.1.0:"))
        .unwrap_or_else(|| panic!("{retagged}"));
    assert!(
        reported.ends_with(", unsigned because the rewrite signs nothing"),
        "{reported}"
    );
    let new_tag = git_out(&repo.root, &["rev-parse", "v0.1.0"]);
    assert_ne!(new_tag, old_tag);
    let raw = git_out(&repo.root, &["cat-file", "tag", "v0.1.0"]);
    assert!(!raw.contains("BEGIN PGP SIGNATURE"), "{raw}");
}

/// Every repository-scoped event file, oldest first. A repository that has
/// recorded none has no directory, which is an answer rather than an error.
pub(crate) fn repository_events(repo: &Repo) -> Vec<PathBuf> {
    let dir = repo.root.join(".git/arc/repository/events");
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .collect();
    paths.sort();
    paths
}

/// Keep the exact recorded rewrite in a legacy batch, including its local
/// repository ID. Only the storage provenance differs.
pub(crate) fn hold_rewrite_without_receipt(repo: &Repo, change: &str) {
    let mut maps = repository_events(repo).into_iter().filter_map(|path| {
        let event: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        (event["event_type"] == "history-rewritten").then_some((path, event))
    });
    let (path, event) = maps.next().unwrap();
    assert!(maps.next().is_none());
    let imports = repo.root.join(".git/arc/imports");
    fs::create_dir_all(&imports).unwrap();
    let batch = serde_json::json!({
        "schema": "arc-import-batch/1", "change_id": change,
        "events": [], "repository_events": [event],
    });
    fs::write(imports.join("legacy.json"), batch.to_string()).unwrap();
    fs::remove_file(path).unwrap();
}

/// Two recorded rewrites that disagree about one revision leave the map
/// unreadable, and an unreadable map is not an empty one.
///
/// Answering as though no rewrite had been recorded is the worst available
/// answer: every projection reverts to pre-rewrite revisions and presents
/// commits this repository does not hold as the current state, with nothing
/// on screen to say the map was even consulted. So a projection refuses, and
/// says where the contradiction is reported.
#[test]
fn a_contradictory_rewrite_record_refuses_a_projection_rather_than_reverting_it() {
    let repo = Repo::new();
    let (change, worktree, recorded) = change_with_patchset(&repo, "contested");
    repo.commit(&worktree, "b.txt", "b\n", "test: a successor");
    let successor = repo.head(&worktree);

    let map = repo.root.join("commit-map");
    fs::write(&map, format!("{recorded} {successor}\n")).unwrap();
    repo.arc(&repo.root)
        .args([
            "history",
            "rewrite",
            "--map",
            map.to_str().unwrap(),
            "--reason",
            "moved the snapshot",
        ])
        .assert()
        .success();
    let resolved = stdout(repo.arc(&repo.root).args(["status", &change]));
    assert!(resolved.contains(&successor[..8]), "{resolved}");

    // A second event naming a different successor for the same revision. The
    // write paths refuse this pair, so it arrives the only way it can: as an
    // event file that did not come through them.
    let recorded_event = repository_events(&repo).pop().unwrap();
    let body = fs::read_to_string(&recorded_event).unwrap();
    let other = repo.head(&repo.root);
    assert_ne!(other, successor);
    let events = recorded_event.parent().unwrap();
    fs::write(
        events.join("01ZZZZZZZZZZZZZZZZZZZZZZZZ.json"),
        body.replace(&successor, &other).replace(
            recorded_event.file_stem().unwrap().to_str().unwrap(),
            "01ZZZZZZZZZZZZZZZZZZZZZZZZ",
        ),
    )
    .unwrap();

    let refused = repo
        .arc(&repo.root)
        .args(["status", &change])
        .output()
        .unwrap();
    assert!(
        !refused.status.success(),
        "a projection built on an unreadable map must refuse"
    );
    let complaint = String::from_utf8_lossy(&refused.stderr);
    assert!(
        complaint.contains("arc doctor"),
        "the refusal points at where the contradiction is reported: {complaint}"
    );
    assert!(
        !String::from_utf8_lossy(&refused.stdout).contains(&recorded[..8]),
        "a refused projection reports no revision at all, least of all the pre-rewrite one"
    );

    let doctor = stdout_any_status(repo.arc(&repo.root).args(["doctor"]));
    assert!(doctor.contains("invalid-rewrite-mapping"), "{doctor}");
}

/// An abbreviation two recorded revisions answer names neither.
///
/// Resolution answers what a recorded revision is called here, so it has to
/// distinguish three things: a revision no rewrite touched, one a rewrite
/// moved, and a query the map cannot resolve. Picking whichever recorded
/// revision came first would answer the third as the second and send a reader
/// to somebody else's commit.
#[test]
fn an_ambiguous_abbreviation_is_refused_rather_than_resolved() {
    let repo = Repo::new();
    let base = repo.head(&repo.root);
    repo.commit(&repo.root, "a.txt", "a\n", "test: one");
    let first = repo.head(&repo.root);
    repo.commit(&repo.root, "b.txt", "b\n", "test: two");
    let second = repo.head(&repo.root);

    // Two recorded revisions sharing a prefix, which is what makes an
    // abbreviation of that prefix ambiguous.
    let shared = format!("{}0", &base[..7]);
    let map = repo.root.join("commit-map");
    fs::write(
        &map,
        format!("{shared}1 {first}\n{shared}2 {second}\n{base} {first}\n"),
    )
    .unwrap();
    repo.arc(&repo.root)
        .args([
            "history",
            "rewrite",
            "--map",
            map.to_str().unwrap(),
            "--reason",
            "two commits sharing a prefix",
        ])
        .assert()
        .success();

    // The full revision resolves; the shared prefix does not.
    let resolved = stdout(repo.arc(&repo.root).args(["history", "resolve", &base]));
    assert!(resolved.contains(&first[..8]), "{resolved}");
    let refused = repo
        .arc(&repo.root)
        .args(["history", "resolve", &shared])
        .output()
        .unwrap();
    assert!(
        !refused.status.success(),
        "an ambiguous abbreviation is not a resolution"
    );
    let complaint = String::from_utf8_lossy(&refused.stderr);
    assert!(
        complaint.contains(&format!("{shared}1")) && complaint.contains(&format!("{shared}2")),
        "the refusal names the candidates: {complaint}"
    );

    // Below the length at which a prefix names a commit it is not an
    // abbreviation of one, so it resolves to nothing rather than to a refusal.
    repo.arc(&repo.root)
        .args(["history", "resolve", &base[..4]])
        .assert()
        .code(2);
}

/// Where a rewrite writes down what it is about to do.
pub(crate) fn intent_path(repo: &Repo) -> PathBuf {
    repo.root.join(".git/arc/repository/rewrite-intent.json")
}

/// A history whose oldest commit is pinned by a retention ref and named by a
/// tag, so a rewrite of it has refs of three kinds to move at once.
fn repo_with_pinned_refs(repo: &Repo) -> String {
    let pinned = repo.head(&repo.root);
    repo.commit(&repo.root, "one.txt", "one\n", "feat: one");
    repo.commit(&repo.root, "two.txt", "two\n", "feat: two");
    git(
        &repo.root,
        &["update-ref", "refs/arc/keep/probe/ps-01", &pinned],
    );
    git(&repo.root, &["tag", "pinned", &pinned]);
    pinned
}

/// A rewrite interrupted before it moved anything leaves every ref where it
/// was and its map on disk, and the next run finishes it rather than starting
/// over.
///
/// Starting over is the defect: the commits would be signed again, gpg signs
/// differently every time, and the map would then claim a second successor
/// for every commit in range.
#[test]
fn a_rewrite_interrupted_before_its_refs_move_is_finished_by_the_next_run() {
    let repo = Repo::new();
    let Some(key) = signing_key(&repo) else {
        return;
    };
    let pinned = repo_with_pinned_refs(&repo);
    let before = git_out(&repo.root, &["log", "--format=%H", "master"]);

    let interrupted = arc_signing(&repo, &key, &repo.root)
        .args(["history", "rewrite", "sign", "--key", &key.fingerprint])
        .env("ARC_REWRITE_INTERRUPT", "intent")
        .output()
        .unwrap();
    assert!(!interrupted.status.success());
    assert_eq!(
        before,
        git_out(&repo.root, &["log", "--format=%H", "master"]),
        "an interruption before the transaction moves no ref"
    );
    assert_eq!(
        git_out(&repo.root, &["rev-parse", "refs/arc/keep/probe/ps-01"]),
        pinned,
        "nor any of the refs that move with it"
    );
    assert!(
        intent_path(&repo).exists(),
        "the map is on disk to be finished"
    );
    // Nothing is recorded yet, so the rewritten commit still resolves to
    // itself.
    repo.arc(&repo.root)
        .args(["history", "resolve", &pinned])
        .assert()
        .code(2);

    let finished = stdout(arc_signing(&repo, &key, &repo.root).args([
        "history",
        "rewrite",
        "sign",
        "--key",
        &key.fingerprint,
    ]));
    assert!(
        finished.contains("finishing the rewrite of master"),
        "{finished}"
    );
    assert_resumed(&repo, &pinned, &key);
}

/// A rewrite interrupted after its refs moved and before its map was
/// recorded leaves the refs where the rewrite put them, and the next run
/// records the map for those same commits.
#[test]
fn a_rewrite_interrupted_before_its_map_is_recorded_records_it_once() {
    let repo = Repo::new();
    let Some(key) = signing_key(&repo) else {
        return;
    };
    let pinned = repo_with_pinned_refs(&repo);
    let before = git_out(&repo.root, &["log", "--format=%H", "master"]);

    let interrupted = arc_signing(&repo, &key, &repo.root)
        .args(["history", "rewrite", "sign", "--key", &key.fingerprint])
        .env("ARC_REWRITE_INTERRUPT", "refs")
        .output()
        .unwrap();
    assert!(!interrupted.status.success());
    let after = git_out(&repo.root, &["log", "--format=%H", "master"]);
    assert_ne!(
        before, after,
        "the transaction committed before the interruption"
    );
    // Every ref moved together or none did, so the refs arc keeps are on the
    // same history as the branch.
    assert_ne!(
        git_out(&repo.root, &["rev-parse", "refs/arc/keep/probe/ps-01"]),
        pinned
    );
    assert!(intent_path(&repo).exists());
    // The refs moved and the map did not, which is the window in which the
    // ledger and Git disagree.
    repo.arc(&repo.root)
        .args(["history", "resolve", &pinned])
        .assert()
        .code(2);

    let finished = stdout(arc_signing(&repo, &key, &repo.root).args([
        "history",
        "rewrite",
        "sign",
        "--key",
        &key.fingerprint,
    ]));
    assert!(
        finished.contains("finishing the rewrite of master"),
        "{finished}"
    );
    assert_eq!(
        after,
        git_out(&repo.root, &["log", "--format=%H", "master"]),
        "finishing the recording recreates no commit"
    );
    assert_resumed(&repo, &pinned, &key);
}

/// What a finished rewrite must look like however far the interrupted run
/// got: one recorded map, one successor per rewritten commit, every ref on
/// the rewritten history, and the whole history signed.
fn assert_resumed(repo: &Repo, pinned: &str, key: &Key) {
    assert!(
        !intent_path(repo).exists(),
        "a finished rewrite keeps no intent"
    );
    let events = repository_events(repo);
    assert_eq!(
        events.len(),
        1,
        "a rewrite finished in two runs is one recorded rewrite, not two"
    );
    let event: serde_json::Value = serde_json::from_slice(&fs::read(&events[0]).unwrap()).unwrap();
    let mapping = event["mapping"].to_string();
    assert_eq!(
        mapping.matches(pinned).count(),
        1,
        "the recorded map names one successor for the rewritten commit: {mapping}"
    );

    let resolved = stdout(repo.arc(&repo.root).args(["history", "resolve", pinned]));
    let successor = resolved.split_whitespace().next_back().unwrap().to_string();
    assert_ne!(successor, pinned);
    // Every ref that named the rewritten commit names its successor, and the
    // successor is what the whole history is built on.
    for name in ["refs/arc/keep/probe/ps-01", "refs/tags/pinned"] {
        assert_eq!(
            git_out(&repo.root, &["rev-parse", name]),
            successor,
            "{name} was left on the replaced line"
        );
    }
    assert!(git_out(&repo.root, &["log", "--format=%H", "master"]).contains(&successor));
    let signatures = git_signing(&repo.root, key, &["log", "--format=%G? %GK", "master"]);
    for line in signatures.lines() {
        let (verification, signer) = line.split_once(' ').unwrap_or((line, ""));
        assert_eq!(
            verification, "G",
            "a finished rewrite leaves the whole history signed: {signatures}"
        );
        assert!(key.fingerprint.ends_with(signer), "{signatures}");
    }
    repo.arc(&repo.root).args(["doctor"]).assert().success();
}

/// A ref an unfinished rewrite is holding, moved by something else in the
/// meantime, stops the rewrite rather than being overwritten.
///
/// The intent says where each ref was and where it is going. A third value
/// means somebody decided where that ref points, and choosing between their
/// decision and the rewrite's is not arc's to make — so it says which ref and
/// leaves everything where it is.
#[test]
fn a_ref_moved_out_from_under_an_unfinished_rewrite_is_refused() {
    let repo = Repo::new();
    let Some(key) = signing_key(&repo) else {
        return;
    };
    let pinned = repo_with_pinned_refs(&repo);
    let before = git_out(&repo.root, &["log", "--format=%H", "master"]);

    arc_signing(&repo, &key, &repo.root)
        .args(["history", "rewrite", "sign", "--key", &key.fingerprint])
        .env("ARC_REWRITE_INTERRUPT", "intent")
        .output()
        .unwrap();
    let elsewhere = repo.head(&repo.root);
    git(
        &repo.root,
        &["update-ref", "refs/arc/keep/probe/ps-01", &elsewhere],
    );

    let refused = arc_signing(&repo, &key, &repo.root)
        .args(["history", "rewrite", "sign", "--key", &key.fingerprint])
        .output()
        .unwrap();
    assert!(!refused.status.success());
    let complaint = String::from_utf8_lossy(&refused.stderr);
    assert!(
        complaint.contains("refs/arc/keep/probe/ps-01") && complaint.contains(&elsewhere[..8]),
        "the refusal names the ref and what it holds: {complaint}"
    );
    assert_eq!(
        before,
        git_out(&repo.root, &["log", "--format=%H", "master"]),
        "a refused transaction moves nothing"
    );
    assert_eq!(
        git_out(&repo.root, &["rev-parse", "refs/tags/pinned"]),
        pinned
    );
    assert!(
        intent_path(&repo).exists(),
        "the rewrite is still there to be finished once the ref is settled"
    );
    assert!(
        repository_events(&repo).is_empty(),
        "and nothing is recorded"
    );
}

/// Editing trailers recreates a commit only when the edit reached it or its
/// ancestry moved, which is what separates this mode from re-signing: a
/// commit the edit does not touch keeps the id it had, and the ledger's
/// revisions on top of the edit follow the map forward.
#[test]
fn editing_trailers_recreates_the_edited_commit_and_everything_on_it() {
    let repo = repo_with_gates();
    let lead = "Assisted-by: a:b#c (lead)";

    // The oldest commit in range already carries the appended line and no
    // dropped key, so the edit has nothing to do to it.
    repo.commit(
        &repo.root,
        "one.txt",
        "one\n",
        &format!("feat: one\n\n{lead}\n"),
    );
    let untouched = repo.head(&repo.root);
    repo.commit(
        &repo.root,
        "two.txt",
        "two\n",
        "feat: two\n\nFoo-Session: x\nReviewed-by: Someone <someone@example.invalid>\n",
    );
    let edited = repo.head(&repo.root);

    // An integrated change, so the ledger holds revisions that sit on top of
    // the edited commit and have to follow the map forward.
    let alpha = opened_change_id(&stdout(repo.arc(&repo.root).args(["begin", "alpha"])));
    let alpha_tree = repo.home.join(".worktrees/repo-alpha");
    repo.commit(&alpha_tree, "alpha.txt", "alpha\n", "feat: alpha");
    stdout(repo.arc(&alpha_tree).args(["snapshot", "alpha"]));
    repo.arc(&alpha_tree)
        .args(["verify", "alpha", "--all"])
        .assert()
        .success();
    repo.arc(&alpha_tree)
        .args(["review", "alpha", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&repo.root)
        .args(["integrate", "alpha"])
        .assert()
        .success();

    let changes = vec![alpha.clone()];
    let before = dump(&repo, &changes);

    let out = stdout(repo.arc(&repo.root).args([
        "history",
        "rewrite",
        "trailers",
        "--include-shared",
        "--no-sign",
        "--drop",
        "foo-session",
        "--append",
        lead,
        "--from",
        &untouched,
    ]));
    assert!(out.contains("rewritten on master"), "{out}");

    assert_eq!(
        git_out(&repo.root, &["rev-parse", &untouched]),
        untouched,
        "a commit the edit did not reach keeps its id: {out}"
    );
    assert!(
        git_out(&repo.root, &["log", "--format=%H", "master"]).contains(&untouched),
        "and stays on the branch: {out}"
    );
    assert!(
        !git_out(&repo.root, &["log", "--format=%H", "master"]).contains(&edited),
        "the edited commit is replaced: {out}"
    );

    // The edit is exactly what was asked for: the named key is gone, the
    // appended line is there once, and the unrelated trailer is untouched.
    let messages = git_out(&repo.root, &["log", "--format=%B", "master"]);
    assert!(!messages.contains("Foo-Session"), "{messages}");
    let two = git_out(
        &repo.root,
        &["log", "-1", "--format=%B", "master", "--", "two.txt"],
    );
    assert_eq!(
        two.trim_end(),
        format!("feat: two\n\nReviewed-by: Someone <someone@example.invalid>\n{lead}").trim_end(),
        "the edited message keeps everything the edit did not name"
    );
    let one = git_out(
        &repo.root,
        &["log", "-1", "--format=%B", &untouched, "--", "one.txt"],
    );
    assert_eq!(one.trim_end(), format!("feat: one\n\n{lead}").trim_end());

    // Every revision the ledger recorded still resolves, through the map.
    let after = dump(&repo, &changes);
    let recorded: Vec<String> = before
        .iter()
        .flat_map(|(_, text)| revisions_in(text))
        .collect();
    let map = recorded_map(&repo, &recorded);
    assert!(!map.is_empty(), "the rewrite recorded no mapping");
    assert_same(
        &before,
        &after,
        &map,
        "a recorded revision reads differently than the map accounts for",
    );
    repo.arc(&repo.root).args(["doctor"]).assert().success();
}

/// A trailer dry run answers with the map and the tags the real run would
/// act on, and writes neither a tag object nor an intent.
#[test]
fn a_trailer_dry_run_previews_the_tags_and_writes_nothing() {
    let repo = Repo::new();
    repo.commit(&repo.root, "one.txt", "one\n", "feat: one");
    let tagged = repo.head(&repo.root);
    git(
        &repo.root,
        &["tag", "-a", "-m", "the first release", "v0.1.0"],
    );
    let tag_object = git_out(&repo.root, &["rev-parse", "v0.1.0"]);
    repo.commit(&repo.root, "two.txt", "two\n", "feat: two");
    let head = repo.head(&repo.root);

    let tag_objects = |repo: &Repo| {
        git_out(
            &repo.root,
            &[
                "cat-file",
                "--batch-all-objects",
                "--batch-check=%(objecttype)",
            ],
        )
        .lines()
        .filter(|kind| *kind == "tag")
        .count()
    };

    let previewed = stdout(repo.arc(&repo.root).args([
        "history",
        "rewrite",
        "trailers",
        "--no-sign",
        "--append",
        "Assisted-by: a:b#c (lead)",
        "--from",
        &tagged,
        "--dry-run",
        "--retag",
    ]));
    assert!(
        previewed
            .lines()
            .any(|line| line.starts_with("would re-point refs/tags/v0.1.0:")),
        "{previewed}"
    );
    assert!(
        previewed.contains("nothing was moved or recorded"),
        "{previewed}"
    );
    assert_eq!(repo.head(&repo.root), head, "a dry run moves nothing");
    assert_eq!(git_out(&repo.root, &["rev-parse", "v0.1.0"]), tag_object);
    assert_eq!(
        tag_objects(&repo),
        1,
        "a dry run writes no tag object: {previewed}"
    );
    assert!(!intent_path(&repo).exists());

    // Without --retag the preview says what the real run would leave alone,
    // in the words the real run uses.
    let left = stdout(repo.arc(&repo.root).args([
        "history",
        "rewrite",
        "trailers",
        "--no-sign",
        "--append",
        "Assisted-by: a:b#c (lead)",
        "--from",
        &tagged,
        "--dry-run",
    ]));
    let reported = left
        .lines()
        .find(|line| line.starts_with("would leave alone: ") && line.contains("refs/tags/v0.1.0"))
        .unwrap_or_else(|| panic!("{left}"));
    assert!(reported.contains("git describe"), "{reported}");
}

/// Appending a line every commit in range already carries changes no message,
/// so nothing is recreated and nothing is recorded.
#[test]
fn appending_a_trailer_every_commit_carries_recreates_nothing() {
    let repo = Repo::new();
    let lead = "Assisted-by: a:b#c (lead)";
    repo.commit(
        &repo.root,
        "one.txt",
        "one\n",
        &format!("feat: one\n\n{lead}\n"),
    );
    let from = repo.head(&repo.root);
    repo.commit(
        &repo.root,
        "two.txt",
        "two\n",
        &format!("feat: two\n\nReviewed-by: Someone <someone@example.invalid>\n{lead}\n"),
    );
    let head = repo.head(&repo.root);

    let out = stdout(repo.arc(&repo.root).args([
        "history",
        "rewrite",
        "trailers",
        "--no-sign",
        "--append",
        lead,
        "--from",
        &from,
    ]));
    assert!(out.contains("changed none of them"), "{out}");
    assert_eq!(repo.head(&repo.root), head, "nothing moved");
    assert!(
        repository_events(&repo).is_empty(),
        "and nothing was recorded"
    );
}

/// The mode says what it cannot guess: which commit to start at, and what to
/// do to the trailers once there.
#[test]
fn a_trailer_rewrite_without_a_range_or_an_edit_is_refused() {
    let repo = Repo::new();
    repo.commit(&repo.root, "one.txt", "one\n", "feat: one");
    repo.arc(&repo.root)
        .args([
            "history",
            "rewrite",
            "trailers",
            "--no-sign",
            "--drop",
            "foo",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("--from"));
    repo.arc(&repo.root)
        .args([
            "history",
            "rewrite",
            "trailers",
            "--no-sign",
            "--from",
            "HEAD",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("--append"));
}

/// An open change with a gate green and an approval on its only patchset, the
/// worktree it lives in, and the commit it approved.
pub(crate) fn approved_change(repo: &Repo, slug: &str) -> (PathBuf, String) {
    let (_, worktree, head) = change_with_patchset(repo, slug);
    repo.arc(&worktree)
        .args(["verify", slug, "--all"])
        .assert()
        .success();
    repo.arc(&worktree)
        .args(["review", slug, "--verdict", "approved"])
        .assert()
        .success();
    assert!(approval_valid(repo, slug), "the fixture approval is valid");
    repo.arc(&worktree).args(["check", slug]).assert().success();
    (worktree, head)
}

fn approval_valid(repo: &Repo, slug: &str) -> bool {
    let status = json_stdout(repo.arc(&repo.root).args(["status", slug, "--json"]));
    status["verdict"]["valid_for_current_head"] == true
}

/// Point the change's branch at a commit of different content, the way an
/// amend or a squash does, and return that commit.
fn replace_head_with_other_content(repo: &Repo, worktree: &Path) -> String {
    git(worktree, &["reset", "--hard", "HEAD~1"]);
    repo.commit(worktree, "other.txt", "other\n", "test: other content");
    repo.head(worktree)
}

/// A map that names a successor with a different tree moves the patchset,
/// and must not move the approval with it.
#[test]
fn a_map_naming_a_different_tree_leaves_the_approval_stale() {
    let repo = repo_with_gates();
    let (worktree, approved) = approved_change(&repo, "alpha");
    let successor = replace_head_with_other_content(&repo, &worktree);
    assert!(!approval_valid(&repo, "alpha"), "a new head is stale");

    repo.arc(&repo.root)
        .args(["history", "rewrite", "--map", "-", "--reason", "amended"])
        .write_stdin(format!("{approved} {successor}\n"))
        .assert()
        .success();

    assert!(
        !approval_valid(&repo, "alpha"),
        "the map moved the patchset onto content nobody approved"
    );
    let status = json_stdout(repo.arc(&repo.root).args(["status", "alpha", "--json"]));
    assert_eq!(status["has_valid_approval"], false, "{status}");
    assert!(
        status["blockers"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("no-valid-approval")),
        "{status}"
    );
    repo.arc(&worktree)
        .args(["check", "alpha"])
        .assert()
        .failure();
}

/// Signing changes the signature and nothing the reviewer read, so an
/// approval survives it.
#[test]
fn re_signing_an_approved_change_keeps_the_approval() {
    let repo = repo_with_gates();
    let Some(key) = signing_key(&repo) else {
        return;
    };
    let (worktree, approved) = approved_change(&repo, "alpha");

    arc_signing(&repo, &key, &worktree)
        .args(["history", "rewrite", "sign", "--key", &key.fingerprint])
        .assert()
        .success();

    assert_ne!(repo.head(&worktree), approved, "the commit was recreated");
    assert!(
        approval_valid(&repo, "alpha"),
        "a signature-only rewrite must keep the approval"
    );
    repo.arc(&worktree)
        .args(["check", "alpha"])
        .assert()
        .success();
    repo.arc(&worktree)
        .args(["snapshot", "alpha"])
        .assert()
        .success()
        .stdout(predicates::str::contains("patchset: ps-01 (unchanged)"));
}

/// A trailer edit keeps the tree and changes the message, and the message is
/// part of what was approved unless the edit only appended role entries.
#[test]
fn editing_a_trailer_of_an_approved_change_leaves_the_approval_stale() {
    let repo = repo_with_gates();
    let (worktree, approved) = approved_change(&repo, "alpha");

    repo.arc(&worktree)
        .args([
            "history",
            "rewrite",
            "trailers",
            "--no-sign",
            "--append",
            "Signed-off-by: Someone <someone@example.invalid>",
            "--from",
            &approved,
        ])
        .assert()
        .success();

    assert_ne!(repo.head(&worktree), approved, "the message was edited");
    assert!(
        !approval_valid(&repo, "alpha"),
        "a reworded commit is not the commit that was approved"
    );
    repo.arc(&worktree)
        .args(["check", "alpha"])
        .assert()
        .failure();
}

fn assert_trailer_reapproval(repo: &Repo, key: Option<&Key>, composed: bool) {
    let (change_id, worktree, approved) = change_with_patchset(repo, "alpha");
    repo.declare_gates_locally(
        "[policy]\nforbid_self_approval = true\n[danger]\npaths = [\"alpha.txt\"]\n",
    );
    repo.arc(&worktree)
        .args(["verify", "alpha", "--all"])
        .assert()
        .success();
    repo.arc(&worktree)
        .env("ARC_ACTOR", "reviewer")
        .args(["review", "alpha", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&worktree)
        .args(["check", "alpha"])
        .assert()
        .success();
    let mut rewrite = repo.arc(&worktree);
    rewrite.args([
        "history",
        "rewrite",
        "trailers",
        "--from",
        &approved,
        "--append",
        "Signed-off-by: Reviewer <reviewer@example.invalid>",
    ]);
    match key {
        Some(key) => {
            rewrite.env("GNUPGHOME", &key.home);
            rewrite.args(["--key", &key.fingerprint]);
        }
        None => {
            rewrite.arg("--no-sign");
        }
    }
    rewrite.assert().success();
    let rewritten = repo.head(&worktree);
    assert_ne!(rewritten, approved);
    assert_eq!(
        git_out(&worktree, &["rev-parse", &format!("{approved}^{{tree}}")]),
        git_out(&worktree, &["rev-parse", "HEAD^{tree}"])
    );
    if let Some(key) = key {
        git_signing(&worktree, key, &["verify-commit", &rewritten]);
    }
    let old_keep_ref = format!("refs/arc/keep/{change_id}/ps-01");
    let old_keep_head = git_out(&worktree, &["rev-parse", &old_keep_ref]);
    let rewrites: Vec<_> = repository_events(repo)
        .into_iter()
        .map(|path| {
            let bytes = fs::read(&path).unwrap();
            (path, bytes)
        })
        .collect();
    assert!(!rewrites.is_empty());
    assert_eq!(
        recorded_map(repo, std::slice::from_ref(&approved))[&approved],
        rewritten
    );
    assert!(!approval_valid(repo, "alpha"));
    repo.arc(&worktree)
        .args(["check", "alpha"])
        .assert()
        .code(3);

    let status = json_stdout(repo.arc(&worktree).args(["status", "alpha", "--json"]));
    assert_eq!(status["next_action"], "snapshot", "{status}");
    assert!(status.get("review_options").is_none(), "{status}");
    let before = event_count(repo, &change_id);
    repo.arc(&worktree)
        .env("ARC_ACTOR", "reviewer")
        .args(["review", "alpha", "--verdict", "approved"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("arc snapshot"))
        .stderr(predicates::str::contains("arc review --snapshot"));
    assert_eq!(event_count(repo, &change_id), before);
    repo.arc(&worktree)
        .args(["review", "alpha"])
        .assert()
        .success();

    // Another verdict on the old patchset still names the pre-edit commit.
    repo.arc(&worktree)
        .env("ARC_ACTOR", "reviewer")
        .args([
            "review",
            "alpha",
            "--patchset",
            "ps-01",
            "--verdict",
            "approved",
        ])
        .assert()
        .success();
    assert!(!approval_valid(repo, "alpha"));

    if !composed {
        let advice = stdout_any_status(repo.arc(&worktree).args(["check", "alpha"]));
        let command = advice
            .lines()
            .find_map(|line| line.strip_prefix("Next step: "))
            .unwrap()
            .strip_suffix(" (snapshot)")
            .unwrap();
        repo.arc_shell(&worktree, command)
            .assert()
            .success()
            .stdout(predicates::str::contains("patchset: ps-02"));
        assert!(
            !approval_valid(repo, "alpha"),
            "a snapshot grants no approval"
        );
        repo.arc(&worktree)
            .args(["check", "alpha"])
            .assert()
            .code(3);
    }
    let mut review = repo.arc(&worktree);
    review
        .env("ARC_ACTOR", "reviewer")
        .args(["review", "alpha", "--verdict", "approved"]);
    if composed {
        review.arg("--snapshot").args(["--contributors", "tester"]);
        review.assert().success();
    } else {
        let advice = stdout_any_status(repo.arc(&worktree).args(["check", "alpha"]));
        let command = advice
            .lines()
            .find_map(|line| line.strip_prefix("Next step: "))
            .unwrap()
            .split_once("to run: ")
            .unwrap()
            .1
            .strip_suffix(" (request_review)")
            .unwrap()
            .replace("<verdict>", "approved");
        repo.arc_shell(&worktree, &command)
            .env("ARC_ACTOR", "reviewer")
            .assert()
            .success();
    }
    let state = json_stdout(repo.arc(&worktree).args(["show", "alpha", "--json"]));
    assert_eq!(state["patchsets"].as_array().unwrap().len(), 2, "{state}");
    assert_eq!(state["patchsets"][1]["id"], "ps-02");
    assert_eq!(state["patchsets"][1]["head"], rewritten);
    assert_eq!(state["verdicts"].as_array().unwrap().len(), 3);
    assert_eq!(state["verdicts"][2]["patchset_id"], "ps-02");
    let status = json_stdout(repo.arc(&worktree).args(["status", "alpha", "--json"]));
    let assessments = status["verdict_assessments"].as_array().unwrap();
    assert_eq!(assessments.len(), 3);
    assert_eq!(assessments[0]["covers_current_head"], false);
    assert_eq!(assessments[1]["covers_current_head"], false);
    assert_eq!(assessments[2]["covers_current_head"], true);
    assert!(approval_valid(repo, "alpha"));
    repo.arc(&worktree)
        .args(["check", "alpha"])
        .assert()
        .success();
    repo.arc(&worktree)
        .args(["snapshot", "alpha"])
        .assert()
        .success()
        .stdout(predicates::str::contains("patchset: ps-02 (unchanged)"));
    assert_eq!(
        git_out(
            &worktree,
            &["rev-parse", &format!("refs/arc/keep/{change_id}/ps-02")]
        ),
        rewritten
    );
    assert_eq!(
        git_out(&worktree, &["rev-parse", &old_keep_ref]),
        old_keep_head
    );
    assert_eq!(
        recorded_map(repo, std::slice::from_ref(&approved))[&approved],
        rewritten
    );
    assert_eq!(repository_events(repo).len(), rewrites.len());
    for (path, bytes) in rewrites {
        assert_eq!(
            fs::read(path).unwrap(),
            bytes,
            "rewrite records are immutable"
        );
    }
}

#[test]
fn unsigned_trailer_rewrite_can_be_reapproved_after_snapshot() {
    for composed in [false, true] {
        let repo = repo_with_gates();
        assert_trailer_reapproval(&repo, None, composed);
    }
}

#[test]
fn signed_trailer_rewrite_can_be_reapproved_after_snapshot() {
    for composed in [false, true] {
        let repo = repo_with_gates();
        let key = signing_key(&repo).expect("reapproval acceptance requires a sandbox signing key");
        assert_trailer_reapproval(&repo, Some(&key), composed);
    }
}

#[test]
fn trailer_rewrite_before_first_snapshot_can_be_approved() {
    let repo = repo_with_gates();
    stdout(repo.arc(&repo.root).args(["begin", "alpha"]));
    let worktree = repo.home.join(".worktrees/repo-alpha");
    repo.commit(&worktree, "alpha.txt", "alpha\n", "feat: alpha");
    repo.arc(&worktree)
        .args([
            "history",
            "rewrite",
            "trailers",
            "--from",
            "HEAD",
            "--no-sign",
            "--append",
            "Reviewed-by: Reviewer <reviewer@example.invalid>",
        ])
        .assert()
        .success();
    repo.arc(&worktree)
        .args(["snapshot", "alpha", "--verify"])
        .assert()
        .success();
    repo.arc(&worktree)
        .env("ARC_ACTOR", "reviewer")
        .args(["review", "alpha", "--verdict", "approved"])
        .assert()
        .success();
    repo.arc(&worktree)
        .args(["check", "alpha"])
        .assert()
        .success();
    let state = json_stdout(repo.arc(&worktree).args(["show", "alpha", "--json"]));
    assert_eq!(state["patchsets"].as_array().unwrap().len(), 1);
    assert_eq!(state["patchsets"][0]["head"], repo.head(&worktree));
}

#[test]
fn a_trailer_rewrite_does_not_inherit_a_debt_waiver() {
    for self_approval in [false, true] {
        let repo = repo_with_gates();
        let (_, worktree, _) = change_with_patchset(&repo, "alpha");
        repo.declare_gates_locally(
            "[policy]\nforbid_self_approval = true\n[danger]\npaths = [\"alpha.txt\"]\n",
        );
        repo.arc(&worktree)
            .args(["verify", "alpha", "--all"])
            .assert()
            .success();
        if self_approval {
            repo.arc(&worktree)
                .args(["review", "alpha", "--verdict", "approved"])
                .assert()
                .success();
        }
        repo.arc(&worktree)
            .args([
                "debt",
                "alpha",
                "--reason",
                "no independent reviewer available",
            ])
            .assert()
            .success();
        repo.arc(&worktree)
            .args(["check", "alpha"])
            .assert()
            .success();
        repo.arc(&worktree)
            .args([
                "history",
                "rewrite",
                "trailers",
                "--from",
                "HEAD",
                "--no-sign",
                "--append",
                "Signed-off-by: Planner <planner@example.invalid>",
            ])
            .assert()
            .success();
        let status = json_stdout(repo.arc(&worktree).args(["status", "alpha", "--json"]));
        assert_eq!(status["head_matches_latest_patchset"], true);
        assert!(status.get("approval_waived_by_debt").is_none(), "{status}");
        assert_eq!(status["next_action"], "snapshot", "{status}");
        repo.arc(&worktree)
            .args(["check", "alpha"])
            .assert()
            .code(3);
        repo.arc(&worktree)
            .args(["snapshot", "alpha"])
            .assert()
            .success();
        let status = json_stdout(repo.arc(&worktree).args(["status", "alpha", "--json"]));
        assert_eq!(status["debt"]["patchset_id"], "ps-01");
        assert!(status.get("approval_waived_by_debt").is_none(), "{status}");
        repo.arc(&worktree)
            .args(["check", "alpha"])
            .assert()
            .code(3);
        repo.arc(&worktree)
            .args([
                "debt",
                "alpha",
                "--reason",
                "no independent reviewer available",
            ])
            .assert()
            .success();
        repo.arc(&worktree)
            .args(["check", "alpha"])
            .assert()
            .success();
    }
}

/// A recorded map arriving in a bundle is judged against this repository's
/// objects, whatever the sender claimed about it.
#[test]
fn an_imported_map_naming_a_different_tree_leaves_the_approval_stale() {
    let repo = repo_with_gates();
    let (worktree, approved) = approved_change(&repo, "alpha");
    let successor = replace_head_with_other_content(&repo, &worktree);
    repo.arc(&repo.root)
        .args(["history", "rewrite", "--map", "-", "--reason", "amended"])
        .write_stdin(format!("{approved} {successor}\n"))
        .assert()
        .success();
    let bundle_path = repo.home.join("alpha.json");
    repo.arc(&repo.root)
        .args([
            "replica",
            "bundle",
            "export",
            "alpha",
            "--output",
            bundle_path.to_str().unwrap(),
        ])
        .assert()
        .success();

    // The sender vouches for a rewrite that changed content.
    let mut bundle: serde_json::Value =
        serde_json::from_slice(&fs::read(&bundle_path).unwrap()).unwrap();
    let events = bundle["repository_events"].as_array_mut().unwrap();
    assert_eq!(events.len(), 1, "{events:?}");
    events[0]["signature_only"] = serde_json::json!([approved]);
    fs::write(&bundle_path, serde_json::to_vec(&bundle).unwrap()).unwrap();

    // The receiving side has never seen the map.
    for path in repository_events(&repo) {
        fs::remove_file(path).unwrap();
    }
    assert!(!approval_valid(&repo, "alpha"));
    repo.arc(&repo.root)
        .args(["replica", "bundle", "import", bundle_path.to_str().unwrap()])
        .assert()
        .success();

    let events = stdout(
        repo.arc(&repo.root)
            .args(["events", "--type", "history-rewritten"]),
    );
    let event: serde_json::Value = serde_json::from_str(events.trim()).unwrap();
    assert!(
        event.get("signature_only").is_none(),
        "the sender's judgement was kept: {event}"
    );
    assert!(
        !approval_valid(&repo, "alpha"),
        "an imported map moved the approval onto unreviewed content"
    );
    repo.arc(&worktree)
        .args(["check", "alpha"])
        .assert()
        .failure();

    // Importing the same bundle again is the same fact, not a contradiction.
    repo.arc(&repo.root)
        .args(["replica", "bundle", "import", bundle_path.to_str().unwrap()])
        .assert()
        .success();
}

/// A rewrite recorded without a judgement, as every one written before the
/// judgement was recorded, verifies nothing.
#[test]
fn a_recorded_rewrite_without_a_judgement_does_not_carry_an_approval() {
    let repo = repo_with_gates();
    let Some(key) = signing_key(&repo) else {
        return;
    };
    let (worktree, _) = approved_change(&repo, "alpha");
    arc_signing(&repo, &key, &worktree)
        .args(["history", "rewrite", "sign", "--key", &key.fingerprint])
        .assert()
        .success();
    assert!(approval_valid(&repo, "alpha"));

    for path in repository_events(&repo) {
        let mut event: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert!(event["signature_only"].as_array().is_some(), "{event}");
        event.as_object_mut().unwrap().remove("signature_only");
        fs::write(&path, serde_json::to_vec_pretty(&event).unwrap()).unwrap();
    }
    assert!(!approval_valid(&repo, "alpha"));
}

fn change_on_signed_merge(repo: &Repo, key: &Key) -> (PathBuf, String, String) {
    git(&repo.root, &["config", "user.signingkey", &key.fingerprint]);
    let base = repo.head(&repo.root);
    git(&repo.root, &["checkout", "-b", "side"]);
    repo.commit(&repo.root, "side.txt", "side\n", "test: side");
    let side = repo.head(&repo.root);
    git(&repo.root, &["checkout", "master"]);
    repo.commit(&repo.root, "main.txt", "main\n", "test: main");
    let main = repo.head(&repo.root);
    let tree = git_out(&repo.root, &["rev-parse", "HEAD^{tree}"]);
    let merge = git_signing(
        &repo.root,
        key,
        &[
            "commit-tree",
            &tree,
            "-p",
            &main,
            "-p",
            &side,
            &format!("-S{}", key.fingerprint),
            "-m",
            "test: signed merge",
        ],
    );
    git(&repo.root, &["reset", "--hard", &merge]);
    git(&repo.root, &["branch", "-D", "side"]);
    let (_, worktree, _) = change_with_patchset(repo, "scoped");
    repo.commit(&worktree, "second.txt", "second\n", "test: second");
    (worktree, merge, base)
}

#[test]
fn signing_a_change_excludes_target_history_and_refuses_shared_ranges() {
    let repo = repo_with_gates();
    let key = signing_key(&repo).expect("scope acceptance requires a sandbox signing key");
    let (worktree, merge, _) = change_on_signed_merge(&repo, &key);
    let own: Vec<String> = git_out(&worktree, &["rev-list", &format!("{merge}..HEAD")])
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(own.len(), 2);
    let before = repo.head(&worktree);
    for dry in [false, true] {
        let mut command = arc_signing(&repo, &key, &worktree);
        command.args([
            "history",
            "rewrite",
            "sign",
            "--from",
            &merge,
            "--key",
            &key.fingerprint,
        ]);
        if dry {
            command.arg("--dry-run");
        }
        command.assert().failure().stderr(
            predicates::str::contains(&merge).and(predicates::str::contains("refs/heads/master")),
        );
        assert_eq!(repo.head(&worktree), before);
        assert!(repository_events(&repo).is_empty());
        assert!(!intent_path(&repo).exists());
    }
    git(&worktree, &["branch", "shared-work", &own[1]]);
    arc_signing(&repo, &key, &worktree)
        .args([
            "history",
            "rewrite",
            "sign",
            "--key",
            &key.fingerprint,
            "--dry-run",
        ])
        .assert()
        .failure()
        .stderr(
            predicates::str::contains(&own[1])
                .and(predicates::str::contains("refs/heads/shared-work")),
        );
    git(&worktree, &["branch", "-D", "shared-work"]);
    arc_signing(&repo, &key, &worktree)
        .args(["history", "rewrite", "sign"])
        .assert()
        .success()
        .stdout(predicates::str::contains("2 commits rewritten"));
    assert_eq!(repo.head(&repo.root), merge);
    assert_eq!(recorded_map(&repo, &own).len(), 2);
    repo.arc(&repo.root)
        .args(["history", "resolve", &merge])
        .assert()
        .code(2)
        .stdout(predicates::str::contains("no recorded rewrite moved it"));
}

#[test]
fn including_shared_history_explicitly_rewrites_the_target_merge() {
    let repo = repo_with_gates();
    let key = signing_key(&repo).expect("escape acceptance requires a sandbox signing key");
    let (worktree, merge, _) = change_on_signed_merge(&repo, &key);
    repo.arc(&worktree)
        .args([
            "history",
            "rewrite",
            "sign",
            "--from",
            &merge,
            "--include-shared",
            "--no-sign",
        ])
        .assert()
        .success();
    assert_ne!(repo.head(&repo.root), merge);
    repo.arc(&repo.root)
        .args(["history", "resolve", &merge])
        .assert()
        .success();
}

#[test]
fn pushed_change_branches_can_rewrite_their_own_history() {
    for mode in ["sign", "trailers"] {
        for configured_upstream in ["none", "matching", "fetch-alias"] {
            let repo = repo_with_gates();
            let key = signing_key(&repo).expect("pushed rewrite acceptance requires a sandbox key");
            let (_, worktree, old) = change_with_patchset(&repo, "alpha");
            let target = repo.head(&repo.root);
            for remote in ["origin", "backup", "nested/backup"] {
                git(
                    &worktree,
                    &["remote", "add", remote, repo.root.to_str().unwrap()],
                );
                git(
                    &worktree,
                    &[
                        "update-ref",
                        &format!("refs/remotes/{remote}/arc/alpha"),
                        &old,
                    ],
                );
            }
            let upstream = if configured_upstream == "fetch-alias" {
                git(
                    &worktree,
                    &[
                        "config",
                        "remote.origin.fetch",
                        "+refs/heads/arc/alpha:refs/remotes/origin/delivery",
                    ],
                );
                git(
                    &worktree,
                    &["update-ref", "refs/remotes/origin/delivery", &old],
                );
                // The alias is the only name the remote fetches the branch to.
                git(
                    &worktree,
                    &["update-ref", "-d", "refs/remotes/origin/arc/alpha"],
                );
                "origin/delivery"
            } else {
                "origin/arc/alpha"
            };
            if configured_upstream != "none" {
                git(
                    &worktree,
                    &["branch", "--set-upstream-to", upstream, "arc/alpha"],
                );
            }
            let remotes = git_out(
                &worktree,
                &[
                    "for-each-ref",
                    "--format=%(refname) %(objectname)",
                    "refs/remotes/",
                ],
            );
            let mut command = arc_signing(&repo, &key, &worktree);
            command.args(["history", "rewrite", mode, "--key", &key.fingerprint]);
            if mode == "trailers" {
                command.args([
                    "--from",
                    &old,
                    "--append",
                    "Planned-by: Planner <planner@example.invalid>",
                ]);
            }
            command.assert().success();
            assert_ne!(repo.head(&worktree), old);
            assert_eq!(repo.head(&repo.root), target);
            assert_eq!(
                git_out(
                    &worktree,
                    &[
                        "for-each-ref",
                        "--format=%(refname) %(objectname)",
                        "refs/remotes/"
                    ]
                ),
                remotes
            );
        }
    }
}

#[test]
fn shared_permission_never_widens_the_default_signing_range() {
    let repo = repo_with_gates();
    let key = signing_key(&repo).expect("range acceptance requires a sandbox key");
    let (worktree, target, _) = change_on_signed_merge(&repo, &key);
    let own = git_out(&worktree, &["rev-list", &format!("{target}..HEAD")]);
    arc_signing(&repo, &key, &worktree)
        .args([
            "history",
            "rewrite",
            "sign",
            "--include-shared",
            "--key",
            &key.fingerprint,
        ])
        .assert()
        .success();
    assert_eq!(repo.head(&repo.root), target);
    let event: serde_json::Value =
        serde_json::from_slice(&fs::read(repository_events(&repo).pop().unwrap()).unwrap())
            .unwrap();
    let mapped = event["mapping"].as_object().unwrap();
    assert_eq!(mapped.len(), 2);
    assert!(own.lines().all(|old| mapped.contains_key(old)));
    let after = ref_snapshot(&worktree);
    arc_signing(&repo, &key, &worktree)
        .args([
            "history",
            "rewrite",
            "sign",
            "--include-shared",
            "--key",
            &key.fingerprint,
        ])
        .assert()
        .success()
        .stdout(predicates::str::contains("nothing to do"));
    assert_eq!(ref_snapshot(&worktree), after);
}

#[test]
fn refusal_advice_preserves_a_range_after_the_change_merged_its_target() {
    for (mode, explicit_from) in [("sign", false), ("sign", true), ("trailers", true)] {
        let repo = repo_with_gates();
        let key = signing_key(&repo).expect("merged target acceptance requires a sandbox key");
        let (_, worktree, from) = change_with_patchset(&repo, "alpha");
        git(&worktree, &["branch", "shared-work", &from]);
        repo.commit(&repo.root, "target.txt", "target\n", "feat: target");
        let target = repo.head(&repo.root);
        git(
            &worktree,
            &["merge", "--no-ff", "-m", "merge: target", "master"],
        );
        let before = ref_snapshot(&worktree);
        let mut command = arc_signing(&repo, &key, &worktree);
        command.args(["history", "rewrite", mode, "--key", &key.fingerprint]);
        if explicit_from {
            command.args(["--from", &from]);
        }
        if mode == "trailers" {
            command.args(["--append", "Planned-by: Planner <planner@example.invalid>"]);
        }
        let out = command.output().unwrap();
        assert!(!out.status.success());
        assert_eq!(ref_snapshot(&worktree), before);
        let refusal = String::from_utf8(out.stderr).unwrap();
        let advice = refusal
            .split("command with ")
            .nth(1)
            .unwrap()
            .split(';')
            .next()
            .unwrap();
        let expected = if explicit_from {
            format!("--include-shared --from {from}")
        } else {
            "--include-shared".to_string()
        };
        assert_eq!(advice, expected, "{refusal}");
        if explicit_from {
            let targets = refusal
                .split("protected target commits: ")
                .nth(1)
                .unwrap()
                .split(';')
                .next()
                .unwrap();
            assert!(targets.contains(&target), "{refusal}");
        }
        let advertised: BTreeMap<String, String> = refusal
            .lines()
            .filter_map(|line| {
                let (name, values) = line.trim().split_once(": ")?;
                name.starts_with("refs/").then(|| {
                    (
                        name.to_string(),
                        values.split_whitespace().next().unwrap().to_string(),
                    )
                })
            })
            .collect();
        assert_eq!(
            advertised.contains_key("refs/heads/master"),
            explicit_from,
            "{refusal}"
        );
        let mut permitted = arc_signing(&repo, &key, &worktree);
        permitted.args(["history", "rewrite", mode, "--key", &key.fingerprint]);
        permitted.args(advice.split_whitespace());
        if mode == "trailers" {
            permitted.args(["--append", "Planned-by: Planner <planner@example.invalid>"]);
        }
        permitted.assert().success();
        let event: serde_json::Value =
            serde_json::from_slice(&fs::read(repository_events(&repo).pop().unwrap()).unwrap())
                .unwrap();
        let actual: BTreeMap<String, String> = event["refs"]
            .as_object()
            .unwrap()
            .iter()
            .map(|(name, moved)| (name.clone(), moved["old"].as_str().unwrap().to_string()))
            .collect();
        assert_eq!(
            actual, advertised,
            "advice and actual ref effects must agree"
        );
        assert_eq!(repo.head(&repo.root) == target, !explicit_from);
        assert_eq!(
            event["mapping"].as_object().unwrap().contains_key(&target),
            explicit_from
        );
    }
}

#[test]
fn a_differently_named_upstream_remains_protected() {
    for mode in ["sign", "trailers"] {
        for (dry, fetch_alias) in [(false, false), (true, false), (false, true), (true, true)] {
            let repo = repo_with_gates();
            let key =
                signing_key(&repo).expect("upstream ownership acceptance requires a sandbox key");
            let (_, worktree, old) = change_with_patchset(&repo, "alpha");
            git(
                &worktree,
                &["remote", "add", "origin", repo.root.to_str().unwrap()],
            );
            let upstream = if fetch_alias {
                git(
                    &worktree,
                    &[
                        "config",
                        "remote.origin.fetch",
                        "+refs/heads/develop:refs/remotes/origin/arc/alpha",
                    ],
                );
                "refs/remotes/origin/arc/alpha"
            } else {
                "refs/remotes/origin/develop"
            };
            git(&worktree, &["update-ref", upstream, &old]);
            git(
                &worktree,
                &[
                    "branch",
                    "--set-upstream-to",
                    upstream.trim_start_matches("refs/remotes/"),
                    "arc/alpha",
                ],
            );
            let before = ref_snapshot(&worktree);
            let mut command = arc_signing(&repo, &key, &worktree);
            command.args(["history", "rewrite", mode, "--key", &key.fingerprint]);
            if mode == "trailers" {
                command.args([
                    "--from",
                    &old,
                    "--append",
                    "Planned-by: Planner <planner@example.invalid>",
                ]);
            }
            if dry {
                command.arg("--dry-run");
            }
            command
                .assert()
                .failure()
                .stderr(predicates::str::contains(upstream));
            assert_eq!(ref_snapshot(&worktree), before);
            assert!(repository_events(&repo).is_empty());
            assert!(!intent_path(&repo).exists());
        }
    }
}

/// A change `alpha` whose remote `origin` fetches through exactly `fetch`,
/// with one remote-tracking ref `tracking` at the change's head.
fn change_fetched_through(fetch: &[&str], tracking: &str) -> (Repo, PathBuf, String) {
    let repo = repo_with_gates();
    let (_, worktree, old) = change_with_patchset(&repo, "alpha");
    git(
        &worktree,
        &["remote", "add", "origin", repo.root.to_str().unwrap()],
    );
    git(&worktree, &["config", "--unset-all", "remote.origin.fetch"]);
    for line in fetch {
        git(&worktree, &["config", "--add", "remote.origin.fetch", line]);
    }
    git(&worktree, &["update-ref", tracking, &old]);
    (repo, worktree, old)
}

/// The trailer rewrite of a change whose remote-tracking refs are in play,
/// from `from` through the branch head.
fn rewrite_trailers_from(repo: &Repo, worktree: &Path, from: &str) -> AssertCommand {
    let mut command = repo.arc(worktree);
    command.args([
        "history",
        "rewrite",
        "trailers",
        "--from",
        from,
        "--no-sign",
        "--append",
        "Planned-by: Planner <planner@example.invalid>",
    ]);
    command
}

#[test]
fn a_remote_ref_is_the_changes_own_only_when_its_fetch_source_is_the_change_branch() {
    let tracking = "refs/remotes/origin/arc/alpha";
    let cases: [(&str, &[&str], &str, bool); 9] = [
        (
            "default refspec",
            &["+refs/heads/*:refs/remotes/origin/*"],
            tracking,
            true,
        ),
        (
            "exact refspec without force",
            &["refs/heads/arc/alpha:refs/remotes/origin/arc/alpha"],
            tracking,
            true,
        ),
        (
            "glob into another namespace",
            &["+refs/heads/*:refs/remotes/mirror/*"],
            "refs/remotes/mirror/arc/alpha",
            true,
        ),
        (
            "several fetch lines",
            &[
                "+refs/heads/master:refs/remotes/origin/master",
                "+refs/heads/arc/alpha:refs/remotes/origin/arc/alpha",
            ],
            tracking,
            true,
        ),
        (
            "another branch fetched onto the change's name",
            &["+refs/heads/develop:refs/remotes/origin/arc/alpha"],
            tracking,
            false,
        ),
        (
            "the target fetched onto the change's name",
            &["+refs/heads/master:refs/remotes/origin/arc/alpha"],
            tracking,
            false,
        ),
        (
            "no refspec maps the ref",
            &["+refs/heads/master:refs/remotes/origin/master"],
            tracking,
            false,
        ),
        (
            "a negative refspec excludes the source",
            &[
                "+refs/heads/*:refs/remotes/origin/*",
                "^refs/heads/arc/alpha",
            ],
            tracking,
            false,
        ),
        (
            "a source outside refs/heads",
            &["+refs/tags/*:refs/remotes/origin/*"],
            tracking,
            false,
        ),
    ];
    for (label, fetch, tracking, own) in cases {
        for dry in [false, true] {
            let (repo, worktree, old) = change_fetched_through(fetch, tracking);
            let before = ref_snapshot(&worktree);
            let mut command = rewrite_trailers_from(&repo, &worktree, &old);
            if dry {
                command.arg("--dry-run");
            }
            if own {
                command.assert().success();
                if !dry {
                    assert_ne!(repo.head(&worktree), old, "{label}");
                }
                assert_eq!(
                    git_out(&worktree, &["rev-parse", tracking]),
                    old,
                    "{label}: the remote ref stays where it was"
                );
            } else {
                command
                    .assert()
                    .failure()
                    .stderr(predicates::str::contains(tracking));
                assert_eq!(ref_snapshot(&worktree), before, "{label}");
                assert!(repository_events(&repo).is_empty(), "{label}");
                assert!(!intent_path(&repo).exists(), "{label}");
            }
        }
    }
}

#[test]
fn configured_upstream_overlapping_sources_refuse_a_signing_rewrite() {
    configured_upstream_overlapping_sources("sign");
}

#[test]
fn configured_upstream_overlapping_sources_refuse_a_trailer_rewrite() {
    configured_upstream_overlapping_sources("trailers");
}

fn configured_upstream_overlapping_sources(mode: &str) {
    let tracking = "refs/remotes/origin/delivery";
    for other_remote in ["origin", "mirror"] {
        for other_source in ["develop", "arc/alpha"] {
            for dry in [false, true] {
                let (repo, worktree, old) = change_fetched_through(
                    &["+refs/heads/arc/alpha:refs/remotes/origin/delivery"],
                    tracking,
                );
                git(
                    &worktree,
                    &[
                        "branch",
                        "--set-upstream-to",
                        "origin/delivery",
                        "arc/alpha",
                    ],
                );
                if other_remote != "origin" {
                    git(
                        &worktree,
                        &["remote", "add", other_remote, repo.root.to_str().unwrap()],
                    );
                    git(&worktree, &["config", "--unset-all", "remote.mirror.fetch"]);
                }
                git(
                    &worktree,
                    &[
                        "config",
                        "--add",
                        &format!("remote.{other_remote}.fetch"),
                        &format!("+refs/heads/{other_source}:{tracking}"),
                    ],
                );
                let key = signing_key(&repo).expect("upstream acceptance requires a sandbox key");
                let before = ref_snapshot(&worktree);
                let mut command = arc_signing(&repo, &key, &worktree);
                command.args(["history", "rewrite", mode, "--key", &key.fingerprint]);
                if mode == "trailers" {
                    command.args([
                        "--from",
                        &old,
                        "--append",
                        "Planned-by: Planner <planner@example.invalid>",
                    ]);
                }
                if dry {
                    command.arg("--dry-run");
                }
                if other_source == "arc/alpha" {
                    command.assert().success();
                    if !dry {
                        assert_ne!(repo.head(&worktree), old);
                    }
                    assert_eq!(git_out(&worktree, &["rev-parse", tracking]), old);
                } else {
                    command.assert().failure().stderr(
                        predicates::str::contains(tracking)
                            .and(predicates::str::contains("--include-shared")),
                    );
                    assert_eq!(ref_snapshot(&worktree), before);
                    assert!(repository_events(&repo).is_empty());
                    assert!(!intent_path(&repo).exists());
                }
            }
        }
    }
}

#[test]
fn a_fetch_alias_onto_the_change_branch_name_refuses_a_signing_rewrite() {
    for dry in [false, true] {
        let (repo, worktree, _) = change_fetched_through(
            &["+refs/heads/develop:refs/remotes/origin/arc/alpha"],
            "refs/remotes/origin/arc/alpha",
        );
        let key = signing_key(&repo).expect("fetch alias acceptance requires a sandbox key");
        let before = ref_snapshot(&worktree);
        let mut command = arc_signing(&repo, &key, &worktree);
        command.args(["history", "rewrite", "sign", "--key", &key.fingerprint]);
        if dry {
            command.arg("--dry-run");
        }
        command
            .assert()
            .failure()
            .stderr(predicates::str::contains("refs/remotes/origin/arc/alpha"));
        assert_eq!(ref_snapshot(&worktree), before);
        assert!(repository_events(&repo).is_empty());
    }
}

#[test]
fn a_target_fetched_under_another_tracking_name_is_protected_as_the_target() {
    let tracking = "refs/remotes/origin/trunk";
    let (repo, worktree, _) =
        change_fetched_through(&["+refs/heads/master:refs/remotes/origin/trunk"], tracking);
    let target = repo.head(&repo.root);
    git(&worktree, &["update-ref", tracking, &target]);
    let before = ref_snapshot(&worktree);
    rewrite_trailers_from(&repo, &worktree, &target)
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "target refs: refs/heads/master, refs/remotes/origin/trunk",
        ));
    assert_eq!(ref_snapshot(&worktree), before);
    assert!(repository_events(&repo).is_empty());
}

#[test]
fn an_own_upstream_exemption_cannot_bypass_target_protection() {
    for mode in ["sign", "trailers"] {
        let repo = repo_with_gates();
        let key = signing_key(&repo).expect("target upstream acceptance requires a sandbox key");
        let (_, worktree, old) = change_with_patchset(&repo, "alpha");
        git(
            &worktree,
            &["remote", "add", "origin", repo.root.to_str().unwrap()],
        );
        git(
            &worktree,
            &["update-ref", "refs/remotes/origin/arc/alpha", &old],
        );
        for branch in ["master", "arc/alpha"] {
            git(
                &worktree,
                &["branch", "--set-upstream-to", "origin/arc/alpha", branch],
            );
        }
        let before = ref_snapshot(&worktree);
        let mut command = arc_signing(&repo, &key, &worktree);
        command.args(["history", "rewrite", mode, "--key", &key.fingerprint]);
        if mode == "trailers" {
            command.args([
                "--from",
                &old,
                "--append",
                "Planned-by: Planner <planner@example.invalid>",
            ]);
        }
        command
            .assert()
            .failure()
            .stderr(predicates::str::contains("refs/remotes/origin/arc/alpha"));
        assert_eq!(ref_snapshot(&worktree), before);
        assert!(repository_events(&repo).is_empty());
    }
}

#[test]
fn shared_guard_uses_a_bounded_number_of_ancestry_probes() {
    let repo = repo_with_gates();
    let (_, worktree, from) = change_with_patchset(&repo, "alpha");
    for index in 0..8 {
        repo.commit(&worktree, "more.txt", &format!("{index}\n"), "feat: more");
    }
    let head = repo.head(&worktree);
    for index in 0..100 {
        git(
            &worktree,
            &[
                "update-ref",
                &format!("refs/remotes/origin/shared-{index}"),
                &head,
            ],
        );
    }
    let trace = repo.home.join("git-trace.jsonl");
    repo.arc(&worktree)
        .env("GIT_TRACE2_EVENT", &trace)
        .args([
            "history",
            "rewrite",
            "trailers",
            "--from",
            &from,
            "--no-sign",
            "--append",
            "Planned-by: Planner <planner@example.invalid>",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "reachable from refs/remotes/origin/shared-",
        ));
    let probes = fs::read_to_string(trace)
        .unwrap()
        .lines()
        .filter(|line| {
            let event: serde_json::Value = serde_json::from_str(line).unwrap();
            event["event"] == "start"
                && event["argv"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|arg| arg == "--is-ancestor")
        })
        .count();
    assert!(
        probes <= 4,
        "shared guard spawned {probes} individual ancestry probes"
    );
}

pub(crate) fn ref_snapshot(cwd: &Path) -> String {
    git_out(cwd, &["for-each-ref", "--format=%(refname) %(objectname)"])
}

#[test]
fn trailer_rewrites_refuse_target_and_other_branch_history() {
    for protected in [
        "refs/heads/master",
        "refs/heads/shared-work",
        "refs/remotes/origin/shared-work",
        "refs/remotes/origin/other/arc/alpha",
    ] {
        for dry in [false, true] {
            let repo = repo_with_gates();
            let (_, worktree, own) = change_with_patchset(&repo, "alpha");
            let from = if protected == "refs/heads/master" {
                repo.head(&repo.root)
            } else {
                git(&worktree, &["update-ref", protected, &own]);
                own
            };
            let before = ref_snapshot(&worktree);
            let mut command = repo.arc(&worktree);
            command.args([
                "history",
                "rewrite",
                "trailers",
                "--from",
                &from,
                "--no-sign",
                "--append",
                "Planned-by: Planner <planner@example.invalid>",
            ]);
            if dry {
                command.arg("--dry-run");
            }
            command.assert().failure().stderr(
                predicates::str::contains(protected)
                    .and(predicates::str::contains("--include-shared"))
                    .and(predicates::str::contains(format!("--from {from}")))
                    .and(predicates::str::contains("refs/heads/arc/alpha:")),
            );
            assert_eq!(ref_snapshot(&worktree), before);
            assert!(repository_events(&repo).is_empty());
            assert!(!intent_path(&repo).exists());
            if protected == "refs/heads/master" {
                repo.commit(&worktree, "later.txt", "later\n", "feat: later");
                repo.arc(&worktree)
                    .args(["snapshot", "alpha"])
                    .assert()
                    .success();
                let state = json_stdout(repo.arc(&worktree).args(["show", "alpha", "--json"]));
                assert_eq!(state["patchsets"][1]["base"], from);
            }
        }
    }
}

#[test]
fn an_explicit_shared_trailer_rewrite_names_every_moved_ref() {
    let repo = repo_with_gates();
    let (_, worktree, _) = change_with_patchset(&repo, "alpha");
    let target = repo.head(&repo.root);
    let out = stdout(repo.arc(&worktree).args([
        "history",
        "rewrite",
        "trailers",
        "--from",
        &target,
        "--no-sign",
        "--include-shared",
        "--append",
        "Planned-by: Planner <planner@example.invalid>",
    ]));
    assert_ne!(repo.head(&repo.root), target);
    let event: serde_json::Value =
        serde_json::from_slice(&fs::read(repository_events(&repo).pop().unwrap()).unwrap())
            .unwrap();
    for (name, moved) in event["refs"].as_object().unwrap() {
        let line = format!(
            "moved: {name} {} → {}",
            moved["old"].as_str().unwrap(),
            moved["new"].as_str().unwrap()
        );
        assert!(out.contains(&line), "{out}");
    }
}

#[test]
fn a_trailer_range_may_include_shared_commits_it_leaves_untouched() {
    let repo = repo_with_gates();
    let line = "Planned-by: Planner <planner@example.invalid>";
    repo.commit(
        &repo.root,
        "base.txt",
        "base\n",
        &format!("feat: base\n\n{line}"),
    );
    let target = repo.head(&repo.root);
    let (_, worktree, own) = change_with_patchset(&repo, "alpha");
    repo.arc(&worktree)
        .args([
            "history",
            "rewrite",
            "trailers",
            "--from",
            &target,
            "--no-sign",
            "--append",
            line,
        ])
        .assert()
        .success();
    assert_eq!(repo.head(&repo.root), target);
    assert_ne!(repo.head(&worktree), own);
    repo.arc(&worktree)
        .args(["history", "resolve", &target])
        .assert()
        .code(2);
}

#[test]
fn contradictory_rewrites_leave_every_ref_unchanged() {
    for mode in ["trailers", "sign"] {
        let repo = repo_with_gates();
        let key = signing_key(&repo).expect("refusal acceptance requires a sandbox signing key");
        let (_, worktree, old) = change_with_patchset(&repo, "alpha");
        git(&worktree, &["tag", "probe", &old]);
        let before = ref_snapshot(&worktree);
        repo.arc(&worktree)
            .args([
                "history",
                "rewrite",
                "trailers",
                "--from",
                &old,
                "--no-sign",
                "--append",
                "Planned-by: First <first@example.invalid>",
            ])
            .assert()
            .success();
        let events: Vec<_> = repository_events(&repo)
            .iter()
            .map(|path| fs::read(path).unwrap())
            .collect();
        for line in before.lines() {
            let (name, value) = line.split_once(' ').unwrap();
            git(&worktree, &["update-ref", name, value]);
        }
        // The first rewrite also created refs; the repository the second
        // starts from is the one before it.
        for created in git_out(
            &worktree,
            &["for-each-ref", "--format=%(refname)", "refs/arc/retained/"],
        )
        .lines()
        {
            git(&worktree, &["update-ref", "-d", created]);
        }
        git(&worktree, &["reset", "--hard", &old]);
        let mut command = arc_signing(&repo, &key, &worktree);
        command.args([
            "history",
            "rewrite",
            mode,
            "--from",
            &old,
            "--key",
            &key.fingerprint,
        ]);
        if mode == "trailers" {
            command.args(["--append", "Planned-by: Second <second@example.invalid>"]);
        }
        command
            .assert()
            .failure()
            .stderr(predicates::str::contains("contradicts"));
        assert_eq!(ref_snapshot(&worktree), before);
        assert!(!intent_path(&repo).exists());
        assert_eq!(
            repository_events(&repo)
                .iter()
                .map(|path| fs::read(path).unwrap())
                .collect::<Vec<_>>(),
            events
        );
    }
}

#[test]
fn a_rewrite_publication_failure_restores_every_ref() {
    use std::os::unix::fs::PermissionsExt;
    let repo = repo_with_gates();
    let (_, worktree, old) = change_with_patchset(&repo, "alpha");
    git(&worktree, &["tag", "probe", &old]);
    let before = ref_snapshot(&worktree);
    let directory = repo.root.join(".git/arc/repository/events");
    fs::create_dir_all(&directory).unwrap();
    let release = repo.home.join("release-rewrite");
    let out = thread::scope(|scope| {
        let blocker = scope.spawn(|| {
            let deadline = Instant::now() + Duration::from_secs(30);
            while repo.head(&worktree) == old {
                assert!(
                    Instant::now() < deadline,
                    "the rewrite never moved its refs"
                );
                thread::sleep(Duration::from_millis(10));
            }
            fs::set_permissions(&directory, fs::Permissions::from_mode(0o500)).unwrap();
            fs::write(&release, "").unwrap();
        });
        let out = repo
            .arc(&worktree)
            .args([
                "history",
                "rewrite",
                "trailers",
                "--from",
                &old,
                "--no-sign",
                "--append",
                "Planned-by: Planner <planner@example.invalid>",
            ])
            .env("ARC_REWRITE_PAUSE", &release)
            .output()
            .unwrap();
        blocker.join().unwrap();
        out
    });
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("ref moves from this attempt were restored")
    );
    assert_eq!(ref_snapshot(&worktree), before);
    assert!(repository_events(&repo).is_empty());
    assert!(intent_path(&repo).exists());
    assert!(git_out(&worktree, &["status", "--porcelain"]).is_empty());
    repo.arc(&worktree)
        .args([
            "history",
            "rewrite",
            "trailers",
            "--from",
            &old,
            "--no-sign",
            "--append",
            "Planned-by: Planner <planner@example.invalid>",
        ])
        .assert()
        .success();
    assert!(!intent_path(&repo).exists());
}

#[test]
fn rewrite_actor_policy_refusals_leave_every_ref_unchanged() {
    for mode in ["trailers", "sign"] {
        let repo = repo_with_gates();
        let key = signing_key(&repo).expect("policy acceptance requires a sandbox signing key");
        let (_, worktree, old) = change_with_patchset(&repo, "alpha");
        repo.declare_gates_locally("[policy]\nrequire_declared_actor = true\n");
        let before = ref_snapshot(&worktree);
        for dry in [false, true] {
            let mut command = arc_signing(&repo, &key, &worktree);
            command.env_remove("ARC_ACTOR").args([
                "history",
                "rewrite",
                mode,
                "--from",
                &old,
                "--key",
                &key.fingerprint,
            ]);
            if dry {
                command.arg("--dry-run");
            }
            if mode == "trailers" {
                command.args(["--append", "Planned-by: Planner <planner@example.invalid>"]);
            }
            command
                .assert()
                .failure()
                .stderr(predicates::str::contains("requires a declared actor"));
            assert_eq!(ref_snapshot(&worktree), before);
            assert!(repository_events(&repo).is_empty());
            assert!(!intent_path(&repo).exists());
        }
    }
}

#[test]
fn failed_publication_on_resume_reports_previously_applied_refs() {
    use std::os::unix::fs::PermissionsExt;
    let repo = repo_with_gates();
    let (_, worktree, old) = change_with_patchset(&repo, "alpha");
    let args = [
        "history",
        "rewrite",
        "trailers",
        "--from",
        &old,
        "--no-sign",
        "--append",
        "Planned-by: Planner <planner@example.invalid>",
    ];
    repo.arc(&worktree)
        .args(args)
        .env("ARC_REWRITE_INTERRUPT", "refs")
        .assert()
        .failure();
    let applied = ref_snapshot(&worktree);
    assert_ne!(repo.head(&worktree), old);
    let directory = repo.root.join(".git/arc/repository/events");
    fs::create_dir_all(&directory).unwrap();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o500)).unwrap();
    let out = repo.arc(&worktree).args(args).output().unwrap();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(!out.status.success());
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(
        error.contains("refs remain applied from a previous attempt"),
        "{error}"
    );
    assert!(!error.contains("were restored"), "{error}");
    assert!(error.contains("arc history rewrite sign"), "{error}");
    assert_eq!(ref_snapshot(&worktree), applied);
    assert!(intent_path(&repo).exists());
    repo.arc(&worktree).args(args).assert().success();
    assert_eq!(ref_snapshot(&worktree), applied);
    assert_eq!(repository_events(&repo).len(), 1);
    assert!(!intent_path(&repo).exists());
}

#[test]
fn a_published_rewrite_failure_retains_refs_and_resumes_without_duplicate_events() {
    let repo = repo_with_gates();
    let (_, worktree, old) = change_with_patchset(&repo, "alpha");
    let args = [
        "history",
        "rewrite",
        "trailers",
        "--from",
        &old,
        "--no-sign",
        "--append",
        "Planned-by: Planner <planner@example.invalid>",
    ];
    repo.arc(&worktree)
        .args(args)
        .env("ARC_REWRITE_INTERRUPT", "record")
        .assert()
        .failure()
        .stderr(predicates::str::contains(
            "is published and refs are applied",
        ));
    assert!(intent_path(&repo).exists());
    assert_ne!(repo.head(&worktree), old);
    let applied = ref_snapshot(&worktree);
    let events = repository_events(&repo);
    assert_eq!(events.len(), 1);
    let bytes = fs::read(&events[0]).unwrap();
    repo.arc(&worktree).args(args).assert().success();
    assert_eq!(ref_snapshot(&worktree), applied);
    assert_eq!(repository_events(&repo).len(), 1);
    assert_eq!(fs::read(&events[0]).unwrap(), bytes);
    assert!(!intent_path(&repo).exists());
    assert!(git_out(&worktree, &["status", "--porcelain"]).is_empty());
}

fn rewrite_event_id(repo: &Repo) -> String {
    repository_events(repo)
        .into_iter()
        .find_map(|path| {
            let event: serde_json::Value =
                serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
            (event["event_type"] == "history-rewritten")
                .then(|| event["event_id"].as_str().unwrap().to_string())
        })
        .unwrap()
}

#[test]
fn withdrawing_a_map_preserves_refs_and_removes_approval_translation() {
    let repo = repo_with_gates();
    let key = signing_key(&repo).expect("withdrawal acceptance requires a sandbox signing key");
    let (worktree, old) = approved_change(&repo, "withdrawn");
    arc_signing(&repo, &key, &worktree)
        .args(["history", "rewrite", "sign", "--key", &key.fingerprint])
        .assert()
        .success();
    let rewritten = repo.head(&worktree);
    let event_id = rewrite_event_id(&repo);
    assert!(approval_valid(&repo, "withdrawn"));
    repo.arc(&worktree)
        .args(["history", "withdraw", &event_id, "--reason", "wrong range"])
        .assert()
        .success()
        .stdout(
            predicates::str::contains("refs/heads/arc/withdrawn")
                .and(predicates::str::contains("No refs were moved back.")),
        );
    assert_eq!(repo.head(&worktree), rewritten);
    repo.arc(&worktree)
        .args(["history", "resolve", &old])
        .assert()
        .code(2)
        .stdout(predicates::str::contains("no recorded rewrite moved it"));
    assert!(!approval_valid(&repo, "withdrawn"));
    let count = repository_events(&repo).len();
    repo.arc(&worktree)
        .args(["history", "withdraw", &event_id, "--reason", "repeat"])
        .assert()
        .success()
        .stdout(predicates::str::contains("already withdrawn"));
    assert_eq!(repository_events(&repo).len(), count);
    let config: serde_json::Value =
        serde_json::from_slice(&fs::read(repo.root.join(".git/arc/config.json")).unwrap()).unwrap();
    assert_eq!(config["schema_version"], 7);
    let tree = git_out(&worktree, &["rev-parse", "HEAD^{tree}"]);
    let correct = git_out(
        &worktree,
        &[
            "commit-tree",
            &tree,
            "-p",
            "master",
            "-m",
            "test: correct successor",
        ],
    );
    repo.arc(&worktree)
        .args([
            "history",
            "rewrite",
            "--map",
            "-",
            "--reason",
            "correct map",
        ])
        .write_stdin(format!("{old} {correct}\n"))
        .assert()
        .success();
    repo.arc(&worktree)
        .args(["history", "resolve", &old])
        .assert()
        .success()
        .stdout(predicates::str::contains(correct));
}

fn copy_objects(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let dest = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_objects(&entry.path(), &dest);
        } else if dest.exists() {
            assert_eq!(fs::read(entry.path()).unwrap(), fs::read(dest).unwrap());
        } else {
            fs::copy(entry.path(), dest).unwrap();
        }
    }
}

/// Claim: replica deltas retain withdrawals and candidate pins with the
/// writer's maximum format. Rejects phantom rewrites, lost candidates and
/// an understated compatibility requirement during transport.
#[test]
fn an_importing_replica_honours_withdrawals_and_pins_candidates() {
    use crate::import_authorization::{enroll, received};
    let sender = repo_with_gates();
    let key = signing_key(&sender).expect("bundle acceptance requires a sandbox signing key");
    let (_, worktree, old) = change_with_patchset(&sender, "portable");
    sender
        .arc(&worktree)
        .args(["brief", "portable", "--body-file", "-"])
        .write_stdin("Produce portable content.\n")
        .assert()
        .success();
    arc_signing(&sender, &key, &worktree)
        .args(["history", "rewrite", "sign", "--key", &key.fingerprint])
        .assert()
        .success();
    let event_id = rewrite_event_id(&sender);
    let bundle = sender.home.join("map.json");
    sender
        .arc(&worktree)
        .args([
            "replica",
            "bundle",
            "export",
            "portable",
            "--output",
            bundle.to_str().unwrap(),
        ])
        .assert()
        .success();
    let initial: serde_json::Value = serde_json::from_slice(&fs::read(&bundle).unwrap()).unwrap();
    let prefix = initial["events_sha256"].as_str().unwrap();
    let receiver = Repo::new();
    enroll(&receiver, &initial, &["facts", "rewrite"], &[], false);
    copy_objects(
        &sender.root.join(".git/objects"),
        &receiver.root.join(".git/objects"),
    );
    received(&receiver, &bundle, false).assert().success();
    receiver
        .arc(&receiver.root)
        .args(["history", "resolve", &old])
        .assert()
        .success();
    let tree = git_out(&worktree, &["rev-parse", "HEAD^{tree}"]);
    sender
        .arc(&worktree)
        .args([
            "candidate",
            "register",
            "--id",
            "portable-candidate",
            "--tree",
            &tree,
            "--brief",
            "portable",
            "--producer",
            "fixture",
        ])
        .assert()
        .success();
    sender
        .arc(&worktree)
        .args(["history", "withdraw", &event_id, "--reason", "wrong map"])
        .assert()
        .success();
    sender
        .arc(&worktree)
        .args([
            "replica",
            "bundle",
            "export",
            "portable",
            "--since",
            prefix,
            "--output",
            bundle.to_str().unwrap(),
        ])
        .assert()
        .success();
    let delta: serde_json::Value = serde_json::from_slice(&fs::read(&bundle).unwrap()).unwrap();
    assert_eq!(delta["schema"], "arc-bundle/6");
    assert_export_format(&delta);
    assert!(delta["repository_events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|event| event["event_type"] == "history-rewrite-withdrawn"));
    assert!(delta["repository_events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|event| event["event_type"] == "candidate-registered"));
    assert_eq!(delta["event_count"], 0);
    let held_count = repository_events(&receiver).len();
    let mut malformed = delta.clone();
    let withdrawal = malformed["repository_events"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|event| event["event_type"] == "history-rewrite-withdrawn")
        .unwrap();
    withdrawal["rewrite_event_id"] = serde_json::json!("not-held");
    fs::write(&bundle, json_file_bytes(&malformed)).unwrap();
    received(&receiver, &bundle, false)
        .assert()
        .failure()
        .stderr(predicates::str::contains("not-held"));
    assert_eq!(repository_events(&receiver).len(), held_count);
    fs::write(&bundle, json_file_bytes(&delta)).unwrap();
    received(&receiver, &bundle, true).assert().success();
    receiver
        .arc(&receiver.root)
        .args(["history", "resolve", &old])
        .assert()
        .success();
    assert!(
        git_out(
            &receiver.root,
            &[
                "for-each-ref",
                "--format=%(objectname)",
                "refs/arc/candidate/portable-candidate",
            ]
        )
        .is_empty(),
        "dry-run must not pin the candidate"
    );
    received(&receiver, &bundle, false).assert().success();
    receiver
        .arc(&receiver.root)
        .args(["history", "resolve", &old])
        .assert()
        .code(2);
    let candidate = json_stdout(receiver.arc(&receiver.root).args([
        "candidate",
        "show",
        "portable-candidate",
        "--json",
    ]));
    assert_eq!(candidate["candidates"][0]["tree"], tree);
    assert_eq!(candidate["candidates"][0]["pin"]["present"], true);
    assert_eq!(
        git_out(
            &receiver.root,
            &["rev-parse", "refs/arc/candidate/portable-candidate",]
        ),
        tree
    );
    let config: serde_json::Value =
        serde_json::from_slice(&fs::read(receiver.root.join(".git/arc/config.json")).unwrap())
            .unwrap();
    assert_eq!(config["schema_version"], 7);
    let correct = sender.head(&sender.root);
    sender
        .arc(&worktree)
        .args([
            "history",
            "rewrite",
            "--map",
            "-",
            "--reason",
            "correct map",
        ])
        .write_stdin(format!("{old} {correct}\n"))
        .assert()
        .success();
    sender
        .arc(&worktree)
        .args([
            "replica",
            "bundle",
            "export",
            "portable",
            "--since",
            prefix,
            "--output",
            bundle.to_str().unwrap(),
        ])
        .assert()
        .success();
    received(&receiver, &bundle, false).assert().success();
    receiver
        .arc(&receiver.root)
        .args(["history", "resolve", &old])
        .assert()
        .success()
        .stdout(predicates::str::contains(&correct));
    sender
        .arc(&worktree)
        .args([
            "replica",
            "bundle",
            "export",
            "portable",
            "--output",
            bundle.to_str().unwrap(),
        ])
        .assert()
        .success();
    let fresh = Repo::new();
    enroll(&fresh, &initial, &["facts", "rewrite"], &[], false);
    copy_objects(
        &sender.root.join(".git/objects"),
        &fresh.root.join(".git/objects"),
    );
    received(&fresh, &bundle, false).assert().success();
    fresh
        .arc(&fresh.root)
        .args(["history", "resolve", &old])
        .assert()
        .success()
        .stdout(predicates::str::contains(correct));
    assert_eq!(
        git_out(
            &fresh.root,
            &["rev-parse", "refs/arc/candidate/portable-candidate",]
        ),
        tree
    );
}

#[test]
fn withdrawals_refuse_other_event_types_and_empty_reasons() {
    let repo = Repo::new();
    let change = begin_change(&repo, "other", None);
    let events = json_stdout(repo.arc(&repo.root).args(["show", &change, "--json"]));
    let opened = fs::read_dir(
        repo.root
            .join(".git/arc/changes")
            .join(&change)
            .join("events"),
    )
    .unwrap()
    .next()
    .unwrap()
    .unwrap()
    .path();
    let event: serde_json::Value = serde_json::from_slice(&fs::read(opened).unwrap()).unwrap();
    let opened_id = event["event_id"].as_str().unwrap();
    repo.arc(&repo.root)
        .args(["history", "withdraw", opened_id, "--reason", "wrong type"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("not a history-rewritten"));
    repo.arc(&repo.root)
        .args(["history", "withdraw", "missing", "--reason", "missing map"])
        .assert()
        .failure();
    repo.arc(&repo.root)
        .args(["history", "withdraw", "missing", "--reason", "   "])
        .assert()
        .failure()
        .stderr(predicates::str::contains("non-empty reason"));
    assert!(repository_events(&repo).is_empty(), "{events}");
}

#[test]
fn contradictory_bundle_refusal_names_both_events_and_suggests_withdraw() {
    let source = repo_with_gates();
    let (change_a, source_wt_a, original_a) = change_with_patchset(&source, "alpha-conflict");

    // Export change A before signing so receiver holds the original commit and change.
    let initial_bundle = source.home.join("alpha-initial.json");
    source
        .arc(&source_wt_a)
        .args([
            "replica",
            "bundle",
            "export",
            &change_a,
            "--output",
            initial_bundle.to_str().unwrap(),
        ])
        .assert()
        .success();

    let receiver = Repo::new();
    copy_objects(
        &source.root.join(".git/objects"),
        &receiver.root.join(".git/objects"),
    );
    git(
        &receiver.root,
        &["branch", "arc/alpha-conflict", &original_a],
    );
    receiver
        .arc(&receiver.root)
        .args([
            "replica",
            "bundle",
            "import",
            initial_bundle.to_str().unwrap(),
        ])
        .assert()
        .success();

    // Receiver creates an unlanded local rewrite on change A's branch.
    let receiver_wt_a = receiver.home.join("wt-alpha");
    git(
        &receiver.root,
        &[
            "worktree",
            "add",
            receiver_wt_a.to_str().unwrap(),
            "arc/alpha-conflict",
        ],
    );
    receiver
        .arc(&receiver_wt_a)
        .args([
            "history",
            "rewrite",
            "trailers",
            "--from",
            &original_a,
            "--no-sign",
            "--append",
            "Planned-by: Local <local@example.invalid>",
        ])
        .assert()
        .success();
    let local_event_id = rewrite_event_id(&receiver);

    // Source rewrites the same original commit to a different successor.
    source
        .arc(&source_wt_a)
        .args([
            "history",
            "rewrite",
            "trailers",
            "--from",
            &original_a,
            "--no-sign",
            "--append",
            "Planned-by: Replica <replica@example.invalid>",
        ])
        .assert()
        .success();
    let incoming_event_id = rewrite_event_id(&source);

    let updated_bundle = source.home.join("alpha-updated.json");
    source
        .arc(&source_wt_a)
        .args([
            "replica",
            "bundle",
            "export",
            &change_a,
            "--output",
            updated_bundle.to_str().unwrap(),
        ])
        .assert()
        .success();
    copy_objects(
        &source.root.join(".git/objects"),
        &receiver.root.join(".git/objects"),
    );

    // Importing change A must refuse with full actionable diagnostics.
    let refusal = receiver
        .arc(&receiver.root)
        .args([
            "replica",
            "bundle",
            "import",
            updated_bundle.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        !refusal.status.success(),
        "conflicting bundle for same change must refuse"
    );
    let stderr = String::from_utf8_lossy(&refusal.stderr);
    for needle in [
        &original_a,
        &local_event_id,
        &incoming_event_id,
        &change_a,
        "arc rewrite trailers",
        "successors never landed",
        &format!("arc history withdraw {local_event_id}"),
    ] {
        assert!(
            stderr.contains(needle),
            "missing {needle:?} in stderr:\n{stderr}"
        );
    }

    // Withdrawing the unlanded local map unblocks importing change A.
    receiver
        .arc(&receiver.root)
        .args([
            "history",
            "withdraw",
            &local_event_id,
            "--reason",
            "superseded unlanded rewrite",
        ])
        .assert()
        .success();
    receiver
        .arc(&receiver.root)
        .args([
            "replica",
            "bundle",
            "import",
            updated_bundle.to_str().unwrap(),
        ])
        .assert()
        .success();
}

#[test]
fn unlanded_rewrite_conflict_on_one_change_does_not_block_unrelated_bundle() {
    let source = repo_with_gates();
    let (change_a, source_wt_a, original_a) = change_with_patchset(&source, "alpha-unlanded");
    let (change_b, source_wt_b, _) = change_with_patchset(&source, "beta-unrelated");

    let initial_a = source.home.join("alpha-initial.json");
    source
        .arc(&source_wt_a)
        .args([
            "replica",
            "bundle",
            "export",
            &change_a,
            "--output",
            initial_a.to_str().unwrap(),
        ])
        .assert()
        .success();

    let receiver = Repo::new();
    copy_objects(
        &source.root.join(".git/objects"),
        &receiver.root.join(".git/objects"),
    );
    git(
        &receiver.root,
        &["branch", "arc/alpha-unlanded", &original_a],
    );
    receiver
        .arc(&receiver.root)
        .args(["replica", "bundle", "import", initial_a.to_str().unwrap()])
        .assert()
        .success();

    // Receiver records an unlanded local rewrite for change A.
    let receiver_wt_a = receiver.home.join("wt-alpha-unlanded");
    git(
        &receiver.root,
        &[
            "worktree",
            "add",
            receiver_wt_a.to_str().unwrap(),
            "arc/alpha-unlanded",
        ],
    );
    receiver
        .arc(&receiver_wt_a)
        .args([
            "history",
            "rewrite",
            "trailers",
            "--from",
            &original_a,
            "--no-sign",
            "--append",
            "Planned-by: Local <local@example.invalid>",
        ])
        .assert()
        .success();
    let local_event_id = rewrite_event_id(&receiver);

    // Source records a contradicting rewrite for change A.
    source
        .arc(&source_wt_a)
        .args([
            "history",
            "rewrite",
            "trailers",
            "--from",
            &original_a,
            "--no-sign",
            "--append",
            "Planned-by: Replica <replica@example.invalid>",
        ])
        .assert()
        .success();
    let source_rewrite_event: serde_json::Value = {
        let path = repository_events(&source).into_iter().next().unwrap();
        serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
    };
    let incoming_event_id = source_rewrite_event["event_id"]
        .as_str()
        .unwrap()
        .to_string();

    // 1. Fresh export of unrelated change B omits change A's scoped rewrite event.
    let bundle_b = source.home.join("beta.json");
    source
        .arc(&source_wt_b)
        .args([
            "replica",
            "bundle",
            "export",
            &change_b,
            "--output",
            bundle_b.to_str().unwrap(),
        ])
        .assert()
        .success();
    let parsed_b: serde_json::Value =
        serde_json::from_slice(&fs::read(&bundle_b).unwrap()).unwrap();
    let exported_repo_events = parsed_b
        .get("repository_events")
        .and_then(|v| v.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    assert!(
        !exported_repo_events
            .iter()
            .any(|event| event["event_id"] == incoming_event_id),
        "export of unrelated change B should omit change A's scoped rewrite: {parsed_b}"
    );

    // 2. Even if a bundle for change B still carries the contradicting unrelated
    // rewrite event (e.g. from an older exporter), import skips it with a warning
    // rather than blocking change B.
    let mut legacy_b = parsed_b.clone();
    legacy_b["repository_events"] = serde_json::json!([source_rewrite_event]);
    let legacy_b_path = source.home.join("beta-legacy.json");
    fs::write(&legacy_b_path, json_file_bytes(&legacy_b)).unwrap();
    copy_objects(
        &source.root.join(".git/objects"),
        &receiver.root.join(".git/objects"),
    );

    let dry = stdout(receiver.arc(&receiver.root).args([
        "replica",
        "bundle",
        "import",
        legacy_b_path.to_str().unwrap(),
        "--dry-run",
    ]));
    assert!(
        dry.contains("skipped unrelated conflicting rewrite")
            && dry.contains(&incoming_event_id)
            && dry.contains(&local_event_id),
        "dry-run should warn about skipped unrelated rewrite:\n{dry}"
    );
    let imported = stdout(receiver.arc(&receiver.root).args([
        "replica",
        "bundle",
        "import",
        legacy_b_path.to_str().unwrap(),
    ]));
    assert!(
        imported.contains("skipped unrelated conflicting rewrite"),
        "import should warn about skipped unrelated rewrite:\n{imported}"
    );

    // Change B is present and readable, and receiver's repository ledger stays consistent.
    receiver
        .arc(&receiver.root)
        .args(["show", &change_b, "--json"])
        .assert()
        .success();
    let receiver_repo_events: Vec<String> = repository_events(&receiver)
        .into_iter()
        .map(|path| path.file_stem().unwrap().to_str().unwrap().to_string())
        .collect();
    assert!(receiver_repo_events.contains(&local_event_id));
    assert!(
        !receiver_repo_events.contains(&incoming_event_id),
        "skipped unrelated rewrite must not be written into receiver store"
    );
    let doctor = json_stdout(receiver.arc(&receiver.root).args(["doctor", "--json"]));
    assert_eq!(doctor["problems"], serde_json::json!([]), "{doctor}");
}

#[test]
fn import_refuses_conflict_connected_through_held_rewrite_chain() {
    let source = repo_with_gates();
    let (change, source_wt, commit_a) = change_with_patchset(&source, "chained-conflict");
    let bundle_path = source.home.join("chained.json");
    source
        .arc(&source_wt)
        .args([
            "replica",
            "bundle",
            "export",
            &change,
            "--output",
            bundle_path.to_str().unwrap(),
        ])
        .assert()
        .success();

    let receiver = Repo::new();
    copy_objects(
        &source.root.join(".git/objects"),
        &receiver.root.join(".git/objects"),
    );
    // Create synthetic successor commits B, C, D, E on receiver so `history rewrite` accepts them.
    let tree = git_out(
        &receiver.root,
        &["rev-parse", &format!("{commit_a}^{{tree}}")],
    );
    let parent = git_out(&receiver.root, &["rev-parse", &format!("{commit_a}^")]);
    let make_commit = |msg: &str| {
        git_out(
            &receiver.root,
            &["commit-tree", &tree, "-p", &parent, "-m", msg],
        )
    };
    let commit_b = make_commit("step B");
    let commit_c = make_commit("step C");
    let commit_d = make_commit("step D");
    let commit_e = make_commit("step E");

    // Held rewrite chain on receiver: A -> B, B -> C, C -> D.
    for (old, new, reason) in [
        (&commit_a, &commit_b, "held step 1"),
        (&commit_b, &commit_c, "held step 2"),
        (&commit_c, &commit_d, "held step 3"),
    ] {
        receiver
            .arc(&receiver.root)
            .args(["history", "rewrite", "--map", "-", "--reason", reason])
            .write_stdin(format!("{old} {new}\n"))
            .assert()
            .success();
    }

    // Incoming bundle cites A and carries C -> E (conflicting with held C -> D).
    let mut bundle: serde_json::Value =
        serde_json::from_slice(&fs::read(&bundle_path).unwrap()).unwrap();
    bundle["repository_events"] = serde_json::json!([{
        "schema_version": 7,
        "event_id": "01ZZZCHAINCONFLICT00000000",
        "repository_id": bundle["repository_id"],
        "change_id": "repository",
        "actor": "tester",
        "created_at": "2026-10-28T18:00:00Z",
        "event_type": "history-rewritten",
        "mapping": { commit_c.clone(): commit_e },
        "reason": "incoming conflicting step",
        "tool": "arc rewrite sign"
    }]);
    let modified = source.home.join("chained-conflict.json");
    fs::write(&modified, json_file_bytes(&bundle)).unwrap();

    for dry_run in [true, false] {
        let mut cmd = receiver.arc(&receiver.root);
        cmd.args(["replica", "bundle", "import", modified.to_str().unwrap()]);
        if dry_run {
            cmd.arg("--dry-run");
        }
        let out = cmd.output().unwrap();
        assert!(
            !out.status.success(),
            "conflict connected through held chain must refuse (dry_run={dry_run})"
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains(&commit_c) && stderr.contains("01ZZZCHAINCONFLICT00000000"),
            "refusal must name conflicting commit and incoming event:\n{stderr}"
        );
    }
}

#[test]
fn export_retains_rewrite_moving_target_branch_alongside_another_change() {
    let repo = repo_with_gates();
    let (change_a, wt_a, _) = change_with_patchset(&repo, "target-observer");
    let (_change_b, wt_b, commit_b) = change_with_patchset(&repo, "target-mover");

    // Fast-forward master to B's snapshotted commit.
    git(&repo.root, &["merge", "--ff-only", &commit_b]);

    // Rewrite B's commit on master with --include-shared so one event moves
    // refs/heads/master, refs/heads/arc/target-mover, and B's keep ref.
    repo.arc(&wt_b)
        .args([
            "history",
            "rewrite",
            "trailers",
            "--from",
            &commit_b,
            "--include-shared",
            "--no-sign",
            "--append",
            "Planned-by: Shared <shared@example.invalid>",
        ])
        .assert()
        .success();
    let shared_rewrite_id = rewrite_event_id(&repo);

    // Export change A: the rewrite moving master MUST remain in A's bundle.
    let bundle_a = repo.home.join("observer.json");
    repo.arc(&wt_a)
        .args([
            "replica",
            "bundle",
            "export",
            &change_a,
            "--output",
            bundle_a.to_str().unwrap(),
        ])
        .assert()
        .success();
    let parsed: serde_json::Value = serde_json::from_slice(&fs::read(&bundle_a).unwrap()).unwrap();
    let repo_events = parsed
        .get("repository_events")
        .and_then(|v| v.as_array())
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    assert!(
        repo_events
            .iter()
            .any(|event| event["event_id"] == shared_rewrite_id),
        "rewrite moving master must not be dropped from change A's export: {parsed}"
    );
}

#[test]
fn import_conflict_reports_unknown_landing_for_absent_incoming_successor() {
    let source = repo_with_gates();
    let (change, source_wt, original) = change_with_patchset(&source, "absent-incoming");
    let initial = source.home.join("absent-initial.json");
    source
        .arc(&source_wt)
        .args([
            "replica",
            "bundle",
            "export",
            &change,
            "--output",
            initial.to_str().unwrap(),
        ])
        .assert()
        .success();

    let receiver = Repo::new();
    copy_objects(
        &source.root.join(".git/objects"),
        &receiver.root.join(".git/objects"),
    );
    git(
        &receiver.root,
        &["branch", "arc/absent-incoming", &original],
    );
    receiver
        .arc(&receiver.root)
        .args(["replica", "bundle", "import", initial.to_str().unwrap()])
        .assert()
        .success();

    // Locally rewrite `original` and land the successor on master so the local
    // map's successor IS known-landed.
    let receiver_wt = receiver.home.join("wt-absent-incoming");
    git(
        &receiver.root,
        &[
            "worktree",
            "add",
            receiver_wt.to_str().unwrap(),
            "arc/absent-incoming",
        ],
    );
    receiver
        .arc(&receiver_wt)
        .args([
            "history",
            "rewrite",
            "trailers",
            "--from",
            &original,
            "--no-sign",
            "--append",
            "Planned-by: Landed <landed@example.invalid>",
        ])
        .assert()
        .success();
    let local_event_id = rewrite_event_id(&receiver);
    let landed_head = receiver.head(&receiver_wt);
    git(&receiver.root, &["merge", "--ff-only", &landed_head]);

    // Build a bundle carrying a relevant conflicting rewrite whose successor
    // object does not exist in receiver's Git object store.
    let absent_successor = "9999999999999999999999999999999999999999";
    let incoming_event_id = "01ZZZABSENTSUCCESSOR000000";
    let mut bundle: serde_json::Value =
        serde_json::from_slice(&fs::read(&initial).unwrap()).unwrap();
    bundle["objects"] = serde_json::json!([]);
    bundle["repository_events"] = serde_json::json!([{
        "schema_version": 7,
        "event_id": incoming_event_id,
        "repository_id": bundle["repository_id"],
        "change_id": "repository",
        "actor": "tester",
        "created_at": "2026-10-28T18:00:00Z",
        "event_type": "history-rewritten",
        "mapping": { original.clone(): absent_successor },
        "reason": "remote re-sign",
        "tool": "arc rewrite sign"
    }]);
    let conflict_bundle = source.home.join("absent-conflict.json");
    fs::write(&conflict_bundle, json_file_bytes(&bundle)).unwrap();

    let refusal = receiver
        .arc(&receiver.root)
        .args([
            "replica",
            "bundle",
            "import",
            conflict_bundle.to_str().unwrap(),
            "--dry-run",
        ])
        .output()
        .unwrap();
    assert!(!refusal.status.success());
    let stderr = String::from_utf8_lossy(&refusal.stderr);
    assert!(
        stderr.contains("successors landed"),
        "local landed map should be reported as landed:\n{stderr}"
    );
    assert!(
        stderr.contains("landing status unknown"),
        "incoming map with absent successor should report unknown landing status:\n{stderr}"
    );
    assert!(
        !stderr.contains("successors never landed"),
        "must not claim absent incoming successor never landed:\n{stderr}"
    );
    assert!(
        !stderr.contains(&format!("arc history withdraw {incoming_event_id}")),
        "must not recommend concrete withdraw for unknown incoming map:\n{stderr}"
    );
    assert!(
        !stderr.contains(&format!("arc history withdraw {local_event_id}")),
        "must not recommend concrete withdraw for known-landed local map:\n{stderr}"
    );
}

#[test]
fn import_refuses_conflicting_rewrite_on_delivery_target_branch() {
    let source = repo_with_gates();
    let (change, source_wt, _commit_a) = change_with_patchset(&source, "target-conflict");
    let bundle_path = source.home.join("target-conflict.json");
    source
        .arc(&source_wt)
        .args([
            "replica",
            "bundle",
            "export",
            &change,
            "--output",
            bundle_path.to_str().unwrap(),
        ])
        .assert()
        .success();

    let receiver = Repo::new();
    copy_objects(
        &source.root.join(".git/objects"),
        &receiver.root.join(".git/objects"),
    );

    // Create revisions E, F, G postdating the delivery's base and uncited by the delivery.
    let base = receiver.head(&receiver.root);
    let tree = git_out(&receiver.root, &["rev-parse", &format!("{base}^{{tree}}")]);
    let make_commit = |msg: &str| {
        git_out(
            &receiver.root,
            &["commit-tree", &tree, "-p", &base, "-m", msg],
        )
    };
    let commit_e = make_commit("target step E");
    let commit_f = make_commit("target step F");
    let commit_g = make_commit("target step G");

    // Hold E -> F locally on receiver.
    receiver
        .arc(&receiver.root)
        .args([
            "history",
            "rewrite",
            "--map",
            "-",
            "--reason",
            "local master rewrite",
        ])
        .write_stdin(format!("{commit_e} {commit_f}\n"))
        .assert()
        .success();

    // Give the incoming bundle a conflicting E -> G rewrite that moves refs/heads/master.
    let mut bundle: serde_json::Value =
        serde_json::from_slice(&fs::read(&bundle_path).unwrap()).unwrap();
    bundle["repository_events"] = serde_json::json!([{
        "schema_version": 7,
        "event_id": "01ZZZTARGETBRANCHCONFLICT0",
        "repository_id": bundle["repository_id"],
        "change_id": "repository",
        "actor": "tester",
        "created_at": "2026-10-28T18:00:00Z",
        "event_type": "history-rewritten",
        "mapping": { commit_e.clone(): commit_g.clone() },
        "reason": "incoming master rewrite",
        "tool": "arc rewrite sign",
        "refs": {
            "refs/heads/master": {
                "old": commit_e,
                "new": commit_g
            }
        }
    }]);
    let modified = source.home.join("target-conflict-bundle.json");
    fs::write(&modified, json_file_bytes(&bundle)).unwrap();

    for dry_run in [true, false] {
        let mut cmd = receiver.arc(&receiver.root);
        cmd.args(["replica", "bundle", "import", modified.to_str().unwrap()]);
        if dry_run {
            cmd.arg("--dry-run");
        }
        let out = cmd.output().unwrap();
        assert!(
            !out.status.success(),
            "conflicting target-branch rewrite must refuse (dry_run={dry_run}); stdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains(&commit_e) && stderr.contains("01ZZZTARGETBRANCHCONFLICT0"),
            "refusal must name conflicting target commit and event:\n{stderr}"
        );
    }
}

#[test]
fn chained_rewrite_conflict_recognizes_landed_final_successor() {
    let repo = Repo::new();
    let base = repo.head(&repo.root);
    let tree = git_out(&repo.root, &["rev-parse", &format!("{base}^{{tree}}")]);
    let make_commit =
        |msg: &str| git_out(&repo.root, &["commit-tree", &tree, "-p", &base, "-m", msg]);
    let commit_a = make_commit("sibling A");
    let commit_b = make_commit("sibling B");
    let commit_c = make_commit("sibling C");
    let commit_d = make_commit("sibling D");

    // Record A -> B, then B -> C, and fast-forward master to C.
    let first_out = stdout(
        repo.arc(&repo.root)
            .args([
                "history",
                "rewrite",
                "--map",
                "-",
                "--reason",
                "first hop A to B",
            ])
            .write_stdin(format!("{commit_a} {commit_b}\n")),
    );
    let first_event_id = first_out
        .lines()
        .find_map(|line| line.strip_prefix("event: "))
        .unwrap()
        .to_string();
    repo.arc(&repo.root)
        .args([
            "history",
            "rewrite",
            "--map",
            "-",
            "--reason",
            "second hop B to C",
        ])
        .write_stdin(format!("{commit_b} {commit_c}\n"))
        .assert()
        .success();
    git(&repo.root, &["merge", "--ff-only", &commit_c]);

    // Sanity check: A resolves to landed C.
    let resolved = stdout(repo.arc(&repo.root).args(["history", "resolve", &commit_a]));
    assert!(resolved.contains(&commit_c), "{resolved}");

    // Attempting to record conflicting A -> D must recognize that A -> B reaches
    // landed C through B -> C and must NOT advise withdrawing A -> B.
    let refusal = repo
        .arc(&repo.root)
        .args([
            "history",
            "rewrite",
            "--map",
            "-",
            "--reason",
            "conflicting A to D",
        ])
        .write_stdin(format!("{commit_a} {commit_d}\n"))
        .output()
        .unwrap();
    assert!(!refusal.status.success());
    let stderr = String::from_utf8_lossy(&refusal.stderr);
    assert!(
        stderr.contains("successors landed"),
        "chained rewrite reaching landed C should report successors landed:\n{stderr}"
    );
    assert!(
        !stderr.contains("successors never landed"),
        "must not claim chained landed rewrite never landed:\n{stderr}"
    );
    assert!(
        !stderr.contains(&format!("arc history withdraw {first_event_id}")),
        "must not recommend withdrawing A -> B when B -> C landed on master:\n{stderr}"
    );
}

#[test]
fn proven_namespaced_fetch_alias_admits_rewrite_and_rejects_ambiguous_unrelated_and_target() {
    // Positive cases: proven namespace-stripping tracking refspec and explicit
    // refs/remotes/<r>/agent/<branch> backed by proven branch-mapping refspec.
    let positive_cases: [(&str, &[&str], &str); 3] = [
        (
            "namespace-stripping tracking glob",
            &["+refs/heads/agent/*:refs/remotes/gak/*"],
            "refs/remotes/gak/arc/alpha",
        ),
        (
            "explicit namespaced tracking ref with local-head namespace glob",
            &[
                "+refs/heads/*:refs/remotes/gak/*",
                "+refs/heads/agent/*:refs/heads/*",
            ],
            "refs/remotes/gak/agent/arc/alpha",
        ),
        (
            "explicit namespaced tracking ref with exact local-head mapping",
            &[
                "+refs/heads/*:refs/remotes/gak/*",
                "+refs/heads/agent/arc/alpha:refs/heads/arc/alpha",
            ],
            "refs/remotes/gak/agent/arc/alpha",
        ),
    ];
    for (label, fetch, tracking) in positive_cases {
        for mode in ["sign", "trailers"] {
            for dry in [true, false] {
                let (repo, worktree, old) = change_fetched_through(&[], tracking);
                git(&worktree, &["remote", "remove", "origin"]);
                git(
                    &worktree,
                    &["remote", "add", "gak", repo.root.to_str().unwrap()],
                );
                git(&worktree, &["config", "--unset-all", "remote.gak.fetch"]);
                for line in fetch {
                    git(&worktree, &["config", "--add", "remote.gak.fetch", line]);
                }
                let mut command = if mode == "sign" {
                    let mut cmd = repo.arc(&worktree);
                    cmd.args(["history", "rewrite", "sign", "--no-sign"]);
                    cmd
                } else {
                    rewrite_trailers_from(&repo, &worktree, &old)
                };
                if dry {
                    command.arg("--dry-run");
                }
                command.assert().success();
                if !dry && mode == "trailers" {
                    assert_ne!(repo.head(&worktree), old, "{label} ({mode})");
                }
                assert_eq!(
                    git_out(&worktree, &["rev-parse", tracking]),
                    old,
                    "{label} ({mode}): tracking ref must remain untouched"
                );
            }
        }
    }

    // Negative controls: unproven tracking ref, ambiguous overlapping tracking
    // destination, competing namespaces, unrelated branch, and protected target.
    let negative_cases: [(&str, &[&str], &str); 5] = [
        (
            "unproven namespaced tracking ref under default glob alone",
            &["+refs/heads/*:refs/remotes/gak/*"],
            "refs/remotes/gak/agent/arc/alpha",
        ),
        (
            "ambiguous overlapping tracking destination",
            &[
                "+refs/heads/*:refs/remotes/gak/*",
                "+refs/heads/agent/*:refs/remotes/gak/*",
            ],
            "refs/remotes/gak/arc/alpha",
        ),
        (
            "ambiguous competing namespaces mapping to the same local branch",
            &[
                "+refs/heads/*:refs/remotes/gak/*",
                "+refs/heads/agent/*:refs/heads/*",
                "+refs/heads/bot/*:refs/heads/*",
            ],
            "refs/remotes/gak/agent/arc/alpha",
        ),
        (
            "unrelated branch under proven namespace refspec",
            &["+refs/heads/agent/*:refs/remotes/gak/*"],
            "refs/remotes/gak/arc/other",
        ),
        (
            "identity-preserving agent/*:refs/remotes/gak/agent/* without stripping",
            &["+refs/heads/agent/*:refs/remotes/gak/agent/*"],
            "refs/remotes/gak/agent/arc/alpha",
        ),
    ];
    for (label, fetch, tracking) in negative_cases {
        let (repo, worktree, old) = change_fetched_through(&[], tracking);
        git(&worktree, &["remote", "remove", "origin"]);
        git(
            &worktree,
            &["remote", "add", "gak", repo.root.to_str().unwrap()],
        );
        git(&worktree, &["config", "--unset-all", "remote.gak.fetch"]);
        for line in fetch {
            git(&worktree, &["config", "--add", "remote.gak.fetch", line]);
        }
        let before = ref_snapshot(&worktree);
        rewrite_trailers_from(&repo, &worktree, &old)
            .assert()
            .failure()
            .stderr(predicates::str::contains(tracking));
        assert_eq!(ref_snapshot(&worktree), before, "{label}");
        assert!(repository_events(&repo).is_empty(), "{label}");
        assert!(!intent_path(&repo).exists(), "{label}");
    }

    // Negative control: protected target ref under a proven namespace refspec
    // stays target-protected, both from a change branch and on the target itself.
    let target_tracking = "refs/remotes/gak/master";
    let (repo, worktree, _) = change_fetched_through(&[], target_tracking);
    git(&worktree, &["remote", "remove", "origin"]);
    git(
        &worktree,
        &["remote", "add", "gak", repo.root.to_str().unwrap()],
    );
    git(&worktree, &["config", "--unset-all", "remote.gak.fetch"]);
    git(
        &worktree,
        &[
            "config",
            "--add",
            "remote.gak.fetch",
            "+refs/heads/agent/*:refs/remotes/gak/*",
        ],
    );
    let target = repo.head(&repo.root);
    git(&worktree, &["update-ref", target_tracking, &target]);
    let before = ref_snapshot(&worktree);
    rewrite_trailers_from(&repo, &worktree, &target)
        .assert()
        .failure()
        .stderr(
            predicates::str::contains(target_tracking)
                .and(predicates::str::contains("target refs:"))
                .and(predicates::str::contains("refs/heads/master")),
        );
    assert_eq!(ref_snapshot(&worktree), before);
    // Also refuse on master itself (protected target branch).
    let master_before = ref_snapshot(&repo.root);
    repo.arc(&repo.root)
        .args([
            "history",
            "rewrite",
            "trailers",
            "--from",
            &target,
            "--no-sign",
            "--append",
            "Planned-by: Planner <planner@example.invalid>",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains(target_tracking));
    assert_eq!(ref_snapshot(&repo.root), master_before);
}
