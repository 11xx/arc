//! Release a landed or abandoned checkout only after accounting for all local content.

use super::*;
use crate::operation_println as println;

/// Shared I10 worktree cleanup guard used by both integration cleanup and
/// `arc close --cleanup`. Returns `Ok(true)` when branch cleanup may proceed,
/// or `Ok(false)` when removing a clean owned worktree failed.
fn cleanup_worktree_if_safe(
    ctx: &Ctx,
    st: &ChangeState,
    target: &Path,
    checkout: &Path,
    style: &CleanupStyle,
    label: &str,
) -> Result<bool> {
    if let Some(wt_path) = &st.worktree {
        let path = PathBuf::from(wt_path);
        if let Ok(meta) = std::fs::symlink_metadata(&path) {
            let reason = if !st.worktree_created {
                if st.checkout_host.as_deref() == Some("t3") {
                    Some("host-owned (t3); settling the T3 thread releases it".to_string())
                } else {
                    Some("not created by arc".to_string())
                }
            } else if meta.file_type().is_symlink() {
                Some(
                    "the recorded path is a symlink, so its contents are not inspected".to_string(),
                )
            } else {
                let canonical_path = path.canonicalize()?;
                if canonical_path == gitio::toplevel(checkout)?.canonicalize()?
                    || canonical_path == target.canonicalize()?
                {
                    Some("is the integration checkout".to_string())
                } else if let Some(prefix) = ctx.excluded_by_sandbox(&path)? {
                    Some(format!("outside the sandbox at {}", prefix.display()))
                } else if !gitio::worktree_inventory(target)?.iter().any(|entry| {
                    !entry.prunable
                        && entry.branch.as_deref() == Some(st.branch.as_str())
                        && entry.path.canonicalize().ok().as_ref() == Some(&canonical_path)
                }) || !gitio::worktree_owner_matches(
                    &path,
                    &st.change_id,
                    st.worktree_owner_token.as_deref(),
                ) {
                    Some("ownership cannot be established".to_string())
                } else {
                    let (content, artifacts) =
                        cleanup_local_content(&path, &style.disposable, style.discard)?;
                    if let Some(content) = content {
                        Some(format!("holds local content not in the branch: {content}"))
                    } else {
                        if let Err(error) =
                            worktree_removal::remove(target, &path, &st.branch, false)
                        {
                            eprintln!(
                                "warning: {label} recorded; cleanup worktree {wt_path} failed: {error:#}"
                            );
                            println!(
                                "skipped branch deletion for {}: worktree removal failed",
                                st.branch
                            );
                            return Ok(false);
                        }
                        for artifact in artifacts {
                            println!("discarded {} ({})", artifact.path, artifact.identified_by);
                        }
                        println!("removed worktree {wt_path}");
                        None
                    }
                }
            };
            if let Some(reason) = reason {
                println!("kept worktree {wt_path}: {reason}");
            }
        }
    }
    Ok(true)
}

fn delete_branch(target: &Path, branch: &str, force: bool, label: &str) {
    let flag = if force { "-D" } else { "-d" };
    match gitio::git(target, &["branch", flag, branch]) {
        Ok(_) => println!("deleted branch {branch}"),
        Err(error) => {
            let message = format!("{error:#}")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            eprintln!("warning: {label} recorded; cleanup branch {branch} failed: {message}");
            println!("kept branch {branch}: Git refused: {message}");
        }
    }
}

pub(super) fn cleanup_integrated_change(
    ctx: &Ctx,
    st: &ChangeState,
    target: &Path,
    checkout: &Path,
    style: &CleanupStyle,
) -> Result<()> {
    // A slot's checkout and branch belong to the slot's release, which
    // detaches the checkout and deletes the merged branch.
    if let Some(record) = &st.slot {
        println!("kept slot checkout {}", record.path);
        return Ok(());
    }
    if !cleanup_worktree_if_safe(ctx, st, target, checkout, style, "integration")? {
        return Ok(());
    }
    if let Some(path) = gitio::worktree_for_branch(target, &st.branch)? {
        println!(
            "kept branch {}: checked out in kept worktree {}",
            st.branch,
            path.display()
        );
    } else if st.branch_created == Some(false) {
        println!("kept branch {}: not created by arc", st.branch);
    } else {
        delete_branch(target, &st.branch, false, "integration");
    }
    Ok(())
}

/// Clean up an abandoned or superseded change under the I10 safety guards.
/// An unmerged branch is force-deleted only when arc created it and its tip
/// matches `base` or a recorded patchset head so unrecorded commits survive.
pub(super) fn cleanup_abandoned_change(
    ctx: &Ctx,
    st: &ChangeState,
    target: &Path,
    checkout: &Path,
    style: &CleanupStyle,
) -> Result<()> {
    if let Some(record) = &st.slot {
        println!("kept slot checkout {}", record.path);
    } else if !cleanup_worktree_if_safe(ctx, st, target, checkout, style, "closure")? {
        return Ok(());
    }
    if let Some(path) = gitio::worktree_for_branch(target, &st.branch)? {
        println!(
            "kept branch {}: checked out in kept worktree {}",
            st.branch,
            path.display()
        );
    } else if st.branch_created == Some(false) {
        println!("kept branch {}: not created by arc", st.branch);
    } else if !gitio::branch_exists(target, &st.branch) {
        return Ok(());
    } else if gitio::is_ancestor(target, &st.branch, &st.target_branch).unwrap_or(false) {
        delete_branch(target, &st.branch, false, "closure");
    } else if st.branch_created == Some(true) {
        match gitio::branch_head(target, &st.branch) {
            Ok(head) => {
                let recorded = head == st.base || st.patchsets.iter().any(|p| p.head == head);
                if recorded {
                    delete_branch(target, &st.branch, true, "closure");
                } else {
                    println!(
                        "kept branch {}: holds commits beyond recorded patchsets; delete manually with git branch -D {}",
                        st.branch, st.branch
                    );
                }
            }
            Err(error) => {
                let message = format!("{error:#}")
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                println!("kept branch {}: cannot inspect tip: {message}", st.branch);
            }
        }
    } else {
        println!(
            "kept branch {}: branch creation authority not recorded; delete manually with git branch -D {}",
            st.branch, st.branch
        );
    }
    Ok(())
}

/// Only the regular ignore file written by the spool may occupy an unused outbox.
fn unused_outbox_metadata(checkout: &Path) -> Result<bool> {
    if !crate::journal::outbox_emptied_by_arc(checkout)? {
        return Ok(false);
    }
    let outbox = checkout.join(".arc/outbox");
    let Ok(metadata) = std::fs::symlink_metadata(&outbox) else {
        return Ok(false);
    };
    if !metadata.is_dir() {
        return Ok(false);
    }
    let entries = std::fs::read_dir(&outbox)?.collect::<std::io::Result<Vec<_>>>()?;
    if entries.len() != 1 || entries[0].file_name() != ".gitignore" {
        return Ok(false);
    }
    let ignore = &entries[0];
    Ok(ignore.file_type()?.is_file() && std::fs::read(ignore.path())? == b"*\n")
}

/// Cleanup reads Git content without configuration shortcuts.
fn cleanup_git(checkout: &Path, args: &[&str]) -> Result<String> {
    let mut command = vec![
        "--work-tree",
        checkout
            .to_str()
            .context("cleanup checkout path is not UTF-8")?,
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.untrackedCache=false",
        "-c",
        "status.showUntrackedFiles=all",
        "-c",
        "core.ignoreStat=false",
        "-c",
        "core.fileMode=true",
        "-c",
        "core.symlinks=true",
        "-c",
        "core.ignoreCase=false",
        "-c",
        "core.trustCtime=true",
        "-c",
        "core.checkStat=default",
    ];
    command.extend_from_slice(args);
    gitio::git(checkout, &command)
}

fn cleanup_status(checkout: &Path, untracked: &str) -> Result<String> {
    cleanup_git(
        checkout,
        &[
            "status",
            "--porcelain",
            "-z",
            "--ignored=traditional",
            "--ignore-submodules=none",
            untracked,
        ],
    )
}

/// Inspect the checkout tree independently of Git status, without following symlinks.
fn cleanup_nested_repositories(checkout: &Path) -> Result<Vec<String>> {
    // A root that is not a real directory cannot be inspected, so it is never
    // reported clean.
    if !std::fs::symlink_metadata(checkout)
        .with_context(|| format!("cannot inspect {}", checkout.display()))?
        .is_dir()
    {
        bail!("{} is not a directory", checkout.display());
    }
    let mut pending = vec![checkout.to_path_buf()];
    let mut repositories = Vec::new();
    while let Some(directory) = pending.pop() {
        if !std::fs::symlink_metadata(&directory)
            .with_context(|| format!("cannot inspect {}", directory.display()))?
            .is_dir()
        {
            continue;
        }
        let mut children = Vec::new();
        let mut checkout_marker = false;
        let mut head = false;
        let mut objects = false;
        let mut refs = false;
        for entry in std::fs::read_dir(&directory)
            .with_context(|| format!("cannot read {}", directory.display()))?
        {
            let entry = entry
                .with_context(|| format!("cannot read an entry in {}", directory.display()))?;
            let kind = entry
                .file_type()
                .with_context(|| format!("cannot inspect {}", entry.path().display()))?;
            if directory == checkout && entry.file_name() == ".git" && kind.is_file() {
                continue;
            }
            match entry.file_name().to_str() {
                Some(".git") => checkout_marker = true,
                Some("HEAD") => head = kind.is_file() || kind.is_symlink(),
                Some("objects") => objects = kind.is_dir() || kind.is_symlink(),
                Some("refs") => refs = kind.is_dir() || kind.is_symlink(),
                _ => {}
            }
            if kind.is_dir() {
                children.push(entry.path());
            }
        }
        if checkout_marker || head && objects && refs {
            let relative = directory.strip_prefix(checkout)?;
            repositories.push(if relative.as_os_str().is_empty() {
                ".".to_string()
            } else {
                relative.to_string_lossy().into_owned()
            });
        }
        pending.extend(children);
    }
    Ok(repositories)
}

fn cleanup_local_content(
    checkout: &Path,
    rules: &[crate::artifacts::Rule],
    discard: crate::style::Discard,
) -> Result<(Option<String>, Vec<crate::artifacts::Artifact>)> {
    let mut paths = match cleanup_nested_repositories(checkout) {
        Ok(repositories) => repositories
            .into_iter()
            .map(|path| format!("{path} (nested Git repository)"))
            .collect::<Vec<_>>(),
        Err(error) => vec![format!("repository scan failed: {error:#}")],
    };
    let flagged = cleanup_git(checkout, &["ls-files", "-v", "-z"])?;
    paths.extend(
        flagged
            .split('\0')
            .filter(|entry| {
                entry
                    .as_bytes()
                    .first()
                    .is_some_and(|tag| *tag == b'S' || tag.is_ascii_lowercase())
            })
            .filter_map(|entry| entry.get(2..))
            .map(str::to_string),
    );
    let status = cleanup_status(checkout, "--untracked-files=all")?;
    let ignored = cleanup_status(checkout, "--untracked-files=normal")?;
    let ignored_entries = ignored
        .split('\0')
        .filter(|entry| entry.starts_with("!! "))
        .map(str::to_string)
        .collect::<Vec<_>>();
    let mut artifacts = crate::artifacts::recognize(checkout, &ignored_entries, rules);
    let unused_outbox = unused_outbox_metadata(checkout)?;
    let collapsed_outbox = unused_outbox
        && status
            .split('\0')
            .filter_map(|entry| entry.strip_prefix("!! .arc/"))
            .eq(std::iter::once("outbox/.gitignore"));
    let mut entries = status.split('\0').filter(|entry| !entry.is_empty());
    while let Some(entry) = entries.next() {
        if let Some(path) = entry.get(3..) {
            let metadata = unused_outbox
                && matches!(&entry[..2], "??" | "!!")
                && matches!(path, ".arc/outbox/" | ".arc/outbox/.gitignore");
            if !metadata && !entry.starts_with("!! ") {
                paths.push(path.to_string());
            }
        }
        if entry
            .as_bytes()
            .get(..2)
            .is_some_and(|tag| tag.contains(&b'R') || tag.contains(&b'C'))
        {
            if let Some(source) = entries.next() {
                paths.push(source.to_string());
            }
        }
    }
    for entry in ignored_entries {
        let path = &entry[3..];
        let metadata = (unused_outbox && matches!(path, ".arc/outbox/" | ".arc/outbox/.gitignore"))
            || (collapsed_outbox && path == ".arc/");
        if metadata {
            continue;
        }
        let arc_content = path == ".arc" || path.starts_with(".arc/");
        let recognized = artifacts.iter().any(|artifact| artifact.path == path);
        if arc_content || !recognized && discard == crate::style::Discard::Artifacts {
            paths.push(path.to_string());
        } else if !recognized {
            artifacts.push(crate::artifacts::Artifact {
                path: path.to_string(),
                identified_by: "ignored; integration.discard = ignored".to_string(),
            });
        }
    }
    paths.sort();
    paths.dedup();
    if paths.is_empty() {
        return Ok((None, artifacts));
    }
    let mut summary = paths.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
    if paths.len() > 5 {
        summary.push_str(", ...");
    }
    Ok((Some(summary), artifacts))
}
