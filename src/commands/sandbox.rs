//! A disposable copy of one project, under a sandbox prefix.
//!
//! A sandbox prefix stands in for the home directory, so pointing `ARC_SANDBOX`
//! at an empty prefix gives arc a fresh set of roots and no history. What that
//! alone does not give is a *copy*: to rehearse something destructive — a
//! history rewrite, a bulk debt discharge, a schema migration — the rehearsal
//! has to start from the state the real run would start from.
//!
//! So a clone carries the four things a project's answers are made of: the
//! repository, the ledger, the journal, and the configuration. The registry
//! needs nothing of its own, being derived from the journal root.
//!
//! A workbench's content is none of those: arc records the acts on it and
//! never reads what it holds, and one journal can keep gigabytes there. A
//! clone makes every workbench directory with its index, so the copy's
//! records and directories agree, and copies the content only when asked.
//!
//! Everything a clone writes is under the prefix. The source is read, never
//! written, and the copy has no remote pointing back at it, so nothing done in
//! a sandbox can travel home by accident. A copied ledger still states the
//! source's absolute checkout paths, and the prefix bounds those too: a
//! command under the sandbox refuses a recorded checkout outside it rather
//! than running there.
//!
//! Discarding one is the reverse question — not "where may arc write" but
//! "is this directory arc's to remove" — and the marker answers it only by
//! agreeing with the directory it sits in.

use super::Ctx;
use crate::config;
use crate::custody::{self, Availability, Content, Custody};
use crate::gitio;
use crate::journal;
use crate::model::Event;
use crate::store::Store;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

/// Names a prefix as arc's to remove. `discard` deletes a whole directory
/// tree, so it acts only where arc itself recorded what the tree is.
const MARKER: &str = ".arc-sandbox.json";

const MARKER_SCHEMA: &str = "arc-sandbox/2";
const DIFF_SCHEMA: &str = "arc-sandbox-diff/2";

/// The schema line alone, so a marker of another format is named as one
/// instead of being reported as malformed for lacking this format's fields.
#[derive(Debug, Deserialize)]
struct MarkerSchema {
    schema: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct Marker {
    schema: String,
    created_at: String,
    /// The prefix this marker was written for, canonical. A marker describes
    /// one directory, and `discard` removes a directory: the two are the same
    /// directory only if this says so.
    prefix: String,
    /// The project this sandbox was copied from, as it was then.
    source_repository: String,
    source_ledger: String,
    source_journal: String,
    /// The copy, inside the prefix.
    repository: String,
    ledger: String,
    journal: String,
}

#[derive(Debug, Serialize)]
struct CloneReport {
    schema: &'static str,
    prefix: String,
    repository: String,
    ledger: String,
    journal: String,
    config: String,
    revision: String,
    workbenches: journal::WorkbenchSandboxCopy,
}

pub fn clone(ctx: &Ctx, prefix: &Path, workbench_content: bool, json: bool) -> Result<i32> {
    let prefix = absolute(prefix)?;
    // The source is resolved as a whole project, not as the checkout the
    // caller happens to stand in: a linked worktree holds one branch, while
    // the ledger, the journal, and every other branch belong to the project.
    let source_repository = gitio::primary_worktree(&ctx.cwd)
        .context("arc sandbox clone copies a project, so it runs inside a Git repository")?;
    let source_ledger = Store::resolve_root(&ctx.cwd)?;
    let source_journal = journal::resolve_dir(&ctx.cwd)?;
    journal::refuse_unreal_workbench_holding(&source_journal)?;

    let name = source_repository
        .file_name()
        .context("cannot determine the repository's name")?
        .to_owned();
    let repository = prefix.join(&name);
    refuse_unless_available(&prefix, &repository)?;

    let ai_home = config::ai_home_under(&prefix);
    let journal = ai_home
        .join("journals")
        .join(config::path_slug(&repository));
    let config_path = ai_home.join("arc").join("config.toml");

    fs::create_dir_all(&prefix).with_context(|| format!("cannot create {}", prefix.display()))?;
    clone_repository(&source_repository, &repository)?;
    let ledger = repository.join(".git").join("arc");
    if source_ledger.is_dir() {
        copy_tree(&source_ledger, &ledger, None)?;
    }
    let mut workbenches = journal::WorkbenchSandboxCopy {
        content: workbench_content,
        ..Default::default()
    };
    if source_journal.is_dir() {
        copy_tree(&source_journal, &journal, Some(journal::WORKBENCH_DIR))?;
        workbenches =
            journal::copy_workbenches_for_sandbox(&source_journal, &journal, workbench_content)?;
        // The copy is addressed by its own project's slugged path, and the
        // binding is what states which project that is. Left saying the
        // source, the copy would be read as the source's journal living in an
        // unexpected place.
        journal::record_binding(
            &journal,
            "cloned",
            &repository,
            &source_repository,
            ctx.harness.clone(),
            ctx.session.clone(),
        )?;
    }
    write_config(ctx, &config_path)?;

    let revision = gitio::head_if_present(&repository)?.unwrap_or_default();
    write_marker(
        &prefix,
        &Marker {
            schema: MARKER_SCHEMA.to_string(),
            created_at: chrono::Utc::now().to_rfc3339(),
            prefix: display(&config::resolved(&prefix)),
            source_repository: display(&source_repository),
            source_ledger: display(&source_ledger),
            source_journal: display(&source_journal),
            repository: display(&repository),
            ledger: display(&ledger),
            journal: display(&journal),
        },
    )?;

    let report = CloneReport {
        schema: "arc-sandbox-clone/2",
        prefix: display(&prefix),
        repository: display(&repository),
        ledger: display(&ledger),
        journal: display(&journal),
        config: display(&config_path),
        revision,
        workbenches,
    };
    if json {
        println!("{}", serde_json::to_string(&report)?);
    } else {
        println!("sandbox: {}", report.prefix);
        println!("repository: {}", report.repository);
        println!("ledger: {}", report.ledger);
        println!("journal: {}", report.journal);
        println!("config: {}", report.config);
        let held = &report.workbenches;
        if held.directories > 0 || held.files > 0 {
            let size = format!(
                "{} in {} files",
                crate::worktree_usage::human(held.bytes),
                held.files
            );
            if held.content {
                println!("workbenches: {}, copied whole ({size})", held.directories);
            } else {
                println!(
                    "workbenches: {}, each with its index; their content ({size}) stays in the source, and --workbench-content copies it",
                    held.directories
                );
            }
        }
        println!(
            "work in it: ARC_SANDBOX={} arc catchup, from {}",
            report.prefix, report.repository
        );
        // Everything derived from the ledger answers the same in the copy.
        // Checkouts are the exception, and saying so here is cheaper than
        // letting the first `arc catchup` in a sandbox look like a fault.
        println!(
            "note: an open change's recorded checkout is the source's; the copy \
             stands on {} and has none until one is made here",
            if report.revision.is_empty() {
                "no revision"
            } else {
                &report.revision
            }
        );
        // The same rule stated where the paths that trip it are created: a
        // recorded checkout outside the prefix is refused by name, so the
        // remedy is a checkout inside it rather than a path to correct.
        println!(
            "note: a command under this sandbox refuses a recorded checkout outside {}; \
             give a change one with `git worktree add {}/<name> <branch>`",
            report.prefix, report.prefix
        );
    }
    Ok(0)
}

#[derive(Debug, Serialize)]
struct DiffReport {
    schema: &'static str,
    prefix: String,
    identical: bool,
    ledger_events: SetDiff,
    journal_events: SetDiff,
    refs: SetDiff,
    custody: CustodyDiff,
}

/// What one side holds that the other does not. Both directions are reported:
/// a sandbox that lost an event says something as loudly as one that gained it.
#[derive(Debug, Serialize)]
struct SetDiff {
    only_in_sandbox: Vec<String>,
    only_in_source: Vec<String>,
}

impl SetDiff {
    fn between(sandbox: BTreeSet<String>, source: BTreeSet<String>) -> SetDiff {
        SetDiff {
            only_in_sandbox: sandbox.difference(&source).cloned().collect(),
            only_in_source: source.difference(&sandbox).cloned().collect(),
        }
    }

    fn identical(&self) -> bool {
        self.only_in_sandbox.is_empty() && self.only_in_source.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum CustodyStatus {
    Available,
    Missing,
    Unreadable,
    Corrupt,
}

impl CustodyStatus {
    fn as_str(self) -> &'static str {
        match self {
            CustodyStatus::Available => "available",
            CustodyStatus::Missing => "missing",
            CustodyStatus::Unreadable => "unreadable",
            CustodyStatus::Corrupt => "corrupt",
        }
    }
}

/// Presence and availability of one referenced custody object on one side.
/// Never carries payload bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct CustodySide {
    referenced: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    present: Option<bool>,
    status: CustodyStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

#[derive(Debug, Serialize)]
struct CustodyEntryDiff {
    sha256: String,
    byte_length: u64,
    sandbox: CustodySide,
    source: CustodySide,
}

/// Differences in referenced custody presence and availability across both
/// sides.
#[derive(Debug, Serialize)]
struct CustodyDiff {
    referenced: usize,
    differences: Vec<CustodyEntryDiff>,
}

impl CustodyDiff {
    fn between(
        sandbox_root: &Path,
        sandbox_referenced: &BTreeSet<Content>,
        source_root: &Path,
        source_referenced: &BTreeSet<Content>,
    ) -> CustodyDiff {
        let sandbox_custody = Custody::at(sandbox_root);
        let source_custody = Custody::at(source_root);
        let mut all = BTreeSet::new();
        all.extend(sandbox_referenced.iter().cloned());
        all.extend(source_referenced.iter().cloned());

        let mut differences = Vec::new();
        for content in &all {
            let sandbox = custody_side(
                sandbox_root,
                &sandbox_custody,
                content,
                sandbox_referenced.contains(content),
            );
            let source = custody_side(
                source_root,
                &source_custody,
                content,
                source_referenced.contains(content),
            );
            if sandbox != source {
                differences.push(CustodyEntryDiff {
                    sha256: content.sha256.clone(),
                    byte_length: content.byte_length,
                    sandbox,
                    source,
                });
            }
        }
        CustodyDiff {
            referenced: all.len(),
            differences,
        }
    }

    fn identical(&self) -> bool {
        self.differences.is_empty()
    }
}

fn custody_side(
    ledger_root: &Path,
    custody: &Custody,
    content: &Content,
    referenced: bool,
) -> CustodySide {
    match custody.availability(content) {
        Availability::Available => CustodySide {
            referenced,
            present: Some(true),
            status: CustodyStatus::Available,
            reason: None,
        },
        Availability::Unavailable => CustodySide {
            referenced,
            present: Some(false),
            status: CustodyStatus::Missing,
            reason: None,
        },
        Availability::Corrupt(reason) => {
            if let Some(detail) = reason.strip_prefix("unreadable: ") {
                CustodySide {
                    referenced,
                    present: None,
                    status: CustodyStatus::Unreadable,
                    reason: Some(sanitize_ledger_root(detail, ledger_root)),
                }
            } else {
                CustodySide {
                    referenced,
                    present: Some(custody::is_digest(&content.sha256)),
                    status: CustodyStatus::Corrupt,
                    reason: Some(reason),
                }
            }
        }
    }
}

fn sanitize_ledger_root(detail: &str, ledger_root: &Path) -> String {
    let prefix = ledger_root.display().to_string();
    if prefix.is_empty() {
        detail.to_string()
    } else {
        detail.replace(&prefix, "<ledger>")
    }
}

pub fn diff(_ctx: &Ctx, prefix: &Path, json: bool) -> Result<i32> {
    let prefix = absolute(prefix)?;
    let marker = read_marker(&prefix)?;

    let sandbox_ledger_root = Path::new(&marker.ledger);
    let source_ledger_root = Path::new(&marker.source_ledger);
    let sandbox_ledger = scan_ledger(sandbox_ledger_root)?;
    let source_ledger = scan_ledger(source_ledger_root)?;

    let ledger_events = SetDiff::between(sandbox_ledger.events, source_ledger.events);
    let journal_events = SetDiff::between(
        journal_events(Path::new(&marker.journal))?,
        journal_events(Path::new(&marker.source_journal))?,
    );
    let refs = SetDiff::between(
        refs(Path::new(&marker.repository))?,
        refs(Path::new(&marker.source_repository))?,
    );
    let custody = CustodyDiff::between(
        sandbox_ledger_root,
        &sandbox_ledger.custody,
        source_ledger_root,
        &source_ledger.custody,
    );
    let identical = ledger_events.identical()
        && journal_events.identical()
        && refs.identical()
        && custody.identical();

    let report = DiffReport {
        schema: DIFF_SCHEMA,
        prefix: display(&prefix),
        identical,
        ledger_events,
        journal_events,
        refs,
        custody,
    };
    if json {
        println!("{}", serde_json::to_string(&report)?);
    } else if report.identical {
        println!(
            "identical: ledger events, journal events, refs, and custody all match the source"
        );
    } else {
        render("ledger events", &report.ledger_events);
        render("journal events", &report.journal_events);
        render("refs", &report.refs);
        render_custody(&report.custody);
    }
    Ok(0)
}

fn render(label: &str, diff: &SetDiff) {
    if diff.identical() {
        return;
    }
    println!("{label}:");
    for item in &diff.only_in_sandbox {
        println!("  + {item}");
    }
    for item in &diff.only_in_source {
        println!("  - {item}");
    }
}

fn render_custody(diff: &CustodyDiff) {
    if diff.identical() {
        return;
    }
    println!("custody:");
    for entry in &diff.differences {
        println!(
            "  sha256:{} ({} bytes): sandbox={}, source={}",
            entry.sha256,
            entry.byte_length,
            format_custody_side(&entry.sandbox),
            format_custody_side(&entry.source),
        );
    }
}

fn format_custody_side(side: &CustodySide) -> String {
    let mut notes = Vec::new();
    if !side.referenced {
        notes.push("unreferenced");
    }
    if let Some(reason) = side.reason.as_deref() {
        notes.push(reason);
    }
    if notes.is_empty() {
        side.status.as_str().to_string()
    } else {
        format!("{} ({})", side.status.as_str(), notes.join("; "))
    }
}

pub fn discard(ctx: &Ctx, prefix: &Path) -> Result<i32> {
    let prefix = absolute(prefix)?;
    // Every refusal happens before anything is removed: the marker is read,
    // then checked against the directory it claims to describe.
    let marker = read_marker(&prefix)?;
    ensure_removable(ctx, &prefix, &marker)?;
    fs::remove_dir_all(&prefix).with_context(|| format!("cannot remove {}", prefix.display()))?;
    println!("discarded: {}", prefix.display());
    Ok(0)
}

/// Copy a repository so the copy holds every ref the source does and stands on
/// the same revision, with no remote pointing home.
///
/// A mirror clone is the only clone that reproduces refs exactly — an ordinary
/// one turns branches into remote-tracking refs, which would leave every
/// change's branch missing from the copy's own namespace. It produces a bare
/// repository, so the copy is turned back into a checkout afterwards.
///
/// Objects are copied rather than hardlinked: a sandbox exists to be treated
/// roughly, and sharing inodes with the source is the one way roughness could
/// reach it.
fn clone_repository(source: &Path, destination: &Path) -> Result<()> {
    let parent = destination
        .parent()
        .context("sandbox repository has no parent directory")?;
    fs::create_dir_all(parent).with_context(|| format!("cannot create {}", parent.display()))?;
    let git_dir = destination.join(".git");
    gitio::git(
        parent,
        &[
            "clone",
            "--quiet",
            "--no-hardlinks",
            "--mirror",
            &source.to_string_lossy(),
            &git_dir.to_string_lossy(),
        ],
    )
    .with_context(|| format!("cannot clone {}", source.display()))?;
    gitio::git(destination, &["config", "core.bare", "false"])?;
    // A sandbox that can push is not a sandbox.
    gitio::git(
        destination,
        &["config", "--remove-section", "remote.origin"],
    )?;
    // A mirror clone leaves no worktree and no index; HEAD already names the
    // source's branch, so a hard reset is what populates the checkout.
    gitio::git(destination, &["reset", "--quiet", "--hard"])?;
    Ok(())
}

/// Write the sandbox's configuration: the behaviour the source project chose,
/// and no path settings at all.
///
/// A path a configuration states is a path outside the prefix, which is the one
/// thing a sandbox must not inherit. The prefix supplies every root instead, so
/// the copy's layout is derived from where it is rather than from where the
/// source was.
fn write_config(ctx: &Ctx, path: &Path) -> Result<()> {
    let _ = ctx;
    let source = config::load()?;
    let parent = path.parent().context("config path has no parent")?;
    fs::create_dir_all(parent).with_context(|| format!("cannot create {}", parent.display()))?;
    let body = format!(
        "[journal]\nauto_log = {}\n\n[identity]\ndetect = {}\n\n[provenance]\ngit_identity = {:?}\n",
        source.journal_auto_log,
        source.identity_detect,
        source.provenance_git_identity.as_str(),
    );
    fs::write(path, body).with_context(|| format!("cannot write {}", path.display()))
}

struct LedgerSnapshot {
    events: BTreeSet<String>,
    custody: BTreeSet<Content>,
}

/// Every ledger event, addressed the way the store addresses it (change or
/// repository scope plus event file), together with every content reference
/// those events carry.
fn scan_ledger(root: &Path) -> Result<LedgerSnapshot> {
    let mut events = BTreeSet::new();
    let mut custody = BTreeSet::new();
    for (scope, dir) in scopes(root)? {
        let entries = match crate::store::event_entries(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("cannot read {}", dir.display()))
            }
        };
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.ends_with(".json") {
                continue;
            }
            events.insert(format!("{scope}/{name}"));
            let path = entry.path();
            let bytes =
                fs::read(&path).with_context(|| format!("cannot read {}", path.display()))?;
            let event: Event = serde_json::from_slice(&bytes)
                .with_context(|| format!("malformed ledger event {}", path.display()))?;
            custody.extend(custody::referenced(std::iter::once(&event.payload)));
        }
    }
    Ok(LedgerSnapshot { events, custody })
}

/// The event directories a ledger has: one per change, plus the repository's own.
fn scopes(root: &Path) -> Result<Vec<(String, PathBuf)>> {
    let mut scopes = vec![(
        Store::REPOSITORY_SCOPE.to_string(),
        root.join("repository").join("events"),
    )];
    let changes = root.join("changes");
    match fs::read_dir(&changes) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry?;
                if !entry.file_type()?.is_dir() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().into_owned();
                scopes.push((name, entry.path().join("events")));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).with_context(|| format!("cannot read {}", changes.display()))
        }
    }
    Ok(scopes)
}

/// Every journal event, as the line that records it. A journal event carries
/// no identifier of its own, and the line is what a reader replays.
fn journal_events(dir: &Path) -> Result<BTreeSet<String>> {
    let path = dir.join("events.jsonl");
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(error) => return Err(error).with_context(|| format!("cannot read {}", path.display())),
    };
    Ok(text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(str::to_owned)
        .collect())
}

fn refs(repository: &Path) -> Result<BTreeSet<String>> {
    Ok(gitio::git(
        repository,
        &["for-each-ref", "--format=%(refname) %(objectname)"],
    )?
    .lines()
    .filter(|line| !line.trim().is_empty())
    .map(str::to_owned)
    .collect())
}

fn absolute(prefix: &Path) -> Result<PathBuf> {
    let expanded = config::expand_tilde(&prefix.to_string_lossy())?;
    if !expanded.is_absolute() {
        bail!(
            "a sandbox prefix must be an absolute path, got {}",
            prefix.display()
        );
    }
    Ok(expanded)
}

/// A prefix is available when arc can build a whole sandbox in it: either it
/// does not exist, or it is an empty directory. An existing sandbox is refused
/// rather than merged into, because two projects' copies in one prefix share a
/// journal root and cannot both be the source of an answer.
fn refuse_unless_available(prefix: &Path, repository: &Path) -> Result<()> {
    if prefix.join(MARKER).is_file() {
        bail!(
            "{} already holds a sandbox; compare it with `arc sandbox diff` or remove it with \
             `arc sandbox discard`",
            prefix.display()
        );
    }
    if repository.exists() {
        bail!("{} already exists", repository.display());
    }
    match fs::read_dir(prefix) {
        Ok(mut entries) => {
            if entries.next().is_some() {
                bail!(
                    "{} is not empty; a sandbox prefix is a whole directory arc owns",
                    prefix.display()
                );
            }
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("cannot read {}", prefix.display())),
    }
}

fn write_marker(prefix: &Path, marker: &Marker) -> Result<()> {
    let path = prefix.join(MARKER);
    let mut body = serde_json::to_vec_pretty(marker)?;
    body.push(b'\n');
    fs::write(&path, body).with_context(|| format!("cannot write {}", path.display()))
}

fn read_marker(prefix: &Path) -> Result<Marker> {
    let path = prefix.join(MARKER);
    let bytes = fs::read(&path).with_context(|| {
        format!(
            "{} is not a sandbox arc made: no {MARKER}",
            prefix.display()
        )
    })?;
    let declared: MarkerSchema =
        serde_json::from_slice(&bytes).with_context(|| format!("malformed {}", path.display()))?;
    if declared.schema != MARKER_SCHEMA {
        bail!(
            "{} records an unreadable sandbox format {:?}",
            path.display(),
            declared.schema
        );
    }
    let marker: Marker =
        serde_json::from_slice(&bytes).with_context(|| format!("malformed {}", path.display()))?;
    Ok(marker)
}

/// Refuse a prefix whose marker does not describe a sandbox arc built there.
///
/// `discard` removes a whole directory tree, and a marker is a file anyone can
/// write, so being parseable is not evidence. What is evidence is agreement:
/// the marker names this exact directory, everything it claims to hold lies
/// inside it, and the repository it names is there with a Git directory. A
/// prefix that is also the home directory, the filesystem root, or an ancestor
/// of the caller is refused whatever its marker says — no sandbox is any of
/// those, so a marker claiming otherwise is the strongest reason to stop.
fn ensure_removable(ctx: &Ctx, prefix: &Path, marker: &Marker) -> Result<()> {
    let here = config::resolved(prefix);
    if here == config::resolved(Path::new("/")) {
        bail!("refusing to discard the filesystem root");
    }
    if here == config::resolved(&config::real_home()?) {
        bail!(
            "refusing to discard {}: that is the home directory, not a sandbox",
            prefix.display()
        );
    }
    if config::resolved(&ctx.cwd).starts_with(&here) {
        bail!(
            "cannot discard {} from inside it; run this from outside the sandbox",
            prefix.display()
        );
    }
    if config::resolved(Path::new(&marker.prefix)) != here {
        bail!(
            "{} holds a marker written for {}, so it does not describe this directory",
            prefix.display(),
            marker.prefix
        );
    }
    for (label, claimed) in [
        ("repository", &marker.repository),
        ("ledger", &marker.ledger),
        ("journal", &marker.journal),
    ] {
        if !config::resolved(Path::new(claimed)).starts_with(&here) {
            bail!(
                "{}'s marker puts its {label} at {claimed}, outside the prefix; \
                 a sandbox holds everything it names",
                prefix.display()
            );
        }
    }
    let repository = Path::new(&marker.repository);
    if !repository.is_dir() {
        bail!(
            "{}'s marker names a repository at {} that is not there",
            prefix.display(),
            marker.repository
        );
    }
    if !repository.join(".git").exists() {
        bail!(
            "{} is named as this sandbox's repository but holds no Git directory",
            marker.repository
        );
    }
    Ok(())
}

/// Copy `source` into `destination`, leaving out the top-level entry named
/// `except`.
fn copy_tree(source: &Path, destination: &Path, except: Option<&str>) -> Result<()> {
    fs::create_dir_all(destination)
        .with_context(|| format!("cannot create {}", destination.display()))?;
    for entry in
        fs::read_dir(source).with_context(|| format!("cannot read {}", source.display()))?
    {
        let entry = entry?;
        if except.is_some_and(|name| entry.file_name() == name) {
            continue;
        }
        let from = entry.path();
        let to = destination.join(entry.file_name());
        // Follows what the entry points at rather than reproducing the link:
        // a copy holding a symlink into the source is a copy that is not one.
        let kind = fs::metadata(&from)
            .with_context(|| format!("cannot stat {}", from.display()))?
            .file_type();
        if kind.is_dir() {
            copy_tree(&from, &to, None)?;
        } else if kind.is_file() {
            // Opened without waiting, and copied only while what it opened
            // is a regular file: a pipe put in its place is never read.
            use std::os::unix::fs::OpenOptionsExt;
            fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&from)
                .and_then(|file| match file.metadata()?.is_file() {
                    true => journal::copy_open_file(file, &to),
                    false => Ok(()),
                })
                .with_context(|| format!("cannot copy {} to {}", from.display(), to.display()))?;
        }
    }
    Ok(())
}

fn display(path: &Path) -> String {
    path.display().to_string()
}
