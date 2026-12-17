use super::*;
use crate::journal;
use crate::session_store::{self, RecentSession, Turn};
use crate::state::{Brief, ClaimIdentity};
use crate::status::{self, BriefBaseDrift, FindingSummary, GateStatus};
use chrono::{DateTime, SecondsFormat, Utc};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const RESCUE_SCHEMA: &str = "arc-rescue/5";
const MAX_SESSION_ARTIFACTS: usize = 20;
const MAX_WORKBENCH_RECENT_FILES: usize = 8;
const MAX_WORKBENCH_WALK_ENTRIES: usize = 256;

#[derive(Serialize)]
struct RescueOutput<'a> {
    schema: &'static str,
    change_id: &'a str,
    title: &'a str,
    brief: Option<&'a Brief>,
    stage: Option<String>,
    open_findings: Vec<&'a FindingSummary>,
    gates: &'a [GateStatus],
    next_action: &'a str,
    #[serde(skip)]
    next_step: String,
    worktree_dirty: Option<bool>,
    head_state: &'static str,
    claim: Option<RescueClaim<'a>>,
    abandoned: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    t3_delegates: Option<crate::t3_advisory::T3DelegateAdvisory>,
    #[serde(skip_serializing_if = "Option::is_none")]
    transcript: Option<RescueTranscript>,
    #[serde(skip)]
    base_drift: Option<BriefBaseDrift>,
}

#[derive(Serialize)]
struct RescueClaim<'a> {
    owner: &'a ClaimIdentity,
    stage: String,
    active: bool,
    stale: bool,
    expired: bool,
    age_seconds: u64,
}

#[derive(Serialize)]
struct SessionRescueOutput {
    schema: &'static str,
    mode: &'static str,
    session: SessionRescueIdentity,
    artifacts: Vec<SessionArtifactEntry>,
    workbenches: Vec<SessionWorkbenchEntry>,
    artifact_claims: Vec<SessionArtifactClaim>,
    lanes: Vec<SessionLaneEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    t3_delegates: Option<crate::t3_advisory::SessionT3Delegates>,
    #[serde(skip_serializing_if = "Option::is_none")]
    transcript: Option<RescueTranscript>,
}

#[derive(Serialize)]
struct SessionRescueIdentity {
    #[serde(skip_serializing_if = "Option::is_none")]
    harness: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_activity: Option<String>,
}

#[derive(Serialize)]
struct SessionArtifactEntry {
    file: String,
    kind: String,
    event: String,
    ts: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    open: bool,
}

#[derive(Serialize)]
struct SessionWorkbenchEntry {
    name: String,
    purpose: String,
    path: String,
    storage: String,
    opened_by_session: bool,
    facts: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    files: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stale: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    recent_files: Vec<String>,
}

#[derive(Serialize)]
struct SessionArtifactClaim {
    file: String,
    claim_id: String,
    owner: ClaimIdentity,
    stage: String,
    state: &'static str,
    age_seconds: u64,
    owned_by_session: bool,
}

#[derive(Serialize)]
struct SessionLaneEntry {
    topic: String,
    owner_harness: String,
    owner_session: String,
    state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    item: Option<String>,
    last_activity: String,
    owned_by_session: bool,
}

#[derive(Serialize)]
struct RescueTranscript {
    path: Option<PathBuf>,
    count: usize,
    turns: Vec<Turn>,
    /// The reader that supplied the turns, when any did.
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<&'static str>,
    /// The window the answer rests on, when a reader stopped before the start
    /// of the recording.
    #[serde(skip_serializing_if = "Option::is_none")]
    bound: Option<TranscriptBound>,
    /// Why the transcript is empty, when `count` and the readers do not say.
    /// A `count: 0` consumer separates an absent recording, an unknown
    /// identity, and text outside the read window from this alone.
    #[serde(skip_serializing_if = "Option::is_none")]
    cause: Option<TranscriptCause>,
    /// The reader's diagnostic when lookup or reading could not finish.
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    /// Why a Claude session's subagent lineage withholds unambiguous parent
    /// attribution, when present (unfinished children missing stop evidence or
    /// unreadable subagent lineage).
    #[serde(skip_serializing_if = "Option::is_none")]
    lineage_diagnostic: Option<String>,
    /// The human rendering's lines, composed where the readers are known.
    #[serde(skip)]
    lines: Vec<String>,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
enum TranscriptBound {
    /// A recording file read from its end: the newest `window_bytes`, with
    /// `skipped_bytes` of older recording before it when the read measured
    /// the file.
    FileTail {
        window_bytes: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        skipped_bytes: Option<u64>,
    },
    /// A store read that stopped at the newest `records` records of one kind.
    RecordPage { records: usize, of: String },
    /// A returned turn's text was cut at a fixed length by its source.
    TextCut { turns: usize, chars: usize },
    /// A reader reported an omission it could not name.
    Unnamed,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "kebab-case")]
enum TranscriptCause {
    /// The claim names no session, or one whose harness no reader can read.
    UnknownIdentity,
    /// No reader found a recording for the session.
    NoRecording,
    /// More than one recording matched the claimed id.
    Ambiguous,
    /// The reader could not establish or read the claimed recording.
    Unreadable,
    /// A recording exists, and the read window holds no operator turn because
    /// older text lies outside it.
    OutsideReadBound,
}

impl From<session_store::ReadBound> for TranscriptBound {
    fn from(bound: session_store::ReadBound) -> Self {
        match bound {
            session_store::ReadBound::FileTail { bytes, skipped } => TranscriptBound::FileTail {
                window_bytes: bytes,
                skipped_bytes: (skipped > 0).then_some(skipped),
            },
            session_store::ReadBound::RecordPage { records, of } => {
                TranscriptBound::RecordPage { records, of }
            }
            session_store::ReadBound::TurnText { turns, chars } => {
                TranscriptBound::TextCut { turns, chars }
            }
            session_store::ReadBound::Other => TranscriptBound::Unnamed,
        }
    }
}

impl TranscriptBound {
    /// What a human reads: what was read, what was not, and how to reach the
    /// rest with the `tapes` command, which reads a whole recording.
    fn line(&self, session: &str) -> String {
        match self {
            TranscriptBound::FileTail {
                window_bytes,
                skipped_bytes: Some(skipped),
            } => format!(
                "the newest {window_bytes} bytes of a {}-byte recording; {skipped} earlier bytes were not read",
                window_bytes + skipped
            ),
            TranscriptBound::FileTail {
                window_bytes,
                skipped_bytes: None,
            } => format!(
                "the newest {window_bytes} bytes; older text was not read (`tapes show {session} --full` reads the whole recording)"
            ),
            TranscriptBound::RecordPage { records, of } => format!(
                "the newest {records} {of} records; older records were not read (`tapes show {session} --full` reads the whole recording)"
            ),
            TranscriptBound::TextCut { turns, chars } => format!(
                "{turns} returned turns carry text the store cut at {chars} characters"
            ),
            TranscriptBound::Unnamed => format!(
                "the reader stopped before the start of the recording (`tapes show {session} --full` reads the whole recording)"
            ),
        }
    }
}

impl TranscriptCause {
    fn line(self) -> String {
        match self {
            TranscriptCause::UnknownIdentity => {
                "Unavailable: claim harness/session is unknown".to_string()
            }
            TranscriptCause::NoRecording => {
                "Unavailable: no recording of the claimed session in its harness's store"
                    .to_string()
            }
            TranscriptCause::Ambiguous => {
                "Unavailable: the claimed session lookup is ambiguous".to_string()
            }
            TranscriptCause::Unreadable => {
                "Unreadable: the claimed session lookup could not complete".to_string()
            }
            TranscriptCause::OutsideReadBound => {
                "Outside read bound: the read window holds no operator turn".to_string()
            }
        }
    }
}

/// Read the claimed or rescued session's transcript through the tapes library,
/// which holds every supported harness's store knowledge (including
/// `antigravity`, `claude`, `codex`, `opencode`, and `pi`). A bound the read
/// rested on is reported rather than hidden, and the cause of an empty answer
/// is carried into the machine view.
fn read_transcript(owner: Option<&ClaimIdentity>, tail: usize) -> Result<RescueTranscript> {
    let readable = owner.is_some_and(|owner| {
        !owner.session.trim().is_empty() && session_store::has_store(&owner.harness)
    });
    let Some(owner) = owner.filter(|_| readable) else {
        return Ok(RescueTranscript {
            path: None,
            count: 0,
            turns: Vec::new(),
            source: None,
            bound: None,
            cause: Some(TranscriptCause::UnknownIdentity),
            reason: None,
            lineage_diagnostic: None,
            lines: vec![
                "Source: none (the claim names no session a reader can read)".to_string(),
                TranscriptCause::UnknownIdentity.line(),
            ],
        });
    };

    let (read, lookup_cause, reason, lookup_coverage) =
        match session_store::read_session(&owner.harness, &owner.session) {
            session_store::SessionAnswer::Read(read) => (Some(read), None, None, Vec::new()),
            session_store::SessionAnswer::NoRecording => {
                (None, Some(TranscriptCause::NoRecording), None, Vec::new())
            }
            session_store::SessionAnswer::Ambiguous(reason) => (
                None,
                Some(TranscriptCause::Ambiguous),
                Some(session_store::bounded_reason(&reason)),
                Vec::new(),
            ),
            session_store::SessionAnswer::Unreadable { reason, coverage } => (
                None,
                Some(TranscriptCause::Unreadable),
                Some(session_store::bounded_reason(&reason)),
                coverage,
            ),
        };
    let (turns, bound, path, lineage_diagnostic) = match read {
        Some(read) => (read.turns, read.bound, read.path, read.lineage_diagnostic),
        None => (Vec::new(), None, None, None),
    };
    let withheld = bound.as_ref().is_some_and(|bound| bound.withholds_turns());
    let bound: Option<TranscriptBound> = bound.map(Into::into);
    let source = (!turns.is_empty()).then_some("tapes");
    let cause = lookup_cause
        .or_else(|| (turns.is_empty() && withheld).then_some(TranscriptCause::OutsideReadBound));
    let turns = session_store::operator_view(turns, tail);
    let mut lines = vec![match (source, &reason) {
        (Some(source), _) => format!("Source: {source}"),
        (None, Some(reason)) => format!("Source: none (tapes could not read it: {reason})"),
        (None, None) => "Source: none".to_string(),
    }];
    if let Some(summary) = session_store::format_lookup_coverage(&lookup_coverage) {
        lines.push(format!("Coverage: {summary}"));
    }
    if let Some(path) = &path {
        lines.push(format!("Path: `{}`", path.display()));
    }
    if let Some(bound) = &bound {
        lines.push(format!("Bound: {}", bound.line(&owner.session)));
    }
    if let Some(diagnostic) = &lineage_diagnostic {
        lines.push(format!("Subagents: {diagnostic}"));
    }
    match cause {
        Some(cause) => lines.push(cause.line()),
        None => lines.push(format!("Turns: {}", turns.len())),
    }
    Ok(RescueTranscript {
        path,
        count: turns.len(),
        turns,
        source,
        bound,
        cause,
        reason,
        lineage_diagnostic,
        lines,
    })
}

#[allow(clippy::too_many_arguments)]
pub fn rescue(
    ctx: &Ctx,
    reference: Option<&str>,
    target_session: Option<&str>,
    target_harness: Option<&str>,
    fallback_error: Option<anyhow::Error>,
    json: bool,
    take: bool,
    include_transcript: bool,
    tail: usize,
) -> Result<i32> {
    if let Some(reference) = reference {
        return rescue_change(ctx, reference, json, take, include_transcript, tail);
    }
    rescue_session(
        ctx,
        target_session,
        target_harness,
        fallback_error,
        json,
        take,
        include_transcript,
        tail,
    )
}

fn rescue_change(
    ctx: &Ctx,
    reference: &str,
    json: bool,
    take: bool,
    include_transcript: bool,
    tail: usize,
) -> Result<i32> {
    let rescued_owner = if take {
        let (code, previous_owner) = super::claims::takeover_abandoned(ctx, reference)?;
        if code != 0 {
            return Ok(code);
        }
        let previous_owner =
            previous_owner.context("abandoned takeover did not capture the previous owner")?;
        let store = ctx.store()?;
        let change_id = store.resolve_change(reference)?;
        let (_, state) = ctx.load_state(&store, &change_id)?;
        crate::journal::auto_log(
            ctx,
            &state.slug,
            &format!(
                "rescued change {change_id} from {} via {}/{}",
                previous_owner.actor, previous_owner.harness, previous_owner.session
            ),
        );
        Some(previous_owner)
    } else {
        None
    };

    let store = ctx.store()?;
    let change_id = store.resolve_change(reference)?;
    let (_, state) = ctx.load_state(&store, &change_id)?;
    let report = ctx.report(&store, &state)?;
    let now = Utc::now();
    let claim = state.claim.as_ref().map(|claim| {
        let timing = state::claim_timing_at(claim, now);
        RescueClaim {
            owner: &claim.owner,
            stage: timing.stage,
            active: timing.active,
            stale: timing.stale,
            expired: timing.expired,
            age_seconds: timing.age_seconds,
        }
    });
    let abandoned = state.claim.as_ref().is_some_and(|held| {
        let timing = state::claim_timing_at(held, now);
        let caller = (
            ctx.actor.as_str(),
            ctx.harness.as_deref(),
            ctx.session.as_deref(),
        );
        let owner = (
            held.owner.actor.as_str(),
            Some(held.owner.harness.as_str()),
            Some(held.owner.session.as_str()),
        );
        caller != owner && (timing.stale || timing.expired)
    });
    let open_findings = report
        .findings
        .iter()
        .filter(|finding| {
            !matches!(
                finding.status.as_str(),
                "resolved" | "acceptedrisk" | "obsolete"
            )
        })
        .collect::<Vec<_>>();
    let head_state = match (
        report.latest_patchset.as_ref(),
        report.head_matches_latest_patchset,
    ) {
        (None, _) => "no-patchset",
        (Some(_), true) => "matches",
        (Some(_), false) => "moved-past",
    };
    let transcript_owner = rescued_owner
        .as_ref()
        .or_else(|| state.claim.as_ref().map(|claim| &claim.owner));
    let t3_delegates = crate::t3_advisory::rescue_delegates(&state, transcript_owner);
    let transcript = include_transcript
        .then(|| read_transcript(transcript_owner, tail))
        .transpose()?;
    let base_drift = state.latest_brief().and_then(|brief| {
        status::brief_base_drift(
            &ctx.cwd,
            brief.base_revision.as_deref(),
            report.current_head.as_deref(),
        )
    });
    let output = RescueOutput {
        schema: RESCUE_SCHEMA,
        change_id: &state.change_id,
        title: &state.title,
        brief: state.latest_brief(),
        stage: claim.as_ref().map(|claim| claim.stage.clone()),
        open_findings,
        gates: &report.gates,
        next_action: &report.next_action,
        next_step: crate::render::next_step(&report),
        worktree_dirty: report.worktree_dirty,
        head_state,
        claim,
        abandoned,
        t3_delegates,
        transcript,
        base_drift,
    };

    if json {
        println!("{}", serde_json::to_string_pretty(&output)?);
    } else {
        render(&output);
    }
    Ok(0)
}

#[derive(Clone)]
struct SessionCandidate {
    harness: Option<String>,
    session: String,
    model: Option<String>,
    last_activity: Option<DateTime<Utc>>,
}

/// Inspect a workbench directory on disk (bounded walk) and return up to
/// `MAX_WORKBENCH_RECENT_FILES` relative paths ordered newest first.
fn scan_workbench_recent_files(root: &Path) -> Vec<String> {
    if !root.is_dir() {
        return Vec::new();
    }
    let mut queue = VecDeque::new();
    queue.push_back(PathBuf::new());
    let mut visited = 0usize;
    let mut files: Vec<(SystemTime, String)> = Vec::new();
    while let Some(rel_dir) = queue.pop_front() {
        let abs_dir = if rel_dir.as_os_str().is_empty() {
            root.to_path_buf()
        } else {
            root.join(&rel_dir)
        };
        let Ok(entries) = std::fs::read_dir(&abs_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            visited += 1;
            if visited > MAX_WORKBENCH_WALK_ENTRIES {
                break;
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            let name = entry.file_name();
            let rel = if rel_dir.as_os_str().is_empty() {
                PathBuf::from(&name)
            } else {
                rel_dir.join(&name)
            };
            if ft.is_dir() {
                queue.push_back(rel);
            } else if ft.is_file() {
                let mtime = entry
                    .metadata()
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .unwrap_or(SystemTime::UNIX_EPOCH);
                files.push((mtime, rel.to_string_lossy().into_owned()));
            }
        }
        if visited > MAX_WORKBENCH_WALK_ENTRIES {
            break;
        }
    }
    files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    files
        .into_iter()
        .take(MAX_WORKBENCH_RECENT_FILES)
        .map(|(_, path)| path)
        .collect()
}

fn collect_recent_sessions_best_effort(
    ctx: &Ctx,
    events: &[journal::JournalEvent],
) -> Vec<SessionCandidate> {
    let mut by_key: BTreeMap<(Option<String>, String), SessionCandidate> = BTreeMap::new();
    let recent: Vec<RecentSession> =
        if super::workspace::has_git_repository(&ctx.cwd).unwrap_or(false) {
            journal::recent_sessions(ctx, 50)
                .map(|(rows, _)| rows)
                .unwrap_or_default()
        } else {
            session_store::project_sessions(&ctx.cwd, 50)
                .map(|(rows, _)| rows)
                .unwrap_or_default()
        };
    for row in recent {
        if row.session.trim().is_empty() {
            continue;
        }
        let harness = (!row.harness.trim().is_empty()).then_some(row.harness);
        let entry = by_key
            .entry((harness.clone(), row.session.clone()))
            .or_insert_with(|| SessionCandidate {
                harness,
                session: row.session,
                model: row.model.clone(),
                last_activity: row.last_activity,
            });
        if row.last_activity > entry.last_activity {
            entry.last_activity = row.last_activity;
            if row.model.is_some() {
                entry.model = row.model;
            }
        } else if entry.model.is_none() && row.model.is_some() {
            entry.model = row.model;
        }
    }
    for event in events {
        let Some(sess) = event.session().filter(|s| !s.trim().is_empty()) else {
            continue;
        };
        let harness = event
            .harness()
            .filter(|h| !h.trim().is_empty())
            .map(str::to_owned);
        let ts = event.timestamp();
        let ev_model = serde_json::to_value(event)
            .ok()
            .and_then(|v| v["model"].as_str().map(str::to_owned));
        let entry = by_key
            .entry((harness.clone(), sess.to_owned()))
            .or_insert_with(|| SessionCandidate {
                harness,
                session: sess.to_owned(),
                model: ev_model.clone(),
                last_activity: ts,
            });
        if ts > entry.last_activity {
            entry.last_activity = ts;
            if ev_model.is_some() {
                entry.model = ev_model;
            }
        } else if entry.model.is_none() && ev_model.is_some() {
            entry.model = ev_model;
        }
    }
    let mut list: Vec<SessionCandidate> = by_key.into_values().collect();
    list.sort_by(|a, b| {
        b.last_activity
            .cmp(&a.last_activity)
            .then_with(|| a.session.cmp(&b.session))
    });
    list
}

#[allow(clippy::too_many_arguments)]
fn rescue_session(
    ctx: &Ctx,
    target_session: Option<&str>,
    target_harness: Option<&str>,
    fallback_error: Option<anyhow::Error>,
    json: bool,
    take: bool,
    include_transcript: bool,
    tail: usize,
) -> Result<i32> {
    if take {
        bail!("--take only applies to change or artifact claims, not session-level rescue");
    }
    let now = Utc::now();
    let journal_dir = journal::resolve_dir(&ctx.cwd).ok();
    let events = journal_dir
        .as_deref()
        .and_then(|dir| journal::read_events(dir).ok())
        .unwrap_or_default();
    let open_items = journal::collect_open(ctx, None, true).ok();
    let candidates = collect_recent_sessions_best_effort(ctx, &events);
    let lanes_raw = journal::lanes_from_journal(&events, now);

    // Collect all open/expired artifact claims across the journal.
    let mut claimed_files: BTreeSet<&str> = BTreeSet::new();
    for event in &events {
        if let Some(file) = event.file.as_deref() {
            claimed_files.insert(file);
        }
    }
    let mut raw_claims = Vec::new();
    for file in claimed_files {
        for claim in journal::open_artifact_claims(&events, file) {
            raw_claims.push((file.to_owned(), claim));
        }
    }

    let open_workbench_count = open_items
        .as_ref()
        .map_or(0, |items| items.workbenches.len());
    let open_artifact_count = open_items.as_ref().map_or(0, |items| {
        let (a, b, c) = items.tier_counts();
        a + b + c
    });
    let has_planning_context = open_workbench_count > 0
        || open_artifact_count > 0
        || !candidates.is_empty()
        || !lanes_raw.is_empty()
        || !raw_claims.is_empty();

    if target_session.is_none() && !has_planning_context {
        if let Some(err) = fallback_error {
            return Err(err);
        }
        bail!("cannot infer a change, and no planning sessions, open workbenches, or open journal items were found");
    }

    // Resolve the target session identity.
    let resolved: Option<SessionCandidate> = match target_session {
        Some(requested) => {
            let requested = requested.trim();
            if requested.is_empty() {
                bail!("--session cannot be empty");
            }
            let exact = candidates.iter().find(|c| {
                c.session == requested
                    && target_harness.is_none_or(|h| c.harness.as_deref() == Some(h))
            });
            let matched = exact.cloned().or_else(|| {
                if requested.len() >= 4 {
                    let prefix_matches: Vec<&SessionCandidate> = candidates
                        .iter()
                        .filter(|c| {
                            c.session.starts_with(requested)
                                && target_harness.is_none_or(|h| c.harness.as_deref() == Some(h))
                        })
                        .collect();
                    if prefix_matches.len() == 1 {
                        return Some(prefix_matches[0].clone());
                    }
                }
                None
            });
            Some(match matched {
                Some(mut candidate) => {
                    if let Some(h) = target_harness {
                        candidate.harness = Some(h.to_owned());
                    }
                    candidate
                }
                None => SessionCandidate {
                    harness: target_harness.map(str::to_owned),
                    session: requested.to_owned(),
                    model: None,
                    last_activity: None,
                },
            })
        }
        None => {
            // Prefer the most recent session other than the current caller so an
            // incoming lead rescuing an interrupted predecessor lands on it directly.
            let caller_harness = ctx.harness.as_deref();
            let caller_session = ctx.session.as_deref();
            candidates
                .iter()
                .find(|c| {
                    let same_session = caller_session == Some(c.session.as_str());
                    let same_harness = caller_harness.is_none()
                        || c.harness.is_none()
                        || caller_harness == c.harness.as_deref();
                    !(same_session && same_harness)
                })
                .or_else(|| candidates.first())
                .cloned()
        }
    };

    let target_sess_id = resolved.as_ref().map(|r| r.session.as_str());
    let target_harness_resolved = resolved.as_ref().and_then(|r| r.harness.as_deref());

    // Collect recent journal artifacts written/touched by the rescued session
    // and any recorded T3 session_links from those events.
    let mut artifacts = Vec::new();
    let mut seen_artifact_files = BTreeSet::new();
    let mut session_links = Vec::new();
    for event in events.iter().rev() {
        let matches_session = match target_sess_id {
            Some(sess) => {
                event.session() == Some(sess)
                    && target_harness_resolved
                        .is_none_or(|h| event.harness().is_none_or(|eh| eh == h))
            }
            None => true,
        };
        if !matches_session {
            continue;
        }
        let ev_val = serde_json::to_value(event).ok();
        if let Some(link) = ev_val
            .as_ref()
            .and_then(|v| v["session_link"].as_str())
            .filter(|s| !s.trim().is_empty())
        {
            session_links.push(link.to_owned());
        }
        let Some(file) = event.file.as_deref() else {
            continue;
        };
        if !seen_artifact_files.insert(file.to_owned()) {
            continue;
        }
        let kind = journal::parse_artifact_name(file)
            .map(|(_, kind, _)| kind)
            .unwrap_or_else(|| event.event.clone());
        let ts = ev_val
            .as_ref()
            .and_then(|v| v["ts"].as_str())
            .map(str::to_owned)
            .or_else(|| {
                event
                    .timestamp()
                    .map(|t| t.to_rfc3339_opts(SecondsFormat::Secs, true))
            })
            .unwrap_or_default();
        let title = ev_val
            .as_ref()
            .and_then(|v| v["title"].as_str())
            .filter(|t| !t.trim().is_empty())
            .map(str::to_owned);
        artifacts.push(SessionArtifactEntry {
            file: file.to_owned(),
            kind,
            event: event.event.clone(),
            ts,
            title,
            open: !journal::is_consumed(&events, file),
        });
        if artifacts.len() >= MAX_SESSION_ARTIFACTS {
            break;
        }
    }

    // Open workbenches, highlighting any opened or linked by the rescued session.
    let mut workbenches = Vec::new();
    if let Some(items) = &open_items {
        for wb in &items.workbenches {
            let val = serde_json::to_value(wb).unwrap_or_default();
            let path = val["path"].as_str().unwrap_or_default().to_owned();
            let storage = val["storage"].as_str().unwrap_or("unknown").to_owned();
            let opened_by_session = target_sess_id.is_some_and(|sess| {
                let opener_matches = val["opened_by"]["session"].as_str() == Some(sess)
                    && target_harness_resolved.is_none_or(|h| {
                        val["opened_by"]["harness"]
                            .as_str()
                            .is_none_or(|oh| oh == h)
                    });
                let artifact_matches = val["artifacts"].as_array().is_some_and(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str())
                        .any(|f| seen_artifact_files.contains(f))
                });
                opener_matches || artifact_matches
            });
            let recent_files = if storage == "hot" && !path.is_empty() {
                scan_workbench_recent_files(Path::new(&path))
            } else {
                Vec::new()
            };
            workbenches.push(SessionWorkbenchEntry {
                name: wb.name().to_owned(),
                purpose: wb.purpose().to_owned(),
                path,
                storage,
                opened_by_session,
                facts: wb.facts(),
                files: val["files"].as_u64(),
                bytes: val["bytes"].as_u64(),
                stale: val["stale"].as_bool(),
                recent_files,
            });
        }
        // Highlight session-owned/linked workbenches first while preserving newest-first within groups.
        workbenches.sort_by_key(|wb| !wb.opened_by_session);
    }

    // Open/expired artifact claims, session-owned first.
    let mut artifact_claims: Vec<SessionArtifactClaim> = raw_claims
        .into_iter()
        .map(|(file, claim)| {
            let timing = state::claim_timing_at(&claim.state, now);
            let state_label = if timing.expired {
                "expired"
            } else if timing.stale {
                "stale"
            } else {
                "active"
            };
            let owned_by_session = target_sess_id.is_some_and(|sess| {
                claim.state.owner.session == sess
                    && target_harness_resolved.is_none_or(|h| claim.state.owner.harness == h)
            });
            SessionArtifactClaim {
                file,
                claim_id: claim.state.claim_id,
                owner: claim.state.owner,
                stage: timing.stage,
                state: state_label,
                age_seconds: timing.age_seconds,
                owned_by_session,
            }
        })
        .collect();
    artifact_claims.sort_by(|a, b| {
        b.owned_by_session
            .cmp(&a.owned_by_session)
            .then_with(|| a.file.cmp(&b.file))
    });

    // Active/expired lanes, session-owned first.
    let mut lanes: Vec<SessionLaneEntry> = lanes_raw
        .into_iter()
        .map(|lane| {
            let owned_by_session = target_sess_id.is_some_and(|sess| {
                lane.owner.session == sess
                    && target_harness_resolved.is_none_or(|h| lane.owner.harness == h)
            });
            SessionLaneEntry {
                topic: lane.topic,
                owner_harness: lane.owner.harness,
                owner_session: lane.owner.session,
                state: lane.state,
                item: lane.item.map(|item| item.to_string()),
                last_activity: lane.last_activity,
                owned_by_session,
            }
        })
        .collect();
    lanes.sort_by(|a, b| {
        b.owned_by_session
            .cmp(&a.owned_by_session)
            .then_with(|| a.topic.cmp(&b.topic))
    });

    // Advisory T3 delegates for the rescued session/thread.
    let t3_delegates = target_sess_id.and_then(|sess| {
        crate::t3_advisory::session_delegates(target_harness_resolved, sess, &session_links)
    });

    // Optional transcript tail using fixed read_transcript (supporting antigravity, claude, codex, opencode, pi).
    let transcript = if include_transcript {
        let owner = match (target_harness_resolved, target_sess_id) {
            (Some(harness), Some(session)) => Some(ClaimIdentity {
                actor: String::new(),
                harness: harness.to_owned(),
                session: session.to_owned(),
            }),
            _ => None,
        };
        Some(read_transcript(owner.as_ref(), tail)?)
    } else {
        None
    };

    let output = SessionRescueOutput {
        schema: RESCUE_SCHEMA,
        mode: "session",
        session: SessionRescueIdentity {
            harness: resolved.as_ref().and_then(|r| r.harness.clone()),
            session: resolved.as_ref().map(|r| r.session.clone()),
            model: resolved.as_ref().and_then(|r| r.model.clone()),
            last_activity: resolved.as_ref().and_then(|r| {
                r.last_activity
                    .map(|ts| ts.to_rfc3339_opts(SecondsFormat::Secs, true))
            }),
        },
        artifacts,
        workbenches,
        artifact_claims,
        lanes,
        t3_delegates,
        transcript,
    };

    if json {
        println!("{}", serde_json::to_string_pretty(&output)?);
    } else {
        render_session(&output);
    }
    Ok(0)
}

fn render_session(output: &SessionRescueOutput) {
    let heading = match (
        output.session.harness.as_deref(),
        output.session.session.as_deref(),
    ) {
        (Some(harness), Some(session)) => format!("# Session Rescue (`{harness}/{session}`)"),
        (None, Some(session)) => format!("# Session Rescue (`{session}`)"),
        _ => "# Session Rescue (planning context)".to_string(),
    };
    println!("{heading}");

    println!("\n## Session\n");
    println!(
        "- Harness: {}",
        output.session.harness.as_deref().unwrap_or("(unknown)")
    );
    println!(
        "- Session: {}",
        output
            .session
            .session
            .as_deref()
            .map(|s| format!("`{s}`"))
            .unwrap_or_else(|| "(none recorded)".to_string())
    );
    if let Some(model) = &output.session.model {
        println!("- Model: `{model}`");
    }
    if let Some(last) = &output.session.last_activity {
        println!("- Last activity: {last}");
    }

    if let Some(t3) = &output.t3_delegates {
        println!("\n## T3 Delegates (advisory, {})\n", t3.summary.basis);
        for line in t3.summary.rescue_lines() {
            println!("- {line}");
        }
        if !t3.highlighted.is_empty() {
            println!("- Active / failed delegates:");
            for delegate in &t3.highlighted {
                println!("  - {}", delegate.compact_label());
            }
        }
    }

    println!("\n## Recent Journal Artifacts\n");
    if output.artifacts.is_empty() {
        println!("- (none)");
    } else {
        for entry in &output.artifacts {
            let state = if entry.open { "open" } else { "closed" };
            let title = entry
                .title
                .as_deref()
                .map(|t| format!(" — {t}"))
                .unwrap_or_default();
            println!(
                "- `{}` [{} / {}] ({}){title}",
                entry.file, entry.kind, state, entry.ts
            );
        }
    }

    println!("\n## Open Workbenches\n");
    if output.workbenches.is_empty() {
        println!("- (none)");
    } else {
        for wb in &output.workbenches {
            let owner_tag = if wb.opened_by_session {
                " [this session]"
            } else {
                ""
            };
            println!(
                "- `{}`{owner_tag}: {} ({}) — `{}`",
                wb.name, wb.purpose, wb.facts, wb.path
            );
            if !wb.recent_files.is_empty() {
                println!("  - Recent files: {}", wb.recent_files.join(", "));
            }
        }
    }

    println!("\n## Artifact Claims\n");
    if output.artifact_claims.is_empty() {
        println!("- (none)");
    } else {
        for claim in &output.artifact_claims {
            let tag = if claim.owned_by_session {
                " [this session]"
            } else {
                ""
            };
            println!(
                "- `{}` (`{}`){tag}: {} via {}/{} — `{}` ({}, {}s ago)",
                claim.file,
                claim.claim_id,
                claim.owner.actor,
                claim.owner.harness,
                claim.owner.session,
                claim.stage,
                claim.state,
                claim.age_seconds
            );
        }
    }

    println!("\n## Active Lanes\n");
    if output.lanes.is_empty() {
        println!("- (none)");
    } else {
        for lane in &output.lanes {
            let tag = if lane.owned_by_session {
                " [this session]"
            } else {
                ""
            };
            let item = lane
                .item
                .as_deref()
                .map(|i| format!(" ({i})"))
                .unwrap_or_default();
            println!(
                "- `{}`{item}{tag}: {}/{} — {} (last {})",
                lane.topic, lane.owner_harness, lane.owner_session, lane.state, lane.last_activity
            );
        }
    }

    if let Some(transcript) = &output.transcript {
        println!("\n## Transcript\n");
        for line in &transcript.lines {
            println!("- {line}");
        }
        for turn in &transcript.turns {
            match &turn.ts {
                Some(ts) => println!("\n### {} ({ts})\n\n{}", turn.role, turn.text),
                None => println!("\n### {}\n\n{}", turn.role, turn.text),
            }
        }
    }
}

fn render(output: &RescueOutput<'_>) {
    println!("# {} (`{}`)", output.title, output.change_id);
    if let Some(brief) = output.brief {
        println!("\n## Brief\n");
        if let Some(base_revision) = &brief.base_revision {
            let drift = output
                .base_drift
                .as_ref()
                .and_then(BriefBaseDrift::annotation)
                .unwrap_or_default();
            println!("- Base revision: `{base_revision}`{drift}\n");
        }
        if !brief.acceptance_probes.is_empty() {
            println!("- Acceptance probes:");
            for probe in &brief.acceptance_probes {
                println!(
                    "  - `{}`: `{}`{}",
                    probe.name,
                    probe.command,
                    probe.display_suffix()
                );
            }
            println!();
        }
        print!("{}", brief.body);
        if !brief.body.ends_with('\n') {
            println!();
        }
    }
    println!("\n## Claim / Stage\n");
    match &output.claim {
        Some(claim) => {
            println!(
                "- Owner: {} via {}/{}",
                claim.owner.actor, claim.owner.harness, claim.owner.session
            );
            println!("- Stage: `{}`", claim.stage);
            println!(
                "- State: {}",
                if claim.expired {
                    "expired"
                } else if claim.stale {
                    "stale"
                } else {
                    "active"
                }
            );
            println!("- Last activity: {}s ago", claim.age_seconds);
        }
        None => println!("- (unclaimed)"),
    }
    if let Some(t3_delegates) = &output.t3_delegates {
        println!("\n## T3 Delegates (advisory, {})\n", t3_delegates.basis);
        for line in t3_delegates.rescue_lines() {
            println!("- {line}");
        }
    }
    if let Some(transcript) = &output.transcript {
        println!("\n## Transcript\n");
        for line in &transcript.lines {
            println!("- {line}");
        }
        for turn in &transcript.turns {
            match &turn.ts {
                Some(ts) => println!("\n### {} ({ts})\n\n{}", turn.role, turn.text),
                None => println!("\n### {}\n\n{}", turn.role, turn.text),
            }
        }
    }
    println!("\n## Worktree\n");
    println!(
        "- Branch head: {}",
        match output.head_state {
            "no-patchset" => "no patchset recorded",
            "matches" => "matches the newest patchset",
            _ => "has moved past the newest patchset",
        }
    );
    println!(
        "- Uncommitted edits: {}",
        match output.worktree_dirty {
            Some(true) => "present",
            Some(false) => "absent",
            None => "unknown",
        }
    );
    println!("\n## Open Findings\n");
    if output.open_findings.is_empty() {
        println!("- (none)");
    } else {
        for finding in &output.open_findings {
            let reason = finding
                .resolution_commit_status
                .as_ref()
                .filter(|status| status.leaves_open())
                .and_then(crate::status::ResolutionCommitStatus::reason_summary)
                .map(|reason| format!(" ({reason})"))
                .unwrap_or_default();
            println!(
                "- `{}` [{}] {}{reason}",
                finding.id, finding.status, finding.summary
            );
        }
    }
    println!("\n## Gates at Head\n");
    if output.gates.is_empty() {
        println!("- (none)");
    } else {
        for gate in output.gates {
            println!("- {}: {}", gate.name, crate::render::gate_line(gate));
        }
    }
    println!("\n## Assessment\n");
    println!(
        "- Abandoned: {}",
        if output.abandoned { "yes" } else { "no" }
    );
    println!("\nNext step: {}", output.next_step);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rescue_bounds_and_cleans_ambiguous_and_unreadable_reasons() {
        let oversized = format!(
            "native session query \"sess-1\" could not be completed: head\n\t{}tail-cause",
            "é".repeat(300)
        );
        let bounded = session_store::bounded_reason(&oversized);
        assert_eq!(bounded.chars().count(), 240, "{bounded}");
        assert!(bounded.starts_with("head "), "{bounded}");
        assert!(bounded.ends_with("tail-cause"), "{bounded}");
        assert!(bounded.contains('…'), "{bounded}");
        assert!(!bounded.contains('\n'), "{bounded}");
        assert!(!bounded.contains("native session query"), "{bounded}");
    }
}
