use super::*;
use crate::journal;
use crate::session_store::{self, RecentSession, Turn};
use crate::state::{Brief, ClaimIdentity};
use crate::status::{self, BriefBaseDrift, FindingSummary, GateStatus};
use agent_tapes_core::backend::{self as tapes_backend, Backend as TapesBackend};
use agent_tapes_core::endings::{self as tapes_endings, Fact as EndingFact};
use agent_tapes_core::lineage::Lineage as TapesLineage;
use agent_tapes_core::model::{
    Role as TapesRole, SourceBound as TapesSourceBound, TerminalObservation,
    Transcript as TapesTranscript, TurnKind as TapesTurnKind,
};
use agent_tapes_core::{LookupCoverage, ResolveError};
use chrono::{DateTime, SecondsFormat, Utc};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const RESCUE_SCHEMA: &str = "arc-rescue/5";
const MAX_SESSION_ARTIFACTS: usize = 20;
const MAX_WORKBENCH_RECENT_FILES: usize = 8;
const MAX_WORKBENCH_WALK_ENTRIES: usize = 256;
const SESSION_TAIL_READ_BYTES: u64 = 128 * 1024;
const SESSION_TAIL_TURNS: usize = 16;
const MAX_LAST_TURN_TEXT_CHARS: usize = 200;
const MAX_OLDER_FAILED_DELEGATES_DISPLAY: usize = 5;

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
    t3_delegates: Option<crate::host::t3::T3DelegateAdvisory>,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    last_turn: Option<SessionLastTurn>,
    artifacts: Vec<SessionArtifactEntry>,
    workbenches: Vec<SessionWorkbenchEntry>,
    artifact_claims: Vec<SessionArtifactClaim>,
    lanes: Vec<SessionLaneEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    t3_context: Option<crate::host::t3::T3ThreadContext>,
    #[serde(skip_serializing_if = "Option::is_none")]
    t3_delegates: Option<crate::host::t3::SessionT3Delegates>,
    #[serde(skip_serializing_if = "Option::is_none")]
    transcript: Option<RescueTranscript>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
struct SessionLastTurn {
    status: &'static str,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    facts: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    terminal_outcome: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    terminal_message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    trailing_record: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    unanswered_request: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    timestamp: Option<String>,
}

impl SessionLastTurn {
    fn is_notable(&self) -> bool {
        matches!(
            self.status,
            "failed"
                | "interrupted"
                | "unanswered_operator_request"
                | "call_without_result"
                | "results_without_narration"
        ) || self.unanswered_request.is_some()
    }

    fn render_line(&self) -> String {
        let status_label = match self.status {
            "unanswered_operator_request" => "unanswered operator request",
            "call_without_result" => "tool call without result",
            "results_without_narration" => "tool results without narration",
            other => other,
        };
        let detail = match (
            self.terminal_outcome.as_deref(),
            self.terminal_message.as_deref(),
        ) {
            (Some(outcome), Some(msg))
                if !msg.eq_ignore_ascii_case(outcome)
                    && !outcome.eq_ignore_ascii_case(self.status) =>
            {
                format!(" ({outcome}: {msg})")
            }
            (_, Some(msg)) => format!(" ({msg})"),
            (Some(outcome), None) if !outcome.eq_ignore_ascii_case(self.status) => {
                format!(" ({outcome})")
            }
            _ => String::new(),
        };
        let request = match &self.unanswered_request {
            Some(req) if self.status == "unanswered_operator_request" => format!(": \"{req}\""),
            Some(req) => format!("; operator's latest request unanswered: \"{req}\""),
            None => String::new(),
        };
        let ts = match &self.timestamp {
            Some(ts) => format!(" ({ts})"),
            None => String::new(),
        };
        format!("{status_label}{detail}{request}{ts}")
    }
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
    actionable: bool,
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
    let t3_delegates = crate::host::t3::rescue_delegates(&state, transcript_owner);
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

fn is_actionable_kind(kind: &str) -> bool {
    matches!(
        kind,
        "todo"
            | "handoff"
            | "inbox"
            | "plan"
            | "discussion"
            | "later"
            | "feature-request"
            | "feedback"
    )
}

/// Sanitize untrusted recording text into a single bounded line with control
/// characters, newlines, and Unicode line separators collapsed so recording
/// text can never inject lines into terminal output.
fn sanitize_single_line(text: &str, max_chars: usize) -> Option<String> {
    if max_chars == 0 {
        return None;
    }
    let collapsed = text
        .split(|c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
        .flat_map(str::split_whitespace)
        .collect::<Vec<_>>()
        .join(" ");
    if collapsed.is_empty() {
        return None;
    }
    let mut chars = collapsed.chars();
    let kept: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        let mut truncated: String = kept.chars().take(max_chars.saturating_sub(1)).collect();
        truncated.push('…');
        Some(truncated)
    } else {
        Some(kept)
    }
}

/// Extract the first non-empty line of an operator prompt after stripping
/// known harness envelopes, sanitized to one bounded line.
fn first_sanitized_line(raw: &str, max_chars: usize) -> Option<String> {
    let stripped = agent_tapes_core::model::without_known_envelopes(raw);
    for line in stripped.lines() {
        if let Some(clean) = sanitize_single_line(line, max_chars) {
            return Some(clean);
        }
    }
    None
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TerminalClass {
    Interrupted,
    Failed,
    Ok,
}

fn classify_terminal(term: &TerminalObservation) -> TerminalClass {
    let outcome_lower = term
        .outcome
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let payload_lower = term
        .payload_type
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    let is_ok_outcome = matches!(
        outcome_lower.as_deref(),
        Some("ok" | "success" | "succeeded" | "completed" | "complete" | "done")
    );
    let is_interrupted = payload_lower
        .as_deref()
        .is_some_and(|p| p.contains("abort") || p.contains("interrupt") || p.contains("cancel"))
        || outcome_lower.as_deref().is_some_and(|o| {
            o.contains("abort") || o.contains("interrupt") || o.contains("cancel")
        });
    if is_interrupted {
        return TerminalClass::Interrupted;
    }
    let is_failed = payload_lower
        .as_deref()
        .is_some_and(|p| p.contains("error") || p.contains("fail"))
        || outcome_lower.is_some() && !is_ok_outcome
        || (term.code.is_some() && !is_ok_outcome)
        || (term
            .message
            .as_ref()
            .is_some_and(|m| !m.text.trim().is_empty())
            && !is_ok_outcome);
    if is_failed {
        TerminalClass::Failed
    } else {
        TerminalClass::Ok
    }
}

/// Derive a compact `SessionLastTurn` summary from a native tapes `Transcript`
/// without performing any lineage walk.
fn derive_last_turn(transcript: TapesTranscript) -> Option<SessionLastTurn> {
    let last_operator = transcript
        .turns
        .iter()
        .rev()
        .find(|t| t.kind == TapesTurnKind::Operator);
    let last_assistant = transcript
        .turns
        .iter()
        .rev()
        .find(|t| t.kind == TapesTurnKind::Assistant);
    let last_operator_text =
        last_operator.and_then(|t| first_sanitized_line(&t.text, MAX_LAST_TURN_TEXT_CHARS));
    let last_operator_ts = last_operator.and_then(|t| t.ts);
    let last_assistant_ts = last_assistant.and_then(|t| t.ts);
    let last_turn_ts = transcript.turns.last().and_then(|t| t.ts);

    let ending = tapes_endings::ending(
        transcript,
        Ok(TapesLineage::default()),
        SESSION_TAIL_TURNS,
        false,
    );

    let current_terminal = ending.terminal.as_ref().filter(|term| {
        let Some(term_ts) = term.timestamp else {
            return true;
        };
        let superseded_by_assistant = last_assistant_ts.is_some_and(|asst_ts| asst_ts > term_ts);
        let superseded_by_operator = last_operator_ts.is_some_and(|op_ts| op_ts > term_ts);
        !superseded_by_assistant && !superseded_by_operator
    });

    if ending.last_turn.is_none() && current_terminal.is_none() && ending.trailing_record.is_none()
    {
        return None;
    }

    let terminal_state = current_terminal.map(classify_terminal);
    let terminal_aborted_or_failed = matches!(
        terminal_state,
        Some(TerminalClass::Failed | TerminalClass::Interrupted)
    );
    let has_unanswered_op = ending
        .facts
        .contains(&EndingFact::OperatorTurnAfterAssistant);
    let has_call_without_result = ending.facts.contains(&EndingFact::CallWithoutResult);
    let has_results_without_narration = ending.facts.contains(&EndingFact::ResultsWithoutNarration);
    let has_assistant_close = ending.facts.contains(&EndingFact::AssistantClose);

    let status = match terminal_state {
        Some(TerminalClass::Failed) => "failed",
        Some(TerminalClass::Interrupted) => "interrupted",
        _ if has_unanswered_op => "unanswered_operator_request",
        _ if has_call_without_result => "call_without_result",
        _ if has_results_without_narration => "results_without_narration",
        _ if has_assistant_close => "assistant_close",
        _ => "unknown",
    };

    let unanswered_request = if has_unanswered_op
        || (terminal_aborted_or_failed
            && last_operator_text.is_some()
            && current_terminal.is_some_and(|term| match (term.timestamp, last_operator_ts) {
                (Some(term_ts), Some(op_ts)) => term_ts >= op_ts,
                _ => true,
            })) {
        last_operator_text
    } else {
        None
    };

    let terminal_outcome = current_terminal.and_then(|term| {
        term.outcome
            .as_deref()
            .and_then(|o| sanitize_single_line(o, MAX_LAST_TURN_TEXT_CHARS))
            .or_else(|| {
                if !terminal_aborted_or_failed {
                    return None;
                }
                term.code
                    .as_ref()
                    .and_then(|v| v.as_str())
                    .and_then(|c| sanitize_single_line(c, MAX_LAST_TURN_TEXT_CHARS))
                    .or_else(|| {
                        term.payload_type
                            .as_deref()
                            .and_then(|p| sanitize_single_line(p, MAX_LAST_TURN_TEXT_CHARS))
                    })
            })
    });
    let terminal_message = current_terminal.and_then(|term| {
        term.message
            .as_ref()
            .and_then(|m| sanitize_single_line(&m.text, MAX_LAST_TURN_TEXT_CHARS))
    });
    let trailing_record = ending
        .trailing_record
        .as_ref()
        .and_then(|r| sanitize_single_line(&r.kind, MAX_LAST_TURN_TEXT_CHARS));
    let timestamp = current_terminal
        .and_then(|t| t.timestamp)
        .or(last_turn_ts)
        .or(last_operator_ts)
        .or_else(|| ending.trailing_record.as_ref().and_then(|r| r.timestamp))
        .or(ending.source.ts)
        .map(|ts| ts.to_rfc3339_opts(SecondsFormat::Secs, true));
    let facts = ending
        .facts
        .iter()
        .map(|fact| fact.label().to_owned())
        .collect();

    Some(SessionLastTurn {
        status,
        facts,
        terminal_outcome,
        terminal_message,
        trailing_record,
        unanswered_request,
        timestamp,
    })
}

struct SessionRecordingInspection {
    last_turn: Option<SessionLastTurn>,
    transcript: Option<RescueTranscript>,
    resolved_harness: Option<String>,
    resolved_last_activity: Option<DateTime<Utc>>,
}

fn unknown_identity_transcript() -> RescueTranscript {
    RescueTranscript {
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
    }
}

fn transcript_from_tapes(
    session_id: &str,
    transcript: &TapesTranscript,
    tail: usize,
) -> RescueTranscript {
    let turns: Vec<Turn> = transcript
        .turns
        .iter()
        .filter_map(|turn| {
            let role = match turn.role {
                TapesRole::User => "user",
                TapesRole::Assistant => "assistant",
                _ => return None,
            };
            (!turn.text.is_empty()).then(|| Turn {
                role: role.to_string(),
                text: turn.text.clone(),
                ts: turn.ts.map(|ts| ts.to_rfc3339()),
            })
        })
        .collect();
    let source_length = transcript.read.as_ref().map(|read| read.source_length);
    let read_bound = transcript
        .truncation
        .source
        .first()
        .map(|bound| match bound {
            TapesSourceBound::FileTail { bytes } => session_store::ReadBound::FileTail {
                bytes: *bytes,
                skipped: source_length.unwrap_or(*bytes).saturating_sub(*bytes),
            },
            TapesSourceBound::RecordPage { records, of } => session_store::ReadBound::RecordPage {
                records: *records,
                of: of.clone(),
            },
            TapesSourceBound::TurnText { turns, chars } => session_store::ReadBound::TurnText {
                turns: *turns,
                chars: *chars,
            },
            _ => session_store::ReadBound::Other,
        });
    let path = transcript
        .session
        .source
        .location
        .as_ref()
        .filter(|location| !location.locator.is_empty())
        .map(|location| PathBuf::from(&location.locator))
        .filter(|path| path.is_file());
    let withheld = read_bound
        .as_ref()
        .is_some_and(session_store::ReadBound::withholds_turns);
    let bound: Option<TranscriptBound> = read_bound.map(Into::into);
    let source = (!turns.is_empty()).then_some("tapes");
    let cause = (turns.is_empty() && withheld).then_some(TranscriptCause::OutsideReadBound);
    let turns = session_store::operator_view(turns, tail);
    let mut lines = vec![match source {
        Some(source) => format!("Source: {source}"),
        None => "Source: none".to_string(),
    }];
    if let Some(path) = &path {
        lines.push(format!("Path: `{}`", path.display()));
    }
    if let Some(bound) = &bound {
        lines.push(format!("Bound: {}", bound.line(session_id)));
    }
    match cause {
        Some(cause) => lines.push(cause.line()),
        None => lines.push(format!("Turns: {}", turns.len())),
    }
    RescueTranscript {
        path,
        count: turns.len(),
        turns,
        source,
        bound,
        cause,
        reason: None,
        lineage_diagnostic: None,
        lines,
    }
}

fn transcript_from_lookup_error(
    cause: TranscriptCause,
    reason: Option<String>,
    coverage: &[LookupCoverage],
) -> RescueTranscript {
    let mut lines = vec![match &reason {
        Some(reason) => format!("Source: none (tapes could not read it: {reason})"),
        None => "Source: none".to_string(),
    }];
    if let Some(summary) = session_store::format_lookup_coverage(coverage) {
        lines.push(format!("Coverage: {summary}"));
    }
    lines.push(cause.line());
    RescueTranscript {
        path: None,
        count: 0,
        turns: Vec::new(),
        source: None,
        bound: None,
        cause: Some(cause),
        reason,
        lineage_diagnostic: None,
        lines,
    }
}

fn classify_session_resolve_error(
    error: ResolveError,
) -> (TranscriptCause, Option<String>, Vec<LookupCoverage>) {
    match error {
        ResolveError::NotFound {
            truncated,
            diagnostics,
            coverage,
            ..
        } => {
            let has_diag = diagnostics.iter().any(|d| !d.trim().is_empty());
            let complete = !truncated && !has_diag && coverage.iter().all(|s| s.complete);
            if complete {
                (TranscriptCause::NoRecording, None, Vec::new())
            } else {
                let raw = diagnostics
                    .iter()
                    .map(String::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join("; ");
                let reason = if raw.is_empty() {
                    "candidate coverage is incomplete".to_string()
                } else {
                    session_store::bounded_reason(&raw)
                };
                (TranscriptCause::Unreadable, Some(reason), coverage)
            }
        }
        error @ ResolveError::Ambiguous { .. } => (
            TranscriptCause::Ambiguous,
            Some(session_store::bounded_reason(&error.to_string())),
            Vec::new(),
        ),
        ResolveError::Incomplete {
            diagnostics,
            coverage,
            ..
        }
        | ResolveError::BackendFailed {
            failures: diagnostics,
            coverage,
            ..
        } => {
            let raw = diagnostics
                .iter()
                .map(String::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("; ");
            let reason = if raw.is_empty() {
                "session lookup could not complete".to_string()
            } else {
                session_store::bounded_reason(&raw)
            };
            (TranscriptCause::Unreadable, Some(reason), coverage)
        }
        error => (
            TranscriptCause::Unreadable,
            Some(session_store::bounded_reason(&error.to_string())),
            Vec::new(),
        ),
    }
}

/// Inspect a rescued session's native recording in a single pass.
///
/// Without `--transcript`, this performs a bounded 128 KiB tail read of up to
/// 16 turns strictly to populate `last_turn`. With `--transcript`, it performs
/// one normal transcript read and derives both `transcript` and `last_turn`
/// from the same read so the recording is never read twice.
fn read_session_recording(
    harness: Option<&str>,
    session: Option<&str>,
    include_transcript: bool,
    tail: usize,
) -> SessionRecordingInspection {
    let Some(sess) = session.map(str::trim).filter(|s| !s.is_empty()) else {
        return SessionRecordingInspection {
            last_turn: None,
            transcript: include_transcript.then(unknown_identity_transcript),
            resolved_harness: None,
            resolved_last_activity: None,
        };
    };
    if let Some(h) = harness {
        if !session_store::has_store(h) {
            return SessionRecordingInspection {
                last_turn: None,
                transcript: include_transcript.then(unknown_identity_transcript),
                resolved_harness: None,
                resolved_last_activity: None,
            };
        }
    }

    let backends: Vec<Box<dyn TapesBackend>> = if include_transcript {
        tapes_backend::backends()
    } else {
        match tapes_backend::backends_with_read_bytes(SESSION_TAIL_READ_BYTES) {
            Ok(backends) => backends,
            Err(_) => {
                return SessionRecordingInspection {
                    last_turn: None,
                    transcript: None,
                    resolved_harness: None,
                    resolved_last_activity: None,
                };
            }
        }
    };
    let backends: Vec<Box<dyn TapesBackend>> = match harness {
        Some(h) => backends
            .into_iter()
            .filter(|backend| backend.harness() == h)
            .collect(),
        None => backends,
    };
    if backends.is_empty() {
        return SessionRecordingInspection {
            last_turn: None,
            transcript: include_transcript.then(unknown_identity_transcript),
            resolved_harness: None,
            resolved_last_activity: None,
        };
    }

    let resolved = match agent_tapes_core::resolve_session(&backends, sess) {
        Ok(resolved) => resolved,
        Err(error) => {
            let transcript = include_transcript.then(|| {
                let (cause, reason, coverage) = classify_session_resolve_error(error);
                transcript_from_lookup_error(cause, reason, &coverage)
            });
            return SessionRecordingInspection {
                last_turn: None,
                transcript,
                resolved_harness: None,
                resolved_last_activity: None,
            };
        }
    };
    if resolved.session.id != sess {
        let transcript = include_transcript.then(|| {
            let reason = session_store::bounded_reason(&format!(
                "session {sess} resolves to the recording of a different id, {}",
                resolved.session.id
            ));
            transcript_from_lookup_error(TranscriptCause::Unreadable, Some(reason), &[])
        });
        return SessionRecordingInspection {
            last_turn: None,
            transcript,
            resolved_harness: None,
            resolved_last_activity: None,
        };
    }

    let turn_limit = if include_transcript {
        usize::MAX
    } else {
        SESSION_TAIL_TURNS
    };
    let raw_transcript =
        match backends[resolved.backend_index].transcript(&resolved.session, turn_limit) {
            Ok(transcript) => transcript,
            Err(error) => {
                let transcript = include_transcript.then(|| {
                    let reason = session_store::bounded_reason(&format!("{error:#}"));
                    transcript_from_lookup_error(TranscriptCause::Unreadable, Some(reason), &[])
                });
                return SessionRecordingInspection {
                    last_turn: None,
                    transcript,
                    resolved_harness: None,
                    resolved_last_activity: None,
                };
            }
        };

    let resolved_harness = Some(resolved.session.harness().to_owned());
    let resolved_last_activity = raw_transcript
        .turns
        .last()
        .and_then(|t| t.ts)
        .or_else(|| raw_transcript.terminal.as_ref().and_then(|t| t.timestamp))
        .or(raw_transcript.session.last_activity_at);
    let transcript = include_transcript.then(|| transcript_from_tapes(sess, &raw_transcript, tail));
    let last_turn = derive_last_turn(raw_transcript);

    SessionRecordingInspection {
        last_turn,
        transcript,
        resolved_harness,
        resolved_last_activity,
    }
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
            .map(|(_, _, kind)| kind)
            .unwrap_or_else(|| event.event.clone());
        let actionable = is_actionable_kind(&kind);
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
            open: actionable && !journal::is_consumed(&events, file),
            actionable,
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

    // Bounded native tail read (or full transcript read when `--transcript` is
    // requested) in a single pass so the recording is never read twice.
    let recording = read_session_recording(
        target_harness_resolved,
        target_sess_id,
        include_transcript,
        tail,
    );
    let effective_harness = resolved
        .as_ref()
        .and_then(|r| r.harness.clone())
        .or(recording.resolved_harness);
    let effective_last_activity = match (
        resolved.as_ref().and_then(|r| r.last_activity),
        recording.resolved_last_activity,
    ) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };
    let delegate_reference_time = effective_last_activity.unwrap_or(now);

    // Advisory T3 delegates for the rescued session/thread, partitioned
    // relative to the session's last activity timestamp.
    let t3_delegates = target_sess_id.and_then(|sess| {
        crate::host::t3::session_delegates(
            effective_harness.as_deref(),
            sess,
            &session_links,
            delegate_reference_time,
        )
    });
    let t3_context = target_sess_id.and_then(|sess| {
        crate::host::t3::rescue_thread_context(
            effective_harness.as_deref(),
            sess,
            &session_links,
            t3_delegates.as_ref().map(|d| d.summary.thread_id.as_str()),
        )
    });

    let output = SessionRescueOutput {
        schema: RESCUE_SCHEMA,
        mode: "session",
        session: SessionRescueIdentity {
            harness: effective_harness,
            session: resolved.as_ref().map(|r| r.session.clone()),
            model: resolved.as_ref().and_then(|r| r.model.clone()),
            last_activity: effective_last_activity
                .map(|ts| ts.to_rfc3339_opts(SecondsFormat::Secs, true)),
        },
        last_turn: recording.last_turn,
        artifacts,
        workbenches,
        artifact_claims,
        lanes,
        t3_context,
        t3_delegates,
        transcript: recording.transcript,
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
    if let Some(last_turn) = output.last_turn.as_ref().filter(|lt| lt.is_notable()) {
        println!("- Last turn: {}", last_turn.render_line());
    }

    if let Some(t3_ctx) = &output.t3_context {
        println!("\n## T3 Thread Context (advisory, {})\n", t3_ctx.basis);
        for line in t3_ctx.render_lines() {
            println!("- {line}");
        }
    }

    if let Some(t3) = &output.t3_delegates {
        println!("\n## T3 Delegates (advisory, {})\n", t3.summary.basis);
        for line in t3.summary.rescue_lines() {
            println!("- {line}");
        }
        if !t3.active_or_recent.is_empty() {
            println!("- Active / recent delegates:");
            for delegate in &t3.active_or_recent {
                println!("  - {}", delegate.rescue_label(t3.reference_time));
            }
        }
        if !t3.older_failed.is_empty() {
            println!(
                "- Older failed / interrupted delegates (>1h earlier, {}):",
                t3.older_failed.len()
            );
            for delegate in t3
                .older_failed
                .iter()
                .take(MAX_OLDER_FAILED_DELEGATES_DISPLAY)
            {
                println!("  - {}", delegate.rescue_label(t3.reference_time));
            }
            if t3.older_failed.len() > MAX_OLDER_FAILED_DELEGATES_DISPLAY {
                println!(
                    "  - (... and {} more older failed / interrupted delegates)",
                    t3.older_failed.len() - MAX_OLDER_FAILED_DELEGATES_DISPLAY
                );
            }
        }
    }

    println!("\n## Recent Journal Artifacts\n");
    if output.artifacts.is_empty() {
        println!("- (none)");
    } else {
        for entry in &output.artifacts {
            let tag = if entry.actionable {
                let state = if entry.open { "open" } else { "closed" };
                format!("[{} / {}]", entry.kind, state)
            } else {
                format!("[{}]", entry.kind)
            };
            let title = entry
                .title
                .as_deref()
                .map(|t| format!(": {t}"))
                .unwrap_or_default();
            println!("- `{}` {tag} ({}){title}", entry.file, entry.ts);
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

    #[test]
    fn actionable_kind_classification_matches_contract() {
        for kind in [
            "todo",
            "handoff",
            "inbox",
            "plan",
            "discussion",
            "later",
            "feature-request",
            "feedback",
        ] {
            assert!(is_actionable_kind(kind), "{kind} must be actionable");
        }
        for kind in [
            "conclusion",
            "decision",
            "memory",
            "note",
            "review",
            "incident",
            "progress",
        ] {
            assert!(!is_actionable_kind(kind), "{kind} must not be actionable");
        }
    }

    #[test]
    fn first_sanitized_line_strips_envelopes_and_prevents_line_injection() {
        let prompt = "<environment_context>\nsecret context\n</environment_context>\n\n\tFix \x1b[31mquota\r\x07 handling\u{2028}injected\nSecond line";
        let sanitized = first_sanitized_line(prompt, MAX_LAST_TURN_TEXT_CHARS).unwrap();
        assert_eq!(sanitized, "Fix [31mquota handling injected");
        assert!(!sanitized.chars().any(char::is_control));

        let long = "a".repeat(250);
        let bounded = first_sanitized_line(&long, MAX_LAST_TURN_TEXT_CHARS).unwrap();
        assert_eq!(bounded.chars().count(), MAX_LAST_TURN_TEXT_CHARS);
        assert!(bounded.ends_with('…'));
    }

    #[test]
    fn derive_last_turn_classifies_failed_unanswered_and_clean_endings() {
        use agent_tapes_core::model::{
            BoundedText, Session as TapesSession, SourceDescriptor, TranscriptEvidence, Truncation,
            Turn as TapesTurn,
        };
        use chrono::TimeZone;

        let make_turn = |ordinal: usize,
                         role: TapesRole,
                         kind: TapesTurnKind,
                         text: &str,
                         sec: u32|
         -> TapesTurn {
            TapesTurn {
                origin: None,
                text_truncated: None,
                text_chars: None,
                context_event: None,
                model: None,
                role,
                kind,
                text: text.to_owned(),
                ts: Some(Utc.with_ymd_and_hms(2026, 12, 13, 12, 0, sec).unwrap()),
                ordinal,
                native_id: None,
                request_turn_id: None,
                metadata: None,
                record_ref: None,
                channel: None,
                recipient: None,
                parts: Vec::new(),
                coverage: None,
                tool: None,
            }
        };

        let make_session = || TapesSession {
            id: "sess-1".to_owned(),
            occurrence: None,
            source: SourceDescriptor::installed("codex", "/tmp/sess-1.jsonl"),
            metadata: None,
            model: None,
            model_observation: None,
            model_selections: Vec::new(),
            launch: None,
            title: None,
            derived_title: None,
            derived_title_truncated: None,
            directory: None,
            started_at: None,
            last_activity_at: Some(Utc.with_ymd_and_hms(2026, 12, 13, 12, 0, 10).unwrap()),
            live: None,
            cost: None,
            tokens: None,
            accounting: None,
            start_uncertain: false,
            usage_detail: None,
            list_price_estimate: None,
            t3: None,
        };

        // 1. Quota failure with unanswered operator prompt.
        let failed_transcript = TapesTranscript::with_evidence(
            make_session(),
            vec![make_turn(
                0,
                TapesRole::User,
                TapesTurnKind::Operator,
                "<environment_context>ctx</environment_context>\nShip slice 1\nwith details",
                1,
            )],
            Truncation::default(),
            TranscriptEvidence {
                read: None,
                terminal: Some(TerminalObservation {
                    record_type: "event_msg".to_owned(),
                    payload_type: Some("task_complete".to_owned()),
                    timestamp: Some(Utc.with_ymd_and_hms(2026, 12, 13, 12, 0, 5).unwrap()),
                    native_id: None,
                    turn_id: None,
                    outcome: None,
                    code: Some(serde_json::Value::String("usage_limit_exceeded".to_owned())),
                    message: Some(BoundedText {
                        text: "Provider quota\nreached".to_owned(),
                        chars: 22,
                        truncated: false,
                    }),
                    duration_ms: None,
                }),
                text_tail: None,
            },
            None,
            Vec::new(),
        );
        let failed = derive_last_turn(failed_transcript).unwrap();
        assert_eq!(failed.status, "failed");
        assert!(failed.is_notable());
        assert_eq!(
            failed.terminal_outcome.as_deref(),
            Some("usage_limit_exceeded")
        );
        assert_eq!(
            failed.terminal_message.as_deref(),
            Some("Provider quota reached")
        );
        assert_eq!(failed.unanswered_request.as_deref(), Some("Ship slice 1"));
        assert!(!failed.render_line().contains('\n'));

        // 2. Cleanly answered turn after an older historical error stays quiet.
        let clean_transcript = TapesTranscript::with_evidence(
            make_session(),
            vec![
                make_turn(0, TapesRole::User, TapesTurnKind::Operator, "First ask", 1),
                make_turn(1, TapesRole::User, TapesTurnKind::Operator, "Second ask", 8),
                make_turn(
                    2,
                    TapesRole::Assistant,
                    TapesTurnKind::Assistant,
                    "All done",
                    10,
                ),
            ],
            Truncation::default(),
            TranscriptEvidence {
                read: None,
                terminal: Some(TerminalObservation {
                    record_type: "event_msg".to_owned(),
                    payload_type: Some("error".to_owned()),
                    timestamp: Some(Utc.with_ymd_and_hms(2026, 12, 13, 12, 0, 3).unwrap()),
                    native_id: None,
                    turn_id: None,
                    outcome: Some("failed".to_owned()),
                    code: None,
                    message: Some(BoundedText {
                        text: "transient error".to_owned(),
                        chars: 15,
                        truncated: false,
                    }),
                    duration_ms: None,
                }),
                text_tail: None,
            },
            None,
            Vec::new(),
        );
        let clean = derive_last_turn(clean_transcript).unwrap();
        assert_eq!(clean.status, "assistant_close");
        assert!(!clean.is_notable());
        assert_eq!(clean.unanswered_request, None);
    }
}
