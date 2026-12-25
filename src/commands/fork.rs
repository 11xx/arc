//! Forks: unintegrated work branches arc knows about but does not gate.
//!
//! A fork is a worktree on a `fork/<slug>` branch, deliberately outside the
//! change lifecycle: no ledger change is opened, no gates apply, nothing
//! merges. The point is a place to work that arc records without deciding —
//! the operator later chooses what to merge, rebase, or discard. A fork is a
//! fork until the operator says otherwise; nothing here auto-integrates,
//! auto-deletes, or merges.

use super::*;
mod identity;
use anyhow::{bail, Context, Result};
use identity::{canonical_path, ForkIdentity};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;

/// The branch prefix every fork arc creates carries. A branch under it names
/// a fork, and a change on one is unintegrable: the work is unintegrated by
/// intent, so `integrate` refuses it wherever the caller stands.
pub const FORK_BRANCH_PREFIX: &str = "fork/";

/// The journal topic prefix every fork marker is filed under, so `catchup`
/// and the fork views list them without parsing branch names.
const FORK_TOPIC_PREFIX: &str = "fork-";

/// Whether a branch name names a fork. `fork/` itself is not a branch.
pub fn is_fork_branch(branch: &str) -> bool {
    fork_slug_of_branch(branch).is_some()
}

/// The fork slug a branch carries, for the branches arc names itself. A fork
/// adopted under another name is recorded in a marker, and whether a branch
/// is that fork is the identity resolver's question rather than a string's.
pub fn fork_slug_of_branch(branch: &str) -> Option<String> {
    branch
        .strip_prefix(FORK_BRANCH_PREFIX)
        .filter(|slug| !slug.is_empty())
        .map(str::to_string)
}

/// The fork that records a branch, by the name the branch carries or by the
/// marker an adoption wrote. The marker is what makes an adopted branch a
/// fork, so the boundary and the listing read the same two facts rather than
/// agreeing on one of them.
pub fn fork_slug_for_branch(cwd: &Path, branch: &str) -> Result<Option<String>> {
    if let Some(slug) = fork_slug_of_branch(branch) {
        return Ok(Some(slug));
    }
    identity::marker_slug_for_branch(cwd, branch)
}

/// The fork a readiness report names for a branch. An event log that cannot
/// be read cannot show that a marked fork was retired, so the marker still
/// counts here; the report names the unreadable log beside it.
pub(crate) fn fork_slug_for_report(cwd: &Path, branch: &str) -> Result<Option<String>> {
    fork_slug_for_branch(cwd, branch).or_else(|error| {
        let unread = crate::journal::resolve_dir(cwd)
            .and_then(|dir| crate::journal::read_events(&dir))
            .is_err();
        match (unread, identity::marked_slug(cwd, branch)?) {
            (true, Some(slug)) => Ok(Some(slug)),
            _ => Err(error),
        }
    })
}

fn fork_branch(slug: &str) -> String {
    format!("{FORK_BRANCH_PREFIX}{slug}")
}

fn fork_topic(slug: &str) -> String {
    format!("{FORK_TOPIC_PREFIX}{slug}")
}

const FORK_CONTRACT: &str = "Fork contract: unintegrated by intent; external review deferred; \
     the operator decides what to merge, rebase, or discard.";

fn journal_marker(ctx: &Ctx, slug: &str, title: &str, body: &str) -> Result<()> {
    // `KindWrite.body_file` takes a path or stdin, not inline text, so the
    // body rides through a sibling temp file: same filesystem as the
    // journal, cleaned up on every path out of the scope.
    let dir = crate::journal::resolve_dir(&ctx.cwd)?;
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("cannot create journal dir {}", dir.display()))?;
    let temp = tempfile_name(&dir);
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .with_context(|| format!("cannot stage {}", temp.display()))?;
        f.write_all(body.as_bytes())
            .with_context(|| format!("cannot write {}", temp.display()))?;
    }
    let written = crate::journal::write_kind(
        ctx,
        crate::journal::JournalKind::Plan,
        crate::journal::KindWrite {
            topic: fork_topic(slug),
            body_file: Some(temp.display().to_string()),
            title: Some(title.to_string()),
            scaffold: None,
            no_scaffold: true,
            // A fork marker is authored out of the fork it describes, not
            // distilled from a recorded session.
            source: crate::journal::SourceArgs {
                source: None,
                item_key: None,
            },
            // It is journaled from the repository it names, which is
            // reachable whenever the fork's worktree is.
            spool: false,
            planned_by: Vec::new(),
            no_planner: false,
            attach: Vec::new(),
        },
    );
    let _ = std::fs::remove_file(&temp);
    if written? != 0 {
        bail!("fork marker could not be journaled");
    }
    Ok(())
}

fn tempfile_name(dir: &Path) -> std::path::PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    dir.join(format!(
        ".fork-marker-{}-{}.tmp",
        nanos,
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ))
}

pub fn begin(ctx: &Ctx, slug: &str, base_branch: Option<&str>) -> Result<i32> {
    crate::ids::validate_slug(slug)?;
    let cwd = &ctx.cwd;
    let base = match base_branch {
        Some(branch) => branch.to_string(),
        None => {
            let current = match crate::gitio::current_branch(cwd)? {
                Some(branch) if fork_slug_for_branch(cwd, &branch)?.is_none() => Some(branch),
                _ => None,
            };
            current
                .or_else(|| crate::gitio::default_branch(cwd))
                .context(
                    "no integration branch is discoverable here; name the base with \
                     `arc fork begin <slug> --from <branch>`",
                )?
        }
    };
    if fork_slug_for_branch(cwd, &base)?.is_some() {
        bail!("base branch {base:?} is itself a fork; fork from an integrated branch");
    }
    let branch = fork_branch(slug);
    if identity::by_branch(cwd, slug)?.is_some() {
        bail!(
            "fork {slug} is already recorded; continue it with `arc fork adopt {slug}`, \
             or pick another slug"
        );
    }
    if crate::gitio::branch_exists(cwd, &branch) {
        bail!(
            "branch {branch} already exists; continue it with \
             `arc fork adopt {slug}` or pick another slug"
        );
    }

    let toplevel = crate::gitio::toplevel(cwd)?;
    let repo_name = toplevel
        .file_name()
        .context("cannot determine repository name")?
        .to_string_lossy()
        .into_owned();
    let worktree_root = crate::config::load()?.worktrees_dir;
    let worktree_root = if worktree_root.is_absolute() {
        worktree_root
    } else {
        canonical_path(cwd).join(worktree_root)
    };
    let worktree = worktree_root.join(format!("{repo_name}-fork-{slug}"));
    if worktree.exists() {
        bail!("worktree path {} already exists", worktree.display());
    }
    if let Some(parent) = worktree.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    // A fork is the longest-lived checkout arc creates, so the space it will
    // occupy is reported before it exists rather than discovered later.
    crate::worktree_usage::report_root_free(&worktree_root);
    // Git allocates the worktree and its branch together.
    let _confinement = crate::confinement::Scope::at(cwd, &base);
    crate::gitio::add_worktree_new_branch(cwd, &worktree, &branch, &base)?;
    let admin = crate::gitio::worktree_admin_dir(&worktree)?;
    crate::gitio::populate_worktree(&worktree).with_context(|| {
        let adopt = format!("arc fork adopt {}", crate::context::shell_quote(slug));
        crate::gitio::worktree_population_error(&branch, &worktree, &adopt)
    })?;
    if !crate::gitio::worktree_admin_matches(cwd, &worktree, &admin) {
        bail!(
            "worktree {} changed administrative identity during checkout; keeping all worktrees and recording no fork marker",
            worktree.display()
        );
    }

    // The marker is a journal artifact, not a ledger event: a fork is intent,
    // not gated work, and the ledger records only what the gates decided.
    if let Err(error) = journal_marker(
        ctx,
        slug,
        &format!("fork {slug}"),
        &format!(
            "branch: {branch}\nworktree: {}\nbase: {base}\nstatus: open\n\n\
             {FORK_CONTRACT}\n",
            worktree.display(),
        ),
    ) {
        let mut rollback_notes = Vec::new();
        if crate::gitio::worktree_admin_matches(cwd, &worktree, &admin) {
            if let Err(cleanup) = crate::gitio::remove_worktree(cwd, &worktree, true) {
                rollback_notes.push(format!(
                    "failed to remove worktree {}: {cleanup:#}",
                    worktree.display()
                ));
            }
            if let Err(cleanup) = crate::gitio::git(cwd, &["branch", "-D", "--", &branch]) {
                rollback_notes.push(format!("failed to delete branch {branch}: {cleanup:#}"));
            }
        } else {
            rollback_notes.push(format!(
                "retained worktree {} and branch {branch} because administrative identity changed",
                worktree.display()
            ));
        }
        if rollback_notes.is_empty() {
            return Err(error);
        }
        return Err(error.context(format!(
            "fork marker rollback incomplete: {}",
            rollback_notes.join("; ")
        )));
    }
    println!("fork: {slug}");
    println!("branch: {branch}");
    println!("base: {base}");
    println!("worktree: {}", worktree.display());
    println!("cd {}", worktree.display());
    println!();
    println!("{FORK_CONTRACT} `arc land` refuses a change on a fork branch.");
    Ok(0)
}

pub fn adopt(ctx: &Ctx, slug: &str, branch: Option<&str>, intent: Option<&str>) -> Result<i32> {
    crate::ids::validate_slug(slug)?;
    // A fork is a recorded marker, and the branch it names is whatever the
    // operator called it: `fork/<slug>` is the name arc gives the forks it
    // creates, not a requirement on what may be adopted. `work/foo` is the
    // common case, and renaming a branch to adopt it loses the name every
    // other tool already knows it by.
    let branch = branch
        .map(str::to_string)
        .unwrap_or_else(|| fork_branch(slug));
    if let Some(existing) = identity::resolve_all(&ctx.cwd)?
        .iter()
        .find(|fork| fork.slug() == slug)
        .filter(|fork| fork.branch() != branch)
    {
        bail!(
            "fork {slug} is already recorded on branch {}; pick another slug or retire it",
            existing.branch()
        );
    }
    if !crate::gitio::branch_exists(&ctx.cwd, &branch) {
        bail!("branch {branch:?} does not exist; nothing to adopt");
    }
    // A worktree is where the fork's checkout is, when one is attached, and
    // Git is the only thing that knows: a branch's name stopped predicting
    // its path once any branch could be adopted. This is the same inventory
    // walk `fork list` resolves a fork's worktree from, so the two agree by
    // construction rather than by both happening to guess the same
    // convention. A branch with no checkout is still a fork: a marker records
    // interest in the branch, and inventing a path would name a checkout that
    // is not there.
    let worktree = crate::gitio::worktree_for_branch(&ctx.cwd, &branch)?;
    if let Some(existing) = identity::by_branch(&ctx.cwd, slug)? {
        if let Some(marker) = existing.marker() {
            let dir = crate::journal::resolve_dir(&ctx.cwd)?;
            let events = crate::journal::read_events(&dir)?;
            if crate::journal::is_consumed(&events, marker.filename()) {
                bail!(
                    "fork {slug} was already retired (marker {}); pick another slug to re-adopt branch {branch:?}",
                    marker.filename()
                );
            }
            match existing.worktree() {
                Some(path) => println!("already journaled: {slug} at {}", path.display()),
                None => println!("already journaled: {slug} (no worktree)"),
            }
            println!("{FORK_CONTRACT}");
            return Ok(0);
        }
    }
    // A marker is what makes a branch a fork, so adopting an open change's
    // branch would make that change unintegrable from every directory without
    // touching the change. Nothing un-adopts it: the marker stands until the
    // fork is retired, and the change's own operators would be reading a
    // blocker about work they did not ask about. This is the only point where
    // the state can be kept from existing.
    if let Some((change_id, change_slug)) = open_change_on_branch(ctx, &branch)? {
        bail!(
            "branch {branch:?} is the branch of open change {change_id} ({change_slug}); \
             a fork cannot adopt a change's branch — close the change, or adopt another \
             branch"
        );
    }
    let worktree_line = worktree
        .as_ref()
        .map(|path| format!("worktree: {}\n", path.display()))
        .unwrap_or_default();
    journal_marker(
        ctx,
        slug,
        &format!("fork {slug} (adopted)"),
        &format!(
            "branch: {branch}\n{worktree_line}status: adopted\n{}\n\n{FORK_CONTRACT}\n",
            intent
                .map(|text| format!("intent: {text}\n"))
                .unwrap_or_default(),
        ),
    )?;
    match &worktree {
        Some(path) => println!("adopted: {slug} at {}", path.display()),
        None => println!("adopted: {slug} (no worktree)"),
    }
    println!("{FORK_CONTRACT}");
    Ok(0)
}

/// Record the fork's disposition and remove the worktree. The branch is kept:
/// a merge or a discard happened somewhere else, and the commits are the
/// operator's to keep or delete with Git.
///
/// Removal precedes consumption. A failure leaves the marker unchanged even
/// if Git has already dropped the registration and some checkout files.
///
/// A retire that ran with `--keep-worktree` can be finished later: the
/// record already stands, and removing the leftover worktree is not a
/// second decision.
pub fn retire(
    ctx: &Ctx,
    slug: &str,
    outcome: &str,
    keep_worktree: bool,
    force: bool,
) -> Result<i32> {
    crate::ids::validate_slug(slug)?;
    if outcome.trim().is_empty() {
        bail!("retire needs a disposition: merged, dropped, or kept, with a word of why");
    }
    let Some(resolved) = identity::by_branch(&ctx.cwd, slug)? else {
        bail!("no fork {slug:?} is recorded here; `arc fork list` names the forks there are");
    };
    // The branch is the marker's own record: a fork adopted under a name of
    // its own is retired through that name, not through `fork/<slug>`.
    let branch = resolved.branch().to_string();
    let worktree = resolved.worktree().map(Path::to_path_buf);
    let marker = resolved.marker();
    let dir = crate::journal::resolve_dir(&ctx.cwd)?;
    // Retirement consumes the marker, so a consumed marker is a retired
    // fork whatever the body says — the body is never rewritten.
    if let Some(marker) = &marker {
        let events = crate::journal::read_events(&dir)?;
        if crate::journal::is_consumed(&events, marker.filename()) {
            if !keep_worktree {
                if let Some(worktree) = worktree.as_ref() {
                    worktree_removal::remove(&ctx.cwd, worktree, &branch, force)?;
                    println!("worktree removed: {}", worktree.display());
                }
            }
            bail!("fork {slug} is already retired; the record stands");
        }
    }
    if !keep_worktree {
        if let Some(worktree) = worktree.as_ref() {
            if force {
                // --force destroys work arc cannot see; the operator reads
                // what is being destroyed in the same breath as the
                // decision. A summary, not a refusal — the flag decided.
                let lost = uncommitted_summary(worktree);
                if !lost.is_empty() {
                    println!("discarding: {lost}");
                }
            }
            worktree_removal::remove(&ctx.cwd, worktree, &branch, force)?;
            println!("worktree removed: {}", worktree.display());
        }
    }
    let note = format!("fork {slug} retired: {outcome}");
    match marker {
        None => {
            // Retiring an unjournaled fork is legitimate: a hand-made fork
            // wound down straight to a record. The marker is written and
            // consumed in the same breath — a retirement must not leave the
            // open queue claiming a retired fork is live work.
            journal_marker(
                ctx,
                slug,
                &format!("fork {slug} (retired)"),
                &format!(
                    "branch: {branch}\nstatus: retired\noutcome: {outcome}\n\n\
                     Retired before it was ever journaled.\n"
                ),
            )?;
            let written = identity::by_branch(&ctx.cwd, slug)?
                .expect("the fork just journaled for {slug} must resolve");
            let marker = written
                .marker()
                .expect("the marker just written for {slug} must resolve");
            crate::journal::consume(
                ctx,
                marker.filename(),
                crate::journal::ConsumeOutcome::Done,
                Some(&note),
                None,
                false,
                // A fork marker is retired by the fork that owns it. Nothing
                // acknowledges a claim here: a marker somebody has claimed is
                // refused, and released by its holder.
                &[],
            )?;
        }
        Some(marker) => {
            crate::journal::consume(
                ctx,
                marker.filename(),
                crate::journal::ConsumeOutcome::Done,
                Some(&note),
                None,
                false,
                // A fork marker is retired by the fork that owns it. Nothing
                // acknowledges a claim here: a marker somebody has claimed is
                // refused, and released by its holder.
                &[],
            )?;
        }
    }
    println!("retired: {slug} [{outcome}]");
    println!("branch kept: {branch}");
    Ok(0)
}

/// Every fork this repository knows about: a marker in the journal, a
/// `fork/*` branch, or both — a fork the operator made by hand is not
/// invisible.
pub fn list_entries(ctx: &Ctx) -> Result<Vec<ForkEntry>> {
    let cwd = &ctx.cwd;
    let dir = crate::journal::resolve_dir(cwd)?;

    let events = crate::journal::read_events(&dir)?;
    let consumed: HashSet<&str> = events
        .iter()
        .filter(|event| event.event == "consumed")
        .filter_map(|event| event.file.as_deref())
        .filter(|file| crate::journal::is_consumed(&events, file))
        .collect();

    // The resolver answers which forks exist and where their checkouts are,
    // once, for the whole repository. Listing used to ask that question a
    // second time here and then resolve each answer again per fork, which is
    // both where the listing defects appeared and why a cheap command cost
    // one resolution per fork plus one.
    let mut forks = identity::resolve_all(cwd)?;
    forks.sort_by(|a, b| a.slug().cmp(b.slug()));

    // A promotion records the fork it came from, so what a fork has fed is a
    // ledger fact rather than an inference. Read once for every fork here.
    let promoted = match read_only_store(cwd)? {
        Some(store) => {
            let mut promoted: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for state in store.readable_orientation_states_shared()?.values() {
                if let Some(fork) = &state.from_fork {
                    promoted
                        .entry(fork.slug.clone())
                        .or_default()
                        .push(state.change_id.clone());
                }
            }
            promoted
        }
        None => BTreeMap::new(),
    };

    Ok(forks
        .iter()
        .map(|fork| describe(cwd, fork, &consumed, &promoted))
        .collect())
}

pub fn list(ctx: &Ctx, json: bool) -> Result<i32> {
    let entries = list_entries(ctx)?;

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "schema": "arc-forks/3",
                "forks": entries,
            }))?
        );
        return Ok(0);
    }
    if entries.is_empty() {
        println!("no forks");
        return Ok(0);
    }
    println!("forks ({}):", entries.len());
    for entry in &entries {
        // The same fact --json carries: retirement is visible even when a
        // worktree survives it, or text and JSON would disagree about one
        // fork — and the surviving worktree is exactly the half-state an
        // operator needs to know is still on disk.
        let state = match (&entry.worktree, &entry.retired) {
            (Some(path), Some(_)) => {
                format!("{} (retired, worktree remains: {path})", entry.branch)
            }
            (Some(path), None) => format!("{} ({path})", entry.branch),
            (None, Some(_)) => format!("{} (retired, no worktree)", entry.branch),
            (None, None) => format!("{} (no worktree)", entry.branch),
        };
        let ahead = entry
            .ahead
            .map(|count| format!("+{count}"))
            .unwrap_or_else(|| "+?".to_string());
        let mut facts: Vec<String> = Vec::new();
        if let Some(head) = &entry.head {
            facts.push(format!("head {}", &head[..head.len().min(12)]));
        }
        if let Some(age) = entry.age_seconds {
            facts.push(format!(
                "opened {}",
                crate::journal::format_age(age.max(0) as u64)
            ));
        }
        if let (Some(dirty), Some(untracked)) = (entry.dirty_files, entry.untracked_files) {
            facts.push(format!("{dirty} uncommitted, {untracked} untracked"));
        }
        if !entry.promoted.is_empty() {
            facts.push(format!("promoted: {}", entry.promoted.join(", ")));
        }
        let facts = if facts.is_empty() {
            String::new()
        } else {
            format!("  {}", facts.join("  "))
        };
        println!(
            "  {}  {}  {} over {}{}",
            entry.slug,
            state,
            ahead,
            entry.base_branch.as_deref().unwrap_or("unknown"),
            facts
        );
        if let Some(intent) = &entry.intent {
            println!("    {intent}");
        }
    }
    Ok(0)
}

#[derive(Debug, serde::Serialize)]
pub struct ForkEntry {
    pub slug: String,
    pub branch: String,
    /// The fork worktree's path, when it is still checked out. A fork whose
    /// worktree was removed by hand still has its branch and marker; this is
    /// `None` rather than an invented path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    /// Free text from when the fork was created or adopted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub intent: Option<String>,
    /// Present once the fork's disposition has been recorded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retired: Option<String>,
    /// Commits the fork branch carries that its base branch does not.
    /// `None` when the count cannot be computed — a missing base branch,
    /// a failed rev-list, or no safely discoverable base — because an
    /// uncomputable number is not zero, and a zero a reader would sum is a
    /// lie about work that may exist.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ahead: Option<usize>,
    /// The recorded or discovered integration branch, or null when neither a
    /// marker nor safe repository-level discovery supplied one.
    pub base_branch: Option<String>,
    /// When the fork was opened, from the marker's own record. Absent for a
    /// branch a marker never recorded, where the fork's age is unknowable
    /// rather than zero.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub opened_at: Option<String>,
    /// The fork's age in seconds, derived from `opened_at`. Absent with it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub age_seconds: Option<i64>,
    /// The fork head, so two forks differing only in how much work they hold
    /// are distinguishable. Absent when the branch cannot be resolved.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    /// Files with uncommitted changes in the fork's worktree, and untracked
    /// files beside them. Counts, never contents, and never a walk of the
    /// tree. Absent when the fork has no checkout to read: an unreadable
    /// count is not zero.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dirty_files: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub untracked_files: Option<usize>,
    /// Changes `begin --from-fork` opened from this fork. Empty when none:
    /// a fork with no promoted work is a fork doing its job, not a gap.
    pub promoted: Vec<String>,
}

/// The fork checkouts on disk, for the accounting that measures them. It
/// reads a listing rather than resolving again, so the repository answers the
/// identity question once per command.
pub fn checkouts(entries: &[ForkEntry]) -> Vec<crate::worktree_usage::ForkWorktree> {
    entries
        .iter()
        .filter_map(|entry| {
            entry
                .worktree
                .as_ref()
                .map(|path| crate::worktree_usage::ForkWorktree {
                    slug: entry.slug.clone(),
                    path: std::path::PathBuf::from(path),
                })
        })
        .collect()
}

/// The fork whose checkout the caller stands in, when it is one.
pub struct CurrentFork {
    pub slug: String,
    pub worktree: std::path::PathBuf,
}

/// Answer whether this checkout is a fork's, for the commands whose meaning
/// depends on it. The resolver owns the answer; this only carries it out of
/// the module in the shape a caller can use.
pub fn current(cwd: &Path) -> Result<Option<CurrentFork>> {
    Ok(identity::by_current_path(cwd)?.and_then(|fork| {
        fork.worktree().map(|worktree| CurrentFork {
            slug: fork.slug().to_string(),
            worktree: worktree.to_path_buf(),
        })
    }))
}

/// The identity that opened a fork, and how to reach the session that did.
///
/// A fork outlives the session that made it, and its marker records who was
/// working, through which harness, in which conversation. Reading that back
/// is the difference between a branch nobody can account for and one whose
/// reasoning is a command away. Nothing is inferred: a field the marker event
/// does not carry prints as absent rather than as a plausible guess, and a
/// harness with no stable resume form gets no invented incantation.
pub fn thread(ctx: &Ctx, slug: &str) -> Result<i32> {
    crate::ids::validate_slug(slug)?;
    let Some(resolved) = identity::by_branch(&ctx.cwd, slug)? else {
        bail!("no fork {slug:?} is recorded here; `arc fork list` names the forks there are");
    };
    println!("fork: {slug}");
    println!("branch: {}", resolved.branch());
    match resolved.worktree() {
        Some(worktree) => println!("worktree: {}", worktree.display()),
        None => println!("worktree: absent"),
    }

    let dir = crate::journal::resolve_dir(&ctx.cwd)?;
    let events = crate::journal::read_events(&dir)?;
    let recorded = resolved
        .marker()
        .and_then(|marker| crate::journal::recorded_identity(&events, marker.filename()));
    let Some(recorded) = recorded else {
        println!("identity: absent");
        println!("no journal marker records who opened this fork.");
        return Ok(0);
    };
    for (label, value) in [
        ("harness", &recorded.harness),
        ("session", &recorded.session),
        ("model", &recorded.model),
        ("actor", &recorded.actor),
    ] {
        println!("{label}: {}", value.as_deref().unwrap_or("absent"));
    }
    if let Some((harness, session)) = recorded.harness.as_deref().zip(recorded.session.as_deref()) {
        if let Some(resume) = resume_command(harness, session) {
            println!("resume: {resume}");
        }
    }
    Ok(0)
}

/// The command that reopens a session, for the harnesses whose resume form is
/// a stable part of their CLI. A harness without one is printed as identity
/// alone: a wrong incantation costs a reader more than an absent one.
fn resume_command(harness: &str, session: &str) -> Option<String> {
    match harness {
        "claude" => Some(format!("claude --resume {session}")),
        "codex" => Some(format!("codex resume {session}")),
        _ => None,
    }
}

/// Render one resolved fork. It takes an identity rather than a slug, so the
/// listing resolves the repository once instead of once per fork.
fn describe(
    cwd: &Path,
    fork: &ForkIdentity,
    consumed: &HashSet<&str>,
    promoted: &BTreeMap<String, Vec<String>>,
) -> ForkEntry {
    let marker = fork.marker();
    // A marker's base is the fork's own claim. An unmarked fork uses the
    // primary worktree's branch or origin/HEAD; if neither is safe to use,
    // retain an explicit unknown base instead of guessing a literal.
    let (intent, recorded_base) = marker
        .map(|marker| (marker.field("intent"), marker.field("base")))
        .unwrap_or((None, None));
    let base_branch = recorded_base.or_else(|| crate::gitio::default_branch(cwd));
    let retired = marker
        .filter(|marker| consumed.contains(marker.filename()))
        .map(|_| "retired".to_string());
    let worktree = fork.worktree().map(|path| path.display().to_string());
    let counts = worktree.as_deref().map(Path::new).and_then(worktree_counts);
    let ahead = base_branch
        .as_deref()
        .and_then(|base| crate::gitio::ahead_count(cwd, base, fork.branch()).ok());
    // Age comes from the marker's own name, which is when the fork was
    // journaled. A branch no marker recorded has no open time to report.
    let opened = marker
        .and_then(|marker| crate::journal::parse_artifact_name(marker.filename()))
        .and_then(|(stamp, _, _)| {
            chrono::NaiveDateTime::parse_from_str(&stamp, "%Y%m%dT%H%M%SZ")
                .ok()
                .map(|stamp| stamp.and_utc())
        });
    ForkEntry {
        slug: fork.slug().to_string(),
        branch: fork.branch().to_string(),
        worktree: worktree.clone(),
        intent,
        retired,
        ahead,
        base_branch,
        opened_at: opened.map(|opened| opened.to_rfc3339()),
        age_seconds: opened.map(|opened| (chrono::Utc::now() - opened).num_seconds()),
        head: crate::gitio::rev_parse(cwd, fork.branch()).ok(),
        dirty_files: counts.map(|(dirty, _)| dirty),
        untracked_files: counts.map(|(_, untracked)| untracked),
        promoted: promoted.get(fork.slug()).cloned().unwrap_or_default(),
    }
}

/// The repository's ledger, read-only, when it has one. Reading what a change
/// records must not initialize a store: a repository can hold forks before it
/// holds any change, and a read that created one would be a write.
fn read_only_store(cwd: &Path) -> Result<Option<crate::store::Store>> {
    let root = crate::store::Store::resolve_root(cwd)?;
    crate::store::Store::open_at_for(&root, cwd)
}

/// The open change recording a branch, if one does: the state `adopt` must
/// refuse to record over, because the marker it writes would make that change
/// unintegrable. Read from the ledger alone; the question is what a change
/// records, not where any checkout is.
fn open_change_on_branch(ctx: &Ctx, branch: &str) -> Result<Option<(String, String)>> {
    let Some(store) = read_only_store(&ctx.cwd)? else {
        return Ok(None);
    };
    Ok(ctx
        .load_all_states(&store)?
        .values()
        .find(|state| !state.is_closed() && state.branch == branch)
        .map(|state| (state.change_id.clone(), state.slug.clone())))
}

/// Uncommitted and untracked file counts in a checkout, from Git's own
/// status. Counts, never contents, and never a walk of the tree: `catchup`
/// renders this on every run, so the cost has to stay one status read rather
/// than a pass over the files.
fn worktree_counts(worktree: &Path) -> Option<(usize, usize)> {
    let status = crate::gitio::git(
        worktree,
        &["status", "--porcelain", "--untracked-files=all"],
    )
    .ok()?;
    let mut dirty = 0usize;
    let mut untracked = 0usize;
    for line in status.lines() {
        let state = &line[..2.min(line.len())];
        if state.starts_with('?') {
            untracked += 1;
        } else if !state.trim().is_empty() {
            dirty += 1;
        }
    }
    Some((dirty, untracked))
}

/// What `begin --from-fork` reads from a fork: the branch, and the base,
/// head, and tree its work stands at against a target. A promotion is a read
/// of the fork, never a write: the fork keeps its branch, its worktree, and
/// its marker, and one fork may feed several changes.
pub fn promotion_source(
    cwd: &Path,
    slug: &str,
    target_head: &str,
) -> Result<crate::model::ForkProvenance> {
    crate::ids::validate_slug(slug)?;
    let Some(fork) = identity::by_branch(cwd, slug)? else {
        bail!(
            "no fork {slug:?} is recorded here; `arc fork list` names the forks \
             there are"
        );
    };
    let head = crate::gitio::rev_parse(cwd, fork.branch())?;
    let tree = crate::gitio::git(cwd, &["rev-parse", &format!("{head}^{{tree}}")])?;
    let base = crate::gitio::merge_base(cwd, target_head, &head)?;
    Ok(crate::model::ForkProvenance {
        slug: slug.to_string(),
        branch: fork.branch().to_string(),
        base,
        head,
        tree,
    })
}

/// What a forced removal will destroy, as one line: untracked files, and
/// tracked files carrying uncommitted modifications. A summary a reader can
/// act on before the removal, never a refusal — `--force` already decided.
fn uncommitted_summary(worktree: &Path) -> String {
    let status = crate::gitio::git(
        worktree,
        &["status", "--porcelain", "--untracked-files=all"],
    )
    .unwrap_or_default();
    let mut untracked = 0usize;
    let mut modified = 0usize;
    for line in status.lines() {
        let state = &line[..2.min(line.len())];
        if state.starts_with('?') {
            untracked += 1;
        } else if !state.trim().is_empty() {
            modified += 1;
        }
    }
    match (untracked, modified) {
        (0, 0) => String::new(),
        (u, 0) => format!("{u} untracked file(s)"),
        (0, m) => format!("{m} file(s) with uncommitted changes"),
        (u, m) => format!("{u} untracked file(s), {m} file(s) with uncommitted changes"),
    }
}

/// The refusal `integrate` prints for a change on a fork's branch. It states
/// what the change records — its branch belongs to fork work — because the
/// boundary reads the change and the refusal renders wherever the caller
/// stands, and it names the way out rather than only the wall: a fork merges
/// when its operator promotes the work, and the disposition is recorded, not
/// gated.
pub fn integrate_refusal(branch: &str, slug: &str) -> String {
    format!(
        "branch {branch} is fork {slug}'s work: unintegrated by intent, so arc \
         does not gate or merge it. Promote the work onto a change with \
         `arc begin <change> --from-fork {slug}` when it is ready, and record \
         the disposition with `arc fork retire {slug} <outcome>`."
    )
}

/// The refusal `begin` prints for a branch a fork owns. Opening a change on
/// fork work produces a change that can be gated nowhere and merged nowhere,
/// so the refusal names where the work goes instead.
pub fn promotion_refusal(slug: &str) -> String {
    format!(
        "branch is fork {slug}: unintegrated by intent, so arc does not gate or \
         merge it. Promote the work onto a change with \
         `arc begin <change> --from-fork {slug}` when it is ready, and record \
         the disposition with `arc fork retire {slug} <outcome>`."
    )
}
