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

pub fn squash(
    ctx: &Ctx,
    reference: &str,
    message: &str,
    contributors: Option<Vec<String>>,
    solo: bool,
) -> Result<()> {
    let message = message.trim();
    if message.is_empty() {
        bail!("--message must name the single commit");
    }
    let requested_contributors = super::review::contributor_declaration(ctx, contributors, solo)?;
    let store = ctx.store()?;
    let change_id = store.resolve_change(reference)?;
    // Held from the claim check until the patchset is recorded: a claim taken
    // while the commit is made would otherwise refuse the patchset after the
    // branch has moved.
    let transition = store.lock_transition(&change_id)?;
    let st = store.state(&change_id)?;
    ensure_patchset_allowed(&st)?;
    let worktree = require_clean_worktree(&ctx.cwd, &st.branch)?;
    let (base, head, range, count) = branch_range(&ctx.cwd, &st)?;
    match count {
        0 => bail!("{} adds no commit to {}", st.branch, st.target_branch),
        1 => {
            println!("{}: already one commit on {}", change_id, st.target_branch);
            return Ok(());
        }
        _ => {}
    }
    // The single commit is recorded as a patchset, so a claim that would
    // refuse that recording refuses the squash while the branch is untouched.
    super::review::ensure_attribution_over_claim(
        ctx,
        &st,
        requested_contributors.is_some(),
        chrono::Utc::now(),
    )?;
    let _ = range;
    let squashed = rewrite_single_commit(&ctx.cwd, &worktree, &st.branch, &base, &head, message)?;
    println!(
        "squashed: {count} commits since {} into {squashed} (the tree of {head})",
        st.target_branch
    );
    super::review::snapshot_holding(
        ctx,
        &store,
        &change_id,
        &transition,
        None,
        None,
        super::review::SnapshotRequest::attributed(requested_contributors),
    )
    .map(drop)
}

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
    let (base, head, range, count) = branch_range(&ctx.cwd, &st)?;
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
        bail!("{} adds no commit to {}", st.branch, st.target_branch);
    }
    if count == 1 {
        let existing = gitio::git(&ctx.cwd, &["log", "-1", "--format=%B", &head])?;
        if existing.trim() == message {
            return super::review::snapshot_holding(
                ctx,
                &store,
                &change_id,
                &transition,
                None,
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
    println!(
        "squashed: {count} commits since {} into {squashed} (the tree of {head})",
        st.target_branch
    );
    super::review::snapshot_holding(
        ctx,
        &store,
        &change_id,
        &transition,
        None,
        brief_version,
        request,
    )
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
) -> Result<(String, String, String, usize)> {
    let target_head = gitio::branch_head(cwd, &st.target_branch)?;
    let head = gitio::branch_head(cwd, &st.branch)?;
    let base = gitio::merge_base(cwd, &target_head, &head)?;
    let range = format!("{base}..{head}");
    let count = gitio::git(cwd, &["rev-list", "--count", &range])?
        .trim()
        .parse::<usize>()
        .context("git rev-list --count answered something other than a number")?;
    Ok((base, head, range, count))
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
