//! Read-only advisory summaries of T3 host-projected delegates.
//!
//! T3 Code's `statev2.sqlite` holds a mutable host projection of thread
//! delegates (`orchestration_v2_projection_subagents`). This module exposes
//! compact status counts and a fixed `tapes exchange --delegates` drill-down
//! command strictly as non-authoritative advisory metadata for `arc rescue`
//! and `arc catchup`. It never participates in `arc resume --startup`,
//! identity attribution, or native subagent stop-evidence checks.

use crate::model::ExternalThreadRef;
use crate::session_store::RecentSession;
use crate::state::{ChangeState, ClaimIdentity};
use agent_tapes_core::t3::{self, T3Store};
use agent_tapes_core::t3_exchange::{self, DelegateSummary, EXCHANGE_BASIS};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

/// Upper bound on recent sessions inspected for advisory T3 delegate rollups
/// during `arc catchup`, keeping projection reads O(1) even when a caller asks
/// for a large `--sessions` window.
const MAX_CATCHUP_T3_SESSIONS: usize = 5;

fn is_zero(value: &usize) -> bool {
    *value == 0
}

/// Non-authoritative advisory rollup of T3 host-projected delegates for one
/// T3 thread (`basis: "t3-projection"`, `authoritative: false`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct T3DelegateAdvisory {
    pub(crate) thread_id: String,
    pub(crate) basis: &'static str,
    pub(crate) authoritative: bool,
    pub(crate) total: usize,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) by_status: BTreeMap<String, usize>,
    pub(crate) app_owned: usize,
    pub(crate) provider_native: usize,
    #[serde(skip_serializing_if = "is_zero")]
    pub(crate) other_origin: usize,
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
            total: summary.total,
            by_status: summary.by_status,
            app_owned: summary.app_owned,
            provider_native: summary.provider_native,
            other_origin: summary.other_origin,
            drill_down_command: summary.drill_down_command,
        })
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
        vec![
            "Non-authoritative host projection metadata (`authoritative: false`; never attribution or stop evidence)".to_string(),
            format!("Thread: `{}`", self.thread_id),
            format!(
                "Recorded counts: {} total ({}; {})",
                self.total,
                self.format_status_counts(),
                self.format_origin_counts()
            ),
            format!("Inspect: `{}`", self.drill_down_command),
        ]
    }

    /// Single compact advisory line for `arc catchup` text output.
    pub(crate) fn catchup_line(&self) -> String {
        format!(
            "t3 delegates (advisory, {}): {} total ({}) — {}",
            self.basis,
            self.total,
            self.format_status_counts(),
            self.drill_down_command
        )
    }
}

/// Discover the local T3 store without spawning any subprocess when absent.
///
/// Honors `T3CODE_HOME` when set; otherwise respects an active `ARC_SANDBOX`
/// prefix (`<sandbox>/.t3`) before falling back to `$HOME/.t3`.
fn discover_store() -> Option<T3Store> {
    let explicit_t3_home = std::env::var("T3CODE_HOME")
        .ok()
        .is_some_and(|value| !value.trim().is_empty());
    let store = if explicit_t3_home {
        T3Store::from_env()?
    } else if let Ok(Some(prefix)) = crate::config::sandbox() {
        T3Store::at(prefix.join(".t3"))
    } else {
        T3Store::from_env()?
    };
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

/// Resolve the most relevant T3 thread for a change being rescued, checking the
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

/// Read an advisory T3 delegate summary for `arc rescue`.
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

/// Read bounded advisory T3 delegate summaries for `arc catchup`'s shown recent
/// sessions, keyed by `(harness, session)`.
///
/// Never runs when `sessions` is empty (including `--sessions 0`) or when no
/// T3 store exists. Bounded to `MAX_CATCHUP_T3_SESSIONS` sessions and
/// deduplicated by thread id; errors and empty summaries are omitted cleanly.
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

    let summaries: BTreeMap<String, T3DelegateAdvisory> = std::thread::scope(|scope| {
        let handles: Vec<_> = unique_threads
            .into_iter()
            .map(|thread_id| {
                let store = &store;
                scope.spawn(move || {
                    let advisory = summarize_thread(store, &thread_id);
                    (thread_id, advisory)
                })
            })
            .collect();
        handles
            .into_iter()
            .filter_map(|handle| handle.join().ok())
            .filter_map(|(thread_id, advisory)| Some((thread_id, advisory?)))
            .collect()
    });

    let mut by_session = BTreeMap::new();
    for (key, thread_id) in resolved {
        if let Some(advisory) = thread_id.and_then(|id| summaries.get(&id)) {
            by_session.insert(key, advisory.clone());
        }
    }
    by_session
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
