//! Harness session recordings, read through the tapes library.
//!
//! Where a harness keeps its sessions and what a recording means is tapes'
//! knowledge; arc links it rather than keeping a second model. The library
//! travels with the binary, so reading a recording needs no `tapes` program
//! on the machine. What arc keeps is its own projection of a recording: the
//! exchange turns and the operator's view of them.

use crate::model::{ModelObservation, ModelTurnRelation};
use agent_tapes_core::backend::{self, Backend};
use agent_tapes_core::model::{Role, SourceBound, TurnKind};
use agent_tapes_core::{LookupCoverage, ResolveError};
use anyhow::Context;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, UNIX_EPOCH};

const CLAUDE_MODEL_WAIT: Duration = Duration::from_secs(1);
const CLAUDE_MODEL_POLL: Duration = Duration::from_millis(50);
/// The most characters a lookup reason keeps, its elision marker included.
const REASON_LIMIT: usize = 240;

#[derive(Clone, Debug, Serialize)]
pub struct Turn {
    pub role: String,
    pub text: String,
    pub ts: Option<String>,
}

/// A bound the read rested on, as tapes reports it.
pub enum ReadBound {
    /// Only the final `bytes` of the recording file were read, leaving
    /// `skipped` earlier bytes outside the window.
    FileTail { bytes: u64, skipped: u64 },
    /// The store read stopped at the newest `records` records of one kind.
    RecordPage { records: usize, of: String },
    /// These `turns` carry text the source stored cut at `chars` characters.
    TurnText { turns: usize, chars: usize },
    /// A bound this projection does not name.
    Other,
}

impl ReadBound {
    /// Whether the bound withheld turns rather than shortening text inside a
    /// returned turn. A withheld turn is text outside the read; a text cut is
    /// text inside it.
    pub fn withholds_turns(&self) -> bool {
        !matches!(self, ReadBound::TurnText { .. })
    }
}

/// One recording's exchange turns and what bounded the read.
pub struct SessionRead {
    pub turns: Vec<Turn>,
    pub bound: Option<ReadBound>,
    /// Where the recording lives, when its store is a file.
    pub path: Option<PathBuf>,
    /// Why a Claude session's subagent lineage withholds unambiguous parent
    /// attribution, when present.
    pub lineage_diagnostic: Option<String>,
}

/// How the store answered for one session.
pub enum SessionAnswer {
    Read(SessionRead),
    /// No store of the harness holds a recording for the id.
    NoRecording,
    /// More than one recording matches the claimed id, with the reason as one
    /// bounded line.
    Ambiguous(String),
    /// The store could not establish or read a recording for the exact id,
    /// with the reason as one bounded line and any structured store coverage
    /// tapes reported.
    Unreadable {
        reason: String,
        coverage: Vec<LookupCoverage>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum LookupIssue {
    /// No recording answers for the id, with what was asked and the complete
    /// store coverage that established absence.
    Missing {
        reason: String,
        coverage: Vec<LookupCoverage>,
    },
    /// More than one recording matched the claimed id.
    Ambiguous { reason: String },
    /// No recording could be established for the exact id, with the bounded
    /// cause and any structured store coverage tapes reported separately.
    Unreadable {
        reason: String,
        coverage: Vec<LookupCoverage>,
    },
}

/// A lookup reason omits tapes' debug-quoted native-query failure prefix.
/// As one line an operator and an event can carry: control
/// characters become spaces and whitespace runs collapse. Text past
/// `REASON_LIMIT` characters loses its middle to an elision marker, because
/// an error chain names what was asked first and the root cause last.
pub(crate) fn bounded_reason(text: &str) -> String {
    bounded_line(
        without_query_failure_prefix(text).unwrap_or(text),
        REASON_LIMIT,
    )
}

fn without_query_failure_prefix(text: &str) -> Option<&str> {
    let quoted = text.strip_prefix("native session query \"")?;
    let mut chars = quoted.char_indices();
    while let Some((offset, character)) = chars.next() {
        match character {
            '"' => return quoted[offset + 1..].strip_prefix(" could not be completed: "),
            '\\' => match chars.next()?.1 {
                '"' | '\\' | 'n' | 'r' | 't' | '0' => {}
                'u' => {
                    if chars.next()?.1 != '{' {
                        return None;
                    }
                    let mut codepoint = 0;
                    let mut digits = 0;
                    loop {
                        let character = chars.next()?.1;
                        if character == '}' {
                            if digits == 0 {
                                return None;
                            }
                            char::from_u32(codepoint)?;
                            break;
                        }
                        if digits == 6 {
                            return None;
                        }
                        codepoint = codepoint * 16 + character.to_digit(16)?;
                        digits += 1;
                    }
                }
                _ => return None,
            },
            character if character.is_control() => return None,
            _ => {}
        }
    }
    None
}

/// `text` as one line of at most `limit` characters, with the elision
/// `bounded_reason` describes.
fn bounded_line(text: &str, limit: usize) -> String {
    if limit == 0 {
        return String::new();
    }
    let line = text
        .split(char::is_control)
        .flat_map(str::split_whitespace)
        .collect::<Vec<_>>()
        .join(" ");
    let length = line.chars().count();
    if length <= limit {
        return line;
    }
    let head = (limit - 1) / 2;
    let tail = limit - 1 - head;
    let mut kept: String = line.chars().take(head).collect();
    kept.push('…');
    kept.extend(line.chars().skip(length - tail));
    kept
}

/// Return `Some(sandbox_opencode_dir)` when `ARC_SANDBOX` is active and the
/// ambient OpenCode XDG data root does not already resolve inside the sandbox
/// prefix.
fn opencode_sandbox_override(prefix: &Path) -> Option<PathBuf> {
    let resolved_prefix = crate::config::resolved(prefix);
    let ambient = std::env::var_os("XDG_DATA_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|value| !value.is_empty())
                .map(|home| PathBuf::from(home).join(".local/share"))
        });
    if ambient.is_some_and(|dir| crate::config::resolved(&dir).starts_with(&resolved_prefix)) {
        return None;
    }
    Some(prefix.join(".local/share/opencode"))
}

/// Build installed session-store backends for `read_bytes` without mutating
/// process-global environment variables. When `ARC_SANDBOX` is active and the
/// ambient OpenCode XDG data root lies outside the sandbox prefix, OpenCode
/// stores are rebound explicitly to `<sandbox>/.local/share/opencode` so child
/// processes inherit the sandboxed `XDG_DATA_HOME` per command.
pub(crate) fn backends_for_read_bytes(read_bytes: u64) -> anyhow::Result<Vec<Box<dyn Backend>>> {
    backends_for_read_bytes_inner(read_bytes, false)
}

fn backends_for_discovery(read_bytes: u64) -> anyhow::Result<Vec<Box<dyn Backend>>> {
    backends_for_read_bytes_inner(read_bytes, true)
}

fn backends_for_read_bytes_inner(
    read_bytes: u64,
    force_sandbox_opencode: bool,
) -> anyhow::Result<Vec<Box<dyn Backend>>> {
    let backends = backend::backends_with_read_bytes(read_bytes)?;
    let Some(prefix) = crate::config::sandbox()? else {
        return Ok(backends);
    };
    let opencode_dir = if force_sandbox_opencode {
        prefix.join(".local/share/opencode")
    } else if let Some(dir) = opencode_sandbox_override(&prefix) {
        dir
    } else {
        return Ok(backends);
    };
    let mut out = Vec::with_capacity(backends.len());
    for entry in backends {
        if entry.harness() == "opencode" {
            let store = match entry.store_label() {
                Some("v2") => {
                    agent_tapes_core::NativeStore::opencode_v2_at("opencode2", opencode_dir.clone())
                }
                _ => agent_tapes_core::NativeStore::opencode_stable_at(
                    "opencode",
                    opencode_dir.clone(),
                ),
            };
            let mut replaced = backend::backends_from_stores([store], read_bytes)?;
            out.append(&mut replaced);
        } else {
            out.push(entry);
        }
    }
    Ok(out)
}

/// The backends of one harness. Asking only the harness a session belongs to
/// keeps a lookup from reaching stores, or programs, of harnesses it does not.
fn harness_backends(harness: &str) -> Vec<Box<dyn Backend>> {
    backends_for_read_bytes(backend::DEFAULT_READ_BYTES)
        .unwrap_or_default()
        .into_iter()
        .filter(|backend| backend.harness() == harness)
        .collect()
}

/// Whether arc has a session store reader for `harness`.
pub(crate) fn has_store(harness: &str) -> bool {
    !harness_backends(harness).is_empty()
}

/// Format structured store coverage from tapes as one bounded, portable line.
/// Returns `None` when tapes reported no store coverage.
pub(crate) fn format_lookup_coverage(coverage: &[LookupCoverage]) -> Option<String> {
    if coverage.is_empty() {
        return None;
    }
    let mut incomplete = Vec::new();
    let mut complete = Vec::new();
    for entry in coverage {
        let shared_harness = coverage
            .iter()
            .filter(|other| other.harness == entry.harness)
            .count()
            > 1;
        let label = coverage_store_label(entry, shared_harness);
        if entry.complete {
            complete.push(label);
        } else {
            incomplete.push(label);
        }
    }
    let mut parts = Vec::new();
    if !incomplete.is_empty() {
        parts.push(format!("incomplete stores: {}", incomplete.join(", ")));
    }
    if !complete.is_empty() {
        parts.push(format!("complete stores: {}", complete.join(", ")));
    }
    Some(bounded_line(&parts.join("; "), REASON_LIMIT))
}

fn coverage_store_label(entry: &LookupCoverage, shared_harness: bool) -> String {
    let harness = bounded_line(&entry.harness, CHILD_FIELD_LIMIT);
    let harness = if harness.is_empty() {
        "(unknown)"
    } else {
        harness.as_str()
    };
    let store = entry
        .store
        .as_deref()
        .map(|label| bounded_line(label, CHILD_FIELD_LIMIT))
        .filter(|label| !label.is_empty());
    match store {
        Some(label) if shared_harness || !label.eq_ignore_ascii_case(harness) => {
            format!("{harness} ({label})")
        }
        _ => harness.to_string(),
    }
}

fn non_empty_causes(causes: &[String]) -> Vec<&str> {
    causes
        .iter()
        .map(|cause| cause.trim())
        .filter(|cause| !cause.is_empty())
        .collect()
}

/// Format a bounded single-line reason directly from tapes' cause vectors
/// without wording-based filtering, falling back to structured coverage only
/// when no cause text was reported.
fn reason_from_causes_or_coverage(
    causes: &[String],
    fallback: &str,
    coverage: &[LookupCoverage],
) -> String {
    let causes = non_empty_causes(causes);
    if !causes.is_empty() {
        return bounded_line(&causes.join("; "), REASON_LIMIT);
    }
    let summary = match format_lookup_coverage(coverage) {
        Some(summary) => format!("{fallback} ({summary})"),
        None => fallback.to_string(),
    };
    bounded_line(&summary, REASON_LIMIT)
}

/// Map a structured `ResolveError` into a bounded lookup outcome, preserving
/// tapes' cause vectors verbatim and keeping `coverage` separate.
fn classify_resolve_error(error: ResolveError) -> LookupIssue {
    match error {
        ResolveError::NotFound {
            truncated,
            diagnostics,
            coverage,
            ..
        } => {
            let complete = !truncated
                && non_empty_causes(&diagnostics).is_empty()
                && coverage.iter().all(|store| store.complete);
            if complete {
                LookupIssue::Missing {
                    reason: "no recording for this session in the configured store".to_string(),
                    coverage,
                }
            } else {
                LookupIssue::Unreadable {
                    reason: reason_from_causes_or_coverage(
                        &diagnostics,
                        "candidate coverage is incomplete",
                        &coverage,
                    ),
                    coverage,
                }
            }
        }
        ResolveError::Incomplete {
            diagnostics,
            coverage,
            ..
        } => LookupIssue::Unreadable {
            reason: reason_from_causes_or_coverage(
                &diagnostics,
                "cannot prove a unique session; candidate coverage is incomplete",
                &coverage,
            ),
            coverage,
        },
        error @ ResolveError::Ambiguous { .. } => LookupIssue::Ambiguous {
            reason: bounded_line(&error.to_string(), REASON_LIMIT),
        },
        ResolveError::BackendFailed {
            failures, coverage, ..
        } => LookupIssue::Unreadable {
            reason: reason_from_causes_or_coverage(
                &failures,
                "session lookup could not complete",
                &coverage,
            ),
            coverage,
        },
        ResolveError::StoreFailed {
            answered_by,
            failures,
            ..
        } => {
            let causes = non_empty_causes(&failures);
            let reason = if causes.is_empty() {
                format!("preceding store failed before {answered_by}")
            } else {
                format!(
                    "preceding store failed before {answered_by}: {}",
                    causes.join("; ")
                )
            };
            LookupIssue::Unreadable {
                reason: bounded_line(&reason, REASON_LIMIT),
                coverage: Vec::new(),
            }
        }
        ResolveError::Transient { failures, .. } => {
            let causes = non_empty_causes(&failures);
            let reason = if causes.is_empty() {
                "store lookup failed transiently; a later read may succeed".to_string()
            } else {
                format!(
                    "store lookup failed transiently; a later read may succeed: {}",
                    causes.join("; ")
                )
            };
            LookupIssue::Unreadable {
                reason: bounded_line(&reason, REASON_LIMIT),
                coverage: Vec::new(),
            }
        }
        error @ ResolveError::InvalidQuery => LookupIssue::Unreadable {
            reason: bounded_line(&error.to_string(), REASON_LIMIT),
            coverage: Vec::new(),
        },
    }
}

/// Tapes resolves exact IDs and useful prefixes. Arc attributes an acting
/// session only when the resolved record names the entire claimed ID; a
/// record under another id is a recording arc cannot attribute, not an
/// absent one.
fn resolve_exact(
    harness: &str,
    backends: &[Box<dyn Backend>],
    session: &str,
) -> Result<agent_tapes_core::ResolvedSession, LookupIssue> {
    if backends.is_empty() {
        return Err(LookupIssue::Missing {
            reason: bounded_line(
                &format!("arc reads no session store for the {harness} harness"),
                REASON_LIMIT,
            ),
            coverage: Vec::new(),
        });
    }
    let resolved =
        agent_tapes_core::resolve_session(backends, session).map_err(classify_resolve_error)?;
    if resolved.session.id != session {
        return Err(LookupIssue::Unreadable {
            reason: bounded_line(
                &format!(
                    "session {session} resolves to the recording of a different id, {}",
                    resolved.session.id
                ),
                REASON_LIMIT,
            ),
            coverage: Vec::new(),
        });
    }
    Ok(resolved)
}

/// Read one session's recording through tapes, matched by its exact id, with
/// the bounded read window tapes applies to every recording.
pub fn read_session(harness: &str, session: &str) -> SessionAnswer {
    read_session_with_backends(harness, session, &harness_backends(harness))
}

fn read_session_with_backends(
    harness: &str,
    session: &str,
    backends: &[Box<dyn Backend>],
) -> SessionAnswer {
    let resolved = match resolve_exact(harness, backends, session) {
        Ok(resolved) => resolved,
        Err(LookupIssue::Missing { .. }) => return SessionAnswer::NoRecording,
        Err(LookupIssue::Ambiguous { reason }) => return SessionAnswer::Ambiguous(reason),
        Err(LookupIssue::Unreadable { reason, coverage }) => {
            return SessionAnswer::Unreadable { reason, coverage }
        }
    };
    let backend = &backends[resolved.backend_index];
    let transcript = match backend.transcript(&resolved.session, usize::MAX) {
        Ok(transcript) => transcript,
        Err(error) => {
            return SessionAnswer::Unreadable {
                reason: bounded_reason(&format!("{error:#}")),
                coverage: Vec::new(),
            }
        }
    };
    let turns = transcript
        .turns
        .into_iter()
        .filter_map(|turn| {
            let role = match turn.role {
                Role::User => "user",
                Role::Assistant => "assistant",
                _ => return None,
            };
            (!turn.text.is_empty()).then(|| Turn {
                role: role.to_string(),
                text: turn.text,
                ts: turn.ts.map(|ts| ts.to_rfc3339()),
            })
        })
        .collect();
    let source_length = transcript.read.as_ref().map(|read| read.source_length);
    let bound = transcript
        .truncation
        .source
        .into_iter()
        .next()
        .map(|bound| match bound {
            SourceBound::FileTail { bytes } => ReadBound::FileTail {
                bytes,
                skipped: source_length.unwrap_or(bytes).saturating_sub(bytes),
            },
            SourceBound::RecordPage { records, of } => ReadBound::RecordPage { records, of },
            SourceBound::TurnText { turns, chars } => ReadBound::TurnText { turns, chars },
            _ => ReadBound::Other,
        });
    let path = transcript
        .session
        .source
        .location
        .as_ref()
        .filter(|location| !location.locator.is_empty())
        .map(|location| PathBuf::from(&location.locator))
        .filter(|path| path.is_file());
    let lineage_diagnostic = if harness == "claude" {
        claude_lineage_diagnostic(backend.as_ref(), &resolved.session)
    } else {
        None
    };
    SessionAnswer::Read(SessionRead {
        turns,
        bound,
        path,
        lineage_diagnostic,
    })
}

/// Find an already-recorded visible judgment of this exact receipt item.
pub fn receipt_reply_at(
    harness: &str,
    session: &str,
    key: &str,
    verdict: crate::model::Verdict,
    issued: chrono::DateTime<chrono::Utc>,
    ingestion: chrono::DateTime<chrono::Utc>,
) -> Option<chrono::DateTime<chrono::Utc>> {
    let backends = harness_backends(harness);
    let resolved = resolve_exact(harness, &backends, session).ok()?;
    let expected = serde_json::to_value(verdict).ok()?;
    let echo = format!("{key}: {}", expected.as_str()?);
    let mut earliest = None;
    backends[resolved.backend_index]
        .stream_transcript(&resolved.session, None, &mut |turn| {
            if turn.role != Role::Assistant
                || turn.kind != TurnKind::Assistant
                || turn.text_truncated == Some(true)
            {
                return Ok(());
            }
            let Some(at) = turn.ts.filter(|at| *at >= issued && *at <= ingestion) else {
                return Ok(());
            };
            if turn.text.lines().any(|line| line.trim() == echo)
                || serde_json::from_str::<serde_json::Value>(&turn.text)
                    .ok()
                    .is_some_and(|value| receipt_judgment(&value, key, &expected))
            {
                earliest =
                    Some(earliest.map_or(at, |prior: chrono::DateTime<chrono::Utc>| prior.min(at)));
            }
            Ok(())
        })
        .ok()?;
    earliest
}

fn receipt_judgment(value: &serde_json::Value, key: &str, verdict: &serde_json::Value) -> bool {
    (value.get("key").and_then(|key| key.as_str()) == Some(key)
        && value.get("verdict") == Some(verdict))
        || value
            .get("items")
            .and_then(|items| items.as_array())
            .is_some_and(|items| {
                items
                    .iter()
                    .any(|item| receipt_judgment(item, key, verdict))
            })
}

/// Project session metadata merged from recordings and arc events.
#[derive(Clone, Debug)]
pub(crate) struct RecentSession {
    pub(crate) session: String,
    pub(crate) harness: String,
    pub(crate) model: Option<String>,
    /// All distinct valid recorded models observed for this session in
    /// chronological order; omitted in JSON unless more than one model was
    /// observed.
    pub(crate) models: Vec<String>,
    /// Earliest observed timestamp and insertion sequence per distinct model,
    /// used to keep `models` chronologically ordered regardless of replay order.
    model_first_seen: BTreeMap<String, (Option<chrono::DateTime<chrono::Utc>>, usize)>,
    /// Recorded authoring model per displayed artifact filename.
    pub(crate) artifact_models: BTreeMap<String, String>,
    pub(crate) last_activity: Option<chrono::DateTime<chrono::Utc>>,
    /// Newest timestamp of a journal artifact creation, workbench act, or
    /// handoff/conclusion creation or attachment by this session.
    pub(crate) last_journal_write: Option<chrono::DateTime<chrono::Utc>>,
    /// Set when the session has prior journal writes (`!unfiled`), recent
    /// activity within 7 days, and activity at least 60 seconds after
    /// `last_journal_write`.
    pub(crate) tail_unfiled_since: Option<chrono::DateTime<chrono::Utc>>,
    pub(crate) journal_items: usize,
    pub(crate) handoffs: Vec<String>,
    pub(crate) conclusions: Vec<String>,
    /// Open actionable journal artifacts (`plan`, `discussion`, `todo`,
    /// `progress`) created by this session that remain hot and unconsumed.
    pub(crate) recent_artifacts: Vec<String>,
    /// Workbench slugs this session acted on (`workbench-opened`,
    /// `workbench-adopted`, `workbench-linked`, `workbench-closed`,
    /// `workbench-archived`, `workbench-unarchived`).
    pub(crate) workbenches: Vec<String>,
    /// Count of well-formed workbench events recorded by this session.
    pub(crate) workbench_acts: usize,
    /// Latest `(timestamp, event_index)` of an open artifact creation or open
    /// workbench act, used to prefer fresh open work over older/consumed
    /// handoffs in default `catchup` text output (even within the same second).
    pub(crate) latest_open_artifact_at: Option<(Option<chrono::DateTime<chrono::Utc>>, usize)>,
    /// Latest `(timestamp, event_index)` of a handoff or conclusion associated
    /// with this session.
    pub(crate) latest_handoff_or_conclusion_at:
        Option<(Option<chrono::DateTime<chrono::Utc>>, usize)>,
    /// Whether the session's newest handoff is still hot and unconsumed.
    pub(crate) latest_handoff_is_open: bool,
    pub(crate) unfiled: bool,
    /// Whether this row matches the invoking `(harness, session)`.
    pub(crate) current: bool,
    /// Whether this session appeared in any ledger writer or journal event
    /// (as opposed to recording discovery alone).
    pub(crate) has_recorded_activity: bool,
}

impl Serialize for RecentSession {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("session", &self.session)?;
        map.serialize_entry("harness", &self.harness)?;
        map.serialize_entry("model", &self.model)?;
        if self.models.len() > 1 {
            map.serialize_entry("models", &self.models)?;
        }
        map.serialize_entry("last_activity", &self.last_activity)?;
        map.serialize_entry("journal_items", &self.journal_items)?;
        map.serialize_entry("handoffs", &self.handoffs)?;
        map.serialize_entry("conclusions", &self.conclusions)?;
        if !self.recent_artifacts.is_empty() {
            map.serialize_entry("recent_artifacts", &self.recent_artifacts)?;
        }
        if !self.workbenches.is_empty() {
            map.serialize_entry("workbenches", &self.workbenches)?;
        }
        if self.workbench_acts > 0 {
            map.serialize_entry("workbench_acts", &self.workbench_acts)?;
        }
        map.serialize_entry("unfiled", &self.unfiled)?;
        if let Some(since) = &self.tail_unfiled_since {
            map.serialize_entry("tail_unfiled_since", since)?;
        }
        if self.current {
            map.serialize_entry("current", &true)?;
        }
        if !crate::coordinate::model_recorded(self.model.as_deref(), Some(&self.session)) {
            map.serialize_entry("model_recorded", &false)?;
        }
        map.end()
    }
}

impl RecentSession {
    pub(crate) fn new(harness: &str, session: &str) -> Self {
        Self {
            session: session.to_string(),
            harness: harness.to_string(),
            model: None,
            models: Vec::new(),
            model_first_seen: BTreeMap::new(),
            artifact_models: BTreeMap::new(),
            last_activity: None,
            last_journal_write: None,
            tail_unfiled_since: None,
            journal_items: 0,
            handoffs: Vec::new(),
            conclusions: Vec::new(),
            recent_artifacts: Vec::new(),
            workbenches: Vec::new(),
            workbench_acts: 0,
            latest_open_artifact_at: None,
            latest_handoff_or_conclusion_at: None,
            latest_handoff_is_open: false,
            unfiled: false,
            current: false,
            has_recorded_activity: false,
        }
    }

    fn record_model(&mut self, model: &str, at: Option<chrono::DateTime<chrono::Utc>>) {
        let next_seq = self.model_first_seen.len();
        let entry = self
            .model_first_seen
            .entry(model.to_string())
            .or_insert((at, next_seq));
        if let Some(ts) = at {
            match entry.0 {
                None => entry.0 = Some(ts),
                Some(prev) if ts < prev => entry.0 = Some(ts),
                _ => {}
            }
        }
        let mut ordered: Vec<_> = self.model_first_seen.iter().collect();
        ordered.sort_by(|(name_a, (ts_a, seq_a)), (name_b, (ts_b, seq_b))| {
            ts_a.cmp(ts_b)
                .then_with(|| seq_a.cmp(seq_b))
                .then_with(|| name_a.cmp(name_b))
        });
        self.models = ordered.into_iter().map(|(name, _)| name.clone()).collect();
    }

    pub(crate) fn observe(
        &mut self,
        activity: Option<chrono::DateTime<chrono::Utc>>,
        model: Option<&str>,
    ) {
        let incoming_recorded = crate::coordinate::model_recorded(model, Some(&self.session));
        let current_recorded =
            crate::coordinate::model_recorded(self.model.as_deref(), Some(&self.session));
        let is_newer_or_equal = activity >= self.last_activity;
        if activity > self.last_activity {
            self.last_activity = activity;
        }
        if incoming_recorded {
            if let Some(m) = model {
                self.record_model(m, activity);
            }
            if !current_recorded || is_newer_or_equal {
                self.model = model.map(str::to_string);
            }
        } else if !current_recorded && is_newer_or_equal {
            if let Some(raw) = model {
                self.model = Some(raw.to_string());
            }
        }
    }

    pub(crate) fn observe_earlier_models(&mut self, models: &[String]) {
        for model in models {
            if crate::coordinate::model_recorded(Some(model.as_str()), Some(&self.session)) {
                self.record_model(model, None);
            }
        }
    }

    pub(crate) fn merge_models_from(&mut self, other: &RecentSession) {
        for (model, (at, _)) in &other.model_first_seen {
            if crate::coordinate::model_recorded(Some(model.as_str()), Some(&self.session)) {
                self.record_model(model, *at);
            }
        }
    }

    pub(crate) fn observe_journal_write(&mut self, at: Option<chrono::DateTime<chrono::Utc>>) {
        if at > self.last_journal_write {
            self.last_journal_write = at;
        }
    }

    /// Whether this row is the invoking session discovered only from a
    /// recording with zero ledger or journal activity yet.
    pub(crate) fn is_brand_new_invoking(&self) -> bool {
        self.current
            && !self.has_recorded_activity
            && self.journal_items == 0
            && self.workbench_acts == 0
            && self.handoffs.is_empty()
            && self.conclusions.is_empty()
    }
}

static DISCOVERY_SCOPES: AtomicUsize = AtomicUsize::new(0);
static DISCOVERY_BACKEND_SETS: AtomicUsize = AtomicUsize::new(0);

/// How many project scopes and tapes backend sets session discovery built in
/// this process.
pub(crate) fn discovery_builds() -> (usize, usize) {
    (
        DISCOVERY_SCOPES.load(Ordering::Relaxed),
        DISCOVERY_BACKEND_SETS.load(Ordering::Relaxed),
    )
}

/// Read bound for recent-session discovery in `catchup`. Discovery reads only
/// each session's id, project scope, newest activity timestamp, and latest
/// model, so 128 KiB per file avoids decoding 4 MiB transcript tails across
/// hundreds of recordings.
const DISCOVERY_READ_BYTES: u64 = 128 * 1024;
/// Default candidate cap per file-backed harness (`claude`, `codex`, `pi`) in
/// `catchup` discovery; scales with `--sessions`. Backends report
/// `scan_truncated` when a store holds more candidates than this ceiling.
const FILE_DISCOVERY_CEILING_MIN: usize = 250;
const FILE_DISCOVERY_CEILING_FACTOR: usize = 40;
/// Default candidate cap for `antigravity` in `catchup` discovery. Each
/// Antigravity candidate spawns `sqlite3` metadata queries and reads its
/// transcript, so bounding the newest-mtime window avoids multi-second stalls
/// while preserving explicit `scan_truncated` coverage reporting.
const ANTIGRAVITY_DISCOVERY_CEILING_MIN: usize = 40;
const ANTIGRAVITY_DISCOVERY_CEILING_FACTOR: usize = 8;
const SESSION_DISCOVERY_CACHE_FORMAT: &str = "arc-session-discovery-cache/2";
const SESSION_DISCOVERY_CACHE_FILE: &str = "session-discovery-v1.json";

#[derive(Clone, Debug, Serialize, Deserialize)]
struct CachedSession {
    id: String,
    model: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    models: Vec<String>,
    last_activity: Option<chrono::DateTime<chrono::Utc>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct CachedBackendListing {
    fingerprint: String,
    scanned: usize,
    scan_truncated: bool,
    unavailable: Vec<String>,
    sessions: Vec<CachedSession>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct CachedAntigravityCandidate {
    stamp: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    directory: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    models: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_activity: Option<chrono::DateTime<chrono::Utc>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct SessionDiscoveryCache {
    schema: String,
    entries: BTreeMap<String, CachedBackendListing>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    antigravity_candidates: BTreeMap<String, CachedAntigravityCandidate>,
}

impl Default for SessionDiscoveryCache {
    fn default() -> Self {
        Self {
            schema: SESSION_DISCOVERY_CACHE_FORMAT.to_string(),
            entries: BTreeMap::new(),
            antigravity_candidates: BTreeMap::new(),
        }
    }
}

/// Candidate ceiling for one harness during `catchup` session discovery.
/// Debug builds allow `ARC_TEST_SESSION_DISCOVERY_CEILING` to lower it for
/// deterministic truncation tests.
fn discovery_ceiling(harness: &str, limit: usize) -> usize {
    #[cfg(debug_assertions)]
    if let Some(ceiling) = std::env::var("ARC_TEST_SESSION_DISCOVERY_CEILING")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
    {
        return ceiling;
    }
    match harness {
        "antigravity" => limit
            .saturating_mul(ANTIGRAVITY_DISCOVERY_CEILING_FACTOR)
            .max(ANTIGRAVITY_DISCOVERY_CEILING_MIN),
        "claude" | "codex" | "pi" => limit
            .saturating_mul(FILE_DISCOVERY_CEILING_FACTOR)
            .max(FILE_DISCOVERY_CEILING_MIN),
        _ => usize::MAX,
    }
}

/// Resolve `.git/arc/cache/session-discovery-v1.json` without spawning `git`,
/// returning `None` outside a Git repository.
fn session_discovery_cache_path(cwd: &Path) -> Option<PathBuf> {
    let mut cursor = cwd.to_path_buf();
    loop {
        let dot_git = cursor.join(".git");
        if let Ok(meta) = std::fs::symlink_metadata(&dot_git) {
            let common_dir = if meta.is_dir() {
                dot_git
            } else if meta.is_file() {
                let raw = std::fs::read_to_string(&dot_git).ok()?;
                let gitdir_raw = raw.lines().next()?.strip_prefix("gitdir:")?.trim();
                let gitdir = if Path::new(gitdir_raw).is_absolute() {
                    PathBuf::from(gitdir_raw)
                } else {
                    cursor.join(gitdir_raw)
                };
                let commondir_file = gitdir.join("commondir");
                if let Ok(common_raw) = std::fs::read_to_string(&commondir_file) {
                    let trimmed = common_raw.trim();
                    if Path::new(trimmed).is_absolute() {
                        PathBuf::from(trimmed)
                    } else {
                        gitdir.join(trimmed)
                    }
                } else {
                    gitdir
                }
            } else {
                return None;
            };
            return Some(
                common_dir
                    .join("arc")
                    .join("cache")
                    .join(SESSION_DISCOVERY_CACHE_FILE),
            );
        }
        if !cursor.pop() {
            return None;
        }
    }
}

fn load_discovery_cache(path: &Path) -> SessionDiscoveryCache {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let Ok(mut file) = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
    else {
        return SessionDiscoveryCache::default();
    };
    let Ok(meta) = file.metadata() else {
        return SessionDiscoveryCache::default();
    };
    if !meta.is_file() {
        return SessionDiscoveryCache::default();
    }
    let mut bytes = Vec::with_capacity(meta.len().min(4 * 1024 * 1024) as usize);
    if file.read_to_end(&mut bytes).is_err() {
        return SessionDiscoveryCache::default();
    }
    serde_json::from_slice::<SessionDiscoveryCache>(&bytes)
        .ok()
        .filter(|cache| cache.schema == SESSION_DISCOVERY_CACHE_FORMAT)
        .unwrap_or_default()
}

/// Best-effort symlink-safe atomic cache write. Read-only filesystems or
/// confinement rules that deny writes under `.git/arc/cache/` are ignored
/// silently.
fn save_discovery_cache(path: &Path, cache: &SessionDiscoveryCache) {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let Some(parent) = path.parent() else {
        return;
    };
    if let Ok(meta) = std::fs::symlink_metadata(parent) {
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return;
        }
    } else if std::fs::create_dir_all(parent).is_err() {
        return;
    }
    let Ok(bytes) = serde_json::to_vec(cache) else {
        return;
    };
    let nonce = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = parent.join(format!(
        ".{}.{}.{}.tmp",
        SESSION_DISCOVERY_CACHE_FILE,
        std::process::id(),
        nonce
    ));
    let wrote = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .and_then(|mut file| file.write_all(&bytes))
        .is_ok();
    if !wrote {
        let _ = std::fs::remove_file(&tmp);
        return;
    }
    if std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

fn scope_cache_key(scope: &agent_tapes_core::scope::Scope) -> String {
    let mut roots: Vec<String> = scope
        .roots()
        .iter()
        .map(|root| root.to_string_lossy().into_owned())
        .collect();
    roots.sort();
    let mut hasher = Sha256::new();
    for root in roots {
        hasher.update(root.as_bytes());
        hasher.update(b"\0");
    }
    hex::encode(hasher.finalize())
}

fn backend_coordinate(backend: &dyn Backend, occurrence: usize) -> String {
    if let Some(descriptor) = backend.store_descriptor() {
        return descriptor.coordinate;
    }
    if let Some(store) = backend.store() {
        return store;
    }
    match backend.store_label() {
        Some(label) => format!("{}#{label}#{occurrence}", backend.harness()),
        None => format!("{}#{occurrence}", backend.harness()),
    }
}

fn backend_entry_key(coordinate: &str, scope_key: &str) -> String {
    format!("{coordinate}|{scope_key}")
}

fn antigravity_candidate_cache_key(coordinate: &str, id: &str) -> String {
    format!("{coordinate}:{id}")
}

fn backend_bound_label(backend: &dyn Backend, shared_harness: bool) -> String {
    let harness = backend.harness();
    let store_label = backend
        .store_descriptor()
        .and_then(|descriptor| descriptor.label)
        .or_else(|| backend.store_label().map(str::to_owned));
    match store_label {
        Some(label) if shared_harness && !label.is_empty() => format!("{harness} ({label})"),
        _ => harness.to_string(),
    }
}

fn path_env_digest() -> String {
    let mut hasher = Sha256::new();
    if let Some(path_env) = std::env::var_os("PATH") {
        hasher.update(path_env.to_string_lossy().as_bytes());
    }
    hex::encode(hasher.finalize())
}

fn wrap_store_fingerprint(
    harness: &str,
    coordinate: &str,
    ceiling: usize,
    raw_fingerprint: &str,
    path_digest: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(SESSION_DISCOVERY_CACHE_FORMAT.as_bytes());
    hasher.update(b"\0");
    hasher.update(harness.as_bytes());
    hasher.update(b"\0");
    hasher.update(coordinate.as_bytes());
    hasher.update(b"\0");
    hasher.update((ceiling as u64).to_le_bytes());
    hasher.update(DISCOVERY_READ_BYTES.to_le_bytes());
    hasher.update(raw_fingerprint.as_bytes());
    if harness == "antigravity" {
        hasher.update(b"\0");
        hasher.update(path_digest.as_bytes());
    }
    hex::encode(hasher.finalize())
}

struct AntigravityStoreContext<'a> {
    coordinate: &'a str,
    ceiling: usize,
    fingerprint: &'a backend::StoreFingerprint,
    path_digest: &'a str,
}

fn try_incremental_antigravity(
    backend: &dyn Backend,
    scope: &agent_tapes_core::scope::Scope,
    store: &AntigravityStoreContext<'_>,
    cached_candidates: &BTreeMap<String, CachedAntigravityCandidate>,
) -> Option<(
    CachedBackendListing,
    Vec<(String, CachedAntigravityCandidate)>,
)> {
    if !store.fingerprint.all_clean || !store.fingerprint.all_unique_ids {
        return None;
    }
    let limit = store.ceiling.min(1_000);
    let scan_truncated = store.fingerprint.total_candidates > limit;
    let scanned = store.fingerprint.candidates.len();
    let mut updated = Vec::new();
    let mut matched: Vec<CachedSession> = Vec::new();
    for cand in &store.fingerprint.candidates {
        let cand_key = antigravity_candidate_cache_key(store.coordinate, &cand.id);
        let cand_stamp = format!("{}:{}", cand.stamp, store.path_digest);
        let entry = if let Some(hit) = cached_candidates
            .get(&cand_key)
            .filter(|c| c.stamp == cand_stamp)
        {
            hit.clone()
        } else {
            let Ok(Some(session)) = backend.locate(&cand.id) else {
                return None;
            };
            let normalized_model = session
                .model
                .as_ref()
                .map(|model| model_name("antigravity", model));
            let mut probe = RecentSession::new("antigravity", &cand.id);
            for span in &session.model_selections {
                let selected = model_name("antigravity", &span.model);
                probe.observe(
                    span.last
                        .timestamp
                        .or(span.first.timestamp)
                        .or(session.last_activity_at),
                    Some(&selected),
                );
            }
            probe.observe(session.last_activity_at, normalized_model.as_deref());
            let fresh = CachedAntigravityCandidate {
                stamp: cand_stamp,
                directory: session.directory,
                model: normalized_model,
                models: probe.models,
                last_activity: session.last_activity_at,
            };
            updated.push((cand_key, fresh.clone()));
            fresh
        };
        if entry
            .directory
            .as_deref()
            .is_some_and(|directory| scope.contains(directory))
        {
            matched.push(CachedSession {
                id: cand.id.clone(),
                model: entry.model,
                models: entry.models,
                last_activity: entry.last_activity,
            });
        }
    }
    matched.sort_by(|a, b| {
        b.last_activity
            .cmp(&a.last_activity)
            .then_with(|| a.id.cmp(&b.id))
    });
    Some((
        CachedBackendListing {
            fingerprint: String::new(),
            scanned,
            scan_truncated,
            unavailable: Vec::new(),
            sessions: matched,
        },
        updated,
    ))
}

fn prune_antigravity_candidate_cache(
    candidates: &mut BTreeMap<String, CachedAntigravityCandidate>,
) {
    const MAX_PER_STORE: usize = 256;
    const MAX_TOTAL: usize = 1024;
    if candidates.len() <= MAX_PER_STORE {
        return;
    }
    type StoreCandidateRow = (String, Option<chrono::DateTime<chrono::Utc>>);
    let mut by_store: BTreeMap<String, Vec<StoreCandidateRow>> = BTreeMap::new();
    for (key, entry) in candidates.iter() {
        let store_prefix = key
            .rsplit_once(':')
            .map_or("", |(prefix, _)| prefix)
            .to_string();
        by_store
            .entry(store_prefix)
            .or_default()
            .push((key.clone(), entry.last_activity));
    }
    let mut keep = std::collections::HashSet::new();
    for mut entries in by_store.into_values() {
        entries.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        for (key, _) in entries.into_iter().take(MAX_PER_STORE) {
            keep.insert(key);
        }
    }
    candidates.retain(|key, _| keep.contains(key));
    if candidates.len() > MAX_TOTAL {
        let mut all: Vec<(String, Option<chrono::DateTime<chrono::Utc>>)> = candidates
            .iter()
            .map(|(key, entry)| (key.clone(), entry.last_activity))
            .collect();
        all.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let keep_total: std::collections::HashSet<String> = all
            .into_iter()
            .take(MAX_TOTAL)
            .map(|(key, _)| key)
            .collect();
        candidates.retain(|key, _| keep_total.contains(key));
    }
}

enum BackendDiscoveryOutcome {
    Hit {
        harness: &'static str,
        bound_label: String,
        cached: CachedBackendListing,
    },
    IncrementalAntigravity {
        harness: &'static str,
        bound_label: String,
        entry_key: String,
        cached: CachedBackendListing,
        updated_candidates: Vec<(String, CachedAntigravityCandidate)>,
    },
    Miss {
        harness: &'static str,
        bound_label: String,
        cache_key: Option<(String, String)>,
        listing: anyhow::Result<backend::Listing>,
    },
}

/// Discover recordings in the repository's primary checkout and worktrees.
/// Each backend is queried at most once with a deterministic candidate ceiling
/// and validated against a best-effort local cache under `.git/arc/cache/`.
pub(crate) fn project_sessions(
    cwd: &std::path::Path,
    limit: usize,
) -> anyhow::Result<(Vec<RecentSession>, Vec<String>)> {
    let _phase = crate::perf::phase("sessions");
    // A scope that cannot be read fails discovery as a whole. Each backend
    // then scans its own store at once through that one scope, so a
    // directory's repository is resolved once for all of them, and their
    // rows keep the backends' order.
    DISCOVERY_SCOPES.fetch_add(1, Ordering::Relaxed);
    let scope = agent_tapes_core::scope::Scope::at(cwd)?;
    DISCOVERY_BACKEND_SETS.fetch_add(1, Ordering::Relaxed);
    let backends = backends_for_discovery(DISCOVERY_READ_BYTES)?;
    let cache_path = session_discovery_cache_path(cwd);
    Ok(project_sessions_with_backends(
        &scope,
        limit,
        &backends,
        cache_path.as_deref(),
    ))
}

fn project_sessions_with_backends(
    scope: &agent_tapes_core::scope::Scope,
    limit: usize,
    backends: &[Box<dyn Backend>],
    cache_path: Option<&Path>,
) -> (Vec<RecentSession>, Vec<String>) {
    let mut cache = cache_path.map(load_discovery_cache).unwrap_or_default();
    let scope_key = scope_cache_key(scope);
    let path_digest = path_env_digest();
    let mut occurrences: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut available_counts: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut available_plans: Vec<(&dyn Backend, usize, usize)> = Vec::new();
    for backend in backends {
        let harness = backend.harness();
        let count = occurrences.entry(harness).or_default();
        let occurrence = *count;
        *count += 1;
        if !backend.available() {
            continue;
        }
        *available_counts.entry(harness).or_default() += 1;
        let ceiling = discovery_ceiling(harness, limit);
        available_plans.push((backend.as_ref(), occurrence, ceiling));
    }
    let cache_snapshot = &cache;
    let use_cache = cache_path.is_some();
    let outcomes: Vec<Option<BackendDiscoveryOutcome>> = std::thread::scope(|threads| {
        let workers: Vec<_> = available_plans
            .into_iter()
            .map(|(backend, occurrence, ceiling)| {
                let scope_key = &scope_key;
                let path_digest = &path_digest;
                let shared_harness = available_counts
                    .get(backend.harness())
                    .copied()
                    .unwrap_or(0)
                    > 1;
                threads.spawn(move || {
                    let harness = backend.harness();
                    let coordinate = backend_coordinate(backend, occurrence);
                    let entry_key = backend_entry_key(&coordinate, scope_key);
                    let bound_label = backend_bound_label(backend, shared_harness);
                    let store_fp = use_cache
                        .then(|| backend.store_fingerprint(ceiling))
                        .flatten();
                    let fingerprint = store_fp.as_ref().map(|fp| {
                        wrap_store_fingerprint(
                            harness,
                            &coordinate,
                            ceiling,
                            &fp.fingerprint,
                            path_digest,
                        )
                    });
                    if let Some(ref fp) = fingerprint {
                        if let Some(cached) = cache_snapshot
                            .entries
                            .get(&entry_key)
                            .filter(|entry| entry.fingerprint == *fp)
                        {
                            crate::perf::cache("session_discovery", true);
                            crate::perf::count("session_candidates", cached.scanned as u64);
                            crate::perf::count("session_rows", cached.sessions.len() as u64);
                            return Some(BackendDiscoveryOutcome::Hit {
                                harness,
                                bound_label,
                                cached: cached.clone(),
                            });
                        }
                        if harness == "antigravity" {
                            if let Some(ref raw_fp) = store_fp {
                                let _phase = crate::perf::phase("listing");
                                let store_ctx = AntigravityStoreContext {
                                    coordinate: &coordinate,
                                    ceiling,
                                    fingerprint: raw_fp,
                                    path_digest,
                                };
                                if let Some((mut cached, updated_candidates)) =
                                    try_incremental_antigravity(
                                        backend,
                                        scope,
                                        &store_ctx,
                                        &cache_snapshot.antigravity_candidates,
                                    )
                                {
                                    cached.fingerprint = fp.clone();
                                    crate::perf::cache("session_discovery", false);
                                    crate::perf::count("session_candidates", cached.scanned as u64);
                                    crate::perf::count(
                                        "session_rows",
                                        cached.sessions.len() as u64,
                                    );
                                    return Some(BackendDiscoveryOutcome::IncrementalAntigravity {
                                        harness,
                                        bound_label,
                                        entry_key,
                                        cached,
                                        updated_candidates,
                                    });
                                }
                            }
                        }
                    }
                    crate::perf::cache("session_discovery", false);
                    let mut query = backend::Query::unscoped(usize::MAX);
                    query.scope = Some(scope);
                    let listing = {
                        let _phase = crate::perf::phase("listing");
                        discovery_listing(&mut query, ceiling, |query| backend.list(query))
                    };
                    if let Ok(listing) = &listing {
                        crate::perf::count("session_candidates", listing.scanned as u64);
                        crate::perf::count("session_rows", listing.sessions.len() as u64);
                    }
                    Some(BackendDiscoveryOutcome::Miss {
                        harness,
                        bound_label,
                        cache_key: fingerprint.map(|fp| (entry_key, fp)),
                        listing,
                    })
                })
            })
            .collect();
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap_or(None))
            .collect()
    });
    let mut sessions = Vec::new();
    let mut unavailable = Vec::new();
    let mut cache_dirty = false;
    for outcome in outcomes.into_iter().flatten() {
        match outcome {
            BackendDiscoveryOutcome::Hit {
                harness,
                bound_label,
                cached,
            } => {
                if cached.scan_truncated {
                    unavailable.push(format!(
                        "{}: incomplete session coverage after {} candidates; ranking may omit sessions outside the backend scan bound",
                        bound_label, cached.scanned
                    ));
                }
                unavailable.extend(
                    cached
                        .unavailable
                        .into_iter()
                        .filter(|line| keep_unavailable_line(harness, cached.scan_truncated, line)),
                );
                for session in cached.sessions {
                    let mut row = RecentSession::new(harness, &session.id);
                    row.observe_earlier_models(&session.models);
                    row.observe(session.last_activity, session.model.as_deref());
                    sessions.push(row);
                }
            }
            BackendDiscoveryOutcome::IncrementalAntigravity {
                harness,
                bound_label,
                entry_key,
                cached,
                updated_candidates,
            } => {
                if cached.scan_truncated {
                    unavailable.push(format!(
                        "{}: incomplete session coverage after {} candidates; ranking may omit sessions outside the backend scan bound",
                        bound_label, cached.scanned
                    ));
                }
                unavailable.extend(
                    cached
                        .unavailable
                        .iter()
                        .filter(|line| keep_unavailable_line(harness, cached.scan_truncated, line))
                        .cloned(),
                );
                for session in &cached.sessions {
                    let mut row = RecentSession::new(harness, &session.id);
                    row.observe_earlier_models(&session.models);
                    row.observe(session.last_activity, session.model.as_deref());
                    sessions.push(row);
                }
                cache.entries.insert(entry_key, cached);
                for (key, entry) in updated_candidates {
                    cache.antigravity_candidates.insert(key, entry);
                }
                prune_antigravity_candidate_cache(&mut cache.antigravity_candidates);
                cache_dirty = true;
            }
            BackendDiscoveryOutcome::Miss {
                harness,
                bound_label,
                cache_key,
                listing,
            } => match listing {
                Ok(listing) => {
                    if listing.scan_truncated {
                        unavailable.push(format!(
                            "{}: incomplete session coverage after {} candidates; ranking may omit sessions outside the backend scan bound",
                            bound_label, listing.scanned
                        ));
                    }
                    let mut cached_sessions = Vec::with_capacity(listing.sessions.len());
                    let filtered_unavailable: Vec<String> = listing
                        .unavailable
                        .into_iter()
                        .filter(|line| keep_unavailable_line(harness, listing.scan_truncated, line))
                        .collect();
                    unavailable.extend(filtered_unavailable.iter().cloned());
                    for session in listing.sessions {
                        let normalized_model = session
                            .model
                            .as_ref()
                            .map(|model| model_name(harness, model));
                        let mut row = RecentSession::new(harness, &session.id);
                        for span in &session.model_selections {
                            let selected = model_name(harness, &span.model);
                            row.observe(
                                span.last
                                    .timestamp
                                    .or(span.first.timestamp)
                                    .or(session.last_activity_at),
                                Some(&selected),
                            );
                        }
                        row.observe(session.last_activity_at, normalized_model.as_deref());
                        let cached_models = row.models.clone();
                        sessions.push(row);
                        cached_sessions.push(CachedSession {
                            id: session.id,
                            model: normalized_model,
                            models: cached_models,
                            last_activity: session.last_activity_at,
                        });
                    }
                    if let Some((entry_key, fingerprint)) = cache_key {
                        cache.entries.insert(
                            entry_key,
                            CachedBackendListing {
                                fingerprint,
                                scanned: listing.scanned,
                                scan_truncated: listing.scan_truncated,
                                unavailable: filtered_unavailable,
                                sessions: cached_sessions,
                            },
                        );
                        cache_dirty = true;
                    }
                }
                Err(error) => unavailable.push(format!("{}: {error:#}", bound_label)),
            },
        }
    }
    if cache_dirty {
        if let Some(path) = cache_path {
            save_discovery_cache(path, &cache);
        }
    }
    (sessions, unavailable)
}

/// Retain genuine discovery failures while suppressing redundant bound-hit
/// notices and zero-step Antigravity stubs that never recorded a turn.
fn keep_unavailable_line(harness: &str, scan_truncated: bool, line: &str) -> bool {
    if scan_truncated && line.ends_with(": discovery bound exhausted (candidate enumeration limit)")
    {
        return false;
    }
    if harness == "antigravity"
        && (line.contains("conversation has no recorded steps")
            || line.contains("has no readable native steps"))
    {
        return false;
    }
    true
}

/// Request candidates up to `ceiling` in one scan with no result-count
/// short-circuit so backend bounds remain explicit via `scan_truncated`
/// without silently withholding readable rows.
fn discovery_listing(
    query: &mut backend::Query<'_>,
    ceiling: usize,
    mut list: impl FnMut(&backend::Query<'_>) -> anyhow::Result<backend::Listing>,
) -> anyhow::Result<backend::Listing> {
    query.limit = usize::MAX;
    query.ceiling = ceiling;
    list(query)
}

/// What a store holds for one session, and what arc may report from it.
pub enum SessionIdentity {
    /// The store holds a recording naming this model, as `model#effort` when
    /// the recording carries an effort.
    Named {
        model: String,
        observation: Option<ModelObservation>,
    },
    /// The store holds a recording whose model arc will not report, with the
    /// reason.
    Unnamed(ModelUnavailable),
    /// No store of the harness holds a recording for the id, with what was
    /// asked and the complete store coverage that established absence.
    NoRecording {
        reason: String,
        coverage: Vec<LookupCoverage>,
    },
    /// Store resolution, transcript reading, or the subagent lineage read
    /// could not establish identity, with the reason as one bounded line and
    /// any structured store coverage tapes reported.
    Unresolved {
        reason: String,
        coverage: Vec<LookupCoverage>,
    },
}

/// Why a recording arc found names no model it may report.
pub enum ModelUnavailable {
    /// The recording carries no model selection to attribute.
    NotRecorded,
    /// No model-bearing record appeared during the bounded Claude flush wait.
    NotRecordedAfterWait,
    /// The store holds subagent recordings the session has not recorded as
    /// finished, named as the store names them. A subagent's tool shell
    /// carries its parent's session id, and the store does not say which
    /// subagent a shell belongs to, so the parent's model need not be the
    /// acting one.
    SubagentActivity(Vec<UnfinishedChild>),
    ModelScanLimit,
    OutsideRead,
}

/// The most unfinished subagents a reason names before it counts the rest.
const CHILDREN_NAMED: usize = 3;
/// The most characters of one child's id or role a reason keeps.
const CHILD_FIELD_LIMIT: usize = 64;

/// Why a resolved subagent recording lacks authoritative stop evidence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MissingStopEvidence {
    /// The child's metadata file was unreadable, so finished metadata or call
    /// binding could not be established.
    UnreadableMetadata,
    /// The parent recording exceeded the bounded tail read, so a completion
    /// result or task notification may lie outside the read window.
    TruncatedHistory,
    /// No parent result, matching task notification, or finished metadata with
    /// a usable timestamp was recorded.
    NoCompletionTimestamp,
}

impl MissingStopEvidence {
    fn description(self) -> &'static str {
        match self {
            MissingStopEvidence::UnreadableMetadata => {
                "child metadata unreadable (cannot read finished metadata or call binding)"
            }
            MissingStopEvidence::TruncatedHistory => {
                "parent notification history truncated outside the bounded read window (no stop event in tail or finished metadata with timestamp)"
            }
            MissingStopEvidence::NoCompletionTimestamp => {
                "no completion timestamp (no parent result, matching task notification, or finished metadata with timestamp)"
            }
        }
    }
}

/// A subagent the store holds that the session has not recorded as finished.
/// Both fields come from the recording, so they are cleaned to one short line
/// before anything prints them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnfinishedChild {
    reference: String,
    role: Option<String>,
    missing_evidence: MissingStopEvidence,
}

impl UnfinishedChild {
    fn new(reference: &str, role: Option<&str>, missing_evidence: MissingStopEvidence) -> Self {
        Self {
            reference: bounded_line(reference, CHILD_FIELD_LIMIT),
            role: role
                .map(|role| bounded_line(role, CHILD_FIELD_LIMIT))
                .filter(|role| !role.is_empty()),
            missing_evidence,
        }
    }

    /// `agent <id>` with `, role <role>` when the store names one.
    fn label(&self) -> String {
        let reference = if self.reference.is_empty() {
            "(unnamed)"
        } else {
            &self.reference
        };
        match &self.role {
            Some(role) => format!("agent {reference}, role {role}"),
            None => format!("agent {reference}"),
        }
    }
}

impl ModelUnavailable {
    /// What an operator reads: why no model is named.
    pub fn line(&self) -> String {
        match self {
            ModelUnavailable::ModelScanLimit => "no model selection in this bounded read; rerun arc env to continue the checkpointed lookup while the recording is unchanged".to_string(),
            ModelUnavailable::OutsideRead => "recording head not read; an earlier model selection may be outside the read".to_string(),
            ModelUnavailable::NotRecorded => "the recording names no model for this session".to_string(),
            ModelUnavailable::NotRecordedAfterWait => "the recording names no model for this session after waiting up to 1 second for a model-bearing record".to_string(),
            ModelUnavailable::SubagentActivity(children) => {
                let mut named = children
                    .iter()
                    .take(CHILDREN_NAMED)
                    .map(UnfinishedChild::label)
                    .collect::<Vec<_>>()
                    .join("; ");
                let more = children.len().saturating_sub(CHILDREN_NAMED);
                if more > 0 {
                    named.push_str(&format!("; and {more} more"));
                }
                let mut missing = Vec::new();
                for child in children {
                    let description = child.missing_evidence.description();
                    if !missing.contains(&description) {
                        missing.push(description);
                    }
                }
                let evidence = missing.join("; ");
                let (subject, owner) = match children.len() {
                    1 => (
                        "an unfinished subagent shares".to_string(),
                        "its subagent",
                    ),
                    count => (
                        format!("{count} unfinished subagents share"),
                        "one of its subagents",
                    ),
                };
                format!(
                    "{subject} this session id ({named}); missing stop evidence: {evidence}; the store does not identify whether this shell belongs to the session or {owner}; declare explicitly with --model <model[#effort]> (or ARC_MODEL) and --actor <name> (recorded as declared, not observed)"
                )
            }
        }
    }
}

/// Read the newest selection and operator boundary within tapes' source bound.
/// A corroborated Claude recording without a model is polled every 50 ms for
/// up to one second to allow the assistant record to reach the store.
pub fn session_identity(harness: &str, session: &str) -> SessionIdentity {
    session_identity_with_backends(harness, session, &harness_backends(harness))
}

fn session_identity_with_backends(
    harness: &str,
    session: &str,
    backends: &[Box<dyn Backend>],
) -> SessionIdentity {
    session_identity_with_retry(harness, session, backends, |deadline| {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return false;
        };
        // Debug test runners publish a model only after this model-less read.
        #[cfg(debug_assertions)]
        if std::env::var_os("ARC_TEST_CLAUDE_MODEL_WAIT_TRACE").as_deref()
            == Some(std::ffi::OsStr::new("1"))
        {
            eprintln!("arc test: Claude model lookup has no model; retrying");
        }
        std::thread::sleep(CLAUDE_MODEL_POLL.min(remaining));
        true
    })
}

fn session_identity_with_retry(
    harness: &str,
    session: &str,
    backends: &[Box<dyn Backend>],
    mut retry: impl FnMut(Instant) -> bool,
) -> SessionIdentity {
    let resolved = match resolve_exact(harness, backends, session) {
        Ok(resolved) => resolved,
        Err(LookupIssue::Missing { reason, coverage }) => {
            return SessionIdentity::NoRecording { reason, coverage };
        }
        Err(LookupIssue::Ambiguous { reason }) => {
            return SessionIdentity::Unresolved {
                reason,
                coverage: Vec::new(),
            };
        }
        Err(LookupIssue::Unreadable { reason, coverage }) => {
            return SessionIdentity::Unresolved { reason, coverage };
        }
    };
    let backend = backends[resolved.backend_index].as_ref();
    let deadline = Instant::now() + CLAUDE_MODEL_WAIT;
    loop {
        let identity = recording_identity(harness, backend, &resolved.session);
        if harness != "claude"
            || !matches!(
                identity,
                SessionIdentity::Unnamed(ModelUnavailable::NotRecorded)
            )
        {
            return identity;
        }
        if !retry(deadline) {
            return SessionIdentity::Unnamed(ModelUnavailable::NotRecordedAfterWait);
        }
    }
}

fn recording_identity(
    harness: &str,
    backend: &dyn Backend,
    session: &agent_tapes_core::model::Session,
) -> SessionIdentity {
    // Keep every turn in the file reader's 4 MiB window, so a presentation
    // limit cannot hide its newest operator. Paged stores have a turn cap.
    let turns = if matches!(harness, "claude" | "codex" | "pi") {
        usize::MAX
    } else {
        4096
    };
    let transcript = match backend.transcript(session, turns) {
        Ok(transcript) => transcript,
        Err(error) => {
            return SessionIdentity::Unresolved {
                reason: bounded_reason(&format!("cannot read the recording: {error:#}")),
                coverage: Vec::new(),
            }
        }
    };
    if harness == "claude" {
        match unfinished_subagents(backend, session) {
            Ok(children) if children.is_empty() => {}
            Ok(children) => {
                return SessionIdentity::Unnamed(ModelUnavailable::SubagentActivity(children))
            }
            // An unread lineage cannot rule out the subagent whose shell
            // this may be, so it names no model rather than the parent's.
            Err(error) => {
                return SessionIdentity::Unresolved {
                    reason: bounded_reason(&format!(
                        "cannot read the recording's subagent lineage: {error:#}"
                    )),
                    coverage: Vec::new(),
                }
            }
        }
    }
    let head_read = transcript
        .session
        .model_observation
        .as_ref()
        .is_some_and(|status| status.head_read);
    if let Some(selection) = transcript.session.newest_model_selection() {
        let model = model_name(harness, &selection.model);
        let operator = transcript
            .turns
            .iter()
            .rev()
            .find(|turn| turn.kind == TurnKind::Operator);
        let turn_start = operator.and_then(|turn| turn.ts);
        let turn_relation = match (selection.last.timestamp, turn_start) {
            (Some(record), Some(boundary)) if record >= boundary => ModelTurnRelation::Inside,
            (Some(_), Some(_)) => ModelTurnRelation::Before,
            _ => ModelTurnRelation::Unknown,
        };
        return SessionIdentity::Named {
            model: model.clone(),
            observation: Some(ModelObservation {
                observed: model,
                timestamp: selection.last.timestamp.map(|ts| ts.to_rfc3339()),
                native_id: selection.last.native_id.clone(),
                head_read,
                turn_start: turn_start.map(|ts| ts.to_rfc3339()),
                turn_native_id: operator.and_then(|turn| turn.native_id.clone()),
                turn_relation,
            }),
        };
    }
    if transcript
        .session
        .model_observation
        .as_ref()
        .is_some_and(|status| !status.head_read)
    {
        if harness == "codex" {
            return codex_model_identity(backend, session, &transcript, 16, 1024 * 1024);
        }
        return SessionIdentity::Unnamed(ModelUnavailable::OutsideRead);
    }
    match transcript.session.model.as_ref() {
        Some(model) => SessionIdentity::Named {
            model: model_name(harness, model),
            observation: None,
        },
        None => SessionIdentity::Unnamed(ModelUnavailable::NotRecorded),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct LastConfirmedModel {
    model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    timestamp: Option<chrono::DateTime<chrono::Utc>>,
    source_revision: String,
}

#[derive(Serialize, Deserialize)]
struct ModelCheckpoint {
    format: u32,
    session: String,
    source_revision: String,
    cursor: Option<String>,
    selection: Option<CheckpointSelection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_confirmed_model: Option<LastConfirmedModel>,
}

#[derive(Clone, Serialize, Deserialize)]
struct CheckpointSelection {
    model: String,
    timestamp: Option<chrono::DateTime<chrono::Utc>>,
}

fn prior_confirmed_model(held: &ModelCheckpoint, session_id: &str) -> Option<LastConfirmedModel> {
    if held.format != 1 || held.session != session_id {
        return None;
    }
    let candidate = held.last_confirmed_model.clone().or_else(|| {
        held.selection.as_ref().map(|sel| LastConfirmedModel {
            model: sel.model.clone(),
            timestamp: sel.timestamp,
            source_revision: held.source_revision.clone(),
        })
    })?;
    crate::coordinate::model_defect(&candidate.model, Some(session_id))
        .is_none()
        .then_some(candidate)
}

fn blocking_metadata_gaps(
    page: &agent_tapes_core::history::Page,
) -> Vec<&agent_tapes_core::model::ReadGap> {
    page.read
        .gaps
        .iter()
        .filter(|gap| gap.reason != "discarded-partial-record")
        .collect()
}

/// Accept a model observation on a page that also skipped records only when
/// every skipped record and skipped fragment byte on the page is bounded by an
/// explicit gap span and the observation begins at or after the highest gap
/// end byte.
fn post_skip_authoritative_observation<'a>(
    page: &'a agent_tapes_core::history::Page,
    blocking_gaps: &[&agent_tapes_core::model::ReadGap],
) -> Option<&'a agent_tapes_core::history::ModelObservation> {
    if blocking_gaps.is_empty() {
        return None;
    }
    let accounted_records = blocking_gaps
        .iter()
        .filter(|gap| {
            !matches!(
                gap.reason.as_str(),
                "discarded-partial-suffix" | "oversized-record-fragment"
            )
        })
        .count();
    if accounted_records < page.skipped_records {
        return None;
    }
    let accounted_fragment_bytes: u64 = blocking_gaps
        .iter()
        .filter(|gap| {
            matches!(
                gap.reason.as_str(),
                "discarded-partial-suffix" | "oversized-record-fragment"
            )
        })
        .map(|gap| gap.span.end.saturating_sub(gap.span.start))
        .sum();
    if accounted_fragment_bytes < page.skipped_fragment_bytes as u64 {
        return None;
    }
    let max_skip_end = blocking_gaps.iter().map(|gap| gap.span.end).max()?;
    let latest = page.models.last()?;
    if latest.span.start >= max_skip_end && latest.span.end >= latest.span.start {
        Some(latest)
    } else {
        None
    }
}

fn format_codex_skip_diagnostic(
    page_index: usize,
    page: &agent_tapes_core::history::Page,
    blocking_gaps: &[&agent_tapes_core::model::ReadGap],
    last_confirmed: Option<&LastConfirmedModel>,
) -> String {
    const MAX_GAPS_SHOWN: usize = 2;
    let gaps_summary = if blocking_gaps.is_empty() {
        "none".to_string()
    } else {
        let mut parts: Vec<String> = blocking_gaps
            .iter()
            .take(MAX_GAPS_SHOWN)
            .map(|gap| {
                let reason = bounded_line(&gap.reason, 32);
                format!("{}..{}:{}", gap.span.start, gap.span.end, reason)
            })
            .collect();
        let remaining = blocking_gaps.len().saturating_sub(MAX_GAPS_SHOWN);
        if remaining > 0 {
            parts.push(format!("+{remaining} more"));
        }
        parts.join(", ")
    };
    let confirmed_suffix = match last_confirmed {
        Some(confirmed) => format!(
            "; last_confirmed={} (non-authoritative)",
            bounded_line(&confirmed.model, 64)
        ),
        None => String::new(),
    };
    format!(
        "page {page_index} (bytes {}..{}, skipped_records={}, skipped_fragment_bytes={}, gaps={gaps_summary}){confirmed_suffix}",
        page.start, page.end, page.skipped_records, page.skipped_fragment_bytes
    )
}

fn model_checkpoint_path(session: &agent_tapes_core::model::Session) -> Option<PathBuf> {
    use sha2::{Digest, Sha256};
    let key = serde_json::to_vec(&(session.id.as_str(), &session.source)).ok()?;
    Some(
        crate::config::ai_home()
            .ok()?
            .join("arc/cache/model-lookups")
            .join(format!("{}.json", hex::encode(Sha256::digest(key)))),
    )
}

fn read_model_checkpoint(path: &std::path::Path) -> Option<ModelCheckpoint> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > 32768 {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(32769).read_to_end(&mut bytes).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn save_model_checkpoint(
    path: &std::path::Path,
    checkpoint: &ModelCheckpoint,
) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::other("model checkpoint has no directory"))?;
    let bytes = serde_json::to_vec(checkpoint).map_err(std::io::Error::other)?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)?;
    let staged = path.with_extension(format!("{}.tmp", crate::ids::new_identifier()));
    let result = (|| -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&staged)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        std::fs::rename(&staged, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(staged);
    }
    result
}

fn codex_model_identity(
    backend: &dyn Backend,
    session: &agent_tapes_core::model::Session,
    transcript: &agent_tapes_core::model::Transcript,
    pages: usize,
    bytes: usize,
) -> SessionIdentity {
    let path = model_checkpoint_path(session);
    codex_model_identity_at(backend, session, transcript, pages, bytes, path.as_deref())
}

fn codex_model_identity_at(
    backend: &dyn Backend,
    session: &agent_tapes_core::model::Session,
    transcript: &agent_tapes_core::model::Transcript,
    pages: usize,
    bytes: usize,
    path: Option<&std::path::Path>,
) -> SessionIdentity {
    let result = (|| -> anyhow::Result<SessionIdentity> {
        let mut prior_checkpoint = path.and_then(read_model_checkpoint);
        let prior_confirmed = prior_checkpoint
            .as_ref()
            .and_then(|held| prior_confirmed_model(held, &session.id));
        let mut checkpoint: Option<ModelCheckpoint> = None;
        let mut cursor = None;
        for index in 0..pages {
            let page = backend.metadata_page(session, cursor.as_deref(), bytes)?;
            let revision = page
                .read
                .source_revision
                .clone()
                .ok_or_else(|| anyhow::anyhow!("model metadata read has no source revision"))?;
            if index == 0
                && transcript
                    .read
                    .as_ref()
                    .and_then(|read| read.source_revision.as_ref())
                    != Some(&revision)
            {
                anyhow::bail!(
                    "recording changed between transcript and model metadata reads; retry"
                );
            }
            let blocking_gaps = blocking_metadata_gaps(&page);
            let has_skips = page.skipped_records != 0
                || page.skipped_fragment_bytes != 0
                || !blocking_gaps.is_empty();
            let selected = if has_skips {
                let Some(observed) = post_skip_authoritative_observation(&page, &blocking_gaps)
                else {
                    anyhow::bail!(
                        "{}",
                        format_codex_skip_diagnostic(
                            index,
                            &page,
                            &blocking_gaps,
                            prior_confirmed.as_ref(),
                        )
                    );
                };
                Some(CheckpointSelection {
                    model: model_name("codex", &observed.model),
                    timestamp: observed.timestamp,
                })
            } else {
                page.models.last().map(|observed| CheckpointSelection {
                    model: model_name("codex", &observed.model),
                    timestamp: observed.timestamp,
                })
            };
            if index == 0 {
                checkpoint = prior_checkpoint.take().filter(|held| {
                    held.format == 1
                        && held.session == session.id
                        && held.source_revision == revision
                });
            }
            let held = checkpoint.get_or_insert_with(|| ModelCheckpoint {
                format: 1,
                session: session.id.clone(),
                source_revision: revision.clone(),
                cursor: None,
                selection: None,
                last_confirmed_model: prior_confirmed.clone(),
            });
            if held.last_confirmed_model.is_none() {
                held.last_confirmed_model = prior_confirmed.clone();
            }
            if held.source_revision != revision {
                anyhow::bail!("recording changed during model lookup; retry");
            }
            if let Some(selected) = selected {
                held.selection = Some(selected);
            }
            if let Some(selection) = held.selection.clone() {
                if let Some(defect) =
                    crate::coordinate::model_defect(&selection.model, Some(&session.id))
                {
                    anyhow::bail!("recorded model {}", defect.reason());
                }
                held.last_confirmed_model = Some(LastConfirmedModel {
                    model: selection.model.clone(),
                    timestamp: selection.timestamp,
                    source_revision: revision.clone(),
                });
                let operator = transcript
                    .turns
                    .iter()
                    .rev()
                    .find(|turn| turn.kind == TurnKind::Operator);
                let turn_start = operator.and_then(|turn| turn.ts);
                let relation = match (selection.timestamp, turn_start) {
                    (Some(record), Some(start)) if record >= start => ModelTurnRelation::Inside,
                    (Some(_), Some(_)) => ModelTurnRelation::Before,
                    _ => ModelTurnRelation::Unknown,
                };
                let identity = SessionIdentity::Named {
                    model: selection.model.clone(),
                    observation: Some(ModelObservation {
                        observed: selection.model,
                        timestamp: selection.timestamp.map(|at| at.to_rfc3339()),
                        native_id: None,
                        head_read: false,
                        turn_start: turn_start.map(|at| at.to_rfc3339()),
                        turn_native_id: operator.and_then(|turn| turn.native_id.clone()),
                        turn_relation: relation,
                    }),
                };
                if let Some(path) = path {
                    let _ = save_model_checkpoint(path, held);
                }
                return Ok(identity);
            }
            cursor = if index == 0 {
                held.cursor.take().or(page.next_cursor)
            } else {
                page.next_cursor
            };
            held.cursor = cursor.clone();
            if cursor.is_none() {
                return Ok(SessionIdentity::Unnamed(ModelUnavailable::NotRecorded));
            }
        }
        if let (Some(path), Some(checkpoint)) = (path, &checkpoint) {
            save_model_checkpoint(path, checkpoint)
                .context("cannot retain the bounded model lookup checkpoint")?;
        } else {
            anyhow::bail!(
                "bounded model lookup cannot checkpoint without a private cache location"
            );
        }
        Ok(SessionIdentity::Unnamed(ModelUnavailable::ModelScanLimit))
    })();
    match result {
        Ok(identity) => identity,
        Err(error) => SessionIdentity::Unresolved {
            reason: bounded_reason(&format!(
                "cannot establish the Codex model selection: {error:#}"
            )),
            coverage: Vec::new(),
        },
    }
}

/// Effort suffixes Antigravity appends to model identifiers instead of
/// recording in a separate attribute.
const ANTIGRAVITY_EFFORT_SUFFIXES: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// Split a recognized case-insensitive trailing `-<effort>` suffix from an
/// Antigravity model identifier when no separate effort variant is present and
/// the remaining base identifier is non-empty and does not end with `-`.
///
/// Coordinates that already carry a non-empty `variant` are returned untouched.
pub(crate) fn normalize_antigravity_model(
    id: &str,
    variant: Option<&str>,
) -> (String, Option<String>) {
    if let Some(variant) = variant.filter(|variant| !variant.trim().is_empty()) {
        return (id.to_string(), Some(variant.to_string()));
    }
    if !id.contains('#') {
        if let Some((base, suffix)) = id.rsplit_once('-') {
            if !base.is_empty() && !base.ends_with('-') {
                if let Some(effort) = ANTIGRAVITY_EFFORT_SUFFIXES
                    .iter()
                    .find(|candidate| candidate.eq_ignore_ascii_case(suffix))
                {
                    return (base.to_string(), Some((*effort).to_string()));
                }
            }
        }
    }
    (id.to_string(), None)
}

/// Normalize a recording's `(id, variant)` for `harness`. Only Antigravity
/// encodes effort as a hyphenated suffix on the model identifier; other
/// harnesses keep their identifiers untouched.
pub(crate) fn normalize_model_for_harness(
    harness: &str,
    id: &str,
    variant: Option<&str>,
) -> (String, Option<String>) {
    if harness == "antigravity" {
        normalize_antigravity_model(id, variant)
    } else {
        (id.to_string(), variant.map(str::to_string))
    }
}

fn model_name(harness: &str, model: &agent_tapes_core::model::Model) -> String {
    let (id, variant) = normalize_model_for_harness(harness, &model.id, model.variant.as_deref());
    match variant {
        Some(variant) => format!("{id}#{variant}"),
        None => id,
    }
}

/// Whether tapes recorded an unreadable metadata note for `reference` without
/// echoing local filesystem paths into caller diagnostics.
fn has_unreadable_metadata_note(reference: &str, notes: &[String]) -> bool {
    let suffix = format!("agent-{reference}.meta.json unavailable:");
    notes.iter().any(|note| {
        note.starts_with("Subagent metadata ")
            && note.find(&suffix).is_some_and(|offset| {
                offset == 0 || matches!(note.as_bytes()[offset - 1], b'/' | b'\\' | b' ')
            })
    })
}

fn missing_stop_evidence(
    child: &agent_tapes_core::lineage::ChildRef,
    notes: &[String],
    parent_truncated: bool,
) -> MissingStopEvidence {
    if has_unreadable_metadata_note(&child.reference, notes) {
        MissingStopEvidence::UnreadableMetadata
    } else if parent_truncated {
        MissingStopEvidence::TruncatedHistory
    } else {
        MissingStopEvidence::NoCompletionTimestamp
    }
}

/// The subagent recordings the store holds that the session has not recorded
/// as finished. Any of them may be the process whose shell is asking, and
/// reading its parent's model would answer for the wrong agent.
fn unfinished_subagents(
    backend: &dyn Backend,
    session: &agent_tapes_core::model::Session,
) -> anyhow::Result<Vec<UnfinishedChild>> {
    let lineage = backend.lineage(session)?;
    let parent_truncated = !lineage.truncation.is_empty();
    Ok(lineage
        .children
        .iter()
        .filter(|child| child.resolved && child.completed_at.is_none())
        .map(|child| {
            let evidence = missing_stop_evidence(child, &lineage.notes, parent_truncated);
            UnfinishedChild::new(&child.reference, child.role.as_deref(), evidence)
        })
        .collect())
}

/// Diagnostic explaining why a Claude session's subagent lineage withholds
/// unambiguous parent attribution, or `None` when every resolved child carries
/// authoritative stop evidence.
fn claude_lineage_diagnostic(
    backend: &dyn Backend,
    session: &agent_tapes_core::model::Session,
) -> Option<String> {
    match unfinished_subagents(backend, session) {
        Ok(children) if children.is_empty() => None,
        Ok(children) => Some(ModelUnavailable::SubagentActivity(children).line()),
        Err(error) => Some(bounded_reason(&format!(
            "cannot read the recording's subagent lineage: {error:#}"
        ))),
    }
}

/// The operator's view of a transcript: what they asked, plus where the
/// assistant got to.
pub fn operator_view(turns: Vec<Turn>, limit: usize) -> Vec<Turn> {
    let mut users = Vec::new();
    let mut last_message = None;
    for turn in turns {
        if turn.role == "user" {
            users.push(turn.clone());
        }
        last_message = Some(turn);
    }
    if let Some(turn) = last_message.filter(|turn| turn.role == "assistant") {
        users.push(turn);
    }
    let keep_from = users.len().saturating_sub(limit);
    users.drain(keep_from..).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_tapes_core::backend::claude::ClaudeBackend;
    use serde_json::json;
    use std::fs::{self, OpenOptions};
    use std::io::Write;
    use std::time::{Duration, Instant};

    #[test]
    fn recent_session_observe_backfills_model_from_earlier_event_and_never_clobbers() {
        use chrono::{TimeZone, Utc};
        let t1 = Some(Utc.with_ymd_and_hms(2026, 12, 1, 10, 0, 0).unwrap());
        let t2 = Some(Utc.with_ymd_and_hms(2026, 12, 1, 11, 0, 0).unwrap());
        let t3 = Some(Utc.with_ymd_and_hms(2026, 12, 1, 12, 0, 0).unwrap());

        // Newer recording without a model gets backfilled by an earlier journal/ledger event.
        let mut row = RecentSession::new("codex", "sess-123");
        row.observe(t2, None);
        assert_eq!(row.last_activity, t2);
        assert_eq!(row.model, None);
        row.observe(t1, Some("gpt-6.3-astra#xhigh"));
        assert_eq!(row.last_activity, t2);
        assert_eq!(row.model.as_deref(), Some("gpt-6.3-astra#xhigh"));

        // A newer event with None or an unrecorded placeholder/session-id never clobbers a recorded model.
        row.observe(t3, None);
        assert_eq!(row.last_activity, t3);
        assert_eq!(row.model.as_deref(), Some("gpt-6.3-astra#xhigh"));
        row.observe(t3, Some("unknown"));
        assert_eq!(row.model.as_deref(), Some("gpt-6.3-astra#xhigh"));
        row.observe(t3, Some("sess-123"));
        assert_eq!(row.model.as_deref(), Some("gpt-6.3-astra#xhigh"));

        // A newer event with a valid recorded model updates it.
        row.observe(t3, Some("gpt-6.4-nova#high"));
        assert_eq!(row.model.as_deref(), Some("gpt-6.4-nova#high"));

        // An unrecorded placeholder is replaced when an earlier event carries a recorded model.
        let mut placeholder = RecentSession::new("codex", "sess-456");
        placeholder.observe(t2, Some("unknown"));
        assert_eq!(placeholder.model.as_deref(), Some("unknown"));
        placeholder.observe(t1, Some("gpt-6.3-astra#xhigh"));
        assert_eq!(placeholder.model.as_deref(), Some("gpt-6.3-astra#xhigh"));
    }

    #[test]
    fn keep_unavailable_line_filters_empty_antigravity_stubs_only() {
        assert!(!keep_unavailable_line(
            "antigravity",
            false,
            "antigravity: Antigravity session abc transcript unavailable: conversation has no recorded steps"
        ));
        assert!(keep_unavailable_line(
            "antigravity",
            false,
            "antigravity: Antigravity session abc transcript unavailable: malformed protobuf payload"
        ));
        assert!(keep_unavailable_line(
            "claude",
            false,
            "claude: session abc transcript unavailable: conversation has no recorded steps"
        ));
        assert!(!keep_unavailable_line(
            "claude",
            true,
            "claude: discovery bound exhausted (candidate enumeration limit)"
        ));
    }

    #[test]
    fn recent_producer_json_marks_missing_models() {
        for model in [
            Some("unknown"),
            Some("fixture-recording#high"),
            None,
            Some("m#high"),
        ] {
            let mut row = RecentSession::new("codex", "fixture-recording");
            row.model = model.map(str::to_string);
            let value = serde_json::to_value(row).unwrap();
            assert_eq!(value["model"].as_str(), model);
            assert_eq!(
                value.get("model_recorded"),
                (model != Some("m#high")).then_some(&serde_json::Value::Bool(false))
            );
        }
    }

    #[test]
    fn discovery_queries_capped_backends_once_and_retains_the_listing() {
        let mut query = backend::Query::unscoped(1);
        query.ceiling = 2;
        let mut calls = 0;
        let listing = discovery_listing(&mut query, 40, |window| {
            assert_eq!(window.limit, usize::MAX);
            assert_eq!(window.ceiling, 40);
            calls += 1;
            Ok(backend::Listing {
                scan_truncated: true,
                scanned: 1_000,
                ..Default::default()
            })
        });
        assert_eq!(calls, 1);
        let listing = listing.unwrap();
        assert_eq!(listing.scanned, 1_000);
        assert!(listing.scan_truncated);
    }

    const SESSION: &str = "11111111-2222-3333-4444-555555555555";

    #[test]
    fn codex_model_pages_resume_and_invalidate_on_subsequent_selections() {
        use agent_tapes_core::backend::codex::CodexBackend;
        let root = tempfile::tempdir().unwrap();
        let path = root
            .path()
            .join(format!("rollout-2026-01-01T00-00-00-{SESSION}.jsonl"));
        let mut file = std::fs::File::create(&path).unwrap();
        writeln!(file, "{}", json!({"type":"session_meta", "timestamp":"2026-01-01T00:00:00Z", "payload":{"id":SESSION, "cwd":"/fixture"}})).unwrap();
        writeln!(file, "{}", json!({"type":"turn_context", "timestamp":"2026-01-01T00:00:01Z", "payload":{"model":"fixture-model", "effort":"high"}})).unwrap();
        for _ in 0..1024 {
            writeln!(file, "{}", json!({"type":"event_msg", "timestamp":"2026-01-01T00:00:02Z", "payload":{"type":"agent_message", "message":"padding".repeat(8)}})).unwrap();
        }
        drop(file);
        let backend = CodexBackend::new(root.path()).with_read_bytes(1024);
        let session = backend.locate(SESSION).unwrap().unwrap();
        let transcript = backend.transcript(&session, usize::MAX).unwrap();
        assert!(transcript.session.newest_model_selection().is_none());
        let checkpoint = root.path().join("checkpoint.json");
        let mut found = None;
        let mut previous_cursor = None;
        for _ in 0..512 {
            let identity = codex_model_identity_at(
                &backend,
                &session,
                &transcript,
                2,
                1024,
                Some(&checkpoint),
            );
            match identity {
                SessionIdentity::Named { model, .. } => {
                    found = Some(model);
                    break;
                }
                SessionIdentity::Unnamed(ModelUnavailable::ModelScanLimit) => {
                    let held = read_model_checkpoint(&checkpoint).unwrap();
                    assert_ne!(held.cursor, previous_cursor);
                    previous_cursor = held.cursor;
                }
                SessionIdentity::Unresolved { reason, .. } => panic!("{reason}"),
                _ => panic!("lookup must be explicitly bounded or named"),
            }
        }
        assert_eq!(found.as_deref(), Some("fixture-model#high"));
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(file, "{}", json!({"type":"turn_context", "timestamp":"2026-01-01T00:00:03Z", "payload":{"model":"other-model", "effort":"low"}})).unwrap();
        for _ in 0..16 {
            writeln!(file, "{}", json!({"type":"event_msg", "payload":{"type":"agent_message", "message":"padding".repeat(8)}})).unwrap();
        }
        drop(file);
        let session = backend.locate(SESSION).unwrap().unwrap();
        let transcript = backend.transcript(&session, usize::MAX).unwrap();
        let identity =
            codex_model_identity_at(&backend, &session, &transcript, 16, 1024, Some(&checkpoint));
        assert!(
            matches!(identity, SessionIdentity::Named { model, .. } if model == "other-model#low")
        );
        fs::write(&checkpoint, b"{broken").unwrap();
        let identity =
            codex_model_identity_at(&backend, &session, &transcript, 16, 1024, Some(&checkpoint));
        assert!(
            matches!(identity, SessionIdentity::Named { model, .. } if model == "other-model#low")
        );
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(file, "{{malformed").unwrap();
        drop(file);
        let transcript = backend.transcript(&session, usize::MAX).unwrap();
        let identity =
            codex_model_identity_at(&backend, &session, &transcript, 16, 1024, Some(&checkpoint));
        assert!(matches!(identity, SessionIdentity::Unresolved { .. }));
    }

    fn claude_fixture() -> (tempfile::TempDir, PathBuf, Vec<Box<dyn Backend>>) {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("projects/fixture");
        fs::create_dir_all(&project).unwrap();
        let path = project.join(format!("{SESSION}.jsonl"));
        let user = json!({"type":"user", "uuid":"u1", "timestamp":"2026-01-01T10:00:00Z",
            "message":{"role":"user", "content":"operator prompt"}});
        fs::write(&path, format!("{user}\n")).unwrap();
        let backend: Box<dyn Backend> = Box::new(ClaudeBackend::new(root.path().join("projects")));
        (root, path, vec![backend])
    }

    #[test]
    fn claude_model_wait_reads_an_assistant_line_flushed_after_lookup() {
        let (_root, path, backends) = claude_fixture();
        let (lookup, after_lookup) = std::sync::mpsc::channel();
        let (flushed, after_flush) = std::sync::mpsc::channel();
        let writer = std::thread::spawn(move || {
            after_lookup.recv().unwrap();
            let assistant = json!({"type":"assistant", "uuid":"a1", "timestamp":"2026-01-01T10:00:01Z",
                "perTurnEffort":"medium", "message":{"role":"assistant", "model":"fixture-model", "content":"answer"}});
            let mut recording = OpenOptions::new().append(true).open(path).unwrap();
            writeln!(recording, "{assistant}").unwrap();
            flushed.send(()).unwrap();
        });
        let mut retries = 0;
        let identity = session_identity_with_retry("claude", SESSION, &backends, |_| {
            retries += 1;
            assert_eq!(retries, 1, "the flushed model must answer the next read");
            lookup.send(()).unwrap();
            after_flush.recv().unwrap();
            true
        });
        drop(lookup);
        writer.join().unwrap();
        assert_eq!(retries, 1, "the initial read must have no model");
        assert!(
            matches!(identity, SessionIdentity::Named { model, observation: Some(_) } if model == "fixture-model#medium")
        );
    }

    #[test]
    fn claude_model_wait_does_not_delay_subagent_ambiguity() {
        let (_root, path, backends) = claude_fixture();
        let children = path.with_extension("").join("subagents");
        fs::create_dir_all(&children).unwrap();
        let assistant = json!({"type":"assistant", "sessionId":SESSION, "uuid":"child-a1",
            "timestamp":"2026-01-01T10:00:01Z", "message":{"role":"assistant", "model":"child-model", "content":"answer"}});
        fs::write(children.join("agent-child.jsonl"), format!("{assistant}\n")).unwrap();
        let start = Instant::now();
        let identity = session_identity_with_backends("claude", SESSION, &backends);
        assert!(matches!(
            identity,
            SessionIdentity::Unnamed(ModelUnavailable::SubagentActivity(_))
        ));
        assert!(start.elapsed() < Duration::from_millis(500));
    }

    fn unfinished(reference: &str, role: Option<&str>) -> UnfinishedChild {
        UnfinishedChild::new(reference, role, MissingStopEvidence::NoCompletionTimestamp)
    }

    #[test]
    fn a_withheld_model_names_the_one_unfinished_child() {
        assert_eq!(
            ModelUnavailable::SubagentActivity(vec![unfinished("a01", Some("Explore"))]).line(),
            "an unfinished subagent shares this session id (agent a01, role Explore); missing stop evidence: no completion timestamp (no parent result, matching task notification, or finished metadata with timestamp); the store does not identify whether this shell belongs to the session or its subagent; declare explicitly with --model <model[#effort]> (or ARC_MODEL) and --actor <name> (recorded as declared, not observed)"
        );
        assert_eq!(
            ModelUnavailable::SubagentActivity(vec![unfinished("a01", None)]).line(),
            "an unfinished subagent shares this session id (agent a01); missing stop evidence: no completion timestamp (no parent result, matching task notification, or finished metadata with timestamp); the store does not identify whether this shell belongs to the session or its subagent; declare explicitly with --model <model[#effort]> (or ARC_MODEL) and --actor <name> (recorded as declared, not observed)"
        );
    }

    #[test]
    fn a_withheld_model_names_several_children_and_counts_the_rest() {
        let children = ["a01", "a02", "a03", "a04", "a05"]
            .map(|reference| unfinished(reference, Some("Plan")))
            .into_iter()
            .collect();
        assert_eq!(
            ModelUnavailable::SubagentActivity(children).line(),
            "5 unfinished subagents share this session id (agent a01, role Plan; agent a02, role Plan; agent a03, role Plan; and 2 more); missing stop evidence: no completion timestamp (no parent result, matching task notification, or finished metadata with timestamp); the store does not identify whether this shell belongs to the session or one of its subagents; declare explicitly with --model <model[#effort]> (or ARC_MODEL) and --actor <name> (recorded as declared, not observed)"
        );
    }

    /// Claim: a child agent named by a recording renders on one line: line
    /// breaks become spaces, an overlong field is cut with an ellipsis, and a
    /// blank name reads as unnamed. Rejects recording text breaking out of its
    /// line into what the terminal shows.
    #[test]
    fn a_child_named_by_the_recording_cannot_break_out_of_its_line() {
        let child = unfinished(
            &format!("a01\nunset HOME{}", "x".repeat(CHILD_FIELD_LIMIT)),
            Some("Role\r\necho pwned"),
        );
        let line = ModelUnavailable::SubagentActivity(vec![child]).line();
        assert!(!line.contains(['\n', '\r']), "{line}");
        assert!(line.contains("role Role echo pwned"), "{line}");
        assert!(line.contains("agent a01 unset HOME"), "{line}");
        assert!(line.contains('…'), "{line}");
        assert!(
            ModelUnavailable::SubagentActivity(vec![unfinished("", Some("  "))])
                .line()
                .contains("(agent (unnamed))")
        );
    }

    #[test]
    fn an_unfinished_child_is_named_from_the_lineage() {
        let (_root, path, backends) = claude_fixture();
        let children = path.with_extension("").join("subagents");
        fs::create_dir_all(&children).unwrap();
        let assistant = json!({"type":"assistant", "sessionId":SESSION, "uuid":"child-a1",
            "timestamp":"2026-01-01T10:00:01Z", "message":{"role":"assistant", "model":"child-model", "content":"answer"}});
        fs::write(children.join("agent-ab12.jsonl"), format!("{assistant}\n")).unwrap();
        fs::write(
            children.join("agent-ab12.meta.json"),
            json!({"agentType":"Explore", "toolUseId":"tool-1"}).to_string(),
        )
        .unwrap();
        let SessionIdentity::Unnamed(reason) =
            session_identity_with_backends("claude", SESSION, &backends)
        else {
            panic!("an unfinished child withholds the model");
        };
        assert!(
            reason.line().starts_with(
                "an unfinished subagent shares this session id (agent ab12, role Explore);"
            ),
            "{}",
            reason.line()
        );
    }

    #[test]
    fn model_wait_does_not_delay_other_harnesses_or_missing_recordings() {
        let (_root, _path, backends) = claude_fixture();
        let start = Instant::now();
        assert!(matches!(
            session_identity_with_backends("codex", SESSION, &backends),
            SessionIdentity::Unnamed(ModelUnavailable::NotRecorded)
        ));
        assert!(matches!(
            session_identity_with_backends("claude", "missing", &backends),
            SessionIdentity::NoRecording { .. }
        ));
        assert!(start.elapsed() < Duration::from_millis(500));
    }

    /// A Claude store whose lineage read fails while every other read works.
    struct LineageFails(ClaudeBackend);

    impl Backend for LineageFails {
        fn harness(&self) -> &'static str {
            self.0.harness()
        }
        fn available(&self) -> bool {
            self.0.available()
        }
        fn list(&self, query: &backend::Query) -> anyhow::Result<backend::Listing> {
            self.0.list(query)
        }
        fn locate(&self, id: &str) -> anyhow::Result<Option<agent_tapes_core::model::Session>> {
            self.0.locate(id)
        }
        fn transcript(
            &self,
            session: &agent_tapes_core::model::Session,
            tail: usize,
        ) -> anyhow::Result<agent_tapes_core::model::Transcript> {
            self.0.transcript(session, tail)
        }
        fn kinds(&self) -> agent_tapes_core::model::KindDeclaration {
            self.0.kinds()
        }
        fn lineage(
            &self,
            _session: &agent_tapes_core::model::Session,
        ) -> anyhow::Result<agent_tapes_core::lineage::Lineage> {
            anyhow::bail!("fixture lineage\nfailure")
        }
    }

    fn with_model(path: &std::path::Path) {
        let assistant = json!({"type":"assistant", "uuid":"a1", "timestamp":"2026-01-01T10:00:01Z",
            "message":{"role":"assistant", "model":"parent-model", "content":"answer"}});
        let mut recording = OpenOptions::new().append(true).open(path).unwrap();
        writeln!(recording, "{assistant}").unwrap();
    }

    #[test]
    fn a_failed_lineage_read_is_unresolved_rather_than_no_subagent() {
        let (root, path, _) = claude_fixture();
        with_model(&path);
        let backends: Vec<Box<dyn Backend>> = vec![Box::new(LineageFails(ClaudeBackend::new(
            root.path().join("projects"),
        )))];
        let SessionIdentity::Unresolved { reason, .. } =
            session_identity_with_backends("claude", SESSION, &backends)
        else {
            panic!("a lineage read failure must not name the parent's model");
        };
        assert_eq!(
            reason,
            "cannot read the recording's subagent lineage: fixture lineage failure"
        );
    }

    /// A Claude store whose transcript read fails with a multi-line, oversized
    /// error while every other read works.
    struct TranscriptFails(ClaudeBackend);

    impl Backend for TranscriptFails {
        fn harness(&self) -> &'static str {
            self.0.harness()
        }
        fn available(&self) -> bool {
            self.0.available()
        }
        fn list(&self, query: &backend::Query) -> anyhow::Result<backend::Listing> {
            self.0.list(query)
        }
        fn locate(&self, id: &str) -> anyhow::Result<Option<agent_tapes_core::model::Session>> {
            self.0.locate(id)
        }
        fn transcript(
            &self,
            _session: &agent_tapes_core::model::Session,
            _tail: usize,
        ) -> anyhow::Result<agent_tapes_core::model::Transcript> {
            Err(anyhow::anyhow!("fixture\ntranscript failure")
                .context(format!("asked{}", "x".repeat(REASON_LIMIT))))
        }
        fn kinds(&self) -> agent_tapes_core::model::KindDeclaration {
            self.0.kinds()
        }
    }

    #[test]
    fn an_unreadable_transcript_reads_as_one_bounded_line() {
        let (root, path, _) = claude_fixture();
        with_model(&path);
        let backends: Vec<Box<dyn Backend>> = vec![Box::new(TranscriptFails(ClaudeBackend::new(
            root.path().join("projects"),
        )))];
        let SessionAnswer::Unreadable { reason, .. } =
            read_session_with_backends("claude", SESSION, &backends)
        else {
            panic!("a failed transcript read is unreadable");
        };
        assert!(!reason.contains('\n'), "{reason}");
        assert_eq!(reason.chars().count(), REASON_LIMIT, "{reason}");
        assert!(reason.starts_with("askedx"), "{reason}");
        assert!(reason.ends_with("transcript failure"), "{reason}");
    }

    #[test]
    fn a_prefix_resolution_is_unreadable_to_a_reader_and_names_both_ids() {
        let (_root, path, backends) = claude_fixture();
        with_model(&path);
        let SessionAnswer::Unreadable { reason, .. } =
            read_session_with_backends("claude", "11111111", &backends)
        else {
            panic!("a prefix of a recorded id is not that recording");
        };
        assert_eq!(
            reason,
            format!("session 11111111 resolves to the recording of a different id, {SESSION}")
        );
    }

    #[test]
    fn a_prefix_resolution_names_the_claimed_and_resolved_ids() {
        let (_root, path, backends) = claude_fixture();
        with_model(&path);
        let SessionIdentity::Unresolved { reason, .. } =
            session_identity_with_backends("claude", "11111111", &backends)
        else {
            panic!("a prefix of a recorded id is not that recording");
        };
        assert_eq!(
            reason,
            format!("session 11111111 resolves to the recording of a different id, {SESSION}")
        );
    }

    #[test]
    fn a_storeless_harness_is_named_as_such() {
        let SessionIdentity::NoRecording { reason, coverage } =
            session_identity("fixture-harness", SESSION)
        else {
            panic!("no store answers for an unknown harness");
        };
        assert_eq!(
            reason,
            "arc reads no session store for the fixture-harness harness"
        );
        assert!(coverage.is_empty(), "{coverage:?}");
    }

    /// Minimal synthetic session for testing `resolve_exact` across multiple
    /// stores without touching the filesystem.
    fn synthetic_session(harness: &str, id: &str) -> agent_tapes_core::model::Session {
        serde_json::from_value(json!({
            "id": id,
            "source": {
                "kind": "installed-recording",
                "origin": harness,
                "representation": "fixture"
            }
        }))
        .unwrap()
    }

    type StubLocateFn =
        Box<dyn Fn(&str) -> anyhow::Result<Option<agent_tapes_core::model::Session>> + Send + Sync>;
    type StubListFn =
        Box<dyn Fn(&backend::Query) -> anyhow::Result<backend::Listing> + Send + Sync>;

    struct StubBackend {
        harness: &'static str,
        store: Option<&'static str>,
        shares_ids: bool,
        locate_result: StubLocateFn,
        list_result: StubListFn,
    }

    impl Backend for StubBackend {
        fn harness(&self) -> &'static str {
            self.harness
        }
        fn store_label(&self) -> Option<&str> {
            self.store
        }
        fn shares_session_ids(&self) -> bool {
            self.shares_ids
        }
        fn available(&self) -> bool {
            true
        }
        fn list(&self, query: &backend::Query) -> anyhow::Result<backend::Listing> {
            (self.list_result)(query)
        }
        fn locate(&self, id: &str) -> anyhow::Result<Option<agent_tapes_core::model::Session>> {
            (self.locate_result)(id)
        }
        fn transcript(
            &self,
            _session: &agent_tapes_core::model::Session,
            _tail: usize,
        ) -> anyhow::Result<agent_tapes_core::model::Transcript> {
            anyhow::bail!("stub transcript unused")
        }
        fn kinds(&self) -> agent_tapes_core::model::KindDeclaration {
            agent_tapes_core::model::KindDeclaration {
                recordable: agent_tapes_core::model::TurnSelection::EXCHANGE,
                user_default: None,
            }
        }
    }

    #[test]
    fn classify_resolve_error_preserves_structured_coverage_for_not_found_incomplete_and_backend_failed(
    ) {
        let complete_codex = vec![LookupCoverage {
            harness: "codex".to_string(),
            store: None,
            complete: true,
        }];
        let mixed_opencode = vec![
            LookupCoverage {
                harness: "opencode".to_string(),
                store: Some("stable".to_string()),
                complete: true,
            },
            LookupCoverage {
                harness: "opencode".to_string(),
                store: Some("v2".to_string()),
                complete: false,
            },
        ];

        assert_eq!(
            classify_resolve_error(ResolveError::NotFound {
                query: SESSION.to_string(),
                truncated: false,
                diagnostics: Vec::new(),
                coverage: complete_codex.clone(),
            }),
            LookupIssue::Missing {
                reason: "no recording for this session in the configured store".to_string(),
                coverage: complete_codex.clone(),
            }
        );

        let truncated_not_found = classify_resolve_error(ResolveError::NotFound {
            query: SESSION.to_string(),
            truncated: true,
            diagnostics: Vec::new(),
            coverage: mixed_opencode.clone(),
        });
        assert_eq!(
            truncated_not_found,
            LookupIssue::Unreadable {
                reason: "candidate coverage is incomplete (incomplete stores: opencode (v2); complete stores: opencode (stable))".to_string(),
                coverage: mixed_opencode.clone(),
            }
        );

        // Even if `truncated` is false, an incomplete coverage entry must never
        // report absence as Missing.
        let incomplete_coverage_not_found = classify_resolve_error(ResolveError::NotFound {
            query: SESSION.to_string(),
            truncated: false,
            diagnostics: Vec::new(),
            coverage: mixed_opencode.clone(),
        });
        assert!(matches!(
            incomplete_coverage_not_found,
            LookupIssue::Unreadable { ref coverage, .. } if *coverage == mixed_opencode
        ));

        let incomplete_with_cause = classify_resolve_error(ResolveError::Incomplete {
            query: "ses_123".to_string(),
            diagnostics: vec!["opencode: database locked while scanning".to_string()],
            coverage: mixed_opencode.clone(),
        });
        assert_eq!(
            incomplete_with_cause,
            LookupIssue::Unreadable {
                reason: "opencode: database locked while scanning".to_string(),
                coverage: mixed_opencode.clone(),
            }
        );

        let incomplete_without_cause = classify_resolve_error(ResolveError::Incomplete {
            query: "ses_123".to_string(),
            diagnostics: Vec::new(),
            coverage: mixed_opencode.clone(),
        });
        assert_eq!(
            incomplete_without_cause,
            LookupIssue::Unreadable {
                reason: "cannot prove a unique session; candidate coverage is incomplete (incomplete stores: opencode (v2); complete stores: opencode (stable))".to_string(),
                coverage: mixed_opencode.clone(),
            }
        );

        let backend_failed = classify_resolve_error(ResolveError::BackendFailed {
            query: SESSION.to_string(),
            failures: vec![
                "codex: /store/file.jsonl: open file failed (PermissionDenied)".to_string(),
            ],
            coverage: vec![LookupCoverage {
                harness: "codex".to_string(),
                store: None,
                complete: false,
            }],
        });
        assert_eq!(
            backend_failed,
            LookupIssue::Unreadable {
                reason: "codex: /store/file.jsonl: open file failed (PermissionDenied)".to_string(),
                coverage: vec![LookupCoverage {
                    harness: "codex".to_string(),
                    store: None,
                    complete: false,
                }],
            }
        );

        let backend_failed_empty = classify_resolve_error(ResolveError::BackendFailed {
            query: SESSION.to_string(),
            failures: Vec::new(),
            coverage: mixed_opencode.clone(),
        });
        assert_eq!(
            backend_failed_empty,
            LookupIssue::Unreadable {
                reason: "session lookup could not complete (incomplete stores: opencode (v2); complete stores: opencode (stable))".to_string(),
                coverage: mixed_opencode,
            }
        );
    }

    #[test]
    fn real_causes_with_former_coverage_prefixes_and_reworded_messages_are_preserved_verbatim() {
        let coverage = vec![LookupCoverage {
            harness: "codex".to_string(),
            store: None,
            complete: false,
        }];
        for cause in [
            "incomplete harness stores: disk I/O failure on partition 2",
            "completely searched harness stores: metadata schema mismatch",
            "use the full ID or --harness token rejected by store parser",
            "upstream wording changed: store lookup halted on checksum error",
        ] {
            let backend_issue = classify_resolve_error(ResolveError::BackendFailed {
                query: SESSION.to_string(),
                failures: vec![cause.to_string()],
                coverage: coverage.clone(),
            });
            assert_eq!(
                backend_issue,
                LookupIssue::Unreadable {
                    reason: cause.to_string(),
                    coverage: coverage.clone(),
                }
            );

            let incomplete_issue = classify_resolve_error(ResolveError::Incomplete {
                query: SESSION.to_string(),
                diagnostics: vec![cause.to_string()],
                coverage: coverage.clone(),
            });
            assert_eq!(
                incomplete_issue,
                LookupIssue::Unreadable {
                    reason: cause.to_string(),
                    coverage: coverage.clone(),
                }
            );

            let not_found_issue = classify_resolve_error(ResolveError::NotFound {
                query: SESSION.to_string(),
                truncated: true,
                diagnostics: vec![cause.to_string()],
                coverage: coverage.clone(),
            });
            assert_eq!(
                not_found_issue,
                LookupIssue::Unreadable {
                    reason: cause.to_string(),
                    coverage: coverage.clone(),
                }
            );
        }

        // End-to-end through `resolve_exact`: a backend failure starting with a
        // former prefix is preserved alongside structured coverage.
        let backends: Vec<Box<dyn Backend>> = vec![Box::new(StubBackend {
            harness: "codex",
            store: None,
            shares_ids: false,
            locate_result: Box::new(|_| {
                anyhow::bail!("incomplete harness stores: real permission error")
            }),
            list_result: Box::new(|_| {
                Ok(backend::Listing {
                    scan_truncated: true,
                    ..Default::default()
                })
            }),
        })];
        let issue = resolve_exact("codex", &backends, SESSION).unwrap_err();
        assert_eq!(
            issue,
            LookupIssue::Unreadable {
                reason: "codex: incomplete harness stores: real permission error".to_string(),
                coverage,
            }
        );
    }

    #[test]
    fn resolve_exact_preserves_multi_source_coverage_and_exact_id_mismatches() {
        let expected_mixed_coverage = vec![
            LookupCoverage {
                harness: "opencode".to_string(),
                store: Some("stable".to_string()),
                complete: true,
            },
            LookupCoverage {
                harness: "opencode".to_string(),
                store: Some("v2".to_string()),
                complete: false,
            },
        ];

        // Multi-source BackendFailed: stable store complete, v2 store fails.
        let failing_backends: Vec<Box<dyn Backend>> = vec![
            Box::new(StubBackend {
                harness: "opencode",
                store: Some("stable"),
                shares_ids: true,
                locate_result: Box::new(|_| Ok(None)),
                list_result: Box::new(|_| Ok(backend::Listing::default())),
            }),
            Box::new(StubBackend {
                harness: "opencode",
                store: Some("v2"),
                shares_ids: true,
                locate_result: Box::new(|_| anyhow::bail!("v2 sqlite table unreadable")),
                list_result: Box::new(|_| anyhow::bail!("v2 directory unreadable")),
            }),
        ];
        let SessionIdentity::Unresolved { reason, coverage } =
            session_identity_with_backends("opencode", "ses_missing", &failing_backends)
        else {
            panic!("a failing secondary store must leave lookup unresolved");
        };
        assert!(reason.contains("v2 sqlite table unreadable"), "{reason}");
        assert!(reason.contains("v2 directory unreadable"), "{reason}");
        assert_eq!(coverage, expected_mixed_coverage);
        assert_eq!(
            format_lookup_coverage(&coverage).as_deref(),
            Some("incomplete stores: opencode (v2); complete stores: opencode (stable)")
        );

        let SessionAnswer::Unreadable {
            reason: answer_reason,
            coverage: answer_coverage,
        } = read_session_with_backends("opencode", "ses_missing", &failing_backends)
        else {
            panic!("read_session must preserve failure cause and coverage");
        };
        assert_eq!(answer_reason, reason);
        assert_eq!(answer_coverage, expected_mixed_coverage);

        // Multi-source Incomplete: stable store finds a prefix match while v2 is truncated.
        let incomplete_backends: Vec<Box<dyn Backend>> = vec![
            Box::new(StubBackend {
                harness: "opencode",
                store: Some("stable"),
                shares_ids: true,
                locate_result: Box::new(|_| Ok(None)),
                list_result: Box::new(|_| {
                    Ok(backend::Listing {
                        sessions: vec![synthetic_session("opencode", "ses_prefix_full")],
                        ..Default::default()
                    })
                }),
            }),
            Box::new(StubBackend {
                harness: "opencode",
                store: Some("v2"),
                shares_ids: true,
                locate_result: Box::new(|_| Ok(None)),
                list_result: Box::new(|_| {
                    Ok(backend::Listing {
                        scan_truncated: true,
                        ..Default::default()
                    })
                }),
            }),
        ];
        let incomplete_issue =
            resolve_exact("opencode", &incomplete_backends, "ses_prefix").unwrap_err();
        assert_eq!(
            incomplete_issue,
            LookupIssue::Unreadable {
                reason: "cannot prove a unique session; candidate coverage is incomplete (incomplete stores: opencode (v2); complete stores: opencode (stable))".to_string(),
                coverage: expected_mixed_coverage.clone(),
            }
        );

        // Multi-source NotFound: both stores complete.
        let complete_absent: Vec<Box<dyn Backend>> = vec![
            Box::new(StubBackend {
                harness: "opencode",
                store: Some("stable"),
                shares_ids: true,
                locate_result: Box::new(|_| Ok(None)),
                list_result: Box::new(|_| Ok(backend::Listing::default())),
            }),
            Box::new(StubBackend {
                harness: "opencode",
                store: Some("v2"),
                shares_ids: true,
                locate_result: Box::new(|_| Ok(None)),
                list_result: Box::new(|_| Ok(backend::Listing::default())),
            }),
        ];
        let SessionIdentity::NoRecording { reason, coverage } =
            session_identity_with_backends("opencode", "ses_absent", &complete_absent)
        else {
            panic!("complete absence across all stores is NoRecording");
        };
        assert_eq!(
            reason,
            "no recording for this session in the configured store"
        );
        assert_eq!(
            coverage,
            vec![
                LookupCoverage {
                    harness: "opencode".to_string(),
                    store: Some("stable".to_string()),
                    complete: true,
                },
                LookupCoverage {
                    harness: "opencode".to_string(),
                    store: Some("v2".to_string()),
                    complete: true,
                },
            ]
        );

        // Exact ID mismatch: backend `locate()` returns a record with a different canonical ID.
        let mismatch_backends: Vec<Box<dyn Backend>> = vec![
            Box::new(StubBackend {
                harness: "opencode",
                store: Some("stable"),
                shares_ids: true,
                locate_result: Box::new(|_| Ok(Some(synthetic_session("opencode", "ses_other")))),
                list_result: Box::new(|_| Ok(backend::Listing::default())),
            }),
            Box::new(StubBackend {
                harness: "opencode",
                store: Some("v2"),
                shares_ids: true,
                locate_result: Box::new(|_| Ok(None)),
                list_result: Box::new(|_| {
                    Ok(backend::Listing {
                        scan_truncated: true,
                        ..Default::default()
                    })
                }),
            }),
        ];
        let mismatch_issue =
            resolve_exact("opencode", &mismatch_backends, "ses_requested").unwrap_err();
        assert_eq!(
            mismatch_issue,
            LookupIssue::Unreadable {
                reason: "opencode: exact lookup returned a nonmatching canonical ID".to_string(),
                coverage: expected_mixed_coverage,
            }
        );
    }

    #[test]
    fn long_and_non_ascii_reasons_and_coverage_bound_safely_on_char_boundaries() {
        // Multi-byte UTF-8: 2-byte (é), 3-byte (日本語), 4-byte (🦀🚀), plus control chars.
        let head_tag = "開始café🦀";
        let tail_tag = "末尾🚀終了";
        let non_ascii_cause = format!("{head_tag}\n\t{}\r\u{7}{tail_tag}", "日本語é🦀".repeat(80));
        let long_coverage = vec![
            LookupCoverage {
                harness: format!("ハーネス{}", "あ".repeat(120)),
                store: Some(format!("店舗\n{}", "🚀".repeat(120))),
                complete: false,
            },
            LookupCoverage {
                harness: "codex".to_string(),
                store: None,
                complete: true,
            },
        ];

        let issue = classify_resolve_error(ResolveError::BackendFailed {
            query: "クエリ🦀".to_string(),
            failures: vec![non_ascii_cause.clone()],
            coverage: long_coverage.clone(),
        });
        let LookupIssue::Unreadable { reason, coverage } = issue else {
            panic!("BackendFailed must classify as Unreadable");
        };
        assert_eq!(coverage, long_coverage);
        assert_eq!(reason.chars().count(), REASON_LIMIT, "{reason}");
        assert!(!reason.chars().any(char::is_control), "{reason}");
        assert!(reason.starts_with("開始café🦀 "), "{reason}");
        assert!(reason.ends_with(tail_tag), "{reason}");
        assert_eq!(reason.matches('…').count(), 1, "{reason}");

        // Exact boundary lengths for multi-byte UTF-8 input.
        let exact_non_ascii = "🦀".repeat(REASON_LIMIT);
        assert_eq!(bounded_reason(&exact_non_ascii), exact_non_ascii);
        let over_by_one = "🦀".repeat(REASON_LIMIT + 1);
        let bounded = bounded_reason(&over_by_one);
        assert_eq!(bounded.chars().count(), REASON_LIMIT, "{bounded}");
        assert_eq!(bounded.matches('…').count(), 1, "{bounded}");

        // `bounded_reason` with a non-ASCII debug-quoted query prefix.
        let prefixed = format!(
            "native session query {:?} could not be completed: {non_ascii_cause}",
            "café\"日本語\\🦀\n"
        );
        assert_eq!(bounded_reason(&prefixed), reason);

        // Structured coverage summary bounds long non-ASCII harness/store labels safely.
        let summary = format_lookup_coverage(&long_coverage).unwrap();
        assert!(summary.chars().count() <= REASON_LIMIT, "{summary}");
        assert!(!summary.chars().any(char::is_control), "{summary}");
        assert!(summary.contains("incomplete stores:"), "{summary}");
        assert!(summary.contains("complete stores: codex"), "{summary}");

        // Defensive zero-limit check.
        assert_eq!(bounded_line("🦀abc", 0), "");
    }

    #[test]
    fn reasons_strip_only_the_debug_quoted_query_failure_prefix() {
        let cause = "x".repeat(REASON_LIMIT);
        for query in [
            "fixture-query",
            "fixture\"query",
            "fixture\\query",
            "fixture\nquery",
            "fixture\u{7}query",
        ] {
            let text = format!("native session query {query:?} could not be completed: {cause}");
            assert_eq!(bounded_reason(&text), cause);
        }
        for text in [
            "permission denied",
            "native session query unquoted could not be completed: cause",
            "native session query \"query\" is ambiguous among 2 candidates",
            "context: native session query \"query\" could not be completed: cause",
            "native session query \"query\" could not be completed:cause",
            r#"native session query "bad\q" could not be completed: cause"#,
        ] {
            assert_eq!(bounded_reason(text), text);
        }
    }

    #[test]
    fn reasons_are_one_bounded_line() {
        assert_eq!(bounded_reason("a\nb\tc\u{7}d  e"), "a b c d e");
        let long = format!("asked{}cause", "x".repeat(REASON_LIMIT));
        let bounded = bounded_reason(&long);
        assert_eq!(bounded.chars().count(), REASON_LIMIT);
        assert!(bounded.starts_with("askedx"), "{bounded}");
        assert!(bounded.ends_with("xcause"), "{bounded}");
        assert_eq!(bounded.matches('…').count(), 1, "{bounded}");
        let exact = "y".repeat(REASON_LIMIT);
        assert_eq!(bounded_reason(&exact), exact);
    }

    #[test]
    fn claude_model_wait_gives_up_after_one_second() {
        let (_root, _path, backends) = claude_fixture();
        let start = Instant::now();
        let identity = session_identity_with_backends("claude", SESSION, &backends);
        let elapsed = start.elapsed();
        assert!(
            elapsed >= Duration::from_secs(1),
            "gave up after {elapsed:?}"
        );
        assert!(elapsed < Duration::from_secs(2), "waited {elapsed:?}");
        let SessionIdentity::Unnamed(reason) = identity else {
            panic!("a recording without a model must stay unnamed");
        };
        assert!(reason
            .line()
            .contains("after waiting up to 1 second for a model-bearing record"));
    }

    #[test]
    fn antigravity_model_normalization_splits_recognized_effort_suffixes_and_is_idempotent() {
        for (id, variant, expected_id, expected_variant) in [
            ("gemini-4-neon-low", None, "gemini-4-neon", Some("low")),
            (
                "gemini-4-neon-medium",
                None,
                "gemini-4-neon",
                Some("medium"),
            ),
            (
                "claude-opus-5-5-high",
                None,
                "claude-opus-5-5",
                Some("high"),
            ),
            ("gemini-4-neon-xhigh", None, "gemini-4-neon", Some("xhigh")),
            ("claude-opus-5-5-max", None, "claude-opus-5-5", Some("max")),
            ("gemini-4-neon-HIGH", None, "gemini-4-neon", Some("high")),
            ("gemini-4-neon-XHigh", None, "gemini-4-neon", Some("xhigh")),
            (
                "gemini-4-neon-high",
                Some(""),
                "gemini-4-neon",
                Some("high"),
            ),
            (
                "gemini-4-neon-xhigh",
                Some("   "),
                "gemini-4-neon",
                Some("xhigh"),
            ),
            // Already-split coordinates stay untouched (idempotent with tapes-core).
            (
                "gemini-4-neon",
                Some("xhigh"),
                "gemini-4-neon",
                Some("xhigh"),
            ),
            (
                "gemini-4-neon-high",
                Some("xhigh"),
                "gemini-4-neon-high",
                Some("xhigh"),
            ),
            // Non-effort hyphenated IDs and degenerate forms are preserved.
            (
                "gemini-flash-worker-agy",
                None,
                "gemini-flash-worker-agy",
                None,
            ),
            ("gemini-4-neon", None, "gemini-4-neon", None),
            (
                "gemini-pro-orchestrator-neon",
                None,
                "gemini-pro-orchestrator-neon",
                None,
            ),
            ("high", None, "high", None),
            ("-high", None, "-high", None),
            ("--high", None, "--high", None),
            ("gemini-4-neon--high", None, "gemini-4-neon--high", None),
            ("gemini-4-neon-", None, "gemini-4-neon-", None),
            ("gemini-4-neon#high", None, "gemini-4-neon#high", None),
            (
                "gemini-4-neon#custom-high",
                None,
                "gemini-4-neon#custom-high",
                None,
            ),
            ("", None, "", None),
        ] {
            let (norm_id, norm_variant) = normalize_antigravity_model(id, variant);
            assert_eq!(
                (norm_id.as_str(), norm_variant.as_deref()),
                (expected_id, expected_variant),
                "id={id:?}, variant={variant:?}"
            );
            // Calling a second time on the normalized output must be a no-op.
            assert_eq!(
                normalize_antigravity_model(&norm_id, norm_variant.as_deref()),
                (norm_id, norm_variant),
                "idempotency failed for id={id:?}, variant={variant:?}"
            );
        }
    }

    #[test]
    fn non_antigravity_harnesses_do_not_split_hyphenated_effort_suffixes() {
        for harness in ["claude", "codex", "pi", "opencode"] {
            let model = agent_tapes_core::model::Model {
                id: "claude-opus-5-5-high".to_string(),
                variant: None,
            };
            assert_eq!(model_name(harness, &model), "claude-opus-5-5-high");

            let with_variant = agent_tapes_core::model::Model {
                id: "gpt-6.1-sol".to_string(),
                variant: Some("xhigh".to_string()),
            };
            assert_eq!(model_name(harness, &with_variant), "gpt-6.1-sol#xhigh");
        }
        let agy_raw = agent_tapes_core::model::Model {
            id: "gemini-4-neon-xhigh".to_string(),
            variant: None,
        };
        assert_eq!(model_name("antigravity", &agy_raw), "gemini-4-neon#xhigh");
        let agy_split = agent_tapes_core::model::Model {
            id: "gemini-4-neon".to_string(),
            variant: Some("xhigh".to_string()),
        };
        assert_eq!(model_name("antigravity", &agy_split), "gemini-4-neon#xhigh");
    }

    #[test]
    fn discovery_cache_round_trips_invalidates_and_tolerates_readonly_dir() {
        use agent_tapes_core::backend::codex::CodexBackend;
        use std::os::unix::fs::PermissionsExt;

        assert_eq!(discovery_ceiling("antigravity", 5), 40);
        assert_eq!(discovery_ceiling("antigravity", 20), 160);
        assert_eq!(discovery_ceiling("claude", 5), 250);
        assert_eq!(discovery_ceiling("codex", 10), 400);
        assert_eq!(discovery_ceiling("opencode", 5), usize::MAX);

        let dir = tempfile::tempdir().unwrap();
        let cache_file = dir.path().join("cache/session-discovery-v1.json");
        let mut cache = SessionDiscoveryCache::default();
        cache.entries.insert(
            "claude:/fixture/projects|scope".to_string(),
            CachedBackendListing {
                fingerprint: "fp-1".to_string(),
                scanned: 2,
                scan_truncated: true,
                unavailable: vec!["claude: sample gap".to_string()],
                sessions: vec![CachedSession {
                    id: SESSION.to_string(),
                    model: Some("claude-opus-5-5#high".to_string()),
                    models: Vec::new(),
                    last_activity: Some(chrono::Utc::now()),
                }],
            },
        );
        save_discovery_cache(&cache_file, &cache);
        let reloaded = load_discovery_cache(&cache_file);
        assert_eq!(reloaded.schema, SESSION_DISCOVERY_CACHE_FORMAT);
        let entry = reloaded
            .entries
            .get("claude:/fixture/projects|scope")
            .unwrap();
        assert_eq!(entry.fingerprint, "fp-1");
        assert!(entry.scan_truncated);
        assert_eq!(entry.sessions.len(), 1);

        // Prior cache schema versions invalidate cleanly on load.
        let legacy = json!({
            "schema": "arc-session-discovery-cache/1",
            "entries": {
                "antigravity#0|scope": {
                    "fingerprint": "legacy-fp",
                    "scanned": 1,
                    "scan_truncated": false,
                    "unavailable": [],
                    "sessions": []
                }
            },
            "antigravity_candidates": {}
        });
        std::fs::write(&cache_file, serde_json::to_vec(&legacy).unwrap()).unwrap();
        let invalidated = load_discovery_cache(&cache_file);
        assert_eq!(invalidated.schema, SESSION_DISCOVERY_CACHE_FORMAT);
        assert!(invalidated.entries.is_empty());

        // Stat-only store fingerprint changes when a recording is added or modified.
        let store_dir = dir.path().join("store");
        std::fs::create_dir_all(&store_dir).unwrap();
        let backend = CodexBackend::new(&store_dir);
        let fp1 = backend.store_fingerprint(100).unwrap().fingerprint;
        std::fs::write(store_dir.join("a.jsonl"), "{}\n").unwrap();
        let fp2 = backend.store_fingerprint(100).unwrap().fingerprint;
        assert_ne!(fp1, fp2);
        std::fs::write(store_dir.join("a.jsonl"), "{\"x\":1}\n").unwrap();
        let fp3 = backend.store_fingerprint(100).unwrap().fingerprint;
        assert_ne!(fp2, fp3);

        // Read-only parent directory (simulating confinement) never panics or
        // corrupts behavior on save.
        let readonly = dir.path().join("readonly");
        std::fs::create_dir_all(&readonly).unwrap();
        std::fs::set_permissions(&readonly, std::fs::Permissions::from_mode(0o555)).unwrap();
        let blocked = readonly.join("cache/session-discovery-v1.json");
        save_discovery_cache(&blocked, &cache);
        assert!(!blocked.exists());
        std::fs::set_permissions(&readonly, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Claim: Claude's stat-only store fingerprint invalidates on `.jsonl`
    /// additions and edits, and discovery cache reads/writes reject symlinks
    /// without following them.
    #[test]
    fn claude_store_fingerprint_and_discovery_cache_symlink_safety() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let projects = dir.path().join("projects");
        let proj = projects.join("-home-user-repo");
        std::fs::create_dir_all(&proj).unwrap();

        let backend = ClaudeBackend::new(&projects);
        std::fs::write(proj.join("session-1.jsonl"), "{}\n").unwrap();
        let fp_base = backend.store_fingerprint(1000).unwrap().fingerprint;

        // Adding or editing a project session `.jsonl` invalidates the fingerprint.
        std::fs::write(proj.join("session-2.jsonl"), "{\"n\":2}\n").unwrap();
        let fp_added = backend.store_fingerprint(1000).unwrap().fingerprint;
        assert_ne!(fp_added, fp_base);

        std::fs::write(proj.join("session-2.jsonl"), "{\"n\":222}\n").unwrap();
        let fp_edited = backend.store_fingerprint(1000).unwrap().fingerprint;
        assert_ne!(fp_edited, fp_added);

        // Symlinked discovery cache is never followed on read or write.
        let decoy = dir.path().join("decoy-discovery.json");
        let valid_json = serde_json::to_vec(&SessionDiscoveryCache {
            schema: SESSION_DISCOVERY_CACHE_FORMAT.to_string(),
            entries: BTreeMap::from([(
                "claude:/fixture/projects|scope".to_string(),
                CachedBackendListing {
                    fingerprint: "fp-decoy".to_string(),
                    scanned: 1,
                    scan_truncated: false,
                    unavailable: Vec::new(),
                    sessions: Vec::new(),
                },
            )]),
            antigravity_candidates: BTreeMap::new(),
        })
        .unwrap();
        std::fs::write(&decoy, &valid_json).unwrap();
        let link = dir.path().join("session-discovery-v1.json");
        symlink(&decoy, &link).unwrap();

        let loaded = load_discovery_cache(&link);
        assert!(
            loaded.entries.is_empty(),
            "symlinked discovery cache must not be read"
        );

        let mut replacement = SessionDiscoveryCache::default();
        replacement.entries.insert(
            "codex:/fixture/sessions|scope".to_string(),
            CachedBackendListing {
                fingerprint: "fp-new".to_string(),
                scanned: 0,
                scan_truncated: false,
                unavailable: Vec::new(),
                sessions: Vec::new(),
            },
        );
        save_discovery_cache(&link, &replacement);
        assert_eq!(
            std::fs::read(&decoy).unwrap(),
            valid_json,
            "save must not overwrite symlink target"
        );
    }

    struct CountingAntigravityBackend {
        inner: Box<dyn Backend>,
        project_dir: PathBuf,
        models: std::sync::Arc<std::sync::Mutex<BTreeMap<String, String>>>,
        locate_calls: std::sync::Arc<AtomicUsize>,
        list_calls: std::sync::Arc<AtomicUsize>,
    }

    impl Backend for CountingAntigravityBackend {
        fn harness(&self) -> &'static str {
            self.inner.harness()
        }
        fn store(&self) -> Option<String> {
            self.inner.store()
        }
        fn store_label(&self) -> Option<&str> {
            self.inner.store_label()
        }
        fn store_descriptor(&self) -> Option<backend::StoreDescriptor> {
            self.inner.store_descriptor()
        }
        fn store_fingerprint(&self, ceiling: usize) -> Option<backend::StoreFingerprint> {
            self.inner.store_fingerprint(ceiling)
        }
        fn available(&self) -> bool {
            self.inner.available()
        }
        fn list(&self, _query: &backend::Query) -> anyhow::Result<backend::Listing> {
            self.list_calls.fetch_add(1, Ordering::Relaxed);
            Ok(backend::Listing::default())
        }
        fn locate(&self, id: &str) -> anyhow::Result<Option<agent_tapes_core::model::Session>> {
            use chrono::{TimeZone, Utc};
            self.locate_calls.fetch_add(1, Ordering::Relaxed);
            let Some(model_id) = self.models.lock().unwrap().get(id).cloned() else {
                return Ok(None);
            };
            let mut session = synthetic_session("antigravity", id);
            session.directory = Some(self.project_dir.clone());
            session.model = Some(agent_tapes_core::model::Model {
                id: model_id,
                variant: None,
            });
            session.last_activity_at = Some(Utc.with_ymd_and_hms(2026, 12, 25, 0, 0, 0).unwrap());
            Ok(Some(session))
        }
        fn transcript(
            &self,
            _session: &agent_tapes_core::model::Session,
            _tail: usize,
        ) -> anyhow::Result<agent_tapes_core::model::Transcript> {
            anyhow::bail!("unused in discovery cache test")
        }
        fn kinds(&self) -> agent_tapes_core::model::KindDeclaration {
            self.inner.kinds()
        }
    }

    #[test]
    fn multi_store_antigravity_cache_keys_by_coordinate_and_isolates_wal_shm_updates() {
        use std::sync::{Arc, Mutex};

        const ID_SHARED: &str = "11111111-2222-4333-8444-555555555555";
        const ID_B: &str = "aaaaaaaa-bbbb-4ccc-9ddd-eeeeeeeeeeee";

        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        fs::create_dir_all(&project).unwrap();
        let t3_home = dir.path().join("t3");
        let cli_root = dir.path().join("antigravity-cli");
        let prof_a = "a".repeat(64);
        let prof_b = "b".repeat(64);

        let root_a = t3_home
            .join("userdata/providers/antigravity")
            .join(&prof_a)
            .join("antigravity-acp");
        let root_b = t3_home
            .join("userdata/providers/antigravity")
            .join(&prof_b)
            .join("antigravity-acp");

        let seed_db = |store_root: &Path, id: &str| {
            let conv = store_root.join("conversations");
            let logs = store_root
                .join("brain")
                .join(id)
                .join(".system_generated/logs");
            fs::create_dir_all(&conv).unwrap();
            fs::create_dir_all(&logs).unwrap();
            fs::write(conv.join(format!("{id}.db")), b"db-v1").unwrap();
            fs::write(logs.join("transcript_full.jsonl"), "{}\n").unwrap();
        };
        seed_db(&root_a, ID_SHARED);
        seed_db(&root_b, ID_B);
        seed_db(&cli_root, ID_SHARED);

        let raw_backends = backend::backends_from_stores(
            [
                agent_tapes_core::NativeStore::antigravity_account(t3_home.clone(), prof_a.clone()),
                agent_tapes_core::NativeStore::antigravity_account(t3_home.clone(), prof_b.clone()),
                agent_tapes_core::NativeStore::antigravity_cli(cli_root.clone()),
            ],
            DISCOVERY_READ_BYTES,
        )
        .unwrap();
        let mut iter = raw_backends.into_iter();
        let inner_a = iter.next().unwrap();
        let inner_b = iter.next().unwrap();
        let inner_cli = iter.next().unwrap();

        let coord_a = inner_a.store_descriptor().unwrap().coordinate;
        let coord_b = inner_b.store_descriptor().unwrap().coordinate;
        let coord_cli = inner_cli.store_descriptor().unwrap().coordinate;
        assert_ne!(coord_a, coord_b);
        assert_ne!(coord_a, coord_cli);
        assert_ne!(coord_b, coord_cli);
        assert_eq!(inner_a.store_label(), Some("t3:aaaaaaaa"));
        assert_eq!(inner_b.store_label(), Some("t3:bbbbbbbb"));
        assert_eq!(inner_cli.store_label(), Some("cli"));

        let models_a = Arc::new(Mutex::new(BTreeMap::from([(
            ID_SHARED.to_string(),
            "gemini-4-neon-high".to_string(),
        )])));
        let models_b = Arc::new(Mutex::new(BTreeMap::from([(
            ID_B.to_string(),
            "gemini-4-carbon-medium".to_string(),
        )])));
        let models_cli = Arc::new(Mutex::new(BTreeMap::from([(
            ID_SHARED.to_string(),
            "gemini-4-helium-low".to_string(),
        )])));

        let loc_a = Arc::new(AtomicUsize::new(0));
        let loc_b = Arc::new(AtomicUsize::new(0));
        let loc_cli = Arc::new(AtomicUsize::new(0));
        let list_a = Arc::new(AtomicUsize::new(0));
        let list_b = Arc::new(AtomicUsize::new(0));
        let list_cli = Arc::new(AtomicUsize::new(0));

        let backends: Vec<Box<dyn Backend>> = vec![
            Box::new(CountingAntigravityBackend {
                inner: inner_a,
                project_dir: project.clone(),
                models: models_a.clone(),
                locate_calls: loc_a.clone(),
                list_calls: list_a.clone(),
            }),
            Box::new(CountingAntigravityBackend {
                inner: inner_b,
                project_dir: project.clone(),
                models: models_b.clone(),
                locate_calls: loc_b.clone(),
                list_calls: list_b.clone(),
            }),
            Box::new(CountingAntigravityBackend {
                inner: inner_cli,
                project_dir: project.clone(),
                models: models_cli.clone(),
                locate_calls: loc_cli.clone(),
                list_calls: list_cli.clone(),
            }),
        ];

        let scope = agent_tapes_core::scope::Scope::at(&project).unwrap();
        let scope_key = scope_cache_key(&scope);
        let cache_file = dir.path().join("cache/session-discovery-v1.json");

        // Cold discovery: each store locates its own candidates independently.
        let (rows, errs) = project_sessions_with_backends(&scope, 5, &backends, Some(&cache_file));
        assert!(errs.is_empty(), "{errs:?}");
        assert_eq!(rows.len(), 3);
        let observed_models: Vec<Option<&str>> = rows.iter().map(|r| r.model.as_deref()).collect();
        assert_eq!(
            observed_models,
            vec![
                Some("gemini-4-neon#high"),
                Some("gemini-4-carbon#medium"),
                Some("gemini-4-helium#low"),
            ]
        );
        assert_eq!(loc_a.load(Ordering::Relaxed), 1);
        assert_eq!(loc_b.load(Ordering::Relaxed), 1);
        assert_eq!(loc_cli.load(Ordering::Relaxed), 1);
        assert_eq!(list_a.load(Ordering::Relaxed), 0);
        assert_eq!(list_b.load(Ordering::Relaxed), 0);
        assert_eq!(list_cli.load(Ordering::Relaxed), 0);

        let saved = load_discovery_cache(&cache_file);
        assert_eq!(saved.schema, SESSION_DISCOVERY_CACHE_FORMAT);
        assert!(saved
            .entries
            .contains_key(&backend_entry_key(&coord_a, &scope_key)));
        assert!(saved
            .entries
            .contains_key(&backend_entry_key(&coord_b, &scope_key)));
        assert!(saved
            .entries
            .contains_key(&backend_entry_key(&coord_cli, &scope_key)));
        assert!(saved
            .antigravity_candidates
            .contains_key(&antigravity_candidate_cache_key(&coord_a, ID_SHARED)));
        assert!(saved
            .antigravity_candidates
            .contains_key(&antigravity_candidate_cache_key(&coord_b, ID_B)));
        assert!(saved
            .antigravity_candidates
            .contains_key(&antigravity_candidate_cache_key(&coord_cli, ID_SHARED)));

        // Warm discovery: all three stores hit cache with zero locate calls.
        let (warm_rows, warm_errs) =
            project_sessions_with_backends(&scope, 5, &backends, Some(&cache_file));
        assert!(warm_errs.is_empty(), "{warm_errs:?}");
        assert_eq!(warm_rows.len(), 3);
        assert_eq!(loc_a.load(Ordering::Relaxed), 1);
        assert_eq!(loc_b.load(Ordering::Relaxed), 1);
        assert_eq!(loc_cli.load(Ordering::Relaxed), 1);

        // Mutating Account A's WAL sidecar invalidates only Account A.
        models_a
            .lock()
            .unwrap()
            .insert(ID_SHARED.to_string(), "gemini-4-neon-xhigh".to_string());
        fs::write(
            root_a
                .join("conversations")
                .join(format!("{ID_SHARED}.db-wal")),
            b"wal-frame-1",
        )
        .unwrap();
        let (wal_rows, _) = project_sessions_with_backends(&scope, 5, &backends, Some(&cache_file));
        let wal_models: Vec<Option<&str>> = wal_rows.iter().map(|r| r.model.as_deref()).collect();
        assert_eq!(
            wal_models,
            vec![
                Some("gemini-4-neon#xhigh"),
                Some("gemini-4-carbon#medium"),
                Some("gemini-4-helium#low"),
            ]
        );
        assert_eq!(loc_a.load(Ordering::Relaxed), 2);
        assert_eq!(loc_b.load(Ordering::Relaxed), 1);
        assert_eq!(loc_cli.load(Ordering::Relaxed), 1);

        // Mutating CLI's transcript_full.jsonl invalidates only CLI.
        models_cli
            .lock()
            .unwrap()
            .insert(ID_SHARED.to_string(), "gemini-4-helium-high".to_string());
        fs::write(
            cli_root
                .join("brain")
                .join(ID_SHARED)
                .join(".system_generated/logs/transcript_full.jsonl"),
            "{\"turn\":1}\n{\"turn\":2}\n",
        )
        .unwrap();
        let (cli_rows, _) = project_sessions_with_backends(&scope, 5, &backends, Some(&cache_file));
        let cli_models: Vec<Option<&str>> = cli_rows.iter().map(|r| r.model.as_deref()).collect();
        assert_eq!(
            cli_models,
            vec![
                Some("gemini-4-neon#xhigh"),
                Some("gemini-4-carbon#medium"),
                Some("gemini-4-helium#high"),
            ]
        );
        assert_eq!(loc_a.load(Ordering::Relaxed), 2);
        assert_eq!(loc_b.load(Ordering::Relaxed), 1);
        assert_eq!(loc_cli.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn codex_post_skip_span_selection_and_fail_closed_diagnostics() {
        use agent_tapes_core::backend::codex::CodexBackend;

        let root = tempfile::tempdir().unwrap();
        let path = root
            .path()
            .join(format!("rollout-2026-01-01T00-00-00-{SESSION}.jsonl"));
        let padding_line = json!({
            "type": "event_msg",
            "timestamp": "2026-01-01T00:00:02Z",
            "payload": {"type": "agent_message", "message": "p".repeat(80)}
        })
        .to_string();

        // Build a rollout with a malformed line strictly before a newer
        // turn_context, followed by clean padding that pushes both past the
        // 1024-byte transcript window.
        let mut file = std::fs::File::create(&path).unwrap();
        writeln!(
            file,
            "{}",
            json!({"type":"session_meta", "timestamp":"2026-01-01T00:00:00Z", "payload":{"id":SESSION, "cwd":"/fixture"}})
        )
        .unwrap();
        writeln!(
            file,
            "{}",
            json!({"type":"turn_context", "timestamp":"2026-01-01T00:00:01Z", "payload":{"model":"old-model", "effort":"low"}})
        )
        .unwrap();
        for _ in 0..16 {
            writeln!(file, "{padding_line}").unwrap();
        }
        writeln!(file, "{{malformed-before-selection").unwrap();
        writeln!(
            file,
            "{}",
            json!({"type":"turn_context", "timestamp":"2026-01-01T00:00:05Z", "payload":{"model":"post-skip-model", "effort":"high"}})
        )
        .unwrap();
        for _ in 0..7 {
            writeln!(file, "{padding_line}").unwrap();
        }
        drop(file);

        let backend = CodexBackend::new(root.path()).with_read_bytes(1024);
        let session = backend.locate(SESSION).unwrap().unwrap();
        let transcript = backend.transcript(&session, usize::MAX).unwrap();
        assert!(transcript.session.newest_model_selection().is_none());
        let checkpoint = root.path().join("checkpoint.json");

        // Page 0 (2048 bytes) contains both the malformed line and the later
        // turn_context whose span starts strictly after the malformed gap.
        let identity =
            codex_model_identity_at(&backend, &session, &transcript, 8, 2048, Some(&checkpoint));
        assert!(
            matches!(identity, SessionIdentity::Named { ref model, .. } if model == "post-skip-model#high"),
            "expected post-skip selection on page 0"
        );
        let saved = read_model_checkpoint(&checkpoint).unwrap();
        assert_eq!(
            saved
                .last_confirmed_model
                .as_ref()
                .map(|c| c.model.as_str()),
            Some("post-skip-model#high")
        );

        // With 1024-byte pages, page 0 has zero skips and page 1 carries the
        // malformed line followed by the authoritative turn_context.
        let paged_identity =
            codex_model_identity_at(&backend, &session, &transcript, 8, 1024, None);
        assert!(
            matches!(paged_identity, SessionIdentity::Named { ref model, .. } if model == "post-skip-model#high"),
            "expected post-skip selection on page 1 after clean page 0"
        );

        // Appending a malformed line after the latest turn_context must fail
        // closed with non-private diagnostics and non-authoritative provenance
        // both when the skip sits on page 0 alone (bytes=1024) and when it sits
        // after turn_context on the same page (bytes=2048).
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(file, "{{malformed-secret-prompt-text").unwrap();
        drop(file);
        let session = backend.locate(SESSION).unwrap().unwrap();
        let transcript = backend.transcript(&session, usize::MAX).unwrap();
        let unresolved =
            codex_model_identity_at(&backend, &session, &transcript, 8, 1024, Some(&checkpoint));
        let SessionIdentity::Unresolved { reason, .. } = unresolved else {
            panic!("skip after latest model selection must remain unresolved");
        };
        assert!(reason.contains("page 0"), "{reason}");
        assert!(reason.contains("bytes "), "{reason}");
        assert!(reason.contains("skipped_records=1"), "{reason}");
        assert!(reason.contains("skipped_fragment_bytes=0"), "{reason}");
        assert!(reason.contains("malformed-record"), "{reason}");
        assert!(
            reason.contains("last_confirmed=post-skip-model#high (non-authoritative)"),
            "{reason}"
        );
        assert!(!reason.contains("secret-prompt-text"), "{reason}");
        assert!(
            !reason.contains(root.path().to_str().unwrap()),
            "diagnostic must not leak local paths: {reason}"
        );

        let same_page_unresolved =
            codex_model_identity_at(&backend, &session, &transcript, 8, 2048, Some(&checkpoint));
        let SessionIdentity::Unresolved {
            reason: same_page_reason,
            ..
        } = same_page_unresolved
        else {
            panic!("skip after model selection on the same page must remain unresolved");
        };
        assert!(same_page_reason.contains("page 0"), "{same_page_reason}");
        assert!(
            same_page_reason.contains("skipped_records=2"),
            "{same_page_reason}"
        );
        assert!(
            !same_page_reason.contains("secret-prompt-text"),
            "{same_page_reason}"
        );

        // Oversized valid non-model line streams cleanly past turn_context,
        // while an oversized malformed line fails closed with fragment gap details.
        let root2 = tempfile::tempdir().unwrap();
        let path2 = root2
            .path()
            .join(format!("rollout-2026-01-01T00-00-00-{SESSION}.jsonl"));
        let mut file2 = std::fs::File::create(&path2).unwrap();
        writeln!(
            file2,
            "{}",
            json!({"type":"session_meta", "timestamp":"2026-01-01T00:00:00Z", "payload":{"id":SESSION, "cwd":"/fixture"}})
        )
        .unwrap();
        writeln!(
            file2,
            "{}",
            json!({"type":"turn_context", "timestamp":"2026-01-01T00:00:01Z", "payload":{"model":"streamed-ok", "effort":"xhigh"}})
        )
        .unwrap();
        writeln!(
            file2,
            "{}",
            json!({"type":"response_item", "payload":{"type":"function_call_output", "output":"x".repeat(2500)}})
        )
        .unwrap();
        drop(file2);

        let backend2 = CodexBackend::new(root2.path()).with_read_bytes(1024);
        let session2 = backend2.locate(SESSION).unwrap().unwrap();
        let transcript2 = backend2.transcript(&session2, usize::MAX).unwrap();
        assert!(transcript2.session.newest_model_selection().is_none());
        let checkpoint2 = root2.path().join("checkpoint2.json");
        let ok_identity = codex_model_identity_at(
            &backend2,
            &session2,
            &transcript2,
            8,
            1024,
            Some(&checkpoint2),
        );
        assert!(
            matches!(ok_identity, SessionIdentity::Named { ref model, .. } if model == "streamed-ok#xhigh"),
            "valid oversized non-model record must not block model lookup"
        );

        let mut file2 = OpenOptions::new().append(true).open(&path2).unwrap();
        writeln!(file2, "{{broken-oversized-{}", "z".repeat(2500)).unwrap();
        drop(file2);
        let session2 = backend2.locate(SESSION).unwrap().unwrap();
        let transcript2 = backend2.transcript(&session2, usize::MAX).unwrap();
        let frag_unresolved = codex_model_identity_at(
            &backend2,
            &session2,
            &transcript2,
            8,
            1024,
            Some(&checkpoint2),
        );
        let SessionIdentity::Unresolved { reason, .. } = frag_unresolved else {
            panic!("malformed oversized fragment must fail closed");
        };
        assert!(reason.contains("page 0"), "{reason}");
        assert!(reason.contains("skipped_fragment_bytes=1024"), "{reason}");
        assert!(reason.contains("oversized-record-fragment"), "{reason}");
        assert!(
            reason.contains("last_confirmed=streamed-ok#xhigh (non-authoritative)"),
            "{reason}"
        );
        assert!(!reason.contains("zzzz"), "{reason}");
    }

    fn write_claude_lines(path: &Path, rows: &[serde_json::Value]) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let body: String = rows.iter().map(|row| format!("{row}\n")).collect();
        fs::write(path, body).unwrap();
    }

    fn claude_parent_base(session: &str) -> Vec<serde_json::Value> {
        vec![
            json!({
                "type": "user",
                "sessionId": session,
                "uuid": "parent-u1",
                "timestamp": "2026-10-14T01:00:00Z",
                "message": {"role": "user", "content": "work"}
            }),
            json!({
                "type": "assistant",
                "sessionId": session,
                "uuid": "parent-a1",
                "timestamp": "2026-10-14T01:00:01Z",
                "perTurnEffort": "high",
                "message": {"role": "assistant", "model": "claude-parent", "content": "working"}
            }),
        ]
    }

    fn claude_agent_launch(
        session: &str,
        call_id: &str,
        agent_id: &str,
        role: &str,
    ) -> [serde_json::Value; 2] {
        [
            json!({
                "type": "assistant",
                "sessionId": session,
                "uuid": format!("{call_id}-call"),
                "timestamp": "2026-10-14T01:00:02Z",
                "perTurnEffort": "high",
                "message": {
                    "role": "assistant",
                    "model": "claude-parent",
                    "content": [{
                        "type": "tool_use",
                        "id": call_id,
                        "name": "Agent",
                        "input": {"subagent_type": role, "run_in_background": true}
                    }]
                }
            }),
            json!({
                "type": "user",
                "sessionId": session,
                "uuid": format!("{call_id}-launch"),
                "timestamp": "2026-10-14T01:00:03Z",
                "toolUseResult": {
                    "isAsync": true,
                    "status": "async_launched",
                    "agentId": agent_id,
                    "agentType": role
                },
                "message": {
                    "role": "user",
                    "content": [{
                        "type": "tool_result",
                        "tool_use_id": call_id,
                        "content": "Async agent launched."
                    }]
                }
            }),
        ]
    }

    fn claude_task_notification(
        session: &str,
        task_id: &str,
        call_id: &str,
        status: &str,
        uuid: &str,
        at: &str,
    ) -> serde_json::Value {
        let prompt = format!(
            "<task-notification>\n<task-id>{task_id}</task-id>\n<tool-use-id>{call_id}</tool-use-id>\n<status>{status}</status>\n<summary>Agent stopped</summary>\n</task-notification>"
        );
        json!({
            "type": "user",
            "sessionId": session,
            "uuid": uuid,
            "timestamp": at,
            "origin": {"kind": "task-notification", "producer": "session-task"},
            "message": {"role": "user", "content": prompt}
        })
    }

    #[test]
    fn subagent_stop_evidence_boundary_covers_killed_truncated_and_metadata_cases() {
        use agent_tapes_core::backend::MIN_READ_BYTES;

        // 1. Matching killed notification permits parent attribution; mismatched call or parent stays ambiguous.
        {
            let root = tempfile::tempdir().unwrap();
            let project = root.path().join("projects/fixture");
            let parent_path = project.join(format!("{SESSION}.jsonl"));
            let child_dir = project.join(SESSION).join("subagents");
            let child_rows = vec![
                json!({
                    "type": "user",
                    "sessionId": SESSION,
                    "agentId": "akill1",
                    "uuid": "c-brief",
                    "timestamp": "2026-10-14T01:00:04Z",
                    "message": {"role": "user", "content": "Run task"}
                }),
                json!({
                    "type": "assistant",
                    "sessionId": SESSION,
                    "agentId": "akill1",
                    "uuid": "c-work",
                    "timestamp": "2026-10-14T01:00:05Z",
                    "message": {"role": "assistant", "model": "claude-child", "stop_reason": "tool_use", "content": "working"}
                }),
            ];
            write_claude_lines(&child_dir.join("agent-akill1.jsonl"), &child_rows);
            fs::write(
                child_dir.join("agent-akill1.meta.json"),
                json!({"agentType": "Explore", "toolUseId": "toolu_kill_1"}).to_string(),
            )
            .unwrap();

            // Mismatched call id in killed notification: must stay ambiguous.
            let mut parent_mismatched = claude_parent_base(SESSION);
            parent_mismatched.extend(claude_agent_launch(
                SESSION,
                "toolu_kill_1",
                "akill1",
                "Explore",
            ));
            parent_mismatched.push(claude_task_notification(
                SESSION,
                "aother",
                "toolu_other_child",
                "killed",
                "kill-wrong-child",
                "2026-10-14T01:01:00Z",
            ));
            write_claude_lines(&parent_path, &parent_mismatched);

            // Also place a matching tool-use-id killed notification in a DIFFERENT parent recording.
            let other_session = "22222222-2222-3333-4444-555555555555";
            let mut other_parent = claude_parent_base(other_session);
            other_parent.push(claude_task_notification(
                other_session,
                "akill1",
                "toolu_kill_1",
                "killed",
                "kill-wrong-parent",
                "2026-10-14T01:01:01Z",
            ));
            write_claude_lines(
                &project.join(format!("{other_session}.jsonl")),
                &other_parent,
            );

            let backends: Vec<Box<dyn Backend>> =
                vec![Box::new(ClaudeBackend::new(root.path().join("projects")))];
            let SessionIdentity::Unnamed(ModelUnavailable::SubagentActivity(children)) =
                session_identity_with_backends("claude", SESSION, &backends)
            else {
                panic!("mismatched killed notification must keep attribution ambiguous");
            };
            assert_eq!(children.len(), 1);
            assert_eq!(
                children[0].missing_evidence,
                MissingStopEvidence::NoCompletionTimestamp
            );
            let SessionAnswer::Read(read) =
                read_session_with_backends("claude", SESSION, &backends)
            else {
                panic!("parent transcript must still be readable");
            };
            let diag = read
                .lineage_diagnostic
                .expect("rescue read carries lineage diagnostic");
            assert!(diag.contains("agent akill1, role Explore"), "{diag}");
            assert!(
                diag.contains("missing stop evidence: no completion timestamp"),
                "{diag}"
            );
            assert!(diag.contains("--model <model[#effort]>"), "{diag}");

            // Now record the matching killed notification in the exact parent for toolu_kill_1.
            let mut parent_matched = claude_parent_base(SESSION);
            parent_matched.extend(claude_agent_launch(
                SESSION,
                "toolu_kill_1",
                "akill1",
                "Explore",
            ));
            parent_matched.push(claude_task_notification(
                SESSION,
                "akill1",
                "toolu_kill_1",
                "killed",
                "kill-right-child",
                "2026-10-14T01:02:00Z",
            ));
            write_claude_lines(&parent_path, &parent_matched);
            let identity = session_identity_with_backends("claude", SESSION, &backends);
            assert!(
                matches!(identity, SessionIdentity::Named { ref model, .. } if model == "claude-parent#high"),
                "matching killed notification must permit parent attribution"
            );
            let SessionAnswer::Read(read) =
                read_session_with_backends("claude", SESSION, &backends)
            else {
                panic!("parent transcript must be readable");
            };
            assert!(
                read.lineage_diagnostic.is_none(),
                "{:?}",
                read.lineage_diagnostic
            );
        }

        // 2. Truncated notification history outside the bounded read window stays ambiguous and names truncation.
        {
            let root = tempfile::tempdir().unwrap();
            let project = root.path().join("projects/fixture");
            let parent_path = project.join(format!("{SESSION}.jsonl"));
            let child_dir = project.join(SESSION).join("subagents");
            write_claude_lines(
                &child_dir.join("agent-atrunc1.jsonl"),
                &[json!({
                    "type": "assistant",
                    "sessionId": SESSION,
                    "agentId": "atrunc1",
                    "uuid": "t-a1",
                    "timestamp": "2026-10-14T01:00:05Z",
                    "message": {"role": "assistant", "model": "claude-child", "stop_reason": "tool_use", "content": "done"}
                })],
            );
            fs::write(
                child_dir.join("agent-atrunc1.meta.json"),
                json!({"agentType": "Explore", "toolUseId": "toolu_trunc_1"}).to_string(),
            )
            .unwrap();

            let mut parent = claude_parent_base(SESSION);
            parent.extend(claude_agent_launch(
                SESSION,
                "toolu_trunc_1",
                "atrunc1",
                "Explore",
            ));
            parent.push(claude_task_notification(
                SESSION,
                "atrunc1",
                "toolu_trunc_1",
                "completed",
                "trunc-notice",
                "2026-10-14T01:01:00Z",
            ));
            // Push notification outside the bounded tail while keeping a newer parent model in the tail.
            let pad = "p".repeat(1024);
            for i in 0..(2 * MIN_READ_BYTES as usize / 1024) {
                parent.push(json!({
                    "type": "progress",
                    "sessionId": SESSION,
                    "uuid": format!("pad-{i}"),
                    "timestamp": "2026-10-14T01:02:00Z",
                    "padding": pad
                }));
            }
            parent.push(json!({
                "type": "assistant",
                "sessionId": SESSION,
                "uuid": "parent-tail-a2",
                "timestamp": "2026-10-14T01:03:00Z",
                "perTurnEffort": "high",
                "message": {"role": "assistant", "model": "claude-parent", "content": "later work"}
            }));
            write_claude_lines(&parent_path, &parent);

            let backends: Vec<Box<dyn Backend>> = vec![Box::new(
                ClaudeBackend::new(root.path().join("projects")).with_read_bytes(MIN_READ_BYTES),
            )];
            let SessionIdentity::Unnamed(reason @ ModelUnavailable::SubagentActivity(_)) =
                session_identity_with_backends("claude", SESSION, &backends)
            else {
                panic!("out-of-tail notification must keep attribution ambiguous");
            };
            let line = reason.line();
            assert!(line.contains("agent atrunc1, role Explore"), "{line}");
            assert!(
                line.contains(
                    "parent notification history truncated outside the bounded read window"
                ),
                "{line}"
            );
            assert!(
                line.contains("recorded as declared, not observed"),
                "{line}"
            );
        }

        // 4. Unreadable child metadata file names UnreadableMetadata without leaking local paths.
        {
            let root = tempfile::tempdir().unwrap();
            let project = root.path().join("projects/fixture");
            let parent_path = project.join(format!("{SESSION}.jsonl"));
            let child_dir = project.join(SESSION).join("subagents");
            write_claude_lines(&parent_path, &claude_parent_base(SESSION));
            write_claude_lines(
                &child_dir.join("agent-abadmeta.jsonl"),
                &[json!({
                    "type": "assistant",
                    "sessionId": SESSION,
                    "agentId": "abadmeta",
                    "uuid": "bm-1",
                    "timestamp": "2026-10-14T01:00:05Z",
                    "message": {"role": "assistant", "model": "claude-child", "stop_reason": "end_turn", "content": "done"}
                })],
            );
            fs::write(
                child_dir.join("agent-abadmeta.meta.json"),
                "{not valid json",
            )
            .unwrap();

            let backends: Vec<Box<dyn Backend>> =
                vec![Box::new(ClaudeBackend::new(root.path().join("projects")))];
            let SessionIdentity::Unnamed(reason @ ModelUnavailable::SubagentActivity(_)) =
                session_identity_with_backends("claude", SESSION, &backends)
            else {
                panic!("corrupt child metadata must stay ambiguous");
            };
            let line = reason.line();
            assert!(line.contains("agent abadmeta"), "{line}");
            assert!(line.contains("child metadata unreadable"), "{line}");
            assert!(
                !line.contains(root.path().to_str().unwrap()),
                "diagnostic must not leak local store paths: {line}"
            );
        }
    }
}
