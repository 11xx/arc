//! Lead intent is a read-side annotation. Only status determines which guards
//! apply, and only the commands that perform an action supply its evidence.
use crate::model::{BriefCause, Event, FindingHome, Verdict};
use crate::policy::PolicyFile;
use crate::state::ChangeState;
use crate::status::StatusReport;
use anyhow::{ensure, Result};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum Guard {
    RoundLimit,
    ScopeGrowth,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum Action {
    NarrowRepair,
    ReviseScope,
    SplitFollowUp,
    Defer,
    FurtherReview,
}

impl Action {
    fn prerequisite(self) -> &'static str {
        match self {
            Self::NarrowRepair => "verify-narrower-repair",
            Self::ReviseScope => "record-causal-brief",
            Self::SplitFollowUp | Self::Defer => "record-named-deferrals",
            Self::FurtherReview => "record-review",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Basis {
    repository_id: String,
    opening_event: String,
    change_id: String,
    brief_event: Option<String>,
    brief_version: usize,
    patchset_brief: Option<String>,
    patchset: String,
    patchset_head: String,
    reviewed_patchset: Option<String>,
    verdict_event: Option<String>,
    refusals: Vec<Refusal>,
    unresolved_findings: Vec<String>,
    override_event: Option<String>,
    declared_limit: Option<u32>,
    routing_limit: Option<u32>,
    completed: Option<u32>,
    policy_rounds: Option<u32>,
    growth_factor: Option<String>,
    growth_lines: Option<u64>,
    new_files: Option<usize>,
    growth: Option<Growth>,
    policy_digest: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Refusal {
    event_id: String,
    patchset: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Growth {
    anchor_patchset: String,
    baseline_lines: u64,
    current_lines: u64,
    added_paths: usize,
    tripped: bool,
}

impl Basis {
    fn token(&self, guard: Guard) -> String {
        crate::import_authorization::digest(
            &serde_json::to_vec(&(guard, self)).expect("typed guard basis"),
        )
    }

    fn active(&self, guard: Guard) -> bool {
        match guard {
            Guard::RoundLimit => self
                .routing_limit
                .zip(self.completed)
                .is_some_and(|(limit, n)| n >= limit),
            Guard::ScopeGrowth => self.growth.as_ref().is_some_and(|growth| growth.tripped),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Decision {
    pub guard: Guard,
    pub basis: Basis,
    pub rationale_event: String,
    pub action: Action,
    pub findings: Vec<String>,
    pub home: Option<FindingHome>,
}

impl Decision {
    pub fn validate(&self, event: &Event) -> Result<()> {
        ensure!(
            event.on_behalf_of.is_none()
                && !event.actor.trim().is_empty()
                && event.actor_source.is_some_and(|source| source.declared()),
            "guard decision requires a declared lead actor"
        );
        ensure!(
            self.basis.change_id == event.change_id
                && self.basis.active(self.guard)
                && !self.basis.refusals.is_empty()
                && !self.rationale_event.trim().is_empty(),
            "guard decision needs an active basis and a rationale on its change"
        );
        let named = matches!(self.action, Action::Defer | Action::SplitFollowUp);
        ensure!(self.home.is_some() == named && (!named || !self.findings.is_empty()),
            "defer and split-follow-up require --home and one or more --finding targets; other actions take no home");
        if let Some(home) = &self.home {
            ensure!(
                !home.reference().trim().is_empty() && home.reference() != event.change_id,
                "invalid guard decision home"
            );
            ensure!(
                self.action != Action::SplitFollowUp || matches!(home, FindingHome::Change(_)),
                "split-follow-up requires a change home"
            );
        }
        let mut seen = BTreeSet::new();
        for id in &self.findings {
            ensure!(
                seen.insert(id) && self.basis.unresolved_findings.contains(id),
                "expected unique exact unresolved finding IDs"
            );
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Record {
    event_id: String,
    actor: String,
    origin: String,
    #[serde(skip)]
    pub next_scope_event: Option<String>,
    #[serde(flatten)]
    decision: Decision,
}

impl Record {
    pub fn replay(state: &ChangeState, event: &Event, decision: &Decision) -> Result<Self> {
        decision.validate(event)?;
        let basis = &decision.basis;
        ensure!(
            state.review_round_origin.0 == basis.opening_event
                && state.review_round_origin.1 == basis.repository_id
                && state
                    .kept
                    .iter()
                    .any(|k| k.event_id == decision.rationale_event && !k.body.trim().is_empty())
                && state.patchsets.iter().any(|p| p.id == basis.patchset
                    && p.brief_ref.as_ref().map(|b| &b.event_id) == basis.patchset_brief.as_ref())
                && match (&basis.brief_event, basis.brief_version) {
                    (None, 0) => true,
                    (Some(id), n) if n > 0 => state.briefs.iter().any(|b| &b.event_id == id),
                    _ => false,
                }
                && match (&basis.verdict_event, &basis.reviewed_patchset) {
                    (None, None) => true,
                    (Some(id), Some(patchset)) => state
                        .verdicts
                        .iter()
                        .any(|v| &v.event_id == id && &v.patchset_id == patchset),
                    _ => false,
                }
                && basis.refusals.iter().all(|r| state
                    .verdicts
                    .iter()
                    .any(|v| v.event_id == r.event_id
                        && v.patchset_id == r.patchset
                        && v.verdict == Verdict::ChangesRequested))
                && basis
                    .unresolved_findings
                    .iter()
                    .all(|id| state.findings.contains_key(id)),
            "guard decision references missing or mismatched change evidence"
        );
        Ok(Self {
            event_id: event.event_id.clone(),
            actor: event.actor.clone(),
            origin: event.repository_id.clone(),
            next_scope_event: None,
            decision: decision.clone(),
        })
    }

    fn local(&self, state: &ChangeState) -> bool {
        state.privilege_scope.as_ref().is_some_and(|scope| {
            self.origin == scope.local_origin
                && !scope.imported_event_ids.contains(&self.event_id)
                && scope.permits(
                    &self.event_id,
                    &self.origin,
                    crate::import_authorization::Role::Facts,
                )
        })
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct History {
    #[serde(flatten)]
    record: Record,
    standing: &'static str,
    conflicting: bool,
    prerequisite: Option<&'static str>,
    performed_by_events: Vec<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Entry {
    pub state: &'static str,
    pub token: Option<String>,
    pub actor: Option<String>,
    pub event_id: Option<String>,
    pub action: Option<Action>,
    pub rationale_event: Option<String>,
    pub prerequisite: Option<&'static str>,
    pub conflicting_history: bool,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Report {
    role: &'static str,
    pub basis: Basis,
    pub round_limit: Option<Entry>,
    pub scope_growth: Option<Entry>,
    pub history: Vec<History>,
    effects: Vec<Effect>,
    pub unavailable: Option<&'static str>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "kebab-case")]
enum Effect {
    RoundOverride {
        event_id: String,
        actor: String,
        rounds: Option<u32>,
        unlimited: bool,
        eligible: bool,
    },
    CausalBrief {
        event_id: String,
        actor: String,
        causes: Vec<String>,
    },
    Deferral {
        event_id: String,
        actor: String,
        finding: String,
        home: FindingHome,
    },
}

fn effects(state: &ChangeState) -> Vec<Effect> {
    let mut effects = Vec::new();
    if let Some(limit) = &state.review_rounds_override {
        effects.push(Effect::RoundOverride {
            event_id: limit.event_id.clone(),
            actor: limit.actor.clone(),
            rounds: limit.rounds.map(std::num::NonZeroU32::get),
            unlimited: limit.unlimited,
            eligible: crate::status::waiver_fact(state, &limit.event_id, &limit.origin_replica_id),
        });
    }
    for brief in &state.briefs {
        let causes: Vec<_> = brief
            .caused_by
            .iter()
            .filter_map(|cause| match cause {
                BriefCause::Finding { finding_id } => Some(finding_id.clone()),
                BriefCause::Verdict { event_id } => Some(event_id.clone()),
                _ => None,
            })
            .collect();
        if !causes.is_empty() {
            effects.push(Effect::CausalBrief {
                event_id: brief.event_id.clone(),
                actor: brief.actor.clone(),
                causes,
            });
        }
    }
    for finding in state.findings.values() {
        if let Some((entry, deferral)) = finding.current_deferral() {
            effects.push(Effect::Deferral {
                event_id: entry.event_id.clone(),
                actor: entry.actor.clone(),
                finding: finding.id.clone(),
                home: deferral.home.clone(),
            });
        }
    }
    effects
}

fn performed(state: &ChangeState, record: &Record, effects: &[Effect]) -> Vec<String> {
    let choice = &record.decision;
    // Evidence can close the episode itself (a causal brief or review).
    // An action after a different episode began cannot answer this choice.
    let cutoff = [
        record.next_scope_event.as_ref(),
        state
            .verdicts
            .iter()
            .find(|v| {
                v.event_id > record.event_id
                    && state.review_eligible(&v.event_id, &v.origin_replica_id)
            })
            .map(|v| &v.event_id),
        state
            .review_rounds_override
            .as_ref()
            .filter(|r| {
                r.event_id > record.event_id
                    && crate::status::waiver_fact(state, &r.event_id, &r.origin_replica_id)
            })
            .map(|r| &r.event_id),
        state
            .guard_decisions
            .iter()
            .find(|other| {
                other.event_id > record.event_id
                    && other.decision.guard == choice.guard
                    && other.local(state)
            })
            .map(|r| &r.event_id),
    ]
    .into_iter()
    .flatten()
    .min();
    let later = |id: &String| id > &record.event_id && cutoff.is_none_or(|end| id <= end);
    match choice.action {
        // A smaller footprint alone cannot prove that a repair met its brief.
        Action::NarrowRepair => Vec::new(),
        Action::ReviseScope => effects
            .iter()
            .find_map(|effect| match effect {
                Effect::CausalBrief {
                    event_id, causes, ..
                } if later(event_id)
                    && causes.iter().any(|id| {
                        choice.basis.refusals.iter().any(|r| &r.event_id == id)
                            || choice.findings.contains(id)
                    }) =>
                {
                    Some(event_id.clone())
                }
                _ => None,
            })
            .into_iter()
            .collect(),
        Action::SplitFollowUp | Action::Defer => effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::Deferral {
                    event_id,
                    finding,
                    home,
                    ..
                } if later(event_id)
                    && choice.findings.contains(finding)
                    && choice.home.as_ref() == Some(home) =>
                {
                    Some(event_id.clone())
                }
                _ => None,
            })
            .collect(),
        Action::FurtherReview => state
            .verdicts
            .iter()
            .filter(|v| {
                later(&v.event_id)
                    && v.patchset_id == choice.basis.patchset
                    && state.review_eligible(&v.event_id, &v.origin_replica_id)
            })
            .map(|v| v.event_id.clone())
            .collect(),
    }
}

pub fn derive(
    state: &ChangeState,
    report: &StatusReport,
    policy: &PolicyFile,
    unreadable: bool,
) -> Option<Report> {
    let patch = state.latest_patchset()?;
    let rounds = report.at_review_round_limit();
    let growth = !state.is_closed() && report.scope_growth_tripped();
    if !rounds
        && !growth
        && state.guard_decisions.is_empty()
        && !state
            .verdicts
            .iter()
            .any(|v| v.verdict == Verdict::ChangesRequested)
    {
        return None;
    }
    let anchor =
        crate::scope_drift::earliest_eligible_cr_patchset_for_brief(state, &patch.brief_ref);
    let measured = report
        .scope_drift
        .as_ref()
        .and_then(|d| d.brief_anchor.as_ref().or(d.change_anchor.as_ref()))
        .filter(|d| anchor.is_some_and(|p| p.id == d.anchor_patchset_id));
    let unavailable = if unreadable {
        Some("policy-unavailable")
    } else if report.verdict_contested {
        Some("contested-verdict")
    } else if anchor.is_some() && measured.is_none() {
        Some("scope-drift-unavailable")
    } else {
        None
    };
    let mut rules = policy.sources.as_map();
    rules.retain(|rule, _| {
        rule.starts_with("review.")
            || rule.starts_with("danger.")
            || rule.starts_with("policy.scope_")
            || rule.starts_with("policy.forbid_self_approval")
            || rule.starts_with("policy.review_")
    });
    let basis = Basis {
        repository_id: state.review_round_origin.1.clone(),
        opening_event: state.review_round_origin.0.clone(),
        change_id: state.change_id.clone(),
        brief_event: state.latest_brief().map(|b| b.event_id.clone()),
        brief_version: state.briefs.len(),
        patchset_brief: patch.brief_ref.as_ref().map(|b| b.event_id.clone()),
        patchset: patch.id.clone(),
        patchset_head: patch.head.clone(),
        reviewed_patchset: state.latest_verdict().map(|v| v.patchset_id.clone()),
        verdict_event: state.latest_verdict().map(|v| v.event_id.clone()),
        refusals: state
            .verdicts
            .iter()
            .filter(|v| {
                v.verdict == Verdict::ChangesRequested
                    && state.review_eligible(&v.event_id, &v.origin_replica_id)
            })
            .map(|v| Refusal {
                event_id: v.event_id.clone(),
                patchset: v.patchset_id.clone(),
            })
            .collect(),
        unresolved_findings: report
            .findings
            .iter()
            .filter(|f| f.unresolved())
            .map(|f| f.id.clone())
            .collect(),
        override_event: state
            .review_rounds_override
            .as_ref()
            .filter(|r| crate::status::waiver_fact(state, &r.event_id, &r.origin_replica_id))
            .map(|r| r.event_id.clone()),
        declared_limit: report.review_rounds,
        routing_limit: report.routing_review_rounds,
        completed: report.review_rounds_completed,
        policy_rounds: policy.review.rounds.map(std::num::NonZeroU32::get),
        growth_factor: policy
            .policy
            .scope_growth_advisory_factor
            .map(|n| n.to_string()),
        growth_lines: policy.policy.scope_growth_advisory_lines,
        new_files: policy.policy.scope_new_files_advisory,
        growth: measured.map(|d| Growth {
            anchor_patchset: d.anchor_patchset_id.clone(),
            baseline_lines: d.baseline_total_lines,
            current_lines: d.current_total_lines,
            added_paths: d.new_paths.len(),
            tripped: growth,
        }),
        policy_digest: crate::import_authorization::digest(
            &serde_json::to_vec(&rules).expect("policy sources"),
        ),
    };
    let effects = effects(state);
    let history: Vec<_> = state
        .guard_decisions
        .iter()
        .map(|record| {
            let choice = &record.decision;
            let standing = if !record.local(state) {
                "imported-history"
            } else if state.is_closed() || choice.basis != basis {
                "invalidated"
            } else if unavailable.is_some() {
                "unconfirmed"
            } else {
                "current"
            };
            let performed_by_events = performed(state, record, &effects);
            let required = match choice.action {
                Action::Defer | Action::SplitFollowUp => choice.findings.len(),
                _ => 1,
            };
            let conflicting = state.guard_decisions.iter().any(|other| {
                other.decision.guard == choice.guard
                    && other.decision.basis == choice.basis
                    && &other.decision != choice
            });
            History {
                record: record.clone(),
                standing,
                conflicting,
                prerequisite: (performed_by_events.len() < required)
                    .then(|| choice.action.prerequisite()),
                performed_by_events,
            }
        })
        .collect();
    let project = |guard| {
        let conflicting_history = history.iter().any(|h| {
            h.conflicting && h.record.decision.guard == guard && h.record.decision.basis == basis
        });
        let mut local = history
            .iter()
            .filter(|h| h.record.decision.guard == guard && h.standing == "current");
        let first = local.next();
        let conflict = local.next().is_some();
        let current = first.filter(|_| !conflict);
        let state = if unavailable.is_some() {
            "unconfirmed"
        } else if conflict {
            "conflict"
        } else if current.is_some() {
            "decided"
        } else {
            "pending"
        };
        Entry {
            state,
            token: (state == "pending").then(|| basis.token(guard)),
            actor: current.map(|h| h.record.actor.clone()),
            event_id: current.map(|h| h.record.event_id.clone()),
            action: current.map(|h| h.record.decision.action),
            rationale_event: current.map(|h| h.record.decision.rationale_event.clone()),
            prerequisite: current.and_then(|h| h.prerequisite),
            conflicting_history,
        }
    };
    Some(Report {
        role: "lead",
        round_limit: rounds.then(|| project(Guard::RoundLimit)),
        scope_growth: growth.then(|| project(Guard::ScopeGrowth)),
        basis,
        history,
        effects,
        unavailable,
    })
}

impl Report {
    pub fn entry(&self, guard: Guard) -> Option<&Entry> {
        match guard {
            Guard::RoundLimit => self.round_limit.as_ref(),
            Guard::ScopeGrowth => self.scope_growth.as_ref(),
        }
    }

    pub fn summary(&self) -> String {
        let mut lines = Vec::new();
        for (name, entry) in [
            ("round-limit", &self.round_limit),
            ("scope-growth", &self.scope_growth),
        ] {
            if let Some(e) = entry {
                let mut line = format!("{name} (lead) {}", e.state);
                if let (Some(actor), Some(action), Some(event)) = (&e.actor, e.action, &e.event_id)
                {
                    line.push_str(&format!(
                        " by {actor} · {} · {event}",
                        action.to_possible_value().unwrap().get_name()
                    ));
                }
                if let Some(rationale) = &e.rationale_event {
                    line.push_str(&format!(" · rationale {rationale}"));
                }
                if let Some(needed) = e.prerequisite {
                    line.push_str(&format!(" · needs {needed}"));
                }
                if e.conflicting_history {
                    line.push_str(" · conflicting history");
                }
                lines.push(line);
            }
        }
        if !self.history.is_empty() {
            lines.push(format!(
                "{} decision(s) · inspect status --get review_guards",
                self.history.len()
            ));
        }
        lines.join(" / ")
    }
}

#[derive(clap::Args)]
pub struct Args {
    /// Open change ID or unique prefix
    pub change: String,
    /// Select one trigger. The other keeps its own decision
    #[arg(value_enum)]
    pub guard: Guard,
    /// Intended action. A split names a change as the home of the findings
    #[arg(value_enum)]
    pub action: Action,
    /// Exact token from review_guards.round_limit.token or review_guards.scope_growth.token
    #[arg(long)]
    pub basis: String,
    /// Full event ID from arc keep on this change
    #[arg(long)]
    pub rationale_event: String,
    /// Exact unresolved finding ID, repeatable. Required for defer and split-follow-up
    #[arg(long)]
    pub finding: Vec<String>,
    /// Open change, journal artifact or series item for defer, open change for split-follow-up
    #[arg(long)]
    pub home: Option<String>,
}
