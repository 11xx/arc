//! One commit for a receiver that takes one.
//!
//! A squash is a new head, not an edit of an old one: evidence and verdicts
//! bound to the earlier heads stay where they were, and the single commit is
//! recorded as a patchset that is gated and reviewed like any other.

use crate::commands::Ctx;
use crate::gitio;
use crate::model::Payload;
use crate::perf::Counted;
use anyhow::{bail, Context, Result};
use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;

#[allow(clippy::too_many_arguments)]
pub(super) fn squash_for_snapshot(
    ctx: &Ctx,
    reference: &str,
    message: &str,
    brief_version: Option<usize>,
    contributors: Option<Vec<String>>,
    solo: bool,
    journal_refs: Vec<String>,
    thread: Option<String>,
) -> Result<String> {
    let message = message.trim();
    if message.is_empty() {
        bail!("--message must name the single commit");
    }
    let has_explicit_contributors = contributors.is_some() || solo;
    let store = ctx.store()?;
    let change_id = store.resolve_change(reference)?;
    let request = super::review::SnapshotRequest::validate(
        ctx,
        &store,
        &change_id,
        contributors,
        solo,
        &journal_refs,
        thread,
    )?;
    // Held from the claim check until the patchset is recorded: a claim taken
    // while the commit is made would otherwise refuse the patchset after the
    // branch has moved.
    let transition = store.lock_transition(&change_id)?;
    let st = store.state(&change_id)?;
    ensure_patchset_allowed(&st)?;
    let worktree = require_clean_worktree(&ctx.cwd, &st.branch)?;
    let (base, merge_base, head, range, count) = branch_range(&ctx.cwd, &st)?;
    let explicit_base = (base != merge_base).then(|| base.clone());
    let base_label = if explicit_base.is_some() {
        crate::render::short_sha(&base)
    } else {
        st.target_branch.clone()
    };
    let merges = gitio::git(&ctx.cwd, &["rev-list", "--merges", &range])?;
    if !merges.trim().is_empty() {
        let first = merges.lines().next().unwrap_or_default().trim();
        bail!(
            "{} contains merge commit {} in {range}; run `arc rebase {}` first because squashing onto the recorded base would fold target content into the diff",
            st.branch,
            crate::render::short_sha(first),
            change_id
        );
    }
    if count == 0 {
        bail!("{} adds no commit to {base_label}", st.branch);
    }
    if count == 1 {
        let existing = gitio::git(&ctx.cwd, &["log", "-1", "--format=%B", &head])?;
        if existing.trim() == message {
            return super::review::snapshot_holding(
                ctx,
                &store,
                &change_id,
                &transition,
                explicit_base,
                brief_version,
                request,
            );
        }
    }
    // The single commit is recorded as a patchset, so a claim that would
    // refuse that recording refuses the squash while the branch is untouched.
    super::review::ensure_attribution_over_claim(
        ctx,
        &st,
        has_explicit_contributors,
        chrono::Utc::now(),
    )?;
    let dropped = missing_trailers(&ctx.cwd, &range, message)?;
    if !dropped.is_empty() {
        eprintln!(
            "note: squashed commits carried trailer lines absent from --message: {}",
            dropped.join("; ")
        );
    }
    let squashed = rewrite_single_commit(&ctx.cwd, &worktree, &st.branch, &base, &head, message)?;
    match super::review::snapshot_holding(
        ctx,
        &store,
        &change_id,
        &transition,
        explicit_base,
        brief_version,
        request,
    ) {
        Ok(patchset_id) => {
            println!(
                "squashed: {count} commits since {base_label} into {squashed} (the tree of {head})"
            );
            Ok(patchset_id)
        }
        Err(error) => {
            restore_tracked_state(&worktree, &head)?;
            Err(error).context(
                "recording the squashed patchset failed; restored the original head, index, and tracked files; untracked files are retained",
            )
        }
    }
}

fn ensure_patchset_allowed(st: &crate::state::ChangeState) -> Result<()> {
    // A squash ends in a patchset, so the phase authority is asked about that
    // patchset before the branch moves rather than after.
    super::ensure_append_allowed(
        st,
        &Payload::PatchsetAdded {
            replayed_identical_from: None,
            budget_raise_ids: Vec::new(),
            patchset_id: String::new(),
            base: String::new(),
            head: String::new(),
            merge_base: None,
            brief_ref: None,
            author_name: None,
            author_email: None,
            committer_name: None,
            committer_email: None,
            contributors: Vec::new(),
            inherited_authors: Vec::new(),
            claim_id: None,
            claim_actor: None,
            journal_refs: Vec::new(),
            thread: None,
            candidate: None,
            rebase_started_at: None,
            footprint: None,
        },
    )
}

fn require_clean_worktree(cwd: &Path, branch: &str) -> Result<PathBuf> {
    let worktree = gitio::worktree_for_branch(cwd, branch)?.with_context(|| {
        format!("no worktree has {branch} checked out; squash runs in the checkout that holds it")
    })?;
    if !gitio::is_clean(&worktree)? {
        bail!(
            "{} has uncommitted changes; commit or remove them before squashing",
            worktree.display()
        );
    }
    Ok(worktree)
}

fn branch_range(
    cwd: &Path,
    st: &crate::state::ChangeState,
) -> Result<(String, String, String, String, usize)> {
    let target_head = gitio::branch_head(cwd, &st.target_branch)?;
    let head = gitio::branch_head(cwd, &st.branch)?;
    let merge_base = gitio::merge_base(cwd, &target_head, &head)?;
    let base = super::review::stacked_floor_base(cwd, st, &merge_base, &head)?;
    let range = format!("{base}..{head}");
    let count = gitio::git(cwd, &["rev-list", "--count", &range])?
        .trim()
        .parse::<usize>()
        .context("git rev-list --count answered something other than a number")?;
    Ok((base, merge_base, head, range, count))
}

fn missing_trailers(cwd: &Path, range: &str, message: &str) -> Result<Vec<String>> {
    let existing_raw = gitio::git(
        cwd,
        &["log", "--reverse", "--format=%(trailers:unfold)", range],
    )?;
    let existing_lines: Vec<String> = existing_raw
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect();
    if existing_lines.is_empty() {
        return Ok(Vec::new());
    }
    let mut present: BTreeSet<String> = message
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect();
    let mut child = gitio::git_command()
        .args(["interpret-trailers", "--parse"])
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("cannot run git interpret-trailers --parse")?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(message.as_bytes());
        if !message.ends_with('\n') {
            let _ = stdin.write_all(b"\n");
        }
    }
    let parsed = child
        .wait_with_output()
        .context("cannot read git interpret-trailers --parse output")?;
    if parsed.status.success() {
        for line in String::from_utf8_lossy(&parsed.stdout).lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                present.insert(trimmed.to_string());
            }
        }
    }
    let mut seen = BTreeSet::new();
    let mut dropped = Vec::new();
    for line in existing_lines {
        if !present.contains(&line) && seen.insert(line.clone()) {
            dropped.push(line);
        }
    }
    Ok(dropped)
}

fn rewrite_single_commit(
    cwd: &Path,
    worktree: &Path,
    branch: &str,
    base: &str,
    head: &str,
    message: &str,
) -> Result<String> {
    let tree = tree_of(cwd, head)?;

    // The checkout moves with the branch, so the commit is made there, with
    // the repository's own signing and hook configuration.
    gitio::git(worktree, &["reset", "--soft", base])?;
    if let Err(error) = gitio::git(worktree, &["commit", "-m", message]) {
        restore_tracked_state(worktree, head)?;
        return Err(error).context(
            "the single commit failed; restored the original head, index, and tracked files; untracked files are retained",
        );
    }
    let squashed = gitio::fresh_read(|| gitio::branch_head(cwd, branch))?;
    let squashed_tree = tree_of(cwd, &squashed)?;
    let tracked_dirt = gitio::git(worktree, &["status", "--porcelain", "--untracked-files=no"])?;
    if squashed_tree != tree || !tracked_dirt.is_empty() {
        restore_tracked_state(worktree, head)?;
        bail!("the single commit or tracked files differ from {head}; restored the original head, index, and tracked files; untracked files are retained");
    }
    Ok(squashed)
}

fn restore_tracked_state(worktree: &std::path::Path, head: &str) -> Result<()> {
    gitio::git(worktree, &["reset", "--mixed", head])?;
    preserve_obstructions(worktree, head)?;
    gitio::git(
        worktree,
        &["restore", "--source", head, "--worktree", "--", "."],
    )?;
    Ok(())
}

fn preserve_obstructions(worktree: &Path, head: &str) -> Result<()> {
    let output = gitio::git_command()
        .args(["ls-tree", "-r", "-z", head])
        .current_dir(worktree)
        .counted_output()
        .context("cannot list the original squash tree")?;
    if !output.status.success() {
        bail!(
            "cannot list the original squash tree: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let mut obstructions = BTreeSet::<PathBuf>::new();
    for entry in output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
    {
        let separator = entry
            .iter()
            .position(|byte| *byte == b'\t')
            .context("malformed Git tree entry")?;
        let metadata = std::str::from_utf8(&entry[..separator])?;
        if metadata.split_whitespace().nth(1) != Some("blob") {
            continue;
        }
        #[cfg(unix)]
        let path = {
            use std::os::unix::ffi::OsStrExt;
            Path::new(std::ffi::OsStr::from_bytes(&entry[separator + 1..]))
        };
        #[cfg(not(unix))]
        let path = Path::new(
            std::str::from_utf8(&entry[separator + 1..])
                .context("cannot represent the original squash path")?,
        );
        let mut relative = PathBuf::new();
        for component in path.components() {
            if !matches!(component, Component::Normal(_)) {
                bail!("cannot safely restore squash path {path:?}");
            }
            relative.push(component);
            let metadata = match fs::symlink_metadata(worktree.join(&relative)) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
                Err(error) => return Err(error).context("cannot inspect squash restoration paths"),
            };
            let obstructs = if relative == path {
                metadata.is_dir()
            } else {
                !metadata.is_dir()
            };
            if obstructs {
                if !obstructions.iter().any(|saved| relative.starts_with(saved)) {
                    obstructions.retain(|saved| !saved.starts_with(&relative));
                    obstructions.insert(relative);
                }
                break;
            }
        }
    }
    if obstructions.is_empty() {
        return Ok(());
    }
    let root = gitio::common_dir(worktree)?.join("arc/squash-recovery");
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&root)?;
    let saved = root.join(crate::ids::new_identifier());
    builder.recursive(false).create(&saved)?;
    eprintln!(
        "squash recovery: preserving obstructing paths under {}",
        saved.display()
    );
    for relative in obstructions {
        let destination = saved.join(&relative);
        builder.recursive(true).create(
            destination
                .parent()
                .context("recovery path has no parent")?,
        )?;
        fs::rename(worktree.join(&relative), &destination).with_context(|| {
            format!(
                "cannot preserve {} at {}",
                relative.display(),
                destination.display()
            )
        })?;
    }
    Ok(())
}

fn tree_of(cwd: &std::path::Path, commit: &str) -> Result<String> {
    Ok(gitio::git(
        cwd,
        &["rev-parse", "--verify", &format!("{commit}^{{tree}}")],
    )?
    .trim()
    .to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Event, Payload};
    use chrono::Utc;

    fn init_repo(dir: &Path) {
        gitio::git(dir, &["init", "-q", "-b", "master"]).unwrap();
        gitio::git(dir, &["config", "user.name", "Test"]).unwrap();
        gitio::git(dir, &["config", "user.email", "test@example.com"]).unwrap();
    }

    fn commit_file(dir: &Path, name: &str, body: &str, msg: &str) -> String {
        fs::write(dir.join(name), body).unwrap();
        gitio::git(dir, &["add", name]).unwrap();
        gitio::git(dir, &["commit", "-q", "-m", msg]).unwrap();
        gitio::git(dir, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string()
    }

    fn state_with_base(
        branch: &str,
        base: &str,
        patchsets: &[(&str, &str, bool)],
    ) -> crate::state::ChangeState {
        let make_event = |payload: Payload| Event {
            schema_version: crate::model::SCHEMA_VERSION,
            event_id: crate::ids::new_identifier(),
            repository_id: "repo".to_string(),
            change_id: "chg-child".to_string(),
            created_at: Utc::now(),
            actor: "Test <test@example.com>".to_string(),
            actor_source: Some(crate::model::ActorSource::Flag),
            operator: None,
            on_behalf_of: None,
            harness: None,
            session: None,
            model: None,
            model_provenance: Default::default(),
            session_link: None,
            session_resolution: None,
            session_resolution_reason: None,
            invocation_id: None,
            invocation_elapsed_ms: None,
            invocation_gated_ms: None,
            payload,
        };
        let opened: Payload = serde_json::from_value(serde_json::json!({
            "event_type": "change-opened",
            "slug": "child",
            "title": "Child",
            "profile": "default",
            "target_branch": "master",
            "branch": branch,
            "base": base,
        }))
        .unwrap();
        let mut events = vec![make_event(opened)];
        for (index, (ps_base, ps_head, rebased)) in patchsets.iter().enumerate() {
            let mut ps = serde_json::json!({
                "event_type": "patchset-added",
                "patchset_id": format!("ps-{:02}", index + 1),
                "base": ps_base,
                "head": ps_head,
            });
            if *rebased {
                ps["rebase_started_at"] = "2026-01-01T00:00:00Z".into();
            }
            events.push(make_event(serde_json::from_value(ps).unwrap()));
        }
        crate::state::reduce(&events).unwrap()
    }

    #[test]
    fn branch_range_preserves_stacked_opening_and_rebased_parent_base() {
        let dir = tempfile::tempdir().unwrap();
        init_repo(dir.path());
        let master = commit_file(dir.path(), "base.txt", "base\n", "chore: root");

        // Parent branch adds two commits above master.
        gitio::git(dir.path(), &["checkout", "-q", "-b", "arc/parent"]).unwrap();
        let _parent_c1 = commit_file(dir.path(), "p1.txt", "p1\n", "feat: parent 1");
        let parent_head = commit_file(dir.path(), "p2.txt", "p2\n", "feat: parent 2");

        // Stacked child branch adds two commits above parent_head.
        gitio::git(dir.path(), &["checkout", "-q", "-b", "arc/child"]).unwrap();
        let _child_c1 = commit_file(dir.path(), "c1.txt", "c1\n", "feat: child 1");
        let child_head = commit_file(dir.path(), "c2.txt", "c2\n", "feat: child 2");

        // 1. Stacked opening base (`st.base == parent_head`) must be preserved as
        // the squash floor rather than flattening back to `master`.
        let st_open = state_with_base("arc/child", &parent_head, &[]);
        let (base, merge_base, head, range, count) = branch_range(dir.path(), &st_open).unwrap();
        assert_eq!(merge_base, master);
        assert_eq!(base, parent_head);
        assert_eq!(head, child_head);
        assert_eq!(range, format!("{parent_head}..{child_head}"));
        assert_eq!(count, 2);

        // Squashing with that base collapses only the 2 child commits and keeps
        // both parent commits intact below it.
        let squashed = rewrite_single_commit(
            dir.path(),
            dir.path(),
            "arc/child",
            &base,
            &head,
            "feat: child combined",
        )
        .unwrap();
        let parent_of_squashed = gitio::git(dir.path(), &["rev-parse", &format!("{squashed}^")])
            .unwrap()
            .trim()
            .to_string();
        assert_eq!(parent_of_squashed, parent_head);
        assert_eq!(
            gitio::git(
                dir.path(),
                &["rev-list", "--count", &format!("{master}..{squashed}")]
            )
            .unwrap()
            .trim(),
            "3"
        );

        // 2. When a child was stacked-rebased onto a newer parent commit recorded
        // on `latest_patchset.base`, that newer floor takes precedence over the
        // older opening `st.base`.
        let st_rebased = state_with_base("arc/child", &master, &[(&parent_head, &squashed, true)]);
        let (rebased_base, _, _, _, rebased_count) = branch_range(dir.path(), &st_rebased).unwrap();
        assert_eq!(rebased_base, parent_head);
        assert_eq!(rebased_count, 1);

        // A base named for one later patchset leaves the recorded parent alone.
        let st_named = state_with_base(
            "arc/child",
            &master,
            &[
                (&parent_head, &squashed, true),
                (&squashed, &squashed, false),
            ],
        );
        let (named_base, _, _, _, _) = branch_range(dir.path(), &st_named).unwrap();
        assert_eq!(named_base, parent_head);

        // 3. Non-stacked change (opened at master) uses master as base.
        gitio::git(dir.path(), &["checkout", "-q", "-b", "arc/plain", "master"]).unwrap();
        let plain_c1 = commit_file(dir.path(), "a.txt", "a\n", "feat: plain 1");
        let plain_head = commit_file(dir.path(), "b.txt", "b\n", "feat: plain 2");
        let st_plain = state_with_base("arc/plain", &master, &[]);
        let (plain_base, plain_mb, plain_h, _, plain_count) =
            branch_range(dir.path(), &st_plain).unwrap();
        assert_eq!(plain_base, master);
        assert_eq!(plain_mb, master);
        assert_eq!(plain_h, plain_head);
        assert_eq!(plain_count, 2);

        // 4. A base named for one patchset is not a stacked parent. The change's
        // own first commit stays in the range of every later patchset.
        let st_named = state_with_base("arc/plain", &master, &[(&plain_c1, &plain_head, false)]);
        let (named_base, _, _, _, named_count) = branch_range(dir.path(), &st_named).unwrap();
        assert_eq!(named_base, master);
        assert_eq!(named_count, 2);
    }
}
