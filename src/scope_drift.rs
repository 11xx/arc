//! Two-anchor post-review scope-drift telemetry derived from patchset
//! footprints and eligible `changes-requested` verdicts.
//!
//! Purely advisory telemetry — never an authorization input and never persisted
//! as a ledger event.

use crate::model::{BriefRef, PatchsetFootprint, Verdict};
use crate::policy::PolicyFile;
use crate::state::{ChangeState, Patchset};
use serde::Serialize;
use std::collections::BTreeSet;
use std::path::Path;

fn is_false(value: &bool) -> bool {
    !*value
}

/// How patchset footprints are obtained when deriving scope drift.
#[derive(Debug, Clone, Copy)]
pub enum FootprintLookup<'a> {
    /// Read only recorded `Patchset.footprint` fields; never spawn Git.
    /// Used by `catchup`, `inbox`, and workspace listings so per-change Git
    /// diff forks cannot occur.
    RecordedOnly,
    /// Prefer recorded `Patchset.footprint`; fall back to a live Git diff on
    /// single-change views when a legacy patchset has no recorded footprint.
    RecordedOrGit(&'a Path),
}

/// Resolve one patchset's own diff footprint using `lookup`.
pub fn resolve_footprint(
    patchset: &Patchset,
    lookup: FootprintLookup<'_>,
) -> Option<PatchsetFootprint> {
    if let Some(footprint) = &patchset.footprint {
        return Some(footprint.clone());
    }
    match lookup {
        FootprintLookup::RecordedOnly => None,
        FootprintLookup::RecordedOrGit(cwd) => {
            crate::gitio::patchset_footprint(cwd, &patchset.base, &patchset.head).ok()
        }
    }
}

/// Summary counts and touched paths of one patchset's own diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FootprintSummary {
    pub patchset_id: String,
    pub files: usize,
    pub insertions: u64,
    pub deletions: u64,
    pub total_lines: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
}

impl FootprintSummary {
    pub fn from_footprint(patchset_id: &str, footprint: &PatchsetFootprint) -> Self {
        Self {
            patchset_id: patchset_id.to_string(),
            files: footprint.files,
            insertions: footprint.insertions,
            deletions: footprint.deletions,
            total_lines: footprint.total_lines(),
            paths: footprint.paths.clone(),
        }
    }
}

/// Drift of the latest patchset relative to one `changes-requested` anchor.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AnchorDrift {
    pub anchor_patchset_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anchor_brief_version: Option<usize>,
    pub baseline_files: usize,
    pub baseline_insertions: u64,
    pub baseline_deletions: u64,
    pub baseline_total_lines: u64,
    pub current_files: usize,
    pub current_insertions: u64,
    pub current_deletions: u64,
    pub current_total_lines: u64,
    pub line_delta: i64,
    /// `current_total_lines / baseline_total_lines`, omitted when
    /// `baseline_total_lines == 0`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub growth_ratio: Option<f64>,
    /// Paths touched in the latest patchset that were absent at the anchor.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub new_paths: Vec<String>,
    /// Newly entered paths matching declared `[danger]` patterns. Computed
    /// only when `policy.danger.is_declared()`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub new_danger_paths: Vec<String>,
}

/// Two-anchor scope-drift telemetry for a change's latest patchset.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ScopeDrift {
    pub current: FootprintSummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub brief_version: Option<usize>,
    /// Consecutive patchsets at the tip sharing the latest patchset's bound
    /// brief (or all patchsets when none is bound).
    pub patchsets_since_brief: usize,
    /// Earliest patchset on the change with an eligible `changes-requested`
    /// verdict. Never resets when a brief is revised; absent before any
    /// eligible `changes-requested` verdict.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change_anchor: Option<AnchorDrift>,
    /// Earliest patchset with an eligible `changes-requested` verdict whose
    /// `brief_ref` equals the latest patchset's `brief_ref`, reported whenever
    /// distinct from `change_anchor`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub brief_anchor: Option<AnchorDrift>,
    /// Derived marker (never persisted): true when (a) the bound brief changed
    /// after an earlier eligible `changes-requested` verdict and the latest
    /// diff grew in lines or added new paths, or (b) an opt-in `[policy]`
    /// advisory threshold tripped.
    #[serde(default, skip_serializing_if = "is_false")]
    pub scope_expanded: bool,
    /// Advisory messages for each `[policy]` scope-growth threshold tripped
    /// against `change_anchor` (cumulative across the change).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub advisory_triggers: Vec<String>,
    /// Advisory messages for each `[policy]` scope-growth threshold tripped
    /// against the earliest eligible `changes-requested` patchset under the
    /// latest patchset's bound brief (unfiltered by `change_anchor`). Used for
    /// read-side lead routing so recording a new brief version re-bases
    /// routing while `change_anchor` and `scope_expanded` stay cumulative.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub brief_advisory_triggers: Vec<String>,
}

impl ScopeDrift {
    /// True when at least one declared `[policy]` scope-growth advisory
    /// threshold has tripped under the latest patchset's current brief.
    pub fn routing_growth_tripped(&self) -> bool {
        !self.brief_advisory_triggers.is_empty()
    }
}

/// Patchset IDs on `state` carrying at least one eligible `changes-requested`
/// verdict.
fn eligible_cr_patchsets(state: &ChangeState) -> BTreeSet<&str> {
    state
        .verdicts
        .iter()
        .filter(|verdict| {
            verdict.verdict == Verdict::ChangesRequested
                && state.review_eligible(&verdict.event_id, &verdict.origin_replica_id)
        })
        .map(|verdict| verdict.patchset_id.as_str())
        .collect()
}

/// Earliest patchset on `state` with an eligible `changes-requested` verdict.
pub fn earliest_eligible_cr_patchset(state: &ChangeState) -> Option<&Patchset> {
    let cr_ids = eligible_cr_patchsets(state);
    if cr_ids.is_empty() {
        return None;
    }
    state
        .patchsets
        .iter()
        .find(|patchset| cr_ids.contains(patchset.id.as_str()))
}

/// Earliest patchset on `state` with an eligible `changes-requested` verdict
/// whose `brief_ref` matches `brief_ref`.
pub fn earliest_eligible_cr_patchset_for_brief<'a>(
    state: &'a ChangeState,
    brief_ref: &Option<BriefRef>,
) -> Option<&'a Patchset> {
    let cr_ids = eligible_cr_patchsets(state);
    if cr_ids.is_empty() {
        return None;
    }
    state
        .patchsets
        .iter()
        .find(|patchset| cr_ids.contains(patchset.id.as_str()) && &patchset.brief_ref == brief_ref)
}

/// Paths in `current` absent from `baseline`, in sorted order.
pub fn new_paths_between(baseline: &PatchsetFootprint, current: &PatchsetFootprint) -> Vec<String> {
    let baseline_set: BTreeSet<&str> = baseline.paths.iter().map(String::as_str).collect();
    current
        .paths
        .iter()
        .filter(|path| !baseline_set.contains(path.as_str()))
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn build_anchor_drift(
    anchor: &Patchset,
    baseline: &PatchsetFootprint,
    current: &PatchsetFootprint,
    policy: &PolicyFile,
) -> AnchorDrift {
    let baseline_total = baseline.total_lines();
    let current_total = current.total_lines();
    let line_delta = (current_total as i128 - baseline_total as i128)
        .clamp(i64::MIN as i128, i64::MAX as i128) as i64;
    let growth_ratio = (baseline_total > 0).then(|| current_total as f64 / baseline_total as f64);
    let new_paths = new_paths_between(baseline, current);
    let new_danger_paths = if policy.danger.is_declared() {
        policy.danger.matching(new_paths.iter().map(String::as_str))
    } else {
        Vec::new()
    };
    AnchorDrift {
        anchor_patchset_id: anchor.id.clone(),
        anchor_brief_version: anchor.brief_version,
        baseline_files: baseline.files,
        baseline_insertions: baseline.insertions,
        baseline_deletions: baseline.deletions,
        baseline_total_lines: baseline_total,
        current_files: current.files,
        current_insertions: current.insertions,
        current_deletions: current.deletions,
        current_total_lines: current_total,
        line_delta,
        growth_ratio,
        new_paths,
        new_danger_paths,
    }
}

fn evaluate_advisory_triggers(anchor: &AnchorDrift, policy: &PolicyFile) -> Vec<String> {
    let mut triggers = Vec::new();
    let added_lines = anchor.line_delta.max(0) as u64;
    match (
        policy.policy.scope_growth_advisory_factor,
        policy.policy.scope_growth_advisory_lines,
    ) {
        (Some(factor), Some(min_lines)) => {
            if let Some(ratio) = anchor.growth_ratio {
                if ratio >= factor && added_lines >= min_lines {
                    triggers.push(format!(
                        "diff grew {ratio:.2}x (+{added_lines} lines) since {} \
                         (advisory threshold: >= {factor:.2}x and >= {min_lines} added lines)",
                        anchor.anchor_patchset_id
                    ));
                }
            }
        }
        (Some(factor), None) => {
            if let Some(ratio) = anchor.growth_ratio {
                if ratio >= factor {
                    triggers.push(format!(
                        "diff grew {ratio:.2}x ({} lines) since {} \
                         (advisory threshold: >= {factor:.2}x)",
                        format_signed_delta(anchor.line_delta),
                        anchor.anchor_patchset_id
                    ));
                }
            }
        }
        (None, Some(min_lines)) => {
            if min_lines > 0 && added_lines >= min_lines {
                triggers.push(format!(
                    "diff grew +{added_lines} lines since {} \
                     (advisory threshold: >= {min_lines} added lines)",
                    anchor.anchor_patchset_id
                ));
            }
        }
        (None, None) => {}
    }
    if let Some(min_new_files) = policy.policy.scope_new_files_advisory {
        if min_new_files > 0 && anchor.new_paths.len() >= min_new_files {
            triggers.push(format!(
                "{} new path(s) since {} (advisory threshold: >= {min_new_files})",
                anchor.new_paths.len(),
                anchor.anchor_patchset_id
            ));
        }
    }
    triggers
}

/// Derive two-anchor scope-drift telemetry for `state`.
///
/// Returns `None` when the change has no patchsets or when the latest
/// patchset's footprint is unavailable under `lookup`.
pub fn derive(
    state: &ChangeState,
    policy: &PolicyFile,
    lookup: FootprintLookup<'_>,
) -> Option<ScopeDrift> {
    let latest = state.latest_patchset()?;
    let latest_fp = resolve_footprint(latest, lookup)?;
    let patchsets_since_brief = state
        .patchsets
        .iter()
        .rev()
        .take_while(|patchset| patchset.brief_ref == latest.brief_ref)
        .count();

    let change_anchor_ps = earliest_eligible_cr_patchset(state);
    let change_anchor = change_anchor_ps.and_then(|anchor_ps| {
        let baseline = resolve_footprint(anchor_ps, lookup)?;
        Some(build_anchor_drift(anchor_ps, &baseline, &latest_fp, policy))
    });

    let current_brief_anchor_ps = earliest_eligible_cr_patchset_for_brief(state, &latest.brief_ref);
    let brief_anchor = current_brief_anchor_ps
        .filter(|brief_ps| change_anchor_ps.is_none_or(|change_ps| change_ps.id != brief_ps.id))
        .and_then(|brief_ps| {
            let baseline = resolve_footprint(brief_ps, lookup)?;
            Some(build_anchor_drift(brief_ps, &baseline, &latest_fp, policy))
        });

    let advisory_triggers = change_anchor
        .as_ref()
        .map(|anchor| evaluate_advisory_triggers(anchor, policy))
        .unwrap_or_default();

    let brief_advisory_triggers = match (current_brief_anchor_ps, change_anchor_ps) {
        (Some(brief_ps), Some(change_ps)) if brief_ps.id == change_ps.id => {
            advisory_triggers.clone()
        }
        (Some(_), _) => brief_anchor
            .as_ref()
            .map(|anchor| evaluate_advisory_triggers(anchor, policy))
            .unwrap_or_default(),
        (None, _) => Vec::new(),
    };

    let brief_expanded =
        change_anchor_ps
            .zip(change_anchor.as_ref())
            .is_some_and(|(anchor_ps, anchor)| {
                latest.brief_ref != anchor_ps.brief_ref
                    && (anchor.current_total_lines > anchor.baseline_total_lines
                        || !anchor.new_paths.is_empty())
            });
    let scope_expanded = brief_expanded || !advisory_triggers.is_empty();

    Some(ScopeDrift {
        current: FootprintSummary::from_footprint(&latest.id, &latest_fp),
        brief_version: latest.brief_version,
        patchsets_since_brief,
        change_anchor,
        brief_anchor,
        scope_expanded,
        advisory_triggers,
        brief_advisory_triggers,
    })
}

pub fn format_signed_delta(delta: i64) -> String {
    if delta > 0 {
        format!("+{delta}")
    } else {
        delta.to_string()
    }
}

pub fn format_footprint(footprint: &FootprintSummary) -> String {
    let file_word = if footprint.files == 1 {
        "file"
    } else {
        "files"
    };
    format!(
        "{} {file_word}, +{}/-{} ({} lines)",
        footprint.files, footprint.insertions, footprint.deletions, footprint.total_lines
    )
}

pub fn format_anchor_drift(label: &str, anchor: &AnchorDrift) -> String {
    let brief_note = anchor
        .anchor_brief_version
        .map(|version| format!(" (brief v{version})"))
        .unwrap_or_default();
    let ratio_note = anchor
        .growth_ratio
        .map(|ratio| format!(", {ratio:.2}x"))
        .unwrap_or_default();
    let new_note = if anchor.new_paths.is_empty() {
        String::new()
    } else {
        format!(" (+{} new)", anchor.new_paths.len())
    };
    format!(
        "{label} `{}`{brief_note}: {} -> {} lines ({}{ratio_note}), {} -> {} files{new_note}",
        anchor.anchor_patchset_id,
        anchor.baseline_total_lines,
        anchor.current_total_lines,
        format_signed_delta(anchor.line_delta),
        anchor.baseline_files,
        anchor.current_files
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ActorSource, Event, Payload, ReviewCause};
    use crate::state::reduce;
    use chrono::{TimeZone, Utc};

    fn ev(id: &str, secs: i64, payload: Payload) -> Event {
        Event {
            schema_version: 1,
            event_id: id.to_string(),
            repository_id: "repo".into(),
            change_id: "c-1".into(),
            actor: "lead".into(),
            actor_source: Some(ActorSource::Flag),
            operator: None,
            on_behalf_of: None,
            model: None,
            model_provenance: Default::default(),
            harness: Some("test".into()),
            session: Some("s1".into()),
            session_link: None,
            session_resolution: None,
            session_resolution_reason: None,
            invocation_id: None,
            invocation_elapsed_ms: None,
            invocation_gated_ms: None,
            created_at: Utc.timestamp_opt(1_700_000_000 + secs, 0).unwrap(),
            payload,
        }
    }

    fn open_event() -> Event {
        ev(
            "ev-01",
            0,
            Payload::ChangeOpened {
                slug: "c".into(),
                title: "test".into(),
                profile: "local".into(),
                target_branch: "main".into(),
                branch: "arc/c".into(),
                base: "a".repeat(40),
                worktree: None,
                worktree_created: false,
                worktree_owner_token: None,
                branch_created: None,
                checkout_host: None,
                journal_ref: None,
                journal_ref_digest: None,
                from_fork: None,
                inherited_brief_scaffold: None,
                inherited_must_read: Vec::new(),
                review_rounds: None,
                review_rounds_unlimited: false,
                milestone_review_rounds: None,
                final_round_max_lines: None,
                milestone_final_round_max_lines: None,
                tags: Vec::new(),
                blocked_by: Vec::new(),
                dangerous: false,
            },
        )
    }

    fn brief_event(id: &str, secs: i64) -> Event {
        ev(
            id,
            secs,
            Payload::BriefRecorded {
                title: Some(format!("brief {id}")),
                body: "body".into(),
                caused_by: Vec::new(),
                base_revision: None,
                acceptance_probes: Vec::new(),
                plan_ref: None,
                plan_slice: None,
                plan_source: None,
                must_read: Vec::new(),
                scaffold: None,
                required_sections: Vec::new(),
                siblings_mode: None,
                siblings: Vec::new(),
            },
        )
    }

    fn patchset_event(
        id: &str,
        secs: i64,
        ps_id: &str,
        brief_id: Option<&str>,
        footprint: Option<PatchsetFootprint>,
    ) -> Event {
        ev(
            id,
            secs,
            Payload::PatchsetAdded {
                budget_raise_ids: Vec::new(),
                patchset_id: ps_id.into(),
                base: "a".repeat(40),
                head: format!("{:0<40}", ps_id.replace('-', "")),
                merge_base: None,
                replayed_identical_from: None,
                brief_ref: brief_id.map(|event_id| BriefRef {
                    event_id: event_id.into(),
                }),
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
                footprint,
            },
        )
    }

    fn cr_event(id: &str, secs: i64, ps_id: &str) -> Event {
        let mut event = ev(
            id,
            secs,
            Payload::VerdictRecorded {
                basis: Default::default(),
                tiebreak_reviewer: None,
                tiebreak_target: None,
                forge_sources: Vec::new(),
                forge_frontier: None,
                patchset_id: ps_id.into(),
                verdict: Verdict::ChangesRequested,
                authority_observed: None,
                causes: vec![ReviewCause::Executor],
                body: Some("needs work".into()),
                findings: Vec::new(),
                relation: None,
                provisional: None,
                dispositions: Vec::new(),
                receipt: None,
            },
        );
        event.actor = "reviewer".into();
        event
    }

    fn fp(ins: u64, del: u64, paths: &[&str]) -> PatchsetFootprint {
        let paths: Vec<String> = paths.iter().map(|p| (*p).to_string()).collect();
        PatchsetFootprint {
            files: paths.len(),
            insertions: ins,
            deletions: del,
            paths,
        }
    }

    #[test]
    fn pre_review_reports_only_current_footprint_never_ps01_anchor() {
        let events = vec![
            open_event(),
            brief_event("b-1", 1),
            patchset_event(
                "p-1",
                2,
                "ps-01",
                Some("b-1"),
                Some(fp(20, 5, &["src/a.rs"])),
            ),
            patchset_event(
                "p-2",
                3,
                "ps-02",
                Some("b-1"),
                Some(fp(100, 10, &["src/a.rs", "src/b.rs"])),
            ),
        ];
        let state = reduce(&events).unwrap();
        let policy = PolicyFile::default();
        let drift = derive(&state, &policy, FootprintLookup::RecordedOnly).unwrap();
        assert_eq!(drift.current.patchset_id, "ps-02");
        assert_eq!(drift.current.total_lines, 110);
        assert_eq!(drift.brief_version, Some(1));
        assert_eq!(drift.patchsets_since_brief, 2);
        assert!(drift.change_anchor.is_none());
        assert!(drift.brief_anchor.is_none());
        assert!(!drift.scope_expanded);
    }

    #[test]
    fn two_anchor_lifecycle_tracks_change_and_brief_anchors_independently() {
        let events = vec![
            open_event(),
            brief_event("b-1", 1),
            patchset_event(
                "p-1",
                2,
                "ps-01",
                Some("b-1"),
                Some(fp(40, 0, &["src/a.rs"])),
            ),
            cr_event("v-1", 3, "ps-01"),
            patchset_event(
                "p-2",
                4,
                "ps-02",
                Some("b-1"),
                Some(fp(80, 10, &["src/a.rs", "src/b.rs"])),
            ),
            brief_event("b-2", 5),
            patchset_event(
                "p-3",
                6,
                "ps-03",
                Some("b-2"),
                Some(fp(100, 10, &["src/a.rs", "src/b.rs", "src/danger.rs"])),
            ),
            cr_event("v-2", 7, "ps-03"),
            patchset_event(
                "p-4",
                8,
                "ps-04",
                Some("b-2"),
                Some(fp(
                    150,
                    10,
                    &["src/a.rs", "src/b.rs", "src/danger.rs", "src/c.rs"],
                )),
            ),
        ];
        let state = reduce(&events).unwrap();
        let mut policy = PolicyFile::default();
        policy.danger.paths = vec!["src/danger.rs".into()];

        let drift = derive(&state, &policy, FootprintLookup::RecordedOnly).unwrap();
        assert_eq!(drift.brief_version, Some(2));
        assert_eq!(drift.patchsets_since_brief, 2);
        assert!(drift.scope_expanded);

        let change = drift.change_anchor.as_ref().unwrap();
        assert_eq!(change.anchor_patchset_id, "ps-01");
        assert_eq!(change.anchor_brief_version, Some(1));
        assert_eq!(change.baseline_total_lines, 40);
        assert_eq!(change.current_total_lines, 160);
        assert_eq!(change.line_delta, 120);
        assert_eq!(change.growth_ratio, Some(4.0));
        assert_eq!(
            change.new_paths,
            vec!["src/b.rs", "src/c.rs", "src/danger.rs"]
        );
        assert_eq!(change.new_danger_paths, vec!["src/danger.rs"]);

        let brief = drift.brief_anchor.as_ref().unwrap();
        assert_eq!(brief.anchor_patchset_id, "ps-03");
        assert_eq!(brief.anchor_brief_version, Some(2));
        assert_eq!(brief.baseline_total_lines, 110);
        assert_eq!(brief.current_total_lines, 160);
        assert_eq!(brief.line_delta, 50);
        assert_eq!(brief.new_paths, vec!["src/c.rs"]);
        assert!(brief.new_danger_paths.is_empty());
    }

    #[test]
    fn undeclared_danger_leaves_new_danger_paths_empty() {
        let events = vec![
            open_event(),
            patchset_event("p-1", 1, "ps-01", None, Some(fp(10, 0, &["src/a.rs"]))),
            cr_event("v-1", 2, "ps-01"),
            patchset_event(
                "p-2",
                3,
                "ps-02",
                None,
                Some(fp(30, 0, &["src/a.rs", "src/b.rs"])),
            ),
        ];
        let state = reduce(&events).unwrap();
        let policy = PolicyFile::default();
        assert!(!policy.danger.is_declared());
        let drift = derive(&state, &policy, FootprintLookup::RecordedOnly).unwrap();
        let change = drift.change_anchor.unwrap();
        assert_eq!(change.new_paths, vec!["src/b.rs"]);
        assert!(change.new_danger_paths.is_empty());
    }

    #[test]
    fn policy_advisory_thresholds_require_line_floor_and_mark_scope_expanded() {
        let events = vec![
            open_event(),
            patchset_event("p-1", 1, "ps-01", None, Some(fp(10, 0, &["src/a.rs"]))),
            cr_event("v-1", 2, "ps-01"),
            patchset_event(
                "p-2",
                3,
                "ps-02",
                None,
                Some(fp(25, 0, &["src/a.rs", "src/b.rs"])),
            ),
        ];
        let state = reduce(&events).unwrap();

        // 2.5x growth (+15 lines): suppressed when floor is 50 lines.
        let mut policy = PolicyFile::default();
        policy.policy.scope_growth_advisory_factor = Some(2.0);
        policy.policy.scope_growth_advisory_lines = Some(50);
        let suppressed = derive(&state, &policy, FootprintLookup::RecordedOnly).unwrap();
        assert!(suppressed.advisory_triggers.is_empty());
        assert!(!suppressed.scope_expanded);

        // Floor lowered to 10 lines: now fires and marks scope_expanded.
        policy.policy.scope_growth_advisory_lines = Some(10);
        let fired = derive(&state, &policy, FootprintLookup::RecordedOnly).unwrap();
        assert_eq!(fired.advisory_triggers.len(), 1);
        assert!(fired.scope_expanded);

        // New-files threshold alone also fires.
        let mut files_policy = PolicyFile::default();
        files_policy.policy.scope_new_files_advisory = Some(1);
        let files_fired = derive(&state, &files_policy, FootprintLookup::RecordedOnly).unwrap();
        assert_eq!(files_fired.advisory_triggers.len(), 1);
        assert!(files_fired.scope_expanded);
    }

    #[test]
    fn zero_baseline_omits_growth_ratio_and_legacy_missing_footprint_returns_none() {
        let zero_events = vec![
            open_event(),
            patchset_event("p-1", 1, "ps-01", None, Some(fp(0, 0, &["bin.dat"]))),
            cr_event("v-1", 2, "ps-01"),
            patchset_event(
                "p-2",
                3,
                "ps-02",
                None,
                Some(fp(15, 0, &["bin.dat", "src/a.rs"])),
            ),
        ];
        let state = reduce(&zero_events).unwrap();
        let drift = derive(
            &state,
            &PolicyFile::default(),
            FootprintLookup::RecordedOnly,
        )
        .unwrap();
        let change = drift.change_anchor.unwrap();
        assert_eq!(change.growth_ratio, None);
        assert_eq!(change.line_delta, 15);

        let legacy_events = vec![open_event(), patchset_event("p-1", 1, "ps-01", None, None)];
        let legacy_state = reduce(&legacy_events).unwrap();
        assert!(derive(
            &legacy_state,
            &PolicyFile::default(),
            FootprintLookup::RecordedOnly
        )
        .is_none());
    }

    #[test]
    fn brief_advisory_triggers_clear_on_new_brief_while_cumulative_scope_expanded_persists() {
        let mut policy = PolicyFile::default();
        policy.policy.scope_growth_advisory_factor = Some(2.0);
        policy.policy.scope_growth_advisory_lines = Some(10);

        let mut events = vec![
            open_event(),
            brief_event("b-1", 1),
            patchset_event("p-1", 2, "ps-01", Some("b-1"), Some(fp(10, 0, &["a.rs"]))),
            cr_event("v-1", 3, "ps-01"),
            patchset_event(
                "p-2",
                4,
                "ps-02",
                Some("b-1"),
                Some(fp(30, 0, &["a.rs", "b.rs"])),
            ),
        ];
        let tripped = derive(
            &reduce(&events).unwrap(),
            &policy,
            FootprintLookup::RecordedOnly,
        )
        .unwrap();
        assert!(tripped.routing_growth_tripped());
        assert_eq!(tripped.brief_advisory_triggers.len(), 1);
        assert!(tripped.scope_expanded);

        // Recording a new brief version and snapshotting re-bases routing
        // (`brief_advisory_triggers` clears) while cumulative `scope_expanded`
        // and `advisory_triggers` stay visible.
        events.push(brief_event("b-2", 5));
        events.push(patchset_event(
            "p-3",
            6,
            "ps-03",
            Some("b-2"),
            Some(fp(30, 0, &["a.rs", "b.rs"])),
        ));
        let rebased = derive(
            &reduce(&events).unwrap(),
            &policy,
            FootprintLookup::RecordedOnly,
        )
        .unwrap();
        assert!(!rebased.routing_growth_tripped());
        assert!(rebased.brief_advisory_triggers.is_empty());
        assert!(rebased.scope_expanded);
        assert_eq!(rebased.advisory_triggers.len(), 1);

        // A new CR under brief v2 followed by 2x growth re-trips routing.
        events.push(cr_event("v-2", 7, "ps-03"));
        events.push(patchset_event(
            "p-4",
            8,
            "ps-04",
            Some("b-2"),
            Some(fp(70, 0, &["a.rs", "b.rs", "c.rs"])),
        ));
        let retripped = derive(
            &reduce(&events).unwrap(),
            &policy,
            FootprintLookup::RecordedOnly,
        )
        .unwrap();
        assert!(retripped.routing_growth_tripped());
        assert_eq!(retripped.brief_advisory_triggers.len(), 1);
    }
}
