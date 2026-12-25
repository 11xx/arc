//! Read-only advisory summaries of T3 host-projected delegates.
//!
//! T3 Code's `statev2.sqlite` holds a mutable host projection of thread
//! delegates (`orchestration_v2_projection_subagents`). This module exposes
//! compact status counts, running-delegate projections, and a fixed
//! `tapes exchange --delegates` drill-down command strictly as non-authoritative
//! advisory metadata (`basis: "t3-projection"`, `authoritative: false`) for
//! `arc rescue`, `arc catchup`, `arc coordinate`, and `arc status` / `arc show`.
//! It never participates in `arc resume --startup`, gate decisions, `next_action`,
//! identity attribution, or native subagent stop-evidence checks.

use crate::model::ExternalThreadRef;
use crate::session_store::RecentSession;
use crate::state::{ChangeState, ClaimIdentity};
use agent_tapes_core::t3::{self, T3Store};
use agent_tapes_core::t3_exchange::{
    self, DelegateSummary, ExchangeDelegate, ExchangeNativeSession, ExchangeOptions,
    EXCHANGE_BASIS, MAX_MAX_BYTES,
};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

/// Failed or interrupted delegates older than this window before the session's
/// reference activity timestamp are separated as older failures in rescue output.
pub(crate) const STALE_FAILURE_WINDOW_SECS: i64 = 3600;

/// Upper bound on recent sessions inspected for advisory T3 delegate rollups
/// during `arc catchup`, keeping projection reads O(1) even when a caller asks
/// for a large `--sessions` window.
const MAX_CATCHUP_T3_SESSIONS: usize = 5;

/// Cap on unmatched running delegates listed per thread in status/coordinate output.
const MAX_THREAD_RUNNING_DISPLAY: usize = 16;

/// Cap on highlighted delegates listed in session-level rescue output.
const MAX_SESSION_HIGHLIGHTED_DELEGATES: usize = 20;

/// Cap on active/undelivered delegates rendered inline per session in plain `arc catchup`.
const MAX_CATCHUP_ACTIVE_DELEGATES: usize = 10;

/// SQLite busy timeout (milliseconds) applied to read-only T3 queries.
const SQLITE_BUSY_TIMEOUT_MS: u64 = 1500;

/// Wall-clock timeout for a single read-only `sqlite3` query against T3's projection.
const SQLITE_QUERY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Upper bound on bytes read from a single T3 thread projection query.
const MAX_THREAD_PROJECTION_BYTES: u64 = 1024 * 1024;

/// Maximum stderr bytes retained from a failing `sqlite3` invocation.
const MAX_SQLITE_STDERR_BYTES: u64 = 4096;

/// Upper bound on native provider-session rows returned for one T3 thread.
const MAX_THREAD_PROVIDERS: usize = 64;

/// Upper bound on child delegate provider-session rows returned when `--with-delegates` is set.
const MAX_DELEGATE_PROVIDERS: usize = 128;

const T3_DRIVER_HARNESSES: &[&str] = &["antigravity", "claude", "codex", "opencode", "pi"];

fn is_zero(value: &usize) -> bool {
    *value == 0
}

/// Compact non-authoritative row for one currently active or undelivered T3
/// delegate rendered inline in plain `arc catchup` or `handoff --derive`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct CatchupActiveDelegate {
    pub(crate) subagent_id: String,
    pub(crate) status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) driver: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) title: Option<String>,
    pub(crate) thread_ref: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) matched_change: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) matched_worktree: Option<String>,
}

impl CatchupActiveDelegate {
    pub(crate) fn compact_line(&self) -> String {
        let driver = self.driver.as_deref().unwrap_or("unknown");
        let title = self
            .title
            .as_deref()
            .filter(|t| !t.trim().is_empty())
            .map(|t| format!(" \"{t}\""))
            .unwrap_or_default();
        let target = match (&self.matched_change, &self.matched_worktree) {
            (Some(change), Some(wt)) => format!(" [change {change}, worktree {wt}]"),
            (Some(change), None) => format!(" [change {change}]"),
            (None, _) => " [unmatched]".to_string(),
        };
        format!(
            "{} {driver}{title} ({}){target}",
            self.status, self.thread_ref
        )
    }
}

fn is_active_or_undelivered_status(status: &str) -> bool {
    status.eq_ignore_ascii_case("running")
        || status.eq_ignore_ascii_case("queued")
        || status.eq_ignore_ascii_case("pending")
        || status.eq_ignore_ascii_case("waiting")
        || status.eq_ignore_ascii_case("undelivered")
}

fn short_delegate_ref(raw: &str) -> String {
    let trimmed = raw.trim();
    let tail = trimmed.rsplit('/').next().unwrap_or(trimmed);
    let chars: Vec<char> = tail.chars().collect();
    if chars.len() <= 16 {
        tail.to_string()
    } else {
        let head: String = chars[..16].iter().collect();
        format!("{head}...")
    }
}

fn select_catchup_active_delegates(
    delegates: &[ExchangeDelegate],
    states: &BTreeMap<String, ChangeState>,
    cap: usize,
) -> (Vec<CatchupActiveDelegate>, usize) {
    let mut active: Vec<&ExchangeDelegate> = delegates
        .iter()
        .filter(|d| is_active_or_undelivered_status(&d.status))
        .collect();
    active.sort_by(|a, b| {
        let a_running = !a.status.eq_ignore_ascii_case("running");
        let b_running = !b.status.eq_ignore_ascii_case("running");
        a_running
            .cmp(&b_running)
            .then_with(|| b.updated_at.cmp(&a.updated_at))
            .then_with(|| a.subagent_id.cmp(&b.subagent_id))
    });
    let total_active = active.len();
    let open_states: Vec<&ChangeState> = states
        .values()
        .filter(|state| state.closure.is_none())
        .collect();
    let rows: Vec<CatchupActiveDelegate> = active
        .into_iter()
        .take(cap)
        .map(|delegate| {
            let matched = open_states
                .iter()
                .find(|state| match_delegate_to_change(delegate, state, &[]).is_some());
            let raw_ref = delegate
                .child_thread_id
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(delegate.subagent_id.as_str());
            CatchupActiveDelegate {
                subagent_id: delegate.subagent_id.clone(),
                status: delegate.status.clone(),
                driver: delegate.driver.clone(),
                title: delegate
                    .child_title
                    .as_deref()
                    .and_then(sanitize_projection_line),
                thread_ref: short_delegate_ref(raw_ref),
                matched_change: matched.map(|s| s.change_id.clone()),
                matched_worktree: matched.and_then(|s| s.worktree.clone()),
            }
        })
        .collect();
    let omitted = total_active.saturating_sub(rows.len());
    (rows, omitted)
}

/// Non-authoritative advisory rollup of T3 host-projected delegates for one
/// T3 thread or one provider session on that thread (`basis: "t3-projection"`,
/// `authoritative: false`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct T3DelegateAdvisory {
    pub(crate) thread_id: String,
    pub(crate) basis: &'static str,
    pub(crate) authoritative: bool,
    /// `"session"` when counts are scoped to one provider session on the thread;
    /// omitted when counts are thread-wide.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) scope: Option<&'static str>,
    pub(crate) total: usize,
    /// Total delegates recorded across the entire T3 thread when `scope == Some("session")`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) thread_total: Option<usize>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) by_status: BTreeMap<String, usize>,
    pub(crate) app_owned: usize,
    pub(crate) provider_native: usize,
    #[serde(skip_serializing_if = "is_zero")]
    pub(crate) other_origin: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) active_delegates: Vec<CatchupActiveDelegate>,
    #[serde(skip_serializing_if = "is_zero")]
    pub(crate) active_delegates_omitted: usize,
    pub(crate) drill_down_command: String,
}

impl T3DelegateAdvisory {
    fn from_summary(thread_id: String, summary: DelegateSummary) -> Option<Self> {
        if summary.total == 0 {
            return None;
        }
        Some(Self {
            thread_id,
            basis: EXCHANGE_BASIS,
            authoritative: false,
            scope: None,
            total: summary.total,
            thread_total: None,
            by_status: summary.by_status,
            app_owned: summary.app_owned,
            provider_native: summary.provider_native,
            other_origin: summary.other_origin,
            active_delegates: Vec::new(),
            active_delegates_omitted: 0,
            drill_down_command: summary.drill_down_command,
        })
    }

    fn from_session_delegates(
        thread_id: String,
        delegates: &[&ExchangeDelegate],
        thread_total: usize,
        drill_down_command: String,
    ) -> Option<Self> {
        if delegates.is_empty() {
            return None;
        }
        let mut by_status: BTreeMap<String, usize> = BTreeMap::new();
        let mut app_owned = 0usize;
        let mut provider_native = 0usize;
        let mut other_origin = 0usize;
        for delegate in delegates {
            if !delegate.status.is_empty() {
                *by_status.entry(delegate.status.clone()).or_insert(0) += 1;
            }
            match delegate.origin.as_str() {
                "app_owned" => app_owned += 1,
                "provider_native" => provider_native += 1,
                _ => other_origin += 1,
            }
        }
        Some(Self {
            thread_id,
            basis: EXCHANGE_BASIS,
            authoritative: false,
            scope: Some("session"),
            total: delegates.len(),
            thread_total: Some(thread_total),
            by_status,
            app_owned,
            provider_native,
            other_origin,
            active_delegates: Vec::new(),
            active_delegates_omitted: 0,
            drill_down_command,
        })
    }

    pub(crate) fn with_active_delegates(
        mut self,
        delegates: &[ExchangeDelegate],
        states: &BTreeMap<String, ChangeState>,
    ) -> Self {
        let (active, omitted) =
            select_catchup_active_delegates(delegates, states, MAX_CATCHUP_ACTIVE_DELEGATES);
        self.active_delegates = active;
        self.active_delegates_omitted = omitted;
        self
    }

    /// Bounded inline lines for active/running/undelivered delegates under `catchup_line`.
    pub(crate) fn catchup_active_lines(&self) -> Vec<String> {
        let mut lines: Vec<String> = self
            .active_delegates
            .iter()
            .map(CatchupActiveDelegate::compact_line)
            .collect();
        if self.active_delegates_omitted > 0 {
            lines.push(format!(
                "(+{} more active delegates: {})",
                self.active_delegates_omitted, self.drill_down_command
            ));
        }
        lines
    }

    pub(crate) fn format_status_counts(&self) -> String {
        if self.by_status.is_empty() {
            return "unrecorded status".to_string();
        }
        self.by_status
            .iter()
            .map(|(status, count)| format!("{status}: {count}"))
            .collect::<Vec<_>>()
            .join(", ")
    }

    pub(crate) fn format_origin_counts(&self) -> String {
        let mut parts = vec![
            format!("app_owned: {}", self.app_owned),
            format!("provider_native: {}", self.provider_native),
        ];
        if self.other_origin > 0 {
            parts.push(format!("other: {}", self.other_origin));
        }
        parts.join(", ")
    }

    /// Bullet lines for `arc rescue` text output.
    pub(crate) fn rescue_lines(&self) -> Vec<String> {
        let counts = match (self.scope, self.thread_total) {
            (Some("session"), Some(thread_total)) if thread_total != self.total => format!(
                "Recorded counts (session): {} total ({}; {}) [thread: {} total]",
                self.total,
                self.format_status_counts(),
                self.format_origin_counts(),
                thread_total
            ),
            (Some("session"), _) => format!(
                "Recorded counts (session): {} total ({}; {})",
                self.total,
                self.format_status_counts(),
                self.format_origin_counts()
            ),
            _ => format!(
                "Recorded counts: {} total ({}; {})",
                self.total,
                self.format_status_counts(),
                self.format_origin_counts()
            ),
        };
        vec![
            "Non-authoritative host projection metadata (`authoritative: false`; never attribution or stop evidence)".to_string(),
            format!("Thread: `{}`", self.thread_id),
            counts,
            format!("Inspect: `{}`", self.drill_down_command),
        ]
    }

    /// Single compact advisory line for `arc catchup` text output.
    pub(crate) fn catchup_line(&self) -> String {
        match (self.scope, self.thread_total) {
            (Some("session"), Some(thread_total)) if thread_total != self.total => format!(
                "t3 delegates (advisory, {}, session): {} total ({}) [thread: {} total] — {}",
                self.basis,
                self.total,
                self.format_status_counts(),
                thread_total,
                self.drill_down_command
            ),
            (Some("session"), _) => format!(
                "t3 delegates (advisory, {}, session): {} total ({}) — {}",
                self.basis,
                self.total,
                self.format_status_counts(),
                self.drill_down_command
            ),
            _ => format!(
                "t3 delegates (advisory, {}): {} total ({}) — {}",
                self.basis,
                self.total,
                self.format_status_counts(),
                self.drill_down_command
            ),
        }
    }
}

/// Compact non-authoritative projection of one T3 delegate row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ActiveT3Delegate {
    pub subagent_id: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub driver: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_instance_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub child_thread_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub child_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub child_link: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<String>,
    pub updated_at: String,
    /// How this delegate was associated (`"child_session"`, `"title_match"`,
    /// `"thread_active"`, or `"session_delegate"`).
    pub matched_by: &'static str,
}

impl ActiveT3Delegate {
    fn from_exchange(delegate: &ExchangeDelegate, matched_by: &'static str) -> Self {
        Self {
            subagent_id: delegate.subagent_id.clone(),
            status: delegate.status.clone(),
            driver: delegate.driver.clone(),
            provider_instance_id: delegate.provider_instance_id.clone(),
            child_thread_id: delegate.child_thread_id.clone(),
            child_title: delegate.child_title.clone(),
            child_link: delegate.child_link.clone(),
            started_at: delegate.started_at.clone(),
            completed_at: delegate.completed_at.clone(),
            updated_at: delegate.updated_at.clone(),
            matched_by,
        }
    }

    /// Compact single-line description for text surfaces.
    pub fn compact_label(&self) -> String {
        let driver = self.driver.as_deref().unwrap_or("unknown");
        let title = self
            .child_title
            .as_deref()
            .filter(|t| !t.trim().is_empty())
            .map(|t| format!(" \"{t}\""))
            .unwrap_or_default();
        let locator = self
            .child_link
            .as_deref()
            .or(self.child_thread_id.as_deref())
            .unwrap_or(self.subagent_id.as_str());
        format!("{} {driver}{title} ({locator})", self.status)
    }

    /// Most relevant raw timestamp recorded on this delegate
    /// (`completed_at`, falling back to `updated_at`, then `started_at`).
    pub fn relevant_timestamp_str(&self) -> Option<&str> {
        self.completed_at
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| (!self.updated_at.trim().is_empty()).then_some(self.updated_at.as_str()))
            .or_else(|| self.started_at.as_deref().filter(|s| !s.trim().is_empty()))
    }

    /// Parsed UTC timestamp for `relevant_timestamp_str`, when valid RFC 3339.
    pub fn relevant_timestamp(&self) -> Option<DateTime<Utc>> {
        self.relevant_timestamp_str()
            .and_then(|raw| DateTime::parse_from_rfc3339(raw).ok())
            .map(|dt| dt.with_timezone(&Utc))
    }

    /// Whether this delegate carries a failed or interrupted terminal status.
    pub fn is_failed_or_interrupted(&self) -> bool {
        self.status.eq_ignore_ascii_case("failed")
            || self.status.eq_ignore_ascii_case("interrupted")
            || self.status.eq_ignore_ascii_case("error")
    }

    /// Whether this delegate is a failed or interrupted delegate strictly older
    /// than `STALE_FAILURE_WINDOW_SECS` (1 hour) before `reference_time`.
    /// Unparseable timestamps return `false` so they remain visible in active/recent.
    pub fn is_older_failure(&self, reference_time: DateTime<Utc>) -> bool {
        if !self.is_failed_or_interrupted() {
            return false;
        }
        let Some(ts) = self.relevant_timestamp() else {
            return false;
        };
        reference_time.signed_duration_since(ts).num_seconds() > STALE_FAILURE_WINDOW_SECS
    }

    /// Timestamped single-line description for `arc rescue --session`.
    pub fn rescue_label(&self, reference_time: Option<DateTime<Utc>>) -> String {
        let base = self.compact_label();
        let Some(raw_ts) = self.relevant_timestamp_str() else {
            return base;
        };
        match (self.relevant_timestamp(), reference_time) {
            (Some(ts), Some(reference)) => {
                let ts_str = ts.to_rfc3339_opts(SecondsFormat::Secs, true);
                let age = format_relative_age(ts, reference);
                format!("{base} [at {ts_str}, {age}]")
            }
            (Some(ts), None) => {
                let ts_str = ts.to_rfc3339_opts(SecondsFormat::Secs, true);
                format!("{base} [at {ts_str}]")
            }
            (None, _) => format!("{base} [at {raw_ts}]"),
        }
    }
}

fn format_relative_age(ts: DateTime<Utc>, reference: DateTime<Utc>) -> String {
    let delta = reference.signed_duration_since(ts).num_seconds();
    if delta < 0 {
        let ahead = delta.unsigned_abs();
        return if ahead < 60 {
            format!("+{ahead}s")
        } else if ahead < 3600 {
            format!("+{}m", ahead / 60)
        } else if ahead < 86_400 {
            format!("+{}h", ahead / 3600)
        } else {
            format!("+{}d", ahead / 86_400)
        };
    }
    if delta < 60 {
        format!("{delta}s ago")
    } else if delta < 3600 {
        format!("{}m ago", delta / 60)
    } else if delta < 86_400 {
        let hours = delta / 3600;
        let mins = (delta % 3600) / 60;
        if mins == 0 || hours >= 10 {
            format!("{hours}h ago")
        } else {
            format!("{hours}h {mins}m ago")
        }
    } else {
        format!("{}d ago", delta / 86_400)
    }
}

/// Non-authoritative advisory view of running T3 delegates for one open change
/// (`arc status` / `arc show`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ChangeT3Advisory {
    pub basis: &'static str,
    pub authoritative: bool,
    pub thread_id: String,
    pub running_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub matched: Vec<ActiveT3Delegate>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub thread_running: Vec<ActiveT3Delegate>,
    pub drill_down_command: String,
}

/// Non-authoritative advisory summary of running T3 delegates on one originating
/// T3 thread in `arc coordinate`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ThreadActiveT3Delegates {
    pub basis: &'static str,
    pub authoritative: bool,
    pub thread_id: String,
    pub running_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unmatched: Vec<ActiveT3Delegate>,
    pub drill_down_command: String,
}

/// Non-authoritative advisory delegate view for session-level `arc rescue`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct SessionT3Delegates {
    #[serde(flatten)]
    pub(crate) summary: T3DelegateAdvisory,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) highlighted: Vec<ActiveT3Delegate>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) active_or_recent: Vec<ActiveT3Delegate>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) older_failed: Vec<ActiveT3Delegate>,
    #[serde(skip)]
    pub(crate) reference_time: Option<DateTime<Utc>>,
}

/// One open change supplied to `coordinate_delegates`.
pub(crate) struct CoordinateChangeSubject<'a> {
    pub(crate) repository_id: &'a str,
    pub(crate) change_id: &'a str,
    pub(crate) state: &'a ChangeState,
    pub(crate) series_item_ids: Vec<String>,
}

/// Result of projecting active T3 delegates across an `arc coordinate` scope.
#[derive(Default)]
pub(crate) struct CoordinateT3Projection {
    pub(crate) by_change: BTreeMap<(String, String), Vec<ActiveT3Delegate>>,
    pub(crate) threads: Vec<ThreadActiveT3Delegates>,
}

enum ThreadDelegateData {
    Full {
        summary: DelegateSummary,
        native_sessions: Vec<ExchangeNativeSession>,
        delegates: Vec<ExchangeDelegate>,
    },
    DelegatesOnly {
        summary: DelegateSummary,
        delegates: Vec<ExchangeDelegate>,
    },
    SummaryOnly(DelegateSummary),
}

impl ThreadDelegateData {
    fn summary(&self) -> &DelegateSummary {
        match self {
            Self::Full { summary, .. }
            | Self::DelegatesOnly { summary, .. }
            | Self::SummaryOnly(summary) => summary,
        }
    }

    fn delegates(&self) -> &[ExchangeDelegate] {
        match self {
            Self::Full { delegates, .. } | Self::DelegatesOnly { delegates, .. } => delegates,
            Self::SummaryOnly(_) => &[],
        }
    }

    /// Resolve a session-scoped advisory if `provider_thread_id` maps and rows carry
    /// `parent_provider_thread_id`; omit (`None`) if the session dispatched 0 delegates
    /// on a thread that records parent attribution; fall back to thread-wide otherwise.
    fn advisory_for_session(
        &self,
        thread_id: &str,
        harness: Option<&str>,
        session: &str,
    ) -> Option<(T3DelegateAdvisory, Vec<ExchangeDelegate>)> {
        let summary = self.summary();
        if summary.total == 0 {
            return None;
        }
        if let Self::Full {
            summary,
            native_sessions,
            delegates,
        } = self
        {
            let matching_pts = matching_provider_threads(native_sessions, harness, session);
            let has_parent_attribution = delegates
                .iter()
                .any(|d| d.parent_provider_thread_id.is_some());
            if !matching_pts.is_empty() && has_parent_attribution {
                let scoped: Vec<&ExchangeDelegate> = delegates
                    .iter()
                    .filter(|d| {
                        d.parent_provider_thread_id
                            .as_deref()
                            .is_some_and(|pt| matching_pts.contains(pt))
                    })
                    .collect();
                let advisory = T3DelegateAdvisory::from_session_delegates(
                    thread_id.to_owned(),
                    &scoped,
                    summary.total,
                    summary.drill_down_command.clone(),
                )?;
                return Some((advisory, scoped.into_iter().cloned().collect()));
            }
        }
        let advisory = T3DelegateAdvisory::from_summary(thread_id.to_owned(), summary.clone())?;
        Some((advisory, self.delegates().to_vec()))
    }
}

fn matching_provider_threads<'a>(
    native_sessions: &'a [ExchangeNativeSession],
    harness: Option<&str>,
    session: &str,
) -> BTreeSet<&'a str> {
    native_sessions
        .iter()
        .filter(|ns| {
            ns.native_id.as_deref() == Some(session)
                && harness.is_none_or(|h| ns.harness.as_deref() == Some(h))
        })
        .map(|ns| ns.provider_thread_id.as_str())
        .collect()
}

/// Resolve the local T3 store path without checking for `statev2.sqlite` or
/// spawning any subprocess.
///
/// Honors `T3CODE_HOME` when set; otherwise respects an active `ARC_SANDBOX`
/// prefix (`<sandbox>/.t3`) before falling back to `$HOME/.t3`.
fn store_candidate() -> Option<T3Store> {
    let explicit_t3_home = std::env::var("T3CODE_HOME")
        .ok()
        .is_some_and(|value| !value.trim().is_empty());
    if explicit_t3_home {
        T3Store::from_env()
    } else if let Ok(Some(prefix)) = crate::config::sandbox() {
        Some(T3Store::at(prefix.join(".t3")))
    } else {
        T3Store::from_env()
    }
}

/// Discover the local T3 store without spawning any subprocess when absent.
fn discover_store() -> Option<T3Store> {
    let store = store_candidate()?;
    store.exists().then_some(store)
}

fn has_t3_driver(harness: &str) -> bool {
    matches!(
        harness,
        "antigravity" | "codex" | "claude" | "pi" | "opencode"
    )
}

fn strip_angle_brackets(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed
        .strip_prefix('<')
        .and_then(|rest| rest.strip_suffix('>'))
        .map_or(trimmed, str::trim)
}

fn starts_with_ignore_ascii_case(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

/// Extract a T3 thread id from a recorded `session_link` when it names a T3
/// thread compatible with `store_env`.
///
/// `t3-thread://` app links always identify T3 threads; `http(s)://` web links
/// are accepted only when their environment segment matches `store_env`,
/// preventing non-T3 two-segment URLs (such as Claude Remote Control links)
/// from being mistaken for T3 threads.
fn parse_t3_session_link(raw: &str, store_env: Option<&str>) -> Option<String> {
    let inner = strip_angle_brackets(raw);
    let is_app_link = starts_with_ignore_ascii_case(inner, "t3-thread://");
    let is_web_link = starts_with_ignore_ascii_case(inner, "http://")
        || starts_with_ignore_ascii_case(inner, "https://");
    if !is_app_link && !is_web_link {
        return None;
    }
    let link = t3::parse_link(raw).ok()??;
    if is_web_link {
        let store_env = store_env?;
        if link.environment_id.as_deref() != Some(store_env) {
            return None;
        }
    } else if let (Some(link_env), Some(store_env)) = (link.environment_id.as_deref(), store_env) {
        if link_env != store_env {
            return None;
        }
    }
    Some(link.thread_id)
}

/// Extract a T3 thread id from an explicit `ExternalThreadRef` (`scheme == "t3"`).
fn parse_t3_external_thread(thread: &ExternalThreadRef, store_env: Option<&str>) -> Option<String> {
    if !thread.scheme.eq_ignore_ascii_case("t3") {
        return None;
    }
    if let Ok(Some(link)) = t3::parse_link(&thread.id) {
        if let (Some(link_env), Some(store_env)) = (link.environment_id.as_deref(), store_env) {
            if link_env != store_env {
                return None;
            }
        }
        return Some(link.thread_id);
    }
    let trimmed = thread.id.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return None;
    }
    Some(trimmed.to_owned())
}

fn lookup_thread_for_native(store: &T3Store, harness: &str, session: &str) -> Option<String> {
    if session.trim().is_empty() || !has_t3_driver(harness) {
        return None;
    }
    crate::perf::count("t3_advisory_reads", 1);
    store
        .thread_for_native(harness, session)
        .ok()
        .flatten()
        .map(|thread| thread.thread_id)
}

fn summarize_thread(store: &T3Store, thread_id: &str) -> Option<T3DelegateAdvisory> {
    if thread_id.trim().is_empty() {
        return None;
    }
    crate::perf::count("t3_advisory_reads", 1);
    let summary = t3_exchange::summarize_thread_delegates(store, thread_id).ok()?;
    T3DelegateAdvisory::from_summary(thread_id.to_owned(), summary)
}

/// Read full exchange native-session + delegate metadata when the T3 schema
/// supports `t3_exchange::read`, falling back cleanly to `read_thread_delegates`
/// and then `summarize_thread_delegates` on minimal or partial schemas.
fn read_thread_data(store: &T3Store, thread_id: &str) -> Option<ThreadDelegateData> {
    if thread_id.trim().is_empty() {
        return None;
    }
    crate::perf::count("t3_advisory_reads", 1);
    let options = ExchangeOptions {
        prompts: 0,
        delegates: true,
        max_bytes: MAX_MAX_BYTES,
        ..ExchangeOptions::default()
    };
    if let Ok(view) = t3_exchange::read(store, thread_id, &options) {
        let summary = view.delegates_summary?;
        if summary.total == 0 {
            return None;
        }
        let delegates = view.delegates.unwrap_or_default();
        return Some(ThreadDelegateData::Full {
            summary,
            native_sessions: view.thread.native_sessions,
            delegates,
        });
    }
    if let Ok(td) = t3_exchange::read_thread_delegates(store, thread_id) {
        if td.summary.total == 0 {
            return None;
        }
        return Some(ThreadDelegateData::DelegatesOnly {
            summary: td.summary,
            delegates: td.delegates,
        });
    }
    let summary = t3_exchange::summarize_thread_delegates(store, thread_id).ok()?;
    if summary.total == 0 {
        return None;
    }
    Some(ThreadDelegateData::SummaryOnly(summary))
}

fn read_delegates_only(store: &T3Store, thread_id: &str) -> Option<t3_exchange::ThreadDelegates> {
    if thread_id.trim().is_empty() {
        return None;
    }
    crate::perf::count("t3_advisory_reads", 1);
    let td = t3_exchange::read_thread_delegates(store, thread_id).ok()?;
    (td.summary.total > 0).then_some(td)
}

/// Look up a recorded T3 thread id on `state` associated with `(harness, session)`.
fn recorded_t3_thread_for_session(
    state: &ChangeState,
    harness: &str,
    session: &str,
    store_env: Option<&str>,
) -> Option<String> {
    for patchset in state.patchsets.iter().rev() {
        if patchset.harness.as_deref() == Some(harness)
            && patchset.session.as_deref() == Some(session)
        {
            if let Some(thread_id) = patchset
                .thread
                .as_ref()
                .and_then(|thread| parse_t3_external_thread(thread, store_env))
            {
                return Some(thread_id);
            }
            if let Some(thread_id) = patchset
                .session_link
                .as_deref()
                .and_then(|link| parse_t3_session_link(link, store_env))
            {
                return Some(thread_id);
            }
        }
    }
    for message in state.messages.iter().rev() {
        if message.harness.as_deref() == Some(harness)
            && message.session.as_deref() == Some(session)
        {
            if let Some(thread_id) = message
                .session_link
                .as_deref()
                .and_then(|link| parse_t3_session_link(link, store_env))
            {
                return Some(thread_id);
            }
        }
    }
    if state.opened_harness.as_deref() == Some(harness)
        && state.opened_session.as_deref() == Some(session)
    {
        if let Some(thread_id) = state
            .opened_session_link
            .as_deref()
            .and_then(|link| parse_t3_session_link(link, store_env))
        {
            return Some(thread_id);
        }
    }
    None
}

/// Resolve the most relevant T3 thread for a change, checking the
/// rescued/claimed owner first and falling back to recorded change metadata.
fn resolve_rescue_thread(
    store: &T3Store,
    state: &ChangeState,
    owner: Option<&ClaimIdentity>,
    store_env: Option<&str>,
) -> Option<String> {
    if let Some(owner) = owner {
        if let Some(thread_id) =
            recorded_t3_thread_for_session(state, &owner.harness, &owner.session, store_env)
        {
            return Some(thread_id);
        }
        if let Some(thread_id) = lookup_thread_for_native(store, &owner.harness, &owner.session) {
            return Some(thread_id);
        }
    }
    if let Some(patchset) = state.patchsets.last() {
        if let Some(thread_id) = patchset
            .thread
            .as_ref()
            .and_then(|thread| parse_t3_external_thread(thread, store_env))
        {
            return Some(thread_id);
        }
        if let Some(thread_id) = patchset
            .session_link
            .as_deref()
            .and_then(|link| parse_t3_session_link(link, store_env))
        {
            return Some(thread_id);
        }
        if let (Some(harness), Some(session)) =
            (patchset.harness.as_deref(), patchset.session.as_deref())
        {
            if !owner.is_some_and(|o| o.harness == harness && o.session == session) {
                if let Some(thread_id) = lookup_thread_for_native(store, harness, session) {
                    return Some(thread_id);
                }
            }
        }
    }
    if let Some(thread_id) = state
        .opened_session_link
        .as_deref()
        .and_then(|link| parse_t3_session_link(link, store_env))
    {
        return Some(thread_id);
    }
    if let (Some(harness), Some(session)) = (
        state.opened_harness.as_deref(),
        state.opened_session.as_deref(),
    ) {
        if !owner.is_some_and(|o| o.harness == harness && o.session == session) {
            if let Some(thread_id) = lookup_thread_for_native(store, harness, session) {
                return Some(thread_id);
            }
        }
    }
    None
}

/// Collect recorded T3 thread IDs and fallback native `(harness, session)` pairs
/// from a `ChangeState` without performing SQLite reads yet (for deduplication).
fn collect_change_thread_hints(
    state: &ChangeState,
    store_env: Option<&str>,
) -> (BTreeSet<String>, BTreeSet<(String, String)>) {
    let mut threads = BTreeSet::new();
    let mut native_pairs = BTreeSet::new();
    if let Some(link) = state.opened_session_link.as_deref() {
        if let Some(tid) = parse_t3_session_link(link, store_env) {
            threads.insert(tid);
        }
    }
    if let (Some(h), Some(s)) = (
        state.opened_harness.as_deref(),
        state.opened_session.as_deref(),
    ) {
        if has_t3_driver(h) && !s.trim().is_empty() {
            native_pairs.insert((h.to_owned(), s.to_owned()));
        }
    }
    if let Some(claim) = &state.claim {
        if has_t3_driver(&claim.owner.harness) && !claim.owner.session.trim().is_empty() {
            native_pairs.insert((claim.owner.harness.clone(), claim.owner.session.clone()));
        }
    }
    if let Some(patchset) = state.patchsets.last() {
        if let Some(tid) = patchset
            .thread
            .as_ref()
            .and_then(|t| parse_t3_external_thread(t, store_env))
        {
            threads.insert(tid);
        }
        if let Some(tid) = patchset
            .session_link
            .as_deref()
            .and_then(|l| parse_t3_session_link(l, store_env))
        {
            threads.insert(tid);
        }
        if let (Some(h), Some(s)) = (patchset.harness.as_deref(), patchset.session.as_deref()) {
            if has_t3_driver(h) && !s.trim().is_empty() {
                native_pairs.insert((h.to_owned(), s.to_owned()));
            }
        }
    }
    (threads, native_pairs)
}

/// Case-insensitive token-bounded substring check: the characters immediately
/// adjacent to the match (if any) must not be ASCII alphanumeric.
fn contains_token_ci(haystack: &str, needle: &str) -> bool {
    let needle = needle.trim();
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    let hay = haystack.to_ascii_lowercase();
    let ndl = needle.to_ascii_lowercase();
    let bytes = hay.as_bytes();
    let mut start = 0usize;
    while let Some(rel) = hay[start..].find(&ndl) {
        let pos = start + rel;
        let end = pos + ndl.len();
        let before_ok = pos == 0 || !bytes[pos - 1].is_ascii_alphanumeric();
        let after_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if before_ok && after_ok {
            return true;
        }
        start = pos + 1;
        while start < bytes.len() && !hay.is_char_boundary(start) {
            start += 1;
        }
    }
    false
}

/// Extract a trailing slice token such as `s1`, `s7`, or `slice-2` from a slug.
fn trailing_slice_token(slug: &str) -> Option<&str> {
    let lower = slug.trim();
    if let Some((_, tail)) = lower.rsplit_once('-') {
        let mut chars = tail.chars();
        if let Some(first) = chars.next() {
            if matches!(first, 's' | 'S' | 'i' | 'I')
                && !chars.as_str().is_empty()
                && chars.all(|c| c.is_ascii_digit())
            {
                return Some(tail);
            }
        }
    }
    None
}

/// Sessions recorded as working on a change (claim owner, patchsets, messages).
/// Excludes `opened_session` alone because that is typically the orchestrating
/// parent thread rather than a delegated child session.
fn change_worker_sessions(state: &ChangeState) -> BTreeSet<(&str, &str)> {
    let mut sessions = BTreeSet::new();
    if let Some(claim) = &state.claim {
        if !claim.owner.session.trim().is_empty() {
            sessions.insert((claim.owner.harness.as_str(), claim.owner.session.as_str()));
        }
    }
    for patchset in &state.patchsets {
        if let (Some(h), Some(s)) = (patchset.harness.as_deref(), patchset.session.as_deref()) {
            if !s.trim().is_empty() {
                sessions.insert((h, s));
            }
        }
    }
    for msg in &state.messages {
        if let (Some(h), Some(s)) = (msg.harness.as_deref(), msg.session.as_deref()) {
            if !s.trim().is_empty() {
                sessions.insert((h, s));
            }
        }
    }
    sessions
}

/// Match one `ExchangeDelegate` to a change via child native session or child title.
fn match_delegate_to_change(
    delegate: &ExchangeDelegate,
    state: &ChangeState,
    series_item_ids: &[String],
) -> Option<&'static str> {
    let workers = change_worker_sessions(state);
    if !workers.is_empty()
        && delegate.child_native_sessions.iter().any(|ns| {
            matches!(
                (ns.harness.as_deref(), ns.native_id.as_deref()),
                (Some(h), Some(s)) if workers.contains(&(h, s))
            )
        })
    {
        return Some("child_session");
    }
    let title = delegate.child_title.as_deref()?;
    if contains_token_ci(title, &state.change_id) {
        return Some("title_match");
    }
    if state.slug.len() >= 3 && contains_token_ci(title, &state.slug) {
        return Some("title_match");
    }
    if let Some((_, branch_suffix)) = state.branch.rsplit_once('/') {
        if branch_suffix.len() >= 3
            && branch_suffix != state.slug
            && contains_token_ci(title, branch_suffix)
        {
            return Some("title_match");
        }
    }
    if let Some(slice_tok) = trailing_slice_token(&state.slug) {
        if contains_token_ci(title, slice_tok) {
            return Some("title_match");
        }
    }
    for item_id in series_item_ids {
        if item_id.len() >= 2 && contains_token_ci(title, item_id) {
            return Some("title_match");
        }
    }
    None
}

/// Read an advisory T3 delegate summary for `arc rescue` on a change.
///
/// Returns `None` cleanly whenever no T3 store exists, no T3 thread matches,
/// the thread has zero delegates, or the store is unreadable/schema-mismatched.
pub(crate) fn rescue_delegates(
    state: &ChangeState,
    owner: Option<&ClaimIdentity>,
) -> Option<T3DelegateAdvisory> {
    let store = discover_store()?;
    let store_env = store.environment_id();
    let thread_id = resolve_rescue_thread(&store, state, owner, store_env.as_deref())?;
    summarize_thread(&store, &thread_id)
}

/// Read an advisory T3 delegate summary and highlighted active/failed delegates
/// for session-level `arc rescue`, partitioning recent/active delegates from
/// older (>1h) failures relative to `reference_time`.
pub(crate) fn session_delegates(
    harness: Option<&str>,
    session: &str,
    session_links: &[String],
    reference_time: DateTime<Utc>,
) -> Option<SessionT3Delegates> {
    let store = discover_store()?;
    let store_env = store.environment_id();
    let thread_id = session_links
        .iter()
        .rev()
        .find_map(|link| parse_t3_session_link(link, store_env.as_deref()))
        .or_else(|| match harness {
            Some(h) => lookup_thread_for_native(&store, h, session),
            None => T3_DRIVER_HARNESSES
                .iter()
                .find_map(|h| lookup_thread_for_native(&store, h, session)),
        })?;
    let data = read_thread_data(&store, &thread_id)?;
    let (summary, delegates) = data.advisory_for_session(&thread_id, harness, session)?;
    let highlighted = select_highlighted_delegates(&delegates);
    let (active_or_recent, older_failed) =
        partition_session_delegates(&highlighted, reference_time);
    Some(SessionT3Delegates {
        summary,
        highlighted,
        active_or_recent,
        older_failed,
        reference_time: Some(reference_time),
    })
}

pub(crate) fn partition_session_delegates(
    highlighted: &[ActiveT3Delegate],
    reference_time: DateTime<Utc>,
) -> (Vec<ActiveT3Delegate>, Vec<ActiveT3Delegate>) {
    let mut active_or_recent = Vec::new();
    let mut older_failed = Vec::new();
    for delegate in highlighted {
        if delegate.is_older_failure(reference_time) {
            older_failed.push(delegate.clone());
        } else {
            active_or_recent.push(delegate.clone());
        }
    }
    (active_or_recent, older_failed)
}

fn delegate_highlight_rank(status: &str) -> Option<u8> {
    if status.eq_ignore_ascii_case("running") {
        Some(0)
    } else if status.eq_ignore_ascii_case("queued") || status.eq_ignore_ascii_case("pending") {
        Some(1)
    } else if status.eq_ignore_ascii_case("failed")
        || status.eq_ignore_ascii_case("interrupted")
        || status.eq_ignore_ascii_case("error")
    {
        Some(2)
    } else if status.eq_ignore_ascii_case("waiting") {
        Some(3)
    } else {
        None
    }
}

fn exchange_sort_timestamp(delegate: &ExchangeDelegate) -> &str {
    delegate
        .completed_at
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(delegate.updated_at.as_str())
}

fn select_highlighted_delegates(delegates: &[ExchangeDelegate]) -> Vec<ActiveT3Delegate> {
    let mut ranked: Vec<(u8, &ExchangeDelegate)> = delegates
        .iter()
        .filter_map(|d| Some((delegate_highlight_rank(&d.status)?, d)))
        .collect();
    ranked.sort_by(|(rank_a, a), (rank_b, b)| {
        rank_a
            .cmp(rank_b)
            .then_with(|| exchange_sort_timestamp(b).cmp(exchange_sort_timestamp(a)))
            .then_with(|| a.subagent_id.cmp(&b.subagent_id))
    });
    ranked
        .into_iter()
        .take(MAX_SESSION_HIGHLIGHTED_DELEGATES)
        .map(|(_, d)| ActiveT3Delegate::from_exchange(d, "session_delegate"))
        .collect()
}

/// Read advisory running T3 delegates for one open change (`arc status` / `arc show`).
///
/// Returns `None` whenever no T3 store exists, no T3 thread resolves, or zero
/// delegates are currently `running`. Never called from `arc resume --startup`.
pub(crate) fn change_delegates(state: &ChangeState) -> Option<ChangeT3Advisory> {
    if state.is_closed() {
        return None;
    }
    let store = discover_store()?;
    let store_env = store.environment_id();
    let owner = state.claim.as_ref().map(|c| &c.owner);
    let thread_id = resolve_rescue_thread(&store, state, owner, store_env.as_deref())?;
    let td = read_delegates_only(&store, &thread_id)?;
    let running: Vec<&ExchangeDelegate> = td
        .delegates
        .iter()
        .filter(|d| d.status.eq_ignore_ascii_case("running"))
        .collect();
    if running.is_empty() {
        return None;
    }
    let mut matched = Vec::new();
    let mut thread_running = Vec::new();
    for delegate in &running {
        if let Some(kind) = match_delegate_to_change(delegate, state, &[]) {
            matched.push(ActiveT3Delegate::from_exchange(delegate, kind));
        } else if thread_running.len() < MAX_THREAD_RUNNING_DISPLAY {
            thread_running.push(ActiveT3Delegate::from_exchange(delegate, "thread_active"));
        }
    }
    Some(ChangeT3Advisory {
        basis: EXCHANGE_BASIS,
        authoritative: false,
        thread_id,
        running_count: running.len(),
        matched,
        thread_running,
        drill_down_command: td.summary.drill_down_command,
    })
}

/// Project advisory running T3 delegates onto open changes and originating threads
/// in `arc coordinate`.
pub(crate) fn coordinate_delegates(
    subjects: &[CoordinateChangeSubject<'_>],
    extra_sessions: &[(String, String)],
) -> CoordinateT3Projection {
    if subjects.is_empty() && extra_sessions.is_empty() {
        return CoordinateT3Projection::default();
    }
    let Some(store) = discover_store() else {
        return CoordinateT3Projection::default();
    };
    let store_env = store.environment_id();

    let mut thread_ids = BTreeSet::new();
    let mut native_pairs = BTreeSet::new();
    for subject in subjects {
        let (tids, pairs) = collect_change_thread_hints(subject.state, store_env.as_deref());
        thread_ids.extend(tids);
        native_pairs.extend(pairs);
    }
    for (h, s) in extra_sessions {
        if has_t3_driver(h) && !s.trim().is_empty() {
            native_pairs.insert((h.clone(), s.clone()));
        }
    }

    if !native_pairs.is_empty() {
        let resolved_threads: Vec<String> = std::thread::scope(|scope| {
            let handles: Vec<_> = native_pairs
                .into_iter()
                .map(|(h, s)| {
                    let store = &store;
                    scope.spawn(move || lookup_thread_for_native(store, &h, &s))
                })
                .collect();
            handles
                .into_iter()
                .filter_map(|handle| handle.join().ok().flatten())
                .collect()
        });
        thread_ids.extend(resolved_threads);
    }

    if thread_ids.is_empty() {
        return CoordinateT3Projection::default();
    }

    let thread_results: Vec<(String, t3_exchange::ThreadDelegates)> = std::thread::scope(|scope| {
        let handles: Vec<_> = thread_ids
            .into_iter()
            .map(|tid| {
                let store = &store;
                scope.spawn(move || {
                    let td = read_delegates_only(store, &tid);
                    (tid, td)
                })
            })
            .collect();
        handles
            .into_iter()
            .filter_map(|handle| handle.join().ok())
            .filter_map(|(tid, td)| Some((tid, td?)))
            .collect()
    });

    let mut projection = CoordinateT3Projection::default();
    for (thread_id, td) in thread_results {
        let running: Vec<&ExchangeDelegate> = td
            .delegates
            .iter()
            .filter(|d| d.status.eq_ignore_ascii_case("running"))
            .collect();
        if running.is_empty() {
            continue;
        }
        let mut unmatched = Vec::new();
        for delegate in &running {
            let mut matched_any = false;
            for subject in subjects {
                if let Some(kind) =
                    match_delegate_to_change(delegate, subject.state, &subject.series_item_ids)
                {
                    let key = (
                        subject.repository_id.to_owned(),
                        subject.change_id.to_owned(),
                    );
                    let entry = projection.by_change.entry(key).or_default();
                    if !entry.iter().any(|d| d.subagent_id == delegate.subagent_id) {
                        entry.push(ActiveT3Delegate::from_exchange(delegate, kind));
                    }
                    matched_any = true;
                }
            }
            if !matched_any && unmatched.len() < MAX_THREAD_RUNNING_DISPLAY {
                unmatched.push(ActiveT3Delegate::from_exchange(delegate, "thread_active"));
            }
        }
        projection.threads.push(ThreadActiveT3Delegates {
            basis: EXCHANGE_BASIS,
            authoritative: false,
            thread_id,
            running_count: running.len(),
            unmatched,
            drill_down_command: td.summary.drill_down_command,
        });
    }
    projection
}

/// Read bounded advisory T3 delegate summaries for `arc catchup`'s shown recent
/// sessions, keyed by `(harness, session)`.
///
/// Never runs when `sessions` is empty (including `--sessions 0`) or when no
/// T3 store exists. Bounded to `MAX_CATCHUP_T3_SESSIONS` sessions and
/// deduplicated by thread id. When provider-session mapping and
/// `parent_provider_thread_id` attribution are available, counts are scoped per
/// session (omitting sessions that dispatched 0 delegates); otherwise falls
/// back cleanly to thread-level totals.
pub(crate) fn catchup_delegates(
    sessions: &[RecentSession],
    states: &BTreeMap<String, ChangeState>,
) -> BTreeMap<(String, String), T3DelegateAdvisory> {
    if sessions.is_empty() {
        return BTreeMap::new();
    }
    let Some(store) = discover_store() else {
        return BTreeMap::new();
    };
    let store_env = store.environment_id();
    let candidates: Vec<&RecentSession> = sessions.iter().take(MAX_CATCHUP_T3_SESSIONS).collect();

    let mut resolved: Vec<((String, String), Option<String>)> =
        Vec::with_capacity(candidates.len());
    let mut need_native_lookup: Vec<(usize, &str, &str)> = Vec::new();
    for (index, row) in candidates.iter().enumerate() {
        let recorded = states.values().find_map(|state| {
            recorded_t3_thread_for_session(state, &row.harness, &row.session, store_env.as_deref())
        });
        if recorded.is_none() && has_t3_driver(&row.harness) && !row.session.trim().is_empty() {
            need_native_lookup.push((index, row.harness.as_str(), row.session.as_str()));
        }
        resolved.push(((row.harness.clone(), row.session.clone()), recorded));
    }

    if !need_native_lookup.is_empty() {
        let native_results: Vec<(usize, Option<String>)> = std::thread::scope(|scope| {
            let handles: Vec<_> = need_native_lookup
                .into_iter()
                .map(|(index, harness, session)| {
                    let store = &store;
                    scope.spawn(move || (index, lookup_thread_for_native(store, harness, session)))
                })
                .collect();
            handles
                .into_iter()
                .filter_map(|handle| handle.join().ok())
                .collect()
        });
        for (index, thread_id) in native_results {
            if let Some(thread_id) = thread_id {
                resolved[index].1 = Some(thread_id);
            }
        }
    }

    let unique_threads: BTreeSet<String> = resolved
        .iter()
        .filter_map(|(_, thread_id)| thread_id.clone())
        .collect();
    if unique_threads.is_empty() {
        return BTreeMap::new();
    }

    let thread_data: BTreeMap<String, ThreadDelegateData> = std::thread::scope(|scope| {
        let handles: Vec<_> = unique_threads
            .into_iter()
            .map(|thread_id| {
                let store = &store;
                scope.spawn(move || {
                    let data = read_thread_data(store, &thread_id);
                    (thread_id, data)
                })
            })
            .collect();
        handles
            .into_iter()
            .filter_map(|handle| handle.join().ok())
            .filter_map(|(thread_id, data)| Some((thread_id, data?)))
            .collect()
    });

    let mut by_session = BTreeMap::new();
    for (key, thread_id) in resolved {
        let Some(thread_id) = thread_id else {
            continue;
        };
        let Some(data) = thread_data.get(&thread_id) else {
            continue;
        };
        if let Some((advisory, delegates)) =
            data.advisory_for_session(&thread_id, Some(&key.0), &key.1)
        {
            by_session.insert(key, advisory.with_active_delegates(&delegates, states));
        }
    }
    by_session
}

/// Read active/undelivered advisory T3 delegates for the current thread link
/// when running inside a live T3 thread. Returns `None` if no local T3 store
/// exists, no T3 link is active, or zero active/undelivered delegates exist.
pub(crate) fn active_delegates_for_thread_link(
    session_link: Option<&str>,
    states: &BTreeMap<String, ChangeState>,
) -> Option<T3DelegateAdvisory> {
    let link = current_t3_session_link(session_link)?;
    let store = discover_store()?;
    let store_env = store.environment_id();
    let thread_id = parse_t3_session_link(&link, store_env.as_deref())?;
    let td = read_delegates_only(&store, &thread_id)?;
    let advisory = T3DelegateAdvisory::from_summary(thread_id, td.summary)?
        .with_active_delegates(&td.delegates, states);
    (!advisory.active_delegates.is_empty()).then_some(advisory)
}

/// Read active/undelivered advisory T3 delegates for `arc journal handoff --derive`.
/// Emits running/undelivered delegates only (never completed history).
pub(crate) fn active_delegates_for_handoff(
    session_link: Option<&str>,
    harness: Option<&str>,
    session: Option<&str>,
    states: &BTreeMap<String, ChangeState>,
) -> Option<(String, Vec<CatchupActiveDelegate>, usize)> {
    let store = discover_store()?;
    let store_env = store.environment_id();
    let thread_id = current_t3_session_link(session_link)
        .and_then(|link| parse_t3_session_link(&link, store_env.as_deref()))
        .or_else(|| match (harness, session) {
            (Some(h), Some(s)) => lookup_thread_for_native(&store, h, s),
            _ => None,
        })?;
    let td = read_delegates_only(&store, &thread_id)?;
    let (active, omitted) =
        select_catchup_active_delegates(&td.delegates, states, MAX_THREAD_RUNNING_DISPLAY);
    (!active.is_empty()).then_some((thread_id, active, omitted))
}

/// Count currently running or undelivered delegates on the active T3 thread or
/// on the T3 thread recorded for `state`. Returns 0 cleanly when no T3 store
/// or thread applies.
pub(crate) fn running_delegate_count_for_change_or_thread(
    session_link: Option<&str>,
    state: &ChangeState,
) -> usize {
    if state.closure.is_some() {
        return 0;
    }
    let Some(store) = discover_store() else {
        return 0;
    };
    let store_env = store.environment_id();
    let thread_id = current_t3_session_link(session_link)
        .and_then(|link| parse_t3_session_link(&link, store_env.as_deref()))
        .or_else(|| {
            let owner = state.claim.as_ref().map(|c| &c.owner);
            resolve_rescue_thread(&store, state, owner, store_env.as_deref())
        });
    let Some(thread_id) = thread_id else {
        return 0;
    };
    let Some(td) = read_delegates_only(&store, &thread_id) else {
        return 0;
    };
    td.delegates
        .iter()
        .filter(|d| is_active_or_undelivered_status(&d.status))
        .count()
}

/// Outcome of resolving `T3CODE_THREAD_ID` against `<t3_home>/userdata/environment-id`
/// for `arc env` using environment variables and plain file I/O only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum T3EnvSessionLink {
    /// `T3CODE_THREAD_ID` is unset, empty, or fails verbatim safety validation.
    Absent,
    /// Both `T3CODE_THREAD_ID` and `userdata/environment-id` are valid.
    Resolved { link: String },
    /// `T3CODE_THREAD_ID` is valid, but `userdata/environment-id` is missing,
    /// unreadable, empty, or fails safety validation. Never emits `t3-thread://v1/...`.
    UnknownEnvironment { thread_id: String },
}

fn is_safe_t3_link_segment(raw: &str) -> bool {
    !raw.is_empty()
        && !raw.chars().any(|c| {
            c == '/' || c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | '\'' | '"')
        })
}

/// Resolve `T3CODE_THREAD_ID` to a `t3-thread://v2/<env>/<thread>` link without
/// querying `statev2.sqlite` or spawning any subprocess.
pub(crate) fn t3_env_session_link() -> T3EnvSessionLink {
    let Ok(thread_id) = std::env::var("T3CODE_THREAD_ID") else {
        return T3EnvSessionLink::Absent;
    };
    t3_env_session_link_with(&thread_id, || {
        store_candidate().and_then(|store| store.environment_id())
    })
}

fn t3_env_session_link_with(
    thread_id: &str,
    read_environment_id: impl FnOnce() -> Option<String>,
) -> T3EnvSessionLink {
    if !is_safe_t3_link_segment(thread_id) {
        return T3EnvSessionLink::Absent;
    }
    match read_environment_id().filter(|env_id| is_safe_t3_link_segment(env_id)) {
        Some(env_id) => T3EnvSessionLink::Resolved {
            link: format!("t3-thread://v2/{env_id}/{thread_id}"),
        },
        None => T3EnvSessionLink::UnknownEnvironment {
            thread_id: thread_id.to_owned(),
        },
    }
}

/// Normalize a directory path for `lstat` inspection by rejecting parent
/// traversals (`..`) and stripping trailing separators and `.` segments so
/// `fs::symlink_metadata` inspects a symlink itself rather than its target.
fn normalize_dir_for_lstat(path: &std::path::Path) -> Option<std::path::PathBuf> {
    if path
        .components()
        .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return None;
    }
    let normalized: std::path::PathBuf = path.components().collect();
    if !matches!(
        normalized.components().next_back(),
        Some(std::path::Component::Normal(_))
    ) {
        return None;
    }
    Some(normalized)
}

fn is_real_dir(path: &std::path::Path) -> bool {
    let Some(normalized) = normalize_dir_for_lstat(path) else {
        return false;
    };
    std::fs::symlink_metadata(&normalized)
        .is_ok_and(|meta| !meta.file_type().is_symlink() && meta.file_type().is_dir())
}

/// Resolve the local T3 home directory without requiring the SQLite store to
/// exist. Honors non-empty `T3CODE_HOME` first, then an active `ARC_SANDBOX`
/// prefix (`<sandbox>/.t3`), and finally `$HOME/.t3`.
fn resolve_t3_home() -> Option<std::path::PathBuf> {
    if let Some(raw) = std::env::var_os("T3CODE_HOME") {
        let path = std::path::PathBuf::from(raw);
        if !path.to_string_lossy().trim().is_empty() {
            return Some(path);
        }
    }
    if let Ok(Some(prefix)) = crate::config::sandbox() {
        return Some(prefix.join(".t3"));
    }
    Some(crate::config::real_home().ok()?.join(".t3"))
}

fn worktree_root_from_home(t3_home: &std::path::Path) -> Option<std::path::PathBuf> {
    let t3_home = normalize_dir_for_lstat(t3_home)?;
    if !is_real_dir(&t3_home) {
        return None;
    }
    let worktrees = t3_home.join("worktrees");
    if !is_real_dir(&worktrees) {
        return None;
    }
    std::fs::canonicalize(&worktrees).ok()
}

/// Return the canonical T3 linked-worktree root (`<t3_home>/worktrees`) when
/// both `<t3_home>` and `<t3_home>/worktrees` exist as real directories
/// (neither is a symlink).
pub(crate) fn worktree_root() -> Option<std::path::PathBuf> {
    let home = resolve_t3_home()?;
    worktree_root_from_home(&home)
}

fn is_linked_worktree_under(
    canonical_root: &std::path::Path,
    cwd: &std::path::Path,
    toplevel: &std::path::Path,
    primary: &std::path::Path,
) -> bool {
    let Some(trimmed_top) = normalize_dir_for_lstat(toplevel) else {
        return false;
    };
    let Some(trimmed_cwd) = normalize_dir_for_lstat(cwd) else {
        return false;
    };
    if !is_real_dir(&trimmed_top) || !is_real_dir(&trimmed_cwd) {
        return false;
    }
    let Ok(canonical_top) = std::fs::canonicalize(&trimmed_top) else {
        return false;
    };
    let Ok(canonical_primary) = std::fs::canonicalize(primary) else {
        return false;
    };
    canonical_top != canonical_root
        && canonical_top.starts_with(canonical_root)
        && canonical_top != canonical_primary
}

/// Return true when `(cwd, toplevel)` sits inside a non-symlinked linked
/// worktree strictly under the verified T3 worktree root and is not the
/// repository's primary worktree. Path detection alone gates this check;
/// `T3CODE_THREAD_ID` is not required.
pub(crate) fn is_linked_worktree(cwd: &std::path::Path, toplevel: &std::path::Path) -> bool {
    let Some(root) = worktree_root() else {
        return false;
    };
    let Ok(primary) = crate::gitio::primary_worktree(toplevel) else {
        return false;
    };
    is_linked_worktree_under(&root, cwd, toplevel, &primary)
}

/// Validated T3 thread reference accepted by `arc catchup --thread`.
///
/// App links (`t3-thread://v2/<env>/<thread>`, `t3-thread://v1/<thread>`) and
/// shorthand references (`t3:<id>`) keep their thread ID verbatim without
/// percent-decoding so delegated child IDs containing colons and `%3A` match
/// T3 storage exactly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ParsedThreadRef {
    pub(crate) raw: String,
    pub(crate) environment_id: Option<String>,
    pub(crate) thread_id: String,
    pub(crate) from_shorthand: bool,
}

/// Resolution plan for local T3 projection access on `arc catchup --thread`.
#[derive(Debug)]
pub(crate) enum ThreadStorePlan {
    /// Query the local T3 store once for projection metadata and native sessions.
    Local {
        store: T3Store,
        local_env: Option<String>,
    },
    /// Remote `v2` environment (or unverifiable `v2` env without `--with-delegates`):
    /// match strictly by exact link equality and never query the local T3 store.
    RemoteExactOnly { local_env: Option<String> },
    /// `v1` link with no local T3 store and no `--with-delegates`:
    /// match recorded/declared references without querying SQLite.
    NoLocalStoreExactOnly,
    /// Refuse the command with the exact cause message.
    Refuse(String),
}

/// Compact active and failed delegate counts from T3's subagents projection.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub(crate) struct T3DelegateCounts {
    pub(crate) total: usize,
    pub(crate) active: usize,
    pub(crate) failed: usize,
}

/// Advisory native `(harness, session)` mapping projected from T3's provider
/// thread table (`basis: "t3-projection"`, `authoritative: false`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub(crate) struct T3NativeSession {
    pub(crate) harness: String,
    pub(crate) session: String,
    pub(crate) role: &'static str,
}

/// Compact non-authoritative metadata about one T3 thread
/// (`basis: "t3-projection"`, `authoritative: false`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct T3ThreadContext {
    pub(crate) basis: &'static str,
    pub(crate) authoritative: bool,
    pub(crate) thread_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) environment_id: Option<String>,
    pub(crate) link: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) worktree_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) delegate_counts: Option<T3DelegateCounts>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) native_sessions: Vec<T3NativeSession>,
    pub(crate) drill_down_command: String,
}

impl T3ThreadContext {
    /// Human-readable advisory lines for `arc catchup --thread` and `--session`.
    pub(crate) fn render_lines(&self) -> Vec<String> {
        let mut lines = vec![format!(
            "Non-authoritative host projection metadata (basis: {}, authoritative: false)",
            self.basis
        )];
        if let Some(title) = self.title.as_deref().and_then(sanitize_projection_line) {
            lines.push(format!("Title: {title}"));
        }
        if let Some(branch) = self.branch.as_deref().and_then(sanitize_projection_line) {
            lines.push(format!("Branch: {branch}"));
        }
        if let Some(wt) = self
            .worktree_path
            .as_deref()
            .and_then(sanitize_projection_line)
        {
            lines.push(format!("Worktree: {wt}"));
        }
        if let Some(counts) = &self.delegate_counts {
            lines.push(format!(
                "Delegates: {} total ({} active, {} failed)",
                counts.total, counts.active, counts.failed
            ));
        }
        if !self.native_sessions.is_empty() {
            let rendered = self
                .native_sessions
                .iter()
                .map(|s| format!("{}:{} ({})", s.harness, s.session, s.role))
                .collect::<Vec<_>>()
                .join(", ");
            lines.push(format!("Native sessions (projected, advisory): {rendered}"));
        }
        lines.push(format!("Inspect: `{}`", self.drill_down_command));
        lines
    }
}

/// Output of one bounded T3 thread projection query.
#[derive(Clone, Debug)]
pub(crate) struct ThreadProjection {
    pub(crate) context: T3ThreadContext,
    pub(crate) native_sessions: BTreeSet<(String, String)>,
    pub(crate) delegate_sessions: BTreeSet<(String, String)>,
    pub(crate) truncated: bool,
}

/// Explicit failure causes for a local T3 thread projection query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ThreadProjectionError {
    NoStore { path: std::path::PathBuf },
    NoSqlite3,
    ThreadNotFound { thread_id: String },
    QueryFailed { message: String },
}

impl std::fmt::Display for ThreadProjectionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoStore { path } => write!(f, "no T3 store found at {}", path.display()),
            Self::NoSqlite3 => write!(f, "sqlite3 not found on PATH"),
            Self::ThreadNotFound { thread_id } => write!(f, "T3 thread not found: {thread_id}"),
            Self::QueryFailed { message } => write!(f, "T3 projection query failed: {message}"),
        }
    }
}

fn sanitize_projection_line(raw: &str) -> Option<String> {
    let cleaned = raw
        .split(|c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
        .flat_map(str::split_whitespace)
        .collect::<Vec<_>>()
        .join(" ");
    (!cleaned.is_empty()).then_some(cleaned)
}

fn parse_app_thread_link(raw: &str) -> Option<ParsedThreadRef> {
    let inner = strip_angle_brackets(raw);
    if !starts_with_ignore_ascii_case(inner, "t3-thread://") {
        return None;
    }
    let link = t3::parse_link(inner).ok()??;
    if link.thread_id.is_empty() || link.thread_id.chars().any(char::is_control) {
        return None;
    }
    if let Some(env_id) = link.environment_id.as_deref() {
        if !is_safe_t3_link_segment(env_id) {
            return None;
        }
        return Some(ParsedThreadRef {
            raw: format!("t3-thread://v2/{env_id}/{}", link.thread_id),
            environment_id: Some(env_id.to_owned()),
            thread_id: link.thread_id,
            from_shorthand: false,
        });
    }
    Some(ParsedThreadRef {
        raw: format!("t3-thread://v1/{}", link.thread_id),
        environment_id: None,
        thread_id: link.thread_id,
        from_shorthand: false,
    })
}

/// Resolve the current T3 `t3-thread://` session link using environment
/// variables and `userdata/environment-id` only (zero `sqlite3` reads).
pub(crate) fn current_t3_session_link(ctx_session_link: Option<&str>) -> Option<String> {
    if let Some(link) = ctx_session_link.and_then(parse_app_thread_link) {
        return Some(link.raw);
    }
    match t3_env_session_link() {
        T3EnvSessionLink::Resolved { link } => Some(link),
        T3EnvSessionLink::Absent | T3EnvSessionLink::UnknownEnvironment { .. } => None,
    }
}

/// Collect deduplicated stderr settle cues for recorded `t3-thread://...` links
/// on `states`.
///
/// Emits nothing when `json` is true or when `current_thread_id` is absent,
/// empty, or fails `is_safe_t3_link_segment`. Never queries `statev2.sqlite`.
pub(crate) fn collect_settle_cues(
    states: &[&ChangeState],
    json: bool,
    current_thread_id: Option<&str>,
    current_session_link: Option<&str>,
) -> Vec<String> {
    if json {
        return Vec::new();
    }
    let Some(current_thread_id) = current_thread_id.filter(|id| is_safe_t3_link_segment(id)) else {
        return Vec::new();
    };
    let canonical_current = current_session_link.and_then(parse_app_thread_link);
    let mut seen = BTreeSet::new();
    let mut cues = Vec::new();

    for state in states {
        let recorded = state.opened_session_link.as_deref().into_iter().chain(
            state
                .patchsets
                .iter()
                .filter_map(|ps| ps.session_link.as_deref()),
        );
        for raw in recorded {
            let Some(parsed) = parse_app_thread_link(raw) else {
                continue;
            };
            let link = crate::render::one_line(&parsed.raw);
            let is_same = canonical_current
                .as_ref()
                .is_some_and(|cur| cur.raw == link)
                || parsed.thread_id == current_thread_id;
            let cue = if is_same {
                "t3 thread linked (current thread); settle with t3_thread_organize if done"
                    .to_string()
            } else {
                format!("t3 thread linked: {link}; settle with t3_thread_organize if done")
            };
            if seen.insert(cue.clone()) {
                cues.push(cue);
            }
        }
    }

    cues
}

/// Emit stderr settle cues for recorded `t3-thread://...` links on closed or
/// landed changes when invoked inside a live T3 thread outside `--json` mode.
pub(crate) fn emit_settle_cues(states: &[&ChangeState], json: bool) {
    if json {
        return;
    }
    let Ok(current_thread_id) = std::env::var("T3CODE_THREAD_ID") else {
        return;
    };
    if !is_safe_t3_link_segment(&current_thread_id) {
        return;
    }
    let current_link = current_t3_session_link(None);
    for cue in collect_settle_cues(
        states,
        json,
        Some(&current_thread_id),
        current_link.as_deref(),
    ) {
        eprintln!("{cue}");
    }
}

/// Parse `--thread [<link>|t3:<id>]` strictly. Refuses bare IDs, malformed
/// links, and missing current thread context with a teaching message naming the
/// accepted forms (`t3-thread://v2/<env>/<thread>` or `t3:<id>`).
pub(crate) fn parse_thread_arg(
    raw: &str,
    ctx_session_link: Option<&str>,
) -> Result<ParsedThreadRef, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        if let Some(link) = ctx_session_link.and_then(parse_app_thread_link) {
            return Ok(link);
        }
        return match t3_env_session_link() {
            T3EnvSessionLink::Resolved { link } => parse_app_thread_link(&link).ok_or_else(|| {
                "invalid current T3 thread link; pass --thread t3-thread://v2/<env>/<thread> or --thread t3:<id>".to_string()
            }),
            T3EnvSessionLink::UnknownEnvironment { thread_id } => Err(format!(
                "T3CODE_THREAD_ID ({thread_id}) is set, but userdata/environment-id is missing or invalid; pass --thread t3-thread://v2/<env>/<thread> or --thread t3:<id>"
            )),
            T3EnvSessionLink::Absent => Err(
                "no current T3 thread link found; pass --thread t3-thread://v2/<env>/<thread> or --thread t3:<id>"
                    .to_string(),
            ),
        };
    }

    let inner = strip_angle_brackets(trimmed);
    if starts_with_ignore_ascii_case(inner, "t3-thread://") {
        return parse_app_thread_link(inner).ok_or_else(|| {
            format!(
                "invalid --thread link {inner:?}; pass t3-thread://v2/<env>/<thread> or t3:<id> (t3-thread://v1/<thread> is also accepted)"
            )
        });
    }
    if let Some(rest) = inner.strip_prefix("t3:").or_else(|| {
        inner
            .get(..3)
            .filter(|prefix| prefix.eq_ignore_ascii_case("t3:"))
            .map(|_| &inner[3..])
    }) {
        let id = rest.trim();
        if id.is_empty() || id.chars().any(char::is_control) {
            return Err(format!(
                "invalid --thread shorthand {inner:?}; pass t3-thread://v2/<env>/<thread> or t3:<id>"
            ));
        }
        return Ok(ParsedThreadRef {
            raw: format!("t3:{id}"),
            environment_id: None,
            thread_id: id.to_owned(),
            from_shorthand: true,
        });
    }
    Err(format!(
        "invalid --thread value {inner:?}: bare IDs are refused; pass t3-thread://v2/<env>/<thread> or t3:<id> (t3-thread://v1/<thread> is also accepted)"
    ))
}

/// Pure exact string comparison for bare `arc catchup` `[this thread]` marking.
pub(crate) fn exact_session_link_matches(recorded: &str, current_link: &str) -> bool {
    strip_angle_brackets(recorded) == current_link
}

/// Match a recorded `session_link` against a requested `ParsedThreadRef`.
///
/// Uses strict exact link equality when the requested environment does not
/// match the local store; uses parsed thread ID equality (guarding against
/// mismatched `v2` environment IDs) when environments match.
pub(crate) fn session_link_matches_thread(
    recorded: &str,
    target: &ParsedThreadRef,
    local_env: Option<&str>,
    env_matches_local: bool,
) -> bool {
    let trimmed = strip_angle_brackets(recorded);
    if trimmed == target.raw {
        return true;
    }
    if !env_matches_local {
        return false;
    }
    parse_t3_session_link(trimmed, local_env).is_some_and(|tid| tid == target.thread_id)
}

/// Match a declared `PatchsetAdded.thread` against a requested `ParsedThreadRef`.
pub(crate) fn external_thread_matches(
    thread: &ExternalThreadRef,
    target: &ParsedThreadRef,
    local_env: Option<&str>,
    env_matches_local: bool,
) -> bool {
    if !thread.scheme.eq_ignore_ascii_case("t3") {
        return false;
    }
    let id = strip_angle_brackets(&thread.id);
    if id == target.raw {
        return true;
    }
    if !env_matches_local {
        return false;
    }
    parse_t3_external_thread(thread, local_env).is_some_and(|tid| tid == target.thread_id)
}

/// Decide whether `arc catchup --thread` should query the local T3 store,
/// restrict matching to exact link equality, or refuse explicitly.
pub(crate) fn resolve_store_for_thread(
    target: &ParsedThreadRef,
    with_delegates: bool,
) -> ThreadStorePlan {
    let candidate = store_candidate();
    let local_env = candidate.as_ref().and_then(T3Store::environment_id);
    let store_exists = candidate.as_ref().is_some_and(T3Store::exists);

    if let Some(target_env) = target.environment_id.as_deref() {
        match local_env.as_deref() {
            Some(local) if local == target_env => match candidate {
                Some(store) if store.exists() => ThreadStorePlan::Local { store, local_env },
                Some(store) if with_delegates => ThreadStorePlan::Refuse(format!(
                    "no T3 store found at {}",
                    store.database().display()
                )),
                _ => ThreadStorePlan::RemoteExactOnly { local_env },
            },
            Some(local) => {
                if with_delegates {
                    ThreadStorePlan::Refuse(format!(
                        "environment mismatch: requested thread environment {target_env} differs from local T3 store environment {local}"
                    ))
                } else {
                    ThreadStorePlan::RemoteExactOnly { local_env }
                }
            }
            None => {
                if with_delegates {
                    if !store_exists {
                        let path = candidate
                            .map(|s| s.database().display().to_string())
                            .unwrap_or_else(|| "<T3CODE_HOME>/userdata/statev2.sqlite".to_string());
                        ThreadStorePlan::Refuse(format!("no T3 store found at {path}"))
                    } else {
                        ThreadStorePlan::Refuse(format!(
                            "environment mismatch: local T3 store has no environment-id to verify requested environment {target_env}"
                        ))
                    }
                } else {
                    ThreadStorePlan::RemoteExactOnly { local_env: None }
                }
            }
        }
    } else if target.from_shorthand {
        match candidate {
            Some(store) if store.exists() => ThreadStorePlan::Local { store, local_env },
            Some(store) => ThreadStorePlan::Refuse(format!(
                "no T3 store found at {}",
                store.database().display()
            )),
            None => ThreadStorePlan::Refuse(
                "no T3 store found: T3CODE_HOME and HOME are unset".to_string(),
            ),
        }
    } else {
        // `t3-thread://v1/<id>`
        match candidate {
            Some(store) if store.exists() => ThreadStorePlan::Local { store, local_env },
            Some(store) if with_delegates => ThreadStorePlan::Refuse(format!(
                "no T3 store found at {}",
                store.database().display()
            )),
            None if with_delegates => ThreadStorePlan::Refuse(
                "no T3 store found: T3CODE_HOME and HOME are unset".to_string(),
            ),
            _ => ThreadStorePlan::NoLocalStoreExactOnly,
        }
    }
}

fn driver_to_harness(driver: &str) -> Option<&'static str> {
    match driver {
        "antigravity" => Some("antigravity"),
        "codex" => Some("codex"),
        "claudeAgent" => Some("claude"),
        "pi" => Some("pi"),
        "opencode" => Some("opencode"),
        _ => None,
    }
}

fn normalize_provider_native_id(harness: &str, raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if harness == "pi" {
        if let Some(file) = std::path::Path::new(trimmed)
            .file_name()
            .and_then(|name| name.to_str())
        {
            if let Some(stem) = file.strip_suffix(".jsonl") {
                if let Some((_, id)) = stem.rsplit_once('_') {
                    if !id.is_empty() {
                        return Some(id.to_owned());
                    }
                }
            }
        }
    }
    Some(trimmed.to_owned())
}

fn parse_native_pair_array(value: &serde_json::Value) -> BTreeSet<(String, String)> {
    let mut pairs = BTreeSet::new();
    let Some(items) = value.as_array() else {
        return pairs;
    };
    for item in items {
        let (Some(driver), Some(raw_native)) = (item["driver"].as_str(), item["native"].as_str())
        else {
            continue;
        };
        let Some(harness) = driver_to_harness(driver) else {
            continue;
        };
        if let Some(native_id) = normalize_provider_native_id(harness, raw_native) {
            pairs.insert((harness.to_owned(), native_id));
        }
    }
    pairs
}

fn parse_delegate_counts_array(value: &serde_json::Value) -> T3DelegateCounts {
    let mut counts = T3DelegateCounts::default();
    let Some(items) = value.as_array() else {
        return counts;
    };
    for item in items {
        let n = item["count"].as_u64().unwrap_or(0) as usize;
        if n == 0 {
            continue;
        }
        counts.total += n;
        let status = item["status"].as_str().unwrap_or_default();
        if status.eq_ignore_ascii_case("running")
            || status.eq_ignore_ascii_case("queued")
            || status.eq_ignore_ascii_case("pending")
            || status.eq_ignore_ascii_case("waiting")
        {
            counts.active += n;
        } else if status.eq_ignore_ascii_case("failed")
            || status.eq_ignore_ascii_case("interrupted")
            || status.eq_ignore_ascii_case("error")
        {
            counts.failed += n;
        }
    }
    counts
}

fn format_thread_link(thread_id: &str, environment_id: Option<&str>) -> String {
    match environment_id {
        Some(env_id) => format!("t3-thread://v2/{env_id}/{thread_id}"),
        None => format!("t3-thread://v1/{thread_id}"),
    }
}

fn run_sqlite_json_bounded(
    database: &std::path::Path,
    sql: &str,
    max_bytes: u64,
    timeout: std::time::Duration,
) -> Result<Vec<serde_json::Value>, ThreadProjectionError> {
    use std::io::Read;
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    let timeout_cmd = format!(".timeout {SQLITE_BUSY_TIMEOUT_MS}");
    #[allow(
        clippy::disallowed_methods,
        reason = "sqlite3 reads the local T3 projection read-only with fixed flags, not project code."
    )]
    let mut child = match crate::child_command::command("sqlite3")
        .args(["-readonly", "-batch", "-init", "/dev/null", "-cmd"])
        .arg(&timeout_cmd)
        .arg("-json")
        .arg(database)
        .arg(sql)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(ThreadProjectionError::NoSqlite3);
        }
        Err(error) => {
            return Err(ThreadProjectionError::QueryFailed {
                message: error.to_string(),
            });
        }
    };
    let stdout_handle = child.stdout.take().map(|pipe| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let res = pipe.take(max_bytes + 1).read_to_end(&mut buf);
            res.map(|_| buf)
        })
    });
    let stderr_handle = child.stderr.take().map(|pipe| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = pipe.take(MAX_SQLITE_STDERR_BYTES).read_to_end(&mut buf);
            buf
        })
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    let _ = stdout_handle.and_then(|h| h.join().ok());
                    let _ = stderr_handle.and_then(|h| h.join().ok());
                    return Err(ThreadProjectionError::QueryFailed {
                        message: format!("sqlite3 timed out after {}ms", timeout.as_millis()),
                    });
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = stdout_handle.and_then(|h| h.join().ok());
                let _ = stderr_handle.and_then(|h| h.join().ok());
                return Err(ThreadProjectionError::QueryFailed {
                    message: error.to_string(),
                });
            }
        }
    };

    let stdout = match stdout_handle {
        Some(handle) => match handle.join() {
            Ok(Ok(buf)) => buf,
            Ok(Err(error)) => {
                let _ = stderr_handle.and_then(|h| h.join().ok());
                return Err(ThreadProjectionError::QueryFailed {
                    message: error.to_string(),
                });
            }
            Err(_) => {
                let _ = stderr_handle.and_then(|h| h.join().ok());
                return Err(ThreadProjectionError::QueryFailed {
                    message: "sqlite3 stdout reader panicked".to_string(),
                });
            }
        },
        None => Vec::new(),
    };
    let stderr = stderr_handle
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default();

    if stdout.len() as u64 > max_bytes {
        return Err(ThreadProjectionError::QueryFailed {
            message: format!("response exceeded {max_bytes} bytes"),
        });
    }
    if !status.success() {
        let msg = String::from_utf8_lossy(&stderr);
        let first = msg.lines().next().unwrap_or_default().trim();
        return Err(ThreadProjectionError::QueryFailed {
            message: if first.is_empty() {
                format!("sqlite3 exited with {status}")
            } else {
                first.to_owned()
            },
        });
    }
    if stdout.iter().all(u8::is_ascii_whitespace) {
        return Ok(Vec::new());
    }
    serde_json::from_slice(&stdout).map_err(|error| ThreadProjectionError::QueryFailed {
        message: format!("invalid JSON from sqlite3: {error}"),
    })
}

fn run_sqlite_json_once(
    database: &std::path::Path,
    sql: &str,
) -> Result<Vec<serde_json::Value>, ThreadProjectionError> {
    run_sqlite_json_bounded(
        database,
        sql,
        MAX_THREAD_PROJECTION_BYTES,
        SQLITE_QUERY_TIMEOUT,
    )
}

fn build_thread_projection_sql(
    tid_sql: &str,
    include_subagents: bool,
    with_delegates: bool,
) -> String {
    let provider_probe_limit = MAX_THREAD_PROVIDERS + 1;
    let delegate_probe_limit = MAX_DELEGATE_PROVIDERS + 1;
    let delegate_counts_col = if include_subagents {
        format!(
            ", (SELECT json_group_array(json_object('status', status, 'count', n)) \
                FROM (SELECT status, COUNT(*) AS n \
                      FROM orchestration_v2_projection_subagents \
                      WHERE thread_id = {tid_sql} \
                      GROUP BY status \
                      ORDER BY status)) AS delegate_counts"
        )
    } else {
        String::new()
    };
    let delegate_providers_col = if include_subagents && with_delegates {
        format!(
            ", (SELECT json_group_array(json_object('driver', driver, 'native', native)) \
                FROM (SELECT \
                        CASE WHEN json_valid(cp.payload_json) THEN json_extract(cp.payload_json, '$.nativeThreadRef.driver') END AS driver, \
                        CASE WHEN json_valid(cp.payload_json) THEN json_extract(cp.payload_json, '$.nativeThreadRef.nativeId') END AS native \
                      FROM orchestration_v2_projection_subagents AS s \
                      JOIN orchestration_v2_projection_provider_threads AS cp \
                        ON cp.thread_id = s.child_thread_id \
                      WHERE s.thread_id = {tid_sql} \
                        AND s.child_thread_id IS NOT NULL \
                        AND s.child_thread_id != {tid_sql} \
                      ORDER BY cp.last_run_ordinal DESC, cp.provider_thread_id \
                      LIMIT {delegate_probe_limit})) AS delegate_providers"
        )
    } else {
        String::new()
    };
    format!(
        "SELECT \
           (SELECT json_object( \
              'title', t.title, \
              'branch', CASE WHEN json_valid(t.payload_json) THEN coalesce( \
                CASE WHEN json_type(t.payload_json, '$.branch') = 'text' THEN json_extract(t.payload_json, '$.branch') END, \
                CASE WHEN json_type(t.payload_json, '$.gitBranch') = 'text' THEN json_extract(t.payload_json, '$.gitBranch') END, \
                CASE WHEN json_type(t.payload_json, '$.git.branch') = 'text' THEN json_extract(t.payload_json, '$.git.branch') END \
              ) END, \
              'worktree_path', CASE WHEN json_valid(t.payload_json) THEN coalesce( \
                CASE WHEN json_type(t.payload_json, '$.worktreePath') = 'text' THEN json_extract(t.payload_json, '$.worktreePath') END, \
                CASE WHEN json_type(t.payload_json, '$.worktree_path') = 'text' THEN json_extract(t.payload_json, '$.worktree_path') END, \
                CASE WHEN json_type(t.payload_json, '$.worktree') = 'text' THEN json_extract(t.payload_json, '$.worktree') END \
              ) END \
            ) FROM orchestration_v2_projection_threads AS t WHERE t.thread_id = {tid_sql}) AS thread, \
           (SELECT json_group_array(json_object('driver', driver, 'native', native)) \
            FROM (SELECT \
                    CASE WHEN json_valid(payload_json) THEN json_extract(payload_json, '$.nativeThreadRef.driver') END AS driver, \
                    CASE WHEN json_valid(payload_json) THEN json_extract(payload_json, '$.nativeThreadRef.nativeId') END AS native \
                  FROM orchestration_v2_projection_provider_threads \
                  WHERE thread_id = {tid_sql} \
                  ORDER BY last_run_ordinal DESC, provider_thread_id \
                  LIMIT {provider_probe_limit})) AS providers\
           {delegate_counts_col}{delegate_providers_col}"
    )
}

/// Run ONE bounded read-only SQLite query fetching thread metadata, delegate
/// counts, native `(harness, session)` pairs, and (when `with_delegates` is
/// set) child delegate threads' native `(harness, session)` pairs.
pub(crate) fn query_thread_projection(
    store: &T3Store,
    thread_id: &str,
    with_delegates: bool,
) -> Result<ThreadProjection, ThreadProjectionError> {
    if !store.exists() {
        return Err(ThreadProjectionError::NoStore {
            path: store.database(),
        });
    }
    let tid_sql =
        t3::sql_literal(thread_id).map_err(|error| ThreadProjectionError::QueryFailed {
            message: error.to_string(),
        })?;
    crate::perf::count("t3_advisory_reads", 1);
    let sql = build_thread_projection_sql(&tid_sql, true, with_delegates);
    let (rows, had_subagents) = match run_sqlite_json_once(&store.database(), &sql) {
        Ok(rows) => (rows, true),
        Err(ThreadProjectionError::QueryFailed { message })
            if !with_delegates
                && message.contains("no such table: orchestration_v2_projection_subagents") =>
        {
            crate::perf::count("t3_advisory_reads", 1);
            let fallback_sql = build_thread_projection_sql(&tid_sql, false, false);
            (
                run_sqlite_json_once(&store.database(), &fallback_sql)?,
                false,
            )
        }
        Err(error) => return Err(error),
    };
    let Some(row) = rows.first() else {
        return Err(ThreadProjectionError::ThreadNotFound {
            thread_id: thread_id.to_owned(),
        });
    };
    let thread_val = match row["thread"].as_str() {
        Some(raw) => serde_json::from_str::<serde_json::Value>(raw).map_err(|error| {
            ThreadProjectionError::QueryFailed {
                message: format!("invalid thread column JSON: {error}"),
            }
        })?,
        None => {
            return Err(ThreadProjectionError::ThreadNotFound {
                thread_id: thread_id.to_owned(),
            });
        }
    };
    let env_id = store.environment_id();
    let link = format_thread_link(thread_id, env_id.as_deref());
    let title = thread_val["title"]
        .as_str()
        .and_then(sanitize_projection_line);
    let branch = thread_val["branch"]
        .as_str()
        .and_then(sanitize_projection_line);
    let worktree_path = thread_val["worktree_path"]
        .as_str()
        .and_then(sanitize_projection_line);

    let mut truncated = false;
    let native_sessions = row["providers"]
        .as_str()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
        .map(|val| {
            if let Some(items) = val.as_array() {
                if items.len() > MAX_THREAD_PROVIDERS {
                    truncated = true;
                    return parse_native_pair_array(&serde_json::Value::Array(
                        items[..MAX_THREAD_PROVIDERS].to_vec(),
                    ));
                }
            }
            parse_native_pair_array(&val)
        })
        .unwrap_or_default();

    let delegate_counts = if had_subagents {
        Some(
            row["delegate_counts"]
                .as_str()
                .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
                .map(|val| parse_delegate_counts_array(&val))
                .unwrap_or_default(),
        )
    } else {
        None
    };

    let delegate_sessions = if with_delegates && had_subagents {
        row["delegate_providers"]
            .as_str()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
            .map(|val| {
                if let Some(items) = val.as_array() {
                    if items.len() > MAX_DELEGATE_PROVIDERS {
                        truncated = true;
                        return parse_native_pair_array(&serde_json::Value::Array(
                            items[..MAX_DELEGATE_PROVIDERS].to_vec(),
                        ));
                    }
                }
                parse_native_pair_array(&val)
            })
            .unwrap_or_default()
    } else {
        BTreeSet::new()
    };

    let mut projected_roles: BTreeMap<(String, String), &'static str> = BTreeMap::new();
    for pair in &native_sessions {
        projected_roles.insert(pair.clone(), "thread");
    }
    if with_delegates {
        for pair in &delegate_sessions {
            projected_roles.entry(pair.clone()).or_insert("delegate");
        }
    }
    let context_native_sessions: Vec<T3NativeSession> = projected_roles
        .into_iter()
        .map(|((harness, session), role)| T3NativeSession {
            harness,
            session,
            role,
        })
        .collect();

    Ok(ThreadProjection {
        context: T3ThreadContext {
            basis: EXCHANGE_BASIS,
            authoritative: false,
            thread_id: thread_id.to_owned(),
            environment_id: env_id,
            drill_down_command: format!("tapes exchange --delegates {link}"),
            link,
            title,
            branch,
            worktree_path,
            delegate_counts,
            native_sessions: context_native_sessions,
        },
        native_sessions,
        delegate_sessions,
        truncated,
    })
}

/// Advisory non-authoritative T3 thread context lookup for `arc catchup --session`
/// and `arc rescue --session`. Returns `None` silently when absent or unreadable.
pub(crate) fn rescue_thread_context(
    harness: Option<&str>,
    session: &str,
    session_links: &[String],
    known_thread_id: Option<&str>,
) -> Option<T3ThreadContext> {
    let store = discover_store()?;
    let store_env = store.environment_id();
    let thread_id = known_thread_id
        .map(str::to_owned)
        .or_else(|| {
            session_links
                .iter()
                .rev()
                .find_map(|link| parse_t3_session_link(link, store_env.as_deref()))
        })
        .or_else(|| match harness {
            Some(h) => lookup_thread_for_native(&store, h, session),
            None => T3_DRIVER_HARNESSES
                .iter()
                .find_map(|h| lookup_thread_for_native(&store, h, session)),
        })?;
    query_thread_projection(&store, &thread_id, false)
        .ok()
        .map(|proj| proj.context)
}

// ---------------------------------------------------------------------------
// Explicit T3 delegate bind resolver and unbound-delegate advisories (W3.2)
// ---------------------------------------------------------------------------

const MAX_BIND_QUERY_BYTES: u64 = 8 * 1024 * 1024;
const MAX_BIND_PROVIDER_THREADS: usize = 64;

/// Return whether a local T3 SQLite projection exists without spawning any
/// subprocess. Used by advisory readers to skip extra ledger reads outside T3.
pub(crate) fn has_store() -> bool {
    discover_store().is_some()
}

/// Native identity and canonical handle resolved from a local T3 child thread
/// link for `arc run bind <dispatch> --t3 <link>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResolvedT3Bind {
    pub(crate) harness: String,
    pub(crate) session: String,
    pub(crate) handle: Option<String>,
    pub(crate) parent_session: Option<String>,
    pub(crate) forked_from: Option<String>,
}

/// Non-authoritative advisory view of one unbound T3 host delegate for cost
/// and `arc run list` surfaces (`basis: "t3-projection"`, `authoritative: false`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct UnmeasuredT3Delegate {
    pub(crate) basis: &'static str,
    pub(crate) authoritative: bool,
    pub(crate) thread_id: String,
    pub(crate) subagent_id: String,
    pub(crate) status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) driver: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) child_thread_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) child_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) child_link: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) child_native_sessions: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) change_id: Option<String>,
    pub(crate) bind_hint: String,
}

impl UnmeasuredT3Delegate {
    /// Concise single-line label with bind command for text surfaces.
    pub(crate) fn text_line(&self) -> String {
        let driver = self.driver.as_deref().unwrap_or("unknown");
        let title = self
            .child_title
            .as_deref()
            .filter(|t| !t.trim().is_empty())
            .map(|t| format!(" \"{t}\""))
            .unwrap_or_default();
        let locator = self
            .child_link
            .as_deref()
            .or(self.child_thread_id.as_deref())
            .unwrap_or(self.subagent_id.as_str());
        format!(
            "{} {driver}{title} ({locator}): bind with `{}`",
            self.status, self.bind_hint
        )
    }
}

/// Compact non-authoritative summary of unbound T3 host delegates for an
/// in-flight `arc progress` item.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct ProgressT3Delegates {
    pub(crate) basis: &'static str,
    pub(crate) authoritative: bool,
    pub(crate) thread_id: String,
    pub(crate) unbound_count: usize,
    pub(crate) active_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) bind_hint: Option<String>,
}

struct ParsedT3BindLink {
    env: Option<String>,
    child_thread_id: String,
}

fn is_canonical_t3_segment(seg: &str) -> bool {
    !seg.is_empty()
        && !matches!(seg, "." | "..")
        && !seg.chars().any(|c| {
            matches!(c, '/' | '\\' | '~' | '<' | '>' | '\'' | '"')
                || c.is_whitespace()
                || c.is_control()
        })
}

fn t3_harness_of(driver: &str) -> Option<&'static str> {
    match driver {
        "antigravity" => Some("antigravity"),
        "codex" => Some("codex"),
        "claudeAgent" => Some("claude"),
        "pi" => Some("pi"),
        "opencode" => Some("opencode"),
        _ => None,
    }
}

fn normalize_t3_native_id(harness: &str, raw: &str) -> String {
    if harness == "pi" {
        let base = raw.rsplit(['/', '\\']).next().unwrap_or(raw);
        if let Some(stem) = base.strip_suffix(".jsonl") {
            if let Some((_, id)) = stem.rsplit_once('_') {
                if !id.is_empty() {
                    return id.to_owned();
                }
            }
        }
    }
    raw.to_owned()
}

fn parse_t3_bind_link(raw: &str) -> anyhow::Result<ParsedT3BindLink> {
    let inner = strip_angle_brackets(raw);
    if let Some(rest) = inner
        .get(.."t3-thread://".len())
        .filter(|head| head.eq_ignore_ascii_case("t3-thread://"))
        .map(|_| &inner["t3-thread://".len()..])
    {
        if rest.starts_with("v1/") {
            anyhow::bail!(
                "invalid --t3 link: expected t3-thread://v2/<env>/<child> or t3:<child>; env-less v1 links are not accepted"
            );
        }
        let Some(after_v2) = rest.strip_prefix("v2/") else {
            anyhow::bail!("invalid --t3 link: expected t3-thread://v2/<env>/<child> or t3:<child>");
        };
        let Some((env, child)) = after_v2.split_once('/') else {
            anyhow::bail!("invalid --t3 link: expected t3-thread://v2/<env>/<child> or t3:<child>");
        };
        if !is_canonical_t3_segment(env) || !is_canonical_t3_segment(child) {
            anyhow::bail!(
                "invalid --t3 link: environment and child thread segments must be non-empty safe identifiers"
            );
        }
        return Ok(ParsedT3BindLink {
            env: Some(env.to_owned()),
            child_thread_id: child.to_owned(),
        });
    }
    if let Some(child) = inner
        .get(.."t3:".len())
        .filter(|head| head.eq_ignore_ascii_case("t3:"))
        .map(|_| &inner["t3:".len()..])
    {
        if !is_canonical_t3_segment(child) {
            anyhow::bail!("invalid --t3 link: child thread id must be a non-empty safe identifier");
        }
        return Ok(ParsedT3BindLink {
            env: None,
            child_thread_id: child.to_owned(),
        });
    }
    anyhow::bail!(
        "invalid --t3 link: expected t3-thread://v2/<env>/<child> or t3:<child>; bare thread ids are not accepted"
    )
}

fn portable_optional_session(value: Option<&str>, harness: &str) -> Option<String> {
    let raw = value?.trim();
    if raw.is_empty() {
        return None;
    }
    let normalized = normalize_t3_native_id(harness, raw);
    (crate::model::portable_cost_metadata(&normalized)
        && !normalized.chars().any(char::is_whitespace)
        && !crate::coordinate::is_placeholder(&normalized))
    .then_some(normalized)
}

fn query_t3_sqlite_readonly(
    database: &std::path::Path,
    sql: &str,
    bound: u64,
) -> anyhow::Result<Vec<serde_json::Value>> {
    match run_sqlite_json_bounded(database, sql, bound, SQLITE_QUERY_TIMEOUT) {
        Ok(rows) => Ok(rows),
        Err(ThreadProjectionError::NoSqlite3) => {
            anyhow::bail!("sqlite3 is missing from PATH; cannot read T3 store")
        }
        Err(ThreadProjectionError::QueryFailed { message }) => {
            anyhow::bail!("cannot read T3 store: {message}")
        }
        Err(other) => anyhow::bail!("{other}"),
    }
}

fn build_t3_bind_sql(id_sql: &str, include_subagents: bool) -> String {
    let provider_probe_limit = MAX_BIND_PROVIDER_THREADS + 1;
    let subagent_col = if include_subagents {
        format!(
            ", (SELECT json_object(\
              'parent_thread_id', s.thread_id, \
              'origin', s.origin, \
              'driver', s.driver, \
              'parent_driver', CASE WHEN json_valid(ppt.payload_json) THEN json_extract(ppt.payload_json, '$.nativeThreadRef.driver') END, \
              'parent_native_id', CASE WHEN json_valid(ppt.payload_json) THEN json_extract(ppt.payload_json, '$.nativeThreadRef.nativeId') END\
            ) FROM orchestration_v2_projection_subagents AS s \
            LEFT JOIN orchestration_v2_projection_threads AS pt ON pt.thread_id = s.thread_id \
            LEFT JOIN orchestration_v2_projection_provider_threads AS ppt \
              ON ppt.thread_id = s.thread_id \
              AND ppt.provider_thread_id = coalesce(s.provider_thread_id, pt.active_provider_thread_id) \
            WHERE s.child_thread_id = {id_sql} \
            ORDER BY s.updated_at DESC \
            LIMIT 1) AS subagent"
        )
    } else {
        ", NULL AS subagent".to_string()
    };
    format!(
        "SELECT \
         (SELECT json_object(\
           'title', title, \
           'active', active_provider_thread_id, \
           'deleted', deleted_at IS NOT NULL, \
           'forked_from', CASE WHEN json_valid(payload_json) THEN coalesce(\
             json_extract(payload_json, '$.forkedFrom.nativeId'), \
             json_extract(payload_json, '$.forkedFromSessionId'), \
             json_extract(payload_json, '$.forked_from')\
           ) END, \
           'forked_from_driver', CASE WHEN json_valid(payload_json) THEN json_extract(payload_json, '$.forkedFrom.driver') END\
         ) FROM orchestration_v2_projection_threads WHERE thread_id = {id_sql}) AS thread, \
         (SELECT json_group_array(json_object(\
           'provider_thread_id', provider_thread_id, \
           'last_run_ordinal', last_run_ordinal, \
           'driver', CASE WHEN json_valid(payload_json) THEN json_extract(payload_json, '$.nativeThreadRef.driver') END, \
           'native_id', CASE WHEN json_valid(payload_json) THEN json_extract(payload_json, '$.nativeThreadRef.nativeId') END\
         )) FROM (\
           SELECT provider_thread_id, last_run_ordinal, payload_json \
           FROM orchestration_v2_projection_provider_threads \
           WHERE thread_id = {id_sql} \
           ORDER BY last_run_ordinal DESC, provider_thread_id \
           LIMIT {provider_probe_limit}\
         )) AS providers\
         {subagent_col}"
    )
}

fn embedded_json(
    row: &serde_json::Value,
    column: &str,
) -> anyhow::Result<Option<serde_json::Value>> {
    row[column]
        .as_str()
        .map(|cell| {
            serde_json::from_str(cell)
                .map_err(|_| anyhow::anyhow!("T3 store returned invalid JSON in {column} column"))
        })
        .transpose()
}

/// Resolve a T3 child thread link (`t3-thread://v2/<env>/<child>` or
/// `t3:<child>`) to its native `(harness, session)` identity and canonical
/// `t3-thread://v2/...` handle via a single read-only query against `T3Store`.
///
/// Refuses explicitly when no T3 store exists, `sqlite3` is missing, the
/// environment ID mismatches, the child thread is absent, the native session
/// is unprojected or unsupported, or multiple distinct native sessions match.
pub(crate) fn resolve_t3_child_for_bind(raw_link: &str) -> anyhow::Result<ResolvedT3Bind> {
    let parsed = parse_t3_bind_link(raw_link)?;
    let store = store_candidate().ok_or_else(|| {
        anyhow::anyhow!(
            "no T3 store exists (missing home directory); set T3CODE_HOME to locate userdata/statev2.sqlite"
        )
    })?;
    if !store.exists() {
        anyhow::bail!(
            "no T3 store exists (missing userdata/statev2.sqlite); T3CODE_HOME names its base directory"
        );
    }
    let store_env = store.environment_id();
    let canonical_handle = match parsed.env.as_deref() {
        Some(link_env) => match store_env.as_deref() {
            Some(env) if env == link_env => {
                Some(format!("t3-thread://v2/{env}/{}", parsed.child_thread_id))
            }
            Some(env) => {
                anyhow::bail!(
                    "T3 environment mismatch: link names {link_env}, local T3 store serves {env}"
                );
            }
            None => {
                anyhow::bail!(
                    "T3 environment mismatch: link names {link_env}, but local T3 store has no userdata/environment-id"
                );
            }
        },
        None => store_env
            .as_deref()
            .filter(|env| is_canonical_t3_segment(env))
            .map(|env| format!("t3-thread://v2/{env}/{}", parsed.child_thread_id)),
    };

    let id_sql = t3::sql_literal(&parsed.child_thread_id)?;
    let sql = build_t3_bind_sql(&id_sql, true);

    crate::perf::count("t3_advisory_reads", 1);
    let rows = match query_t3_sqlite_readonly(&store.database(), &sql, MAX_BIND_QUERY_BYTES) {
        Ok(rows) => rows,
        Err(error)
            if error
                .to_string()
                .contains("no such table: orchestration_v2_projection_subagents") =>
        {
            crate::perf::count("t3_advisory_reads", 1);
            let fallback_sql = build_t3_bind_sql(&id_sql, false);
            query_t3_sqlite_readonly(&store.database(), &fallback_sql, MAX_BIND_QUERY_BYTES)?
        }
        Err(error) => return Err(error),
    };
    let row = rows.first().ok_or_else(|| {
        anyhow::anyhow!(
            "T3 store returned no row for child thread {}",
            parsed.child_thread_id
        )
    })?;

    let thread = embedded_json(row, "thread")?;
    let subagent = embedded_json(row, "subagent")?;
    if thread.is_none() && subagent.is_none() {
        anyhow::bail!(
            "T3 child thread {} not found in local T3 store",
            parsed.child_thread_id
        );
    }

    let providers = embedded_json(row, "providers")?
        .and_then(|value| value.as_array().cloned())
        .unwrap_or_default();
    if providers.len() > MAX_BIND_PROVIDER_THREADS {
        anyhow::bail!(
            "T3 child thread {} exceeds {MAX_BIND_PROVIDER_THREADS} projected provider threads; cannot determine a unique native session",
            parsed.child_thread_id
        );
    }
    let mut distinct_sessions = BTreeSet::<(String, String)>::new();
    let mut unsupported_drivers = BTreeSet::<String>::new();
    for entry in &providers {
        let Some(driver) = entry["driver"].as_str().filter(|s| !s.trim().is_empty()) else {
            continue;
        };
        let Some(raw_native) = entry["native_id"].as_str().filter(|s| !s.trim().is_empty()) else {
            continue;
        };
        match t3_harness_of(driver) {
            Some(harness) => {
                let normalized = normalize_t3_native_id(harness, raw_native.trim());
                if !normalized.is_empty() {
                    distinct_sessions.insert((harness.to_owned(), normalized));
                }
            }
            None => {
                unsupported_drivers.insert(driver.to_owned());
            }
        }
    }

    if distinct_sessions.is_empty() {
        if !unsupported_drivers.is_empty() {
            let list = unsupported_drivers
                .into_iter()
                .collect::<Vec<_>>()
                .join(", ");
            anyhow::bail!(
                "T3 child thread {} has no supported native session projected (unsupported driver: {list})",
                parsed.child_thread_id
            );
        }
        anyhow::bail!(
            "T3 child thread {} has no native session projected yet",
            parsed.child_thread_id
        );
    }
    if distinct_sessions.len() > 1 {
        let list = distinct_sessions
            .iter()
            .map(|(h, s)| format!("{h}:{s}"))
            .collect::<Vec<_>>()
            .join(", ");
        anyhow::bail!(
            "T3 child thread {} is ambiguous: {} distinct native sessions projected ({list})",
            parsed.child_thread_id,
            distinct_sessions.len()
        );
    }

    let (harness, session) = distinct_sessions.into_iter().next().unwrap();
    if !crate::model::portable_cost_metadata(&session) || session.chars().any(char::is_whitespace) {
        anyhow::bail!(
            "T3 child thread {} resolved to a nonportable native session id",
            parsed.child_thread_id
        );
    }

    let parent_session = subagent.as_ref().and_then(|sub| {
        if sub["origin"].as_str() != Some("provider_native") {
            return None;
        }
        let parent_driver = sub["parent_driver"].as_str()?;
        if t3_harness_of(parent_driver) != Some(harness.as_str()) {
            return None;
        }
        portable_optional_session(sub["parent_native_id"].as_str(), &harness)
            .filter(|parent| parent != &session)
    });

    let forked_from = thread.as_ref().and_then(|t| {
        if let Some(driver) = t["forked_from_driver"].as_str() {
            if t3_harness_of(driver) != Some(harness.as_str()) {
                return None;
            }
        }
        portable_optional_session(t["forked_from"].as_str(), &harness)
            .filter(|origin| origin != &session)
    });

    Ok(ResolvedT3Bind {
        harness,
        session,
        handle: canonical_handle,
        parent_session,
        forked_from,
    })
}

fn delegate_child_native_pairs(delegate: &ExchangeDelegate) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    for ns in &delegate.child_native_sessions {
        let Some(raw_id) = ns.native_id.as_deref().filter(|s| !s.trim().is_empty()) else {
            continue;
        };
        let harness = ns
            .harness
            .as_deref()
            .or_else(|| ns.driver.as_deref().and_then(t3_harness_of));
        let Some(harness) = harness else {
            continue;
        };
        let normalized = normalize_t3_native_id(harness, raw_id.trim());
        if !normalized.is_empty() {
            let pair = (harness.to_owned(), normalized);
            if !pairs.contains(&pair) {
                pairs.push(pair);
            }
        }
    }
    pairs
}

fn delegate_is_covered(
    delegate: &ExchangeDelegate,
    store_env: Option<&str>,
    child_pairs: &[(String, String)],
    bound_sessions: &BTreeSet<(String, String)>,
    bound_handles: &BTreeSet<String>,
    participant_sessions: &BTreeSet<(String, String)>,
) -> bool {
    if let Some(link) = delegate.child_link.as_deref() {
        if bound_handles.contains(link) {
            return true;
        }
    }
    if let (Some(cid), Some(env)) = (delegate.child_thread_id.as_deref(), store_env) {
        if bound_handles.contains(&format!("t3-thread://v2/{env}/{cid}")) {
            return true;
        }
    }
    child_pairs
        .iter()
        .any(|pair| bound_sessions.contains(pair) || participant_sessions.contains(pair))
}

fn delegate_bind_hint(
    delegate: &ExchangeDelegate,
    store_env: Option<&str>,
    unbound_dispatch_id: Option<&str>,
) -> String {
    let dispatch = unbound_dispatch_id.unwrap_or("<dispatch>");
    let link = delegate
        .child_link
        .as_deref()
        .map(str::to_owned)
        .or_else(|| {
            delegate
                .child_thread_id
                .as_deref()
                .map(|cid| match store_env {
                    Some(env) if is_canonical_t3_segment(env) && is_canonical_t3_segment(cid) => {
                        format!("t3-thread://v2/{env}/{cid}")
                    }
                    _ => format!("t3:{cid}"),
                })
        })
        .unwrap_or_else(|| "<child-link>".to_string());
    format!("arc run bind {dispatch} --t3 {link}")
}

fn matching_provider_threads_for_set<'a>(
    native_sessions: &'a [ExchangeNativeSession],
    sessions: &BTreeSet<(String, String)>,
) -> BTreeSet<&'a str> {
    if sessions.is_empty() {
        return BTreeSet::new();
    }
    native_sessions
        .iter()
        .filter(|ns| {
            let (Some(h), Some(s)) = (ns.harness.as_deref(), ns.native_id.as_deref()) else {
                return false;
            };
            let normalized = normalize_t3_native_id(h, s.trim());
            sessions.contains(&(h.to_owned(), normalized))
        })
        .map(|ns| ns.provider_thread_id.as_str())
        .collect()
}

fn collect_unbound_t3_delegates(
    states: &[&ChangeState],
    extra_sessions: &[(String, String, Option<String>)],
    bound_sessions: &BTreeSet<(String, String)>,
    bound_handles: &BTreeSet<String>,
    participant_sessions: &BTreeSet<(String, String)>,
    unbound_dispatch_by_change: &BTreeMap<String, Option<String>>,
) -> Vec<UnmeasuredT3Delegate> {
    let Some(store) = discover_store() else {
        return Vec::new();
    };
    let store_env = store.environment_id();

    let mut thread_ids = BTreeSet::<String>::new();
    let mut thread_changes = BTreeMap::<String, BTreeSet<String>>::new();
    let mut thread_sessions = BTreeMap::<String, BTreeSet<(String, String)>>::new();
    let mut native_pairs = BTreeSet::<(String, String)>::new();
    let mut native_changes = BTreeMap::<(String, String), BTreeSet<String>>::new();

    for state in states {
        let (tids, pairs) = collect_change_thread_hints(state, store_env.as_deref());
        for tid in tids {
            thread_changes
                .entry(tid.clone())
                .or_default()
                .insert(state.change_id.clone());
            thread_ids.insert(tid);
        }
        for pair in pairs {
            native_changes
                .entry(pair.clone())
                .or_default()
                .insert(state.change_id.clone());
            native_pairs.insert(pair);
        }
    }
    for (h, s, change_id) in extra_sessions {
        if has_t3_driver(h) && !s.trim().is_empty() {
            let pair = (h.clone(), normalize_t3_native_id(h, s.trim()));
            if let Some(cid) = change_id {
                native_changes
                    .entry(pair.clone())
                    .or_default()
                    .insert(cid.clone());
            }
            native_pairs.insert(pair);
        }
    }

    if !native_pairs.is_empty() {
        let resolved: Vec<((String, String), Option<String>)> = std::thread::scope(|scope| {
            let handles: Vec<_> = native_pairs
                .into_iter()
                .map(|pair| {
                    let store = &store;
                    scope.spawn(move || {
                        let tid = lookup_thread_for_native(store, &pair.0, &pair.1);
                        (pair, tid)
                    })
                })
                .collect();
            handles
                .into_iter()
                .filter_map(|handle| handle.join().ok())
                .collect()
        });
        for (pair, tid) in resolved {
            let Some(tid) = tid else {
                continue;
            };
            thread_sessions
                .entry(tid.clone())
                .or_default()
                .insert(pair.clone());
            if let Some(changes) = native_changes.get(&pair) {
                thread_changes
                    .entry(tid.clone())
                    .or_default()
                    .extend(changes.iter().cloned());
            }
            thread_ids.insert(tid);
        }
    }

    if thread_ids.is_empty() {
        return Vec::new();
    }

    let thread_data: BTreeMap<String, ThreadDelegateData> = std::thread::scope(|scope| {
        let handles: Vec<_> = thread_ids
            .into_iter()
            .map(|tid| {
                let store = &store;
                scope.spawn(move || {
                    let data = read_thread_data(store, &tid);
                    (tid, data)
                })
            })
            .collect();
        handles
            .into_iter()
            .filter_map(|handle| handle.join().ok())
            .filter_map(|(tid, data)| Some((tid, data?)))
            .collect()
    });

    let mut out = Vec::new();
    let mut seen = BTreeSet::<(String, String)>::new();
    for (thread_id, data) in thread_data {
        let matching_pts = match &data {
            ThreadDelegateData::Full {
                native_sessions, ..
            } => thread_sessions
                .get(&thread_id)
                .map(|sessions| matching_provider_threads_for_set(native_sessions, sessions))
                .unwrap_or_default(),
            _ => BTreeSet::new(),
        };
        let single_change = thread_changes.get(&thread_id).and_then(|changes| {
            (changes.len() == 1)
                .then(|| changes.iter().next().cloned())
                .flatten()
        });
        let single_unbound_dispatch = single_change
            .as_deref()
            .and_then(|cid| unbound_dispatch_by_change.get(cid))
            .and_then(|opt| opt.as_deref());

        for delegate in data.delegates() {
            if !matching_pts.is_empty() {
                if let Some(parent_pt) = delegate.parent_provider_thread_id.as_deref() {
                    if !matching_pts.contains(parent_pt) {
                        continue;
                    }
                }
            }
            let child_pairs = delegate_child_native_pairs(delegate);
            if delegate_is_covered(
                delegate,
                store_env.as_deref(),
                &child_pairs,
                bound_sessions,
                bound_handles,
                participant_sessions,
            ) {
                continue;
            }
            if !seen.insert((thread_id.clone(), delegate.subagent_id.clone())) {
                continue;
            }
            let bind_hint =
                delegate_bind_hint(delegate, store_env.as_deref(), single_unbound_dispatch);
            let child_link = delegate.child_link.clone().or_else(|| {
                delegate.child_thread_id.as_deref().and_then(|cid| {
                    store_env
                        .as_deref()
                        .filter(|env| is_canonical_t3_segment(env) && is_canonical_t3_segment(cid))
                        .map(|env| format!("t3-thread://v2/{env}/{cid}"))
                })
            });
            out.push(UnmeasuredT3Delegate {
                basis: EXCHANGE_BASIS,
                authoritative: false,
                thread_id: thread_id.clone(),
                subagent_id: delegate.subagent_id.clone(),
                status: delegate.status.clone(),
                driver: delegate.driver.clone(),
                child_thread_id: delegate.child_thread_id.clone(),
                child_title: delegate.child_title.clone(),
                child_link,
                child_native_sessions: child_pairs
                    .into_iter()
                    .map(|(h, s)| format!("{h}:{s}"))
                    .collect(),
                change_id: single_change.clone(),
                bind_hint,
            });
        }
    }
    out
}

/// Read unbound, non-participant T3 host delegates for `arc run cost` /
/// `arc cost`. Returns empty silently when no T3 store exists.
pub(crate) fn unmeasured_cost_delegates(
    states: &[&ChangeState],
    extra_sessions: &[(String, String, Option<String>)],
    bound_sessions: &BTreeSet<(String, String)>,
    bound_handles: &BTreeSet<String>,
    participant_sessions: &BTreeSet<(String, String)>,
    unbound_dispatch_by_change: &BTreeMap<String, Option<String>>,
) -> Vec<UnmeasuredT3Delegate> {
    collect_unbound_t3_delegates(
        states,
        extra_sessions,
        bound_sessions,
        bound_handles,
        participant_sessions,
        unbound_dispatch_by_change,
    )
}

/// Read advisory unbound T3 host delegates for `arc run list`.
/// Returns empty silently when no T3 store exists.
pub(crate) fn unbound_delegates_for_run_list(
    states: &[&ChangeState],
    extra_sessions: &[(String, String, Option<String>)],
    bound_sessions: &BTreeSet<(String, String)>,
    bound_handles: &BTreeSet<String>,
    unbound_dispatch_by_change: &BTreeMap<String, Option<String>>,
) -> Vec<UnmeasuredT3Delegate> {
    let empty_participants = BTreeSet::new();
    collect_unbound_t3_delegates(
        states,
        extra_sessions,
        bound_sessions,
        bound_handles,
        &empty_participants,
        unbound_dispatch_by_change,
    )
}

fn is_active_delegate_status(status: &str) -> bool {
    status.eq_ignore_ascii_case("running")
        || status.eq_ignore_ascii_case("queued")
        || status.eq_ignore_ascii_case("pending")
        || status.eq_ignore_ascii_case("waiting")
}

/// Read compact advisory unbound T3 delegate counts and bind hint for one
/// in-flight `arc progress` item. Returns `None` silently outside T3.
pub(crate) fn progress_change_delegates(
    state: &ChangeState,
    bound_sessions: &BTreeSet<(String, String)>,
    bound_handles: &BTreeSet<String>,
    unbound_dispatch_id: Option<&str>,
) -> Option<ProgressT3Delegates> {
    let store = discover_store()?;
    let store_env = store.environment_id();
    let owner = state.claim.as_ref().map(|c| &c.owner);
    let thread_id = resolve_rescue_thread(&store, state, owner, store_env.as_deref())?;
    let data = read_thread_data(&store, &thread_id)?;

    let mut sessions = BTreeSet::<(String, String)>::new();
    if let (Some(h), Some(s)) = (
        state.opened_harness.as_deref(),
        state.opened_session.as_deref(),
    ) {
        if has_t3_driver(h) && !s.trim().is_empty() {
            sessions.insert((h.to_owned(), normalize_t3_native_id(h, s.trim())));
        }
    }
    if let Some(owner) = owner {
        if has_t3_driver(&owner.harness) && !owner.session.trim().is_empty() {
            sessions.insert((
                owner.harness.clone(),
                normalize_t3_native_id(&owner.harness, owner.session.trim()),
            ));
        }
    }
    let matching_pts = match &data {
        ThreadDelegateData::Full {
            native_sessions, ..
        } => matching_provider_threads_for_set(native_sessions, &sessions),
        _ => BTreeSet::new(),
    };
    let empty_participants = BTreeSet::new();

    let mut unbound = Vec::new();
    for delegate in data.delegates() {
        if !matching_pts.is_empty() {
            if let Some(parent_pt) = delegate.parent_provider_thread_id.as_deref() {
                if !matching_pts.contains(parent_pt) {
                    continue;
                }
            }
        }
        let child_pairs = delegate_child_native_pairs(delegate);
        if delegate_is_covered(
            delegate,
            store_env.as_deref(),
            &child_pairs,
            bound_sessions,
            bound_handles,
            &empty_participants,
        ) {
            continue;
        }
        unbound.push(delegate);
    }
    if unbound.is_empty() {
        return None;
    }
    let active_count = unbound
        .iter()
        .filter(|d| is_active_delegate_status(&d.status))
        .count();
    let sample = unbound
        .iter()
        .find(|d| is_active_delegate_status(&d.status))
        .copied()
        .unwrap_or(unbound[0]);
    let bind_hint = Some(delegate_bind_hint(
        sample,
        store_env.as_deref(),
        unbound_dispatch_id,
    ));
    Some(ProgressT3Delegates {
        basis: EXCHANGE_BASIS,
        authoritative: false,
        thread_id,
        unbound_count: unbound.len(),
        active_count,
        bind_hint,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_delegate(
        id: &str,
        status: &str,
        origin: &str,
        parent_pt: Option<&str>,
        child_title: Option<&str>,
    ) -> ExchangeDelegate {
        ExchangeDelegate {
            subagent_id: id.to_string(),
            child_thread_id: Some(format!("child-{id}")),
            origin: origin.to_string(),
            native_lineage: origin == "provider_native",
            driver: Some("antigravity".to_string()),
            provider_instance_id: Some("inst-1".to_string()),
            status: status.to_string(),
            started_at: Some("2026-12-13T00:01:00Z".to_string()),
            completed_at: None,
            updated_at: "2026-12-13T00:02:00Z".to_string(),
            completion_delivery_state: Some("pending".to_string()),
            parent_provider_thread_id: parent_pt.map(str::to_owned),
            child_provider_thread_id: None,
            child_link: Some(format!("t3-thread://v2/env-1/child-{id}")),
            child_title: child_title.map(str::to_owned),
            child_deleted: None,
            child_native_sessions: Vec::new(),
        }
    }

    #[test]
    fn session_link_parser_accepts_t3_links_and_rejects_non_t3_urls() {
        let env = Some("11111111-2222-4333-8444-555555555555");
        assert_eq!(
            parse_t3_session_link(
                "t3-thread://v2/11111111-2222-4333-8444-555555555555/t3-lead-1",
                env
            ),
            Some("t3-lead-1".to_string())
        );
        assert_eq!(
            parse_t3_session_link("t3-thread://v1/t3-lead-1", env),
            Some("t3-lead-1".to_string())
        );
        assert_eq!(
            parse_t3_session_link(
                "t3-thread://v2/99999999-2222-4333-8444-555555555555/t3-lead-1",
                env
            ),
            None
        );
        assert_eq!(
            parse_t3_session_link(
                "http://localhost:3773/11111111-2222-4333-8444-555555555555/t3-lead-1",
                env
            ),
            Some("t3-lead-1".to_string())
        );
        // Non-T3 two-segment URLs such as Claude Remote Control links must not match.
        assert_eq!(
            parse_t3_session_link("https://claude.ai/code/session_01abc", env),
            None
        );
        assert_eq!(
            parse_t3_session_link("https://claude.ai/code/session_01abc", None),
            None
        );
    }

    #[test]
    fn external_thread_parser_accepts_t3_scheme_and_ignores_others() {
        let env = Some("env-1");
        assert_eq!(
            parse_t3_external_thread(
                &ExternalThreadRef {
                    scheme: "t3".to_string(),
                    id: "t3-thread-42".to_string(),
                },
                env
            ),
            Some("t3-thread-42".to_string())
        );
        assert_eq!(
            parse_t3_external_thread(
                &ExternalThreadRef {
                    scheme: "t3".to_string(),
                    id: "t3-thread://v2/env-1/t3-thread-42".to_string(),
                },
                env
            ),
            Some("t3-thread-42".to_string())
        );
        assert_eq!(
            parse_t3_external_thread(
                &ExternalThreadRef {
                    scheme: "github".to_string(),
                    id: "owner/repo#12".to_string(),
                },
                env
            ),
            None
        );
    }

    #[test]
    fn advisory_formats_deterministic_compact_lines() {
        let mut by_status = BTreeMap::new();
        by_status.insert("completed".to_string(), 2);
        by_status.insert("running".to_string(), 1);
        let advisory = T3DelegateAdvisory::from_summary(
            "t3-lead-1".to_string(),
            DelegateSummary {
                total: 3,
                by_status,
                app_owned: 2,
                provider_native: 1,
                other_origin: 0,
                drill_down_command: "tapes exchange --delegates t3-thread://v2/env-1/t3-lead-1"
                    .to_string(),
            },
        )
        .unwrap();
        assert!(!advisory.authoritative);
        assert_eq!(advisory.basis, "t3-projection");
        assert_eq!(advisory.scope, None);
        assert_eq!(
            advisory.catchup_line(),
            "t3 delegates (advisory, t3-projection): 3 total (completed: 2, running: 1) — tapes exchange --delegates t3-thread://v2/env-1/t3-lead-1"
        );
        let lines = advisory.rescue_lines();
        assert!(lines
            .iter()
            .any(|line| line.contains("authoritative: false")));
        assert!(lines
            .iter()
            .any(|line| line.contains("app_owned: 2, provider_native: 1")));
        assert!(
            lines
                .iter()
                .any(|line| line
                    .contains("tapes exchange --delegates t3-thread://v2/env-1/t3-lead-1"))
        );
    }

    #[test]
    fn session_scoped_advisory_separates_sessions_and_omits_zero_delegate_session() {
        let mut by_status = BTreeMap::new();
        by_status.insert("completed".to_string(), 2);
        by_status.insert("running".to_string(), 1);
        let data = ThreadDelegateData::Full {
            summary: DelegateSummary {
                total: 3,
                by_status,
                app_owned: 3,
                provider_native: 0,
                other_origin: 0,
                drill_down_command: "tapes exchange --delegates t3-thread://v2/env-1/t3-shared"
                    .to_string(),
            },
            native_sessions: vec![
                ExchangeNativeSession {
                    provider_thread_id: "pt-opus".to_string(),
                    driver: Some("claudeAgent".to_string()),
                    harness: Some("claude".to_string()),
                    native_id: Some("opus-sess".to_string()),
                    last_run_ordinal: Some(1),
                    active: false,
                },
                ExchangeNativeSession {
                    provider_thread_id: "pt-agy".to_string(),
                    driver: Some("antigravity".to_string()),
                    harness: Some("antigravity".to_string()),
                    native_id: Some("agy-sess".to_string()),
                    last_run_ordinal: Some(2),
                    active: true,
                },
            ],
            delegates: vec![
                sample_delegate("d1", "running", "app_owned", Some("pt-opus"), Some("s1")),
                sample_delegate("d2", "completed", "app_owned", Some("pt-old"), None),
                sample_delegate("d3", "completed", "app_owned", Some("pt-old"), None),
            ],
        };

        let (opus_adv, opus_rows) = data
            .advisory_for_session("t3-shared", Some("claude"), "opus-sess")
            .expect("opus dispatched 1 delegate");
        assert_eq!(opus_adv.scope, Some("session"));
        assert_eq!(opus_adv.total, 1);
        assert_eq!(opus_adv.thread_total, Some(3));
        assert_eq!(opus_rows.len(), 1);
        assert_eq!(
            opus_adv.catchup_line(),
            "t3 delegates (advisory, t3-projection, session): 1 total (running: 1) [thread: 3 total] — tapes exchange --delegates t3-thread://v2/env-1/t3-shared"
        );

        assert!(
            data.advisory_for_session("t3-shared", Some("antigravity"), "agy-sess")
                .is_none(),
            "incoming session with 0 dispatched delegates must omit advisory"
        );
    }

    #[test]
    fn legacy_null_parent_provider_thread_falls_back_to_thread_scope() {
        let mut by_status = BTreeMap::new();
        by_status.insert("completed".to_string(), 1);
        let data = ThreadDelegateData::Full {
            summary: DelegateSummary {
                total: 1,
                by_status,
                app_owned: 1,
                provider_native: 0,
                other_origin: 0,
                drill_down_command: "tapes exchange --delegates t3-thread://v2/env-1/t3-legacy"
                    .to_string(),
            },
            native_sessions: vec![ExchangeNativeSession {
                provider_thread_id: "pt-1".to_string(),
                driver: Some("codex".to_string()),
                harness: Some("codex".to_string()),
                native_id: Some("sess-1".to_string()),
                last_run_ordinal: Some(1),
                active: true,
            }],
            delegates: vec![sample_delegate("d1", "completed", "app_owned", None, None)],
        };
        let (adv, _) = data
            .advisory_for_session("t3-legacy", Some("codex"), "sess-1")
            .expect("legacy null parent_provider_thread_id falls back to thread scope");
        assert_eq!(adv.scope, None);
        assert_eq!(adv.total, 1);
        assert_eq!(adv.thread_total, None);
    }

    #[test]
    fn token_matching_is_case_insensitive_and_respects_boundaries() {
        assert!(contains_token_ci(
            "Implement ext-report-s1 reporting fix",
            "ext-report-s1"
        ));
        assert!(contains_token_ci("Slice S1: reporting fix", "s1"));
        assert!(!contains_token_ci("Slice S10: reporting fix", "s1"));
        assert!(!contains_token_ci(
            "Implement ext-report-s12",
            "ext-report-s1"
        ));
        assert_eq!(trailing_slice_token("ext-report-s1"), Some("s1"));
        assert_eq!(trailing_slice_token("ext-report-s12"), Some("s12"));
        assert_eq!(trailing_slice_token("plain-slug"), None);
    }

    #[test]
    fn rescue_delegate_preserves_completed_at_formats_timestamps_and_partitions_stale_failures() {
        use chrono::TimeZone;
        let reference = Utc.with_ymd_and_hms(2026, 12, 13, 12, 0, 0).unwrap();

        let mut running = sample_delegate("run-1", "running", "app_owned", None, Some("Active"));
        running.updated_at = "2026-12-13T08:00:00Z".to_string();

        let mut queued = sample_delegate("q-1", "queued", "app_owned", None, Some("Queued"));
        queued.updated_at = "2026-12-13T11:59:00Z".to_string();

        let mut recent_fail = sample_delegate(
            "fail-recent",
            "failed",
            "app_owned",
            None,
            Some("Recent fail"),
        );
        recent_fail.completed_at = Some("2026-12-13T11:58:00Z".to_string());
        recent_fail.updated_at = "2026-12-13T11:58:05Z".to_string();

        let mut old_fail =
            sample_delegate("fail-old", "failed", "app_owned", None, Some("Old fail"));
        old_fail.completed_at = Some("2026-12-13T09:00:00Z".to_string());
        old_fail.updated_at = "2026-12-13T09:00:00Z".to_string();

        let mut unparseable_fail = sample_delegate(
            "fail-bad-ts",
            "interrupted",
            "app_owned",
            None,
            Some("Bad ts"),
        );
        unparseable_fail.completed_at = Some("not-a-timestamp".to_string());
        unparseable_fail.updated_at = "not-a-timestamp".to_string();

        let highlighted = select_highlighted_delegates(&[
            old_fail,
            recent_fail,
            unparseable_fail,
            queued,
            running,
        ]);
        let (active_or_recent, older_failed) = partition_session_delegates(&highlighted, reference);

        let active_ids: Vec<&str> = active_or_recent
            .iter()
            .map(|d| d.subagent_id.as_str())
            .collect();
        assert_eq!(
            active_ids,
            vec!["run-1", "q-1", "fail-bad-ts", "fail-recent"]
        );

        let older_ids: Vec<&str> = older_failed
            .iter()
            .map(|d| d.subagent_id.as_str())
            .collect();
        assert_eq!(older_ids, vec!["fail-old"]);

        let recent_entry = active_or_recent
            .iter()
            .find(|d| d.subagent_id == "fail-recent")
            .unwrap();
        assert_eq!(
            recent_entry.completed_at.as_deref(),
            Some("2026-12-13T11:58:00Z")
        );
        assert_eq!(
            recent_entry.rescue_label(Some(reference)),
            "failed antigravity \"Recent fail\" (t3-thread://v2/env-1/child-fail-recent) [at 2026-12-13T11:58:00Z, 2m ago]"
        );

        let old_entry = &older_failed[0];
        assert_eq!(
            old_entry.rescue_label(Some(reference)),
            "failed antigravity \"Old fail\" (t3-thread://v2/env-1/child-fail-old) [at 2026-12-13T09:00:00Z, 3h ago]"
        );
    }

    #[test]
    fn t3_env_session_link_preserves_verbatim_thread_id_and_rejects_unsafe_segments() {
        let child_id = "thread:delegated-task:command%3Amcp%3A1111%3Adelegate-task%3A2222";
        assert_eq!(
            t3_env_session_link_with(child_id, || Some("env-123".to_string())),
            T3EnvSessionLink::Resolved {
                link: format!("t3-thread://v2/env-123/{child_id}"),
            }
        );

        for invalid in [
            "",
            "has/slash",
            "has space",
            "has\ttab",
            "has\nnewline",
            "has\u{0007}ctrl",
            "has<lt",
            "has>gt",
            "has'quote",
            "has\"dquote",
        ] {
            assert_eq!(
                t3_env_session_link_with(invalid, || Some("env-123".to_string())),
                T3EnvSessionLink::Absent,
                "expected Absent for {invalid:?}"
            );
        }

        assert_eq!(
            t3_env_session_link_with(child_id, || None),
            T3EnvSessionLink::UnknownEnvironment {
                thread_id: child_id.to_string(),
            }
        );
        for bad_env in [
            "",
            "env/slash",
            "env space",
            "env<bad",
            "env'bad",
            "env\"bad",
        ] {
            assert_eq!(
                t3_env_session_link_with(child_id, || Some(bad_env.to_string())),
                T3EnvSessionLink::UnknownEnvironment {
                    thread_id: child_id.to_string(),
                },
                "expected UnknownEnvironment for env {bad_env:?}"
            );
        }
    }

    #[test]
    fn worktree_root_and_linked_worktree_checks_reject_symlinks_and_primary() {
        use std::os::unix::fs::symlink;

        let base = tempfile::tempdir().unwrap();
        let real_home = base.path().join("t3-home");
        let worktrees = real_home.join("worktrees");
        let wt = worktrees.join("proj/wt-1");
        let sub = wt.join("src");
        let primary = base.path().join("repo");
        let outside = base.path().join("outside-wt");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&primary).unwrap();
        std::fs::create_dir_all(&outside).unwrap();

        let root = worktree_root_from_home(&real_home).expect("real t3 worktrees root");
        assert_eq!(root, std::fs::canonicalize(&worktrees).unwrap());
        assert!(is_linked_worktree_under(&root, &wt, &wt, &primary));
        assert!(is_linked_worktree_under(&root, &sub, &wt, &primary));
        assert!(!is_linked_worktree_under(
            &root, &worktrees, &worktrees, &primary
        ));
        assert!(!is_linked_worktree_under(&root, &wt, &wt, &wt));
        assert!(!is_linked_worktree_under(
            &root, &outside, &outside, &primary
        ));

        // Symlinked candidate checkout itself is rejected.
        let sym_wt = worktrees.join("proj/sym-wt");
        symlink(&wt, &sym_wt).unwrap();
        assert!(!is_linked_worktree_under(&root, &sym_wt, &sym_wt, &primary));

        // Symlinked T3 home (plain, trailing slash, `/.`, `/./`, and `..`) is rejected.
        let sym_home = base.path().join("sym-home");
        symlink(&real_home, &sym_home).unwrap();
        assert!(worktree_root_from_home(&sym_home).is_none());
        let sym_home_slash = std::path::PathBuf::from(format!("{}/", sym_home.display()));
        assert!(worktree_root_from_home(&sym_home_slash).is_none());
        let sym_home_dot = std::path::PathBuf::from(format!("{}/.", sym_home.display()));
        assert!(worktree_root_from_home(&sym_home_dot).is_none());
        let sym_home_dot_slash = std::path::PathBuf::from(format!("{}/./", sym_home.display()));
        assert!(worktree_root_from_home(&sym_home_dot_slash).is_none());
        let sym_home_parent =
            std::path::PathBuf::from(format!("{}/worktrees/..", sym_home.display()));
        assert!(worktree_root_from_home(&sym_home_parent).is_none());
        let real_home_dot = std::path::PathBuf::from(format!("{}/.", real_home.display()));
        assert_eq!(worktree_root_from_home(&real_home_dot), Some(root.clone()));

        // Symlinked worktrees directory is rejected.
        let home_with_sym_wt_root = base.path().join("t3-sym-wt-root");
        std::fs::create_dir_all(&home_with_sym_wt_root).unwrap();
        symlink(&worktrees, home_with_sym_wt_root.join("worktrees")).unwrap();
        assert!(worktree_root_from_home(&home_with_sym_wt_root).is_none());
    }

    #[test]
    fn parse_t3_bind_link_accepts_v2_and_t3_scheme_and_rejects_bare_or_v1() {
        let v2 = parse_t3_bind_link("t3-thread://v2/env-1/child:delegated%3A1").unwrap();
        assert_eq!(v2.env.as_deref(), Some("env-1"));
        assert_eq!(v2.child_thread_id, "child:delegated%3A1");

        let short = parse_t3_bind_link("t3:child-42").unwrap();
        assert_eq!(short.env, None);
        assert_eq!(short.child_thread_id, "child-42");

        for bad in [
            "",
            "bare-child-id",
            "t3-thread://v1/child-42",
            "http://localhost:3773/env-1/child-42",
            "t3-thread://v2/env-1/a/b",
            "t3-thread://v2/env-1/../child",
            "t3-thread://v2//child",
            "t3-thread://v2/env-1/",
            "t3:",
            "t3:~/bad",
            "t3:bad\\path",
        ] {
            assert!(
                parse_t3_bind_link(bad).is_err(),
                "expected error for {bad:?}"
            );
        }
    }

    #[test]
    fn normalize_pi_native_id_extracts_session_id_from_recording_path() {
        assert_eq!(
            normalize_t3_native_id(
                "pi",
                "/home/u/.pi/agent/sessions/proj/2026-12-20T00-00-00-000Z_pi-sess-1.jsonl"
            ),
            "pi-sess-1"
        );
        assert_eq!(normalize_t3_native_id("pi", "pi-sess-1"), "pi-sess-1");
        assert_eq!(normalize_t3_native_id("codex", "codex-123"), "codex-123");
    }

    #[test]
    fn collect_settle_cues_enforces_confinement_dedup_and_link_matching() {
        use crate::model::{ActorSource, Event, Payload, SCHEMA_VERSION};

        let make_event = |change_id: &str, session_link: Option<&str>, payload: Payload| Event {
            schema_version: SCHEMA_VERSION,
            event_id: crate::ids::new_event_id().unwrap(),
            repository_id: "repo".into(),
            change_id: change_id.into(),
            actor: "tester".into(),
            actor_source: Some(ActorSource::Flag),
            operator: None,
            on_behalf_of: None,
            model: None,
            model_provenance: Default::default(),
            harness: None,
            session: None,
            session_link: session_link.map(str::to_string),
            session_resolution: None,
            session_resolution_reason: None,
            invocation_id: None,
            invocation_elapsed_ms: None,
            invocation_gated_ms: None,
            created_at: chrono::Utc::now(),
            payload,
        };

        let opened = |change_id: &str, session_link: Option<&str>| {
            make_event(
                change_id,
                session_link,
                Payload::ChangeOpened {
                    milestone_review_rounds: None,
                    review_rounds: None,
                    review_rounds_unlimited: false,
                    final_round_max_lines: None,
                    milestone_final_round_max_lines: None,
                    dangerous: false,
                    slug: change_id.into(),
                    title: change_id.into(),
                    profile: "local".into(),
                    target_branch: "master".into(),
                    branch: format!("arc/{change_id}"),
                    base: "b0".into(),
                    worktree: None,
                    worktree_created: false,
                    worktree_owner_token: None,
                    blocked_by: Vec::new(),
                    tags: Vec::new(),
                    journal_ref: None,
                    journal_ref_digest: None,
                    from_fork: None,
                    inherited_brief_scaffold: None,
                    inherited_must_read: Vec::new(),
                    branch_created: None,
                    checkout_host: None,
                },
            )
        };

        let patchset = |change_id: &str, id: &str, session_link: Option<&str>| {
            make_event(
                change_id,
                session_link,
                Payload::PatchsetAdded {
                    budget_raise_ids: Vec::new(),
                    patchset_id: id.into(),
                    base: "b0".into(),
                    head: "h1".into(),
                    merge_base: None,
                    replayed_identical_from: None,
                    brief_ref: None,
                    author_name: None,
                    author_email: None,
                    committer_name: None,
                    committer_email: None,
                    contributors: Vec::new(),
                    claim_id: None,
                    claim_actor: None,
                    journal_refs: Vec::new(),
                    thread: None,
                    candidate: None,
                    inherited_authors: Vec::new(),
                    rebase_started_at: None,
                    footprint: None,
                },
            )
        };

        let st1 = crate::state::reduce(&[
            opened("c1", Some("  <t3-thread://v2/env-1/thr-cur>  ")),
            patchset("c1", "ps-01", Some("https://claude.ai/code/session_01")),
            patchset("c1", "ps-02", Some("t3-thread://v2/env-1/thr-other")),
        ])
        .unwrap();

        let st2 = crate::state::reduce(&[
            opened("c2", Some("t3-thread://v2/env-1/thr-other")),
            patchset("c2", "ps-01", Some("t3-thread://v1/thr-cur")),
        ])
        .unwrap();

        let states = [&st1, &st2];

        // json=true emits nothing.
        assert!(collect_settle_cues(
            &states,
            true,
            Some("thr-cur"),
            Some("t3-thread://v2/env-1/thr-cur"),
        )
        .is_empty());

        // Missing or unsafe T3CODE_THREAD_ID emits nothing.
        for bad in [
            None,
            Some(""),
            Some("a/b"),
            Some("has space"),
            Some("<thr-cur>"),
            Some("thr\ncur"),
            Some("thr\"cur"),
        ] {
            assert!(
                collect_settle_cues(&states, false, bad, Some("t3-thread://v2/env-1/thr-cur"),)
                    .is_empty(),
                "expected empty cues for {bad:?}"
            );
        }

        // Same thread omits link, different thread echoes canonical link,
        // non-T3 links are ignored, and cues deduplicate across states.
        assert_eq!(
            collect_settle_cues(
                &states,
                false,
                Some("thr-cur"),
                Some("t3-thread://v2/env-1/thr-cur"),
            ),
            vec![
                "t3 thread linked (current thread); settle with t3_thread_organize if done",
                "t3 thread linked: t3-thread://v2/env-1/thr-other; settle with t3_thread_organize if done",
            ]
        );

        // Even when current_session_link is unavailable, thread_id equality marks current thread.
        assert_eq!(
            collect_settle_cues(&[&st1], false, Some("thr-cur"), None),
            vec![
                "t3 thread linked (current thread); settle with t3_thread_organize if done",
                "t3 thread linked: t3-thread://v2/env-1/thr-other; settle with t3_thread_organize if done",
            ]
        );

        // Exact current_session_link match marks current thread even if thread_id differs.
        assert_eq!(
            collect_settle_cues(
                &[&st2],
                false,
                Some("different-env-id"),
                Some("t3-thread://v2/env-1/thr-other"),
            ),
            vec![
                "t3 thread linked (current thread); settle with t3_thread_organize if done",
                "t3 thread linked: t3-thread://v1/thr-cur; settle with t3_thread_organize if done",
            ]
        );
    }

    #[test]
    fn catchup_active_delegates_filters_completed_caps_at_ten_and_matches_open_changes() {
        let mut delegates = Vec::new();
        for idx in 0..12 {
            let mut d = sample_delegate(
                &format!("sub-{idx:02}"),
                if idx == 11 { "queued" } else { "running" },
                "app_owned",
                Some("pt-1"),
                Some(&format!("Task {idx:02} for chg-match")),
            );
            d.child_thread_id = Some(format!("child-thread-{idx:02}"));
            d.updated_at = format!("2026-12-25T05:{idx:02}:00Z");
            delegates.push(d);
        }
        delegates.push(sample_delegate(
            "sub-done",
            "completed",
            "app_owned",
            Some("pt-1"),
            Some("Finished work"),
        ));

        let opened_payload: crate::model::Payload = serde_json::from_value(serde_json::json!({
            "event_type": "change-opened",
            "slug": "match-work",
            "title": "Match work",
            "profile": "local",
            "target_branch": "master",
            "branch": "arc/match-work",
            "base": "abc",
            "worktree": "/tmp/wt-match",
        }))
        .unwrap();
        let open_event = crate::model::Event {
            schema_version: crate::model::SCHEMA_VERSION,
            event_id: "ev-open".into(),
            repository_id: "repo".into(),
            change_id: "chg-match".into(),
            created_at: Utc::now(),
            actor: "lead".into(),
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
            payload: opened_payload,
        };
        let state = crate::state::reduce(&[open_event]).unwrap();
        let mut states = BTreeMap::new();
        states.insert(state.change_id.clone(), state);

        let mut by_status = BTreeMap::new();
        by_status.insert("running".to_string(), 11);
        by_status.insert("queued".to_string(), 1);
        by_status.insert("completed".to_string(), 1);
        let advisory = T3DelegateAdvisory::from_summary(
            "t3-lead".to_string(),
            DelegateSummary {
                total: 13,
                by_status,
                app_owned: 13,
                provider_native: 0,
                other_origin: 0,
                drill_down_command: "tapes exchange --delegates t3-thread://v2/env-1/t3-lead"
                    .to_string(),
            },
        )
        .unwrap()
        .with_active_delegates(&delegates, &states);

        assert_eq!(
            advisory.active_delegates.len(),
            MAX_CATCHUP_ACTIVE_DELEGATES
        );
        assert_eq!(advisory.active_delegates_omitted, 2);
        assert!(advisory
            .active_delegates
            .iter()
            .all(|d| d.status != "completed"));
        assert_eq!(
            advisory.active_delegates[0].matched_change.as_deref(),
            Some("chg-match")
        );
        assert_eq!(
            advisory.active_delegates[0].matched_worktree.as_deref(),
            Some("/tmp/wt-match")
        );
        let lines = advisory.catchup_active_lines();
        assert_eq!(lines.len(), MAX_CATCHUP_ACTIVE_DELEGATES + 1);
        assert!(lines[0].contains("[change chg-match, worktree /tmp/wt-match]"));
        assert!(lines.last().unwrap().contains("+2 more active delegates"));
    }

    #[test]
    fn sqlite_bounded_runner_enforces_byte_limit_and_busy_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("statev2.sqlite");
        // Seed a minimal SQLite fixture using sqlite3 when available.
        #[allow(
            clippy::disallowed_methods,
            reason = "Test fixture invokes fixed sqlite3 utility on a temporary database."
        )]
        let seeded = crate::child_command::command("sqlite3")
            .arg(&db)
            .arg("CREATE TABLE t(v TEXT); INSERT INTO t VALUES (zeroblob(100));")
            .status();
        if !matches!(seeded, Ok(status) if status.success()) {
            return;
        }
        let ok = run_sqlite_json_bounded(
            &db,
            "SELECT 1 AS ok;",
            1024,
            std::time::Duration::from_secs(2),
        )
        .unwrap();
        assert_eq!(ok.len(), 1);
        assert_eq!(ok[0]["ok"], 1);

        let err = run_sqlite_json_bounded(
            &db,
            "SELECT hex(v) AS big FROM t;",
            32,
            std::time::Duration::from_secs(2),
        )
        .unwrap_err();
        assert!(
            matches!(err, ThreadProjectionError::QueryFailed { ref message } if message.contains("exceeded 32 bytes")),
            "expected truncation error, got {err:?}"
        );
    }

    #[test]
    fn query_thread_projection_populates_advisory_native_sessions_and_renders_them() {
        let dir = tempfile::tempdir().unwrap();
        let userdata = dir.path().join("userdata");
        std::fs::create_dir_all(&userdata).unwrap();
        std::fs::write(userdata.join("environment-id"), "env-proj-1\n").unwrap();
        let db = userdata.join("statev2.sqlite");
        let sql = "
            CREATE TABLE orchestration_v2_projection_threads (
                thread_id TEXT PRIMARY KEY,
                title TEXT NOT NULL,
                default_provider TEXT,
                active_provider_thread_id TEXT,
                deleted_at TEXT,
                updated_at TEXT NOT NULL,
                payload_json TEXT NOT NULL
            );
            CREATE TABLE orchestration_v2_projection_provider_threads (
                provider_thread_id TEXT PRIMARY KEY,
                thread_id TEXT NOT NULL,
                last_run_ordinal INTEGER,
                payload_json TEXT NOT NULL
            );
            CREATE TABLE orchestration_v2_projection_subagents (
                subagent_id TEXT PRIMARY KEY,
                thread_id TEXT NOT NULL,
                run_id TEXT,
                provider_thread_id TEXT,
                child_thread_id TEXT,
                origin TEXT NOT NULL,
                status TEXT NOT NULL,
                started_at TEXT,
                completed_at TEXT,
                updated_at TEXT NOT NULL,
                driver TEXT,
                provider_instance_id TEXT,
                completion_delivery_state TEXT
            );
            INSERT INTO orchestration_v2_projection_threads VALUES
                ('lead-t', 'Lead Thread', 'codex', 'pt-lead', NULL, '2026-12-25T00:00:00Z', '{}'),
                ('child-t', 'Failed Delegate', 'claudeAgent', 'pt-child', NULL, '2026-12-25T00:00:00Z', '{}');
            INSERT INTO orchestration_v2_projection_provider_threads VALUES
                ('pt-lead', 'lead-t', 1, '{\"nativeThreadRef\":{\"driver\":\"codex\",\"nativeId\":\"codex-lead-1\"}}'),
                ('pt-child', 'child-t', 1, '{\"nativeThreadRef\":{\"driver\":\"claudeAgent\",\"nativeId\":\"ae74cc12-04b8-4eae-8024-66843a24e2c9\"}}');
            INSERT INTO orchestration_v2_projection_subagents VALUES
                ('sa-1', 'lead-t', 'run-1', 'pt-child', 'child-t', 'app-owned', 'failed', NULL, NULL, '2026-12-25T00:00:00Z', 'claudeAgent', NULL, NULL);
        ";
        #[allow(
            clippy::disallowed_methods,
            reason = "Test fixture invokes fixed sqlite3 utility on a temporary database."
        )]
        let seeded = crate::child_command::command("sqlite3")
            .arg(&db)
            .arg(sql)
            .status();
        if !matches!(seeded, Ok(status) if status.success()) {
            return;
        }
        let store = T3Store::at(dir.path().to_path_buf());

        let child_proj = query_thread_projection(&store, "child-t", false).unwrap();
        assert!(!child_proj.context.authoritative);
        assert_eq!(
            child_proj.context.native_sessions,
            vec![T3NativeSession {
                harness: "claude".to_string(),
                session: "ae74cc12-04b8-4eae-8024-66843a24e2c9".to_string(),
                role: "thread",
            }]
        );
        let child_lines = child_proj.context.render_lines();
        assert!(
            child_lines.iter().any(|line| {
                line.contains("Native sessions (projected, advisory):")
                    && line.contains("claude:ae74cc12-04b8-4eae-8024-66843a24e2c9 (thread)")
            }),
            "{child_lines:?}"
        );

        let lead_proj = query_thread_projection(&store, "lead-t", true).unwrap();
        assert_eq!(
            lead_proj.context.native_sessions,
            vec![
                T3NativeSession {
                    harness: "claude".to_string(),
                    session: "ae74cc12-04b8-4eae-8024-66843a24e2c9".to_string(),
                    role: "delegate",
                },
                T3NativeSession {
                    harness: "codex".to_string(),
                    session: "codex-lead-1".to_string(),
                    role: "thread",
                },
            ]
        );
    }
}
