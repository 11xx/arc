//! Cost judgements use command observations without changing evidence identity.

use crate::gate_suspension::Suspension;
use crate::gates::{Gate, GatesFile};
use anyhow::Result;
use serde::{Deserialize, Deserializer, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetSource {
    pub milliseconds: u64,
    pub source: String,
}

/// How a destination judges a completed, measured pass whose elapsed `run_ms`
/// exceeds its effective time budget.
///
/// Variant order defines strictness precedence (`Advisory < Legacy < Hard`):
/// stricter applicable declarations and operator restrictions always win.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BudgetMode {
    /// Advisory time target on ordinary integration: a completed, measured,
    /// otherwise-eligible pass over budget is accepted as an `AdvisoryOverrun`
    /// while preserving host evidence and recording the overrun. Never applies
    /// on publication.
    Advisory,
    /// Unmarked / legacy budget enforcement: over budget blocks unless excused
    /// by a valid busy-host work proof or an active local budget suspension.
    #[default]
    Legacy,
    /// Explicitly hard performance limit: must fit within budget even on a
    /// busy host or under a local budget suspension.
    Hard,
}

impl BudgetMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Advisory => "advisory",
            Self::Legacy => "legacy",
            Self::Hard => "hard",
        }
    }

    pub fn is_legacy(self) -> bool {
        self == Self::Legacy
    }

    /// Deterministic strictness precedence: `Hard` > `Legacy` > `Advisory`.
    pub fn strictest(self, other: Self) -> Self {
        self.max(other)
    }

    pub fn strictest_opt(left: Option<Self>, right: Option<Self>) -> Option<Self> {
        match (left, right) {
            (Some(a), Some(b)) => Some(a.strictest(b)),
            (a, b) => a.or(b),
        }
    }

    /// Resolve the strictest mode across multiple applicable declarations,
    /// such as members of a mixed landing.
    #[cfg(test)]
    pub fn strictest_of(modes: impl IntoIterator<Item = Self>) -> Option<Self> {
        modes.into_iter().reduce(Self::strictest)
    }

    /// Publication always resolves strict (no advisory effect); `Hard` stays
    /// `Hard`, and `Advisory` resolves to `Legacy`.
    pub fn effective_for_surface(self, surface: BudgetSurface) -> Self {
        match (self, surface) {
            (Self::Advisory, BudgetSurface::Publication) => Self::Legacy,
            (mode, _) => mode,
        }
    }
}

/// Provenance naming which declaration contributed a budget mode.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct BudgetModeSource {
    pub mode: BudgetMode,
    pub source: String,
}

/// The workflow surface judging a verification receipt's time budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BudgetSurface {
    /// Ordinary integration surfaces (verification, reuse, status, queue,
    /// landing, accept, provisional, candidate).
    Integration,
    /// Release/publication verification. Never grants advisory overrun
    /// acceptance or honors local budget suspensions.
    Publication,
}

/// Raw execution correctness and completion status, independent of time target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionOutcome {
    pub result: crate::model::VerifyResult,
    pub timed_out: bool,
    pub interrupted: bool,
}

impl ExecutionOutcome {
    pub fn completed_pass() -> Self {
        Self {
            result: crate::model::VerifyResult::Pass,
            timed_out: false,
            interrupted: false,
        }
    }

    pub fn from_receipt(result: crate::model::VerifyResult, timed_out: bool) -> Self {
        Self {
            result,
            timed_out,
            interrupted: false,
        }
    }

    /// True only when the command completed cleanly with a raw pass (neither
    /// failed, not-admitted, bypassed, timed out, nor interrupted).
    pub fn is_completed_pass(self) -> bool {
        self.result == crate::model::VerifyResult::Pass && !self.timed_out && !self.interrupted
    }
}

/// Explicit typed basis explaining how a destination judged a verification
/// receipt's time budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BudgetAcceptanceBasis {
    /// Gate declares no effective budget; elapsed time does not gate acceptance.
    Unbudgeted,
    /// Completed pass with measured `run_ms <= budget_ms`.
    WithinBudget,
    /// Completed pass over budget, accepted under `Legacy` mode (or publication
    /// strict path) via a valid busy-host work proof.
    BusyHostExcused,
    /// Completed pass over budget, accepted under `Legacy` integration mode via
    /// an active local budget suspension covering this gate.
    Suspended,
    /// Completed, measured pass over budget, accepted on an ordinary
    /// integration surface under `Advisory` mode. Never sets a target, seeds a
    /// work reference or base pass, earns a raise, or validates an absent
    /// measurement.
    AdvisoryOverrun,
    /// Refused because `run_ms > budget_ms` under the destination's effective
    /// policy (`Hard`, `Legacy` without valid excuse/suspension, or
    /// `Publication` without valid excuse).
    RefusedOverBudget,
    /// Refused because a budget is declared and `run_ms` is absent (including
    /// under `Advisory` mode).
    RefusedUnmeasured,
    /// Refused because the command did not produce a completed raw pass
    /// (failed, timed out, interrupted, not-admitted, or bypassed).
    RefusedNotPassed,
}

impl BudgetAcceptanceBasis {
    pub fn accepted(self) -> bool {
        matches!(
            self,
            Self::Unbudgeted
                | Self::WithinBudget
                | Self::BusyHostExcused
                | Self::Suspended
                | Self::AdvisoryOverrun
        )
    }

    /// No budget, or a completed pass within budget: the only receipts that may
    /// seed work references, base passes, or targets.
    #[cfg(test)]
    pub fn fits(self) -> bool {
        matches!(self, Self::Unbudgeted | Self::WithinBudget)
    }

    pub fn is_advisory_overrun(self) -> bool {
        self == Self::AdvisoryOverrun
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unbudgeted => "unbudgeted",
            Self::WithinBudget => "within-budget",
            Self::BusyHostExcused => "busy-host-excused",
            Self::Suspended => "suspended",
            Self::AdvisoryOverrun => "advisory-overrun",
            Self::RefusedOverBudget => "refused-over-budget",
            Self::RefusedUnmeasured => "refused-unmeasured",
            Self::RefusedNotPassed => "refused-not-passed",
        }
    }
}

/// Destination policy inputs for judging a verification receipt's time budget.
#[derive(Debug, Clone)]
pub struct DestinationBudgetPolicy<'a> {
    pub budget_ms: Option<u64>,
    pub budget_sources: &'a [BudgetSource],
    pub mode: BudgetMode,
    pub mode_sources: &'a [BudgetModeSource],
    pub surface: BudgetSurface,
    pub suspension: Option<&'a Suspension>,
}

/// Canonical destination decision separating raw outcome, fit (`run_ms <=
/// budget_ms`), execution timeout/interruption, busy-host/suspension, and
/// destination budget mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DestinationBudgetDecision {
    pub raw_passed: bool,
    pub timed_out: bool,
    pub interrupted: bool,
    pub declared_mode: BudgetMode,
    pub effective_mode: BudgetMode,
    pub surface: BudgetSurface,
    pub basis: BudgetAcceptanceBasis,
    pub budget_ms: Option<u64>,
    pub run_ms: Option<u64>,
    pub excess_ms: Option<u64>,
    pub sources: Vec<BudgetSource>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mode_sources: Vec<BudgetModeSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excuse: Option<Box<crate::gate_work::Excuse>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suspension: Option<Box<Suspension>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raise_allowance_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raise_budget_max_ms: Option<u64>,
}

impl DestinationBudgetDecision {
    pub fn accepted(&self) -> bool {
        self.basis.accepted()
    }

    #[cfg(test)]
    pub fn fits(&self) -> bool {
        self.basis.fits()
    }

    #[cfg(test)]
    pub fn is_advisory_overrun(&self) -> bool {
        self.basis.is_advisory_overrun()
    }

    pub fn has_busy_host_explanation(&self) -> bool {
        self.excuse.is_some()
    }

    /// Project this destination decision onto a `BudgetJudgement` for durable
    /// at-run receipt storage.
    pub fn to_judgement(&self) -> BudgetJudgement {
        let verdict = match self.basis {
            BudgetAcceptanceBasis::Unbudgeted => BudgetVerdict::Undeclared,
            BudgetAcceptanceBasis::WithinBudget => BudgetVerdict::WithinBudget,
            BudgetAcceptanceBasis::BusyHostExcused => BudgetVerdict::Excused,
            BudgetAcceptanceBasis::Suspended => BudgetVerdict::Suspended,
            BudgetAcceptanceBasis::AdvisoryOverrun => BudgetVerdict::AdvisoryOverrun,
            BudgetAcceptanceBasis::RefusedUnmeasured => BudgetVerdict::Unmeasured,
            BudgetAcceptanceBasis::RefusedOverBudget => BudgetVerdict::OverBudget,
            BudgetAcceptanceBasis::RefusedNotPassed => match (self.budget_ms, self.run_ms) {
                (None, _) => BudgetVerdict::Undeclared,
                (Some(_), None) => BudgetVerdict::Unmeasured,
                (Some(b), Some(r)) if r > b => BudgetVerdict::OverBudget,
                (Some(_), Some(_)) => BudgetVerdict::WithinBudget,
            },
        };
        BudgetJudgement {
            excuse: self.excuse.clone(),
            suspension: self.suspension.clone(),
            raise_allowance_ms: self.raise_allowance_ms,
            raise_budget_max_ms: self.raise_budget_max_ms,
            budget_mode: Some(self.effective_mode),
            budget_acceptance_basis: Some(self.basis),
            verdict,
            budget_ms: self.budget_ms,
            run_ms: self.run_ms,
            excess_ms: self.excess_ms,
            sources: self.sources.clone(),
        }
    }
}

/// Canonical destination decision function evaluating raw outcome, time target
/// fit, execution timeout/interruption, busy-host/suspension, surface
/// strictness, and effective budget mode.
pub fn decide_destination(
    outcome: ExecutionOutcome,
    policy: &DestinationBudgetPolicy<'_>,
    timing: &crate::verification_timing::VerificationTiming,
) -> DestinationBudgetDecision {
    let effective_mode = policy.mode.effective_for_surface(policy.surface);
    let run_ms = timing.run_ms;
    let excess_ms = run_ms
        .zip(policy.budget_ms)
        .map(|(r, b)| r.saturating_sub(b));
    let raw_passed = outcome.is_completed_pass();

    if !raw_passed {
        return DestinationBudgetDecision {
            raw_passed: false,
            timed_out: outcome.timed_out,
            interrupted: outcome.interrupted,
            declared_mode: policy.mode,
            effective_mode,
            surface: policy.surface,
            basis: BudgetAcceptanceBasis::RefusedNotPassed,
            budget_ms: policy.budget_ms,
            run_ms,
            excess_ms,
            sources: policy.budget_sources.to_vec(),
            mode_sources: policy.mode_sources.to_vec(),
            excuse: None,
            suspension: None,
            raise_allowance_ms: None,
            raise_budget_max_ms: None,
        };
    }

    let (basis, excuse, suspension) = match (policy.budget_ms, run_ms) {
        (None, _) => (BudgetAcceptanceBasis::Unbudgeted, None, None),
        (Some(_), None) => (BudgetAcceptanceBasis::RefusedUnmeasured, None, None),
        (Some(b), Some(r)) if r <= b => (BudgetAcceptanceBasis::WithinBudget, None, None),
        (Some(b), Some(_)) => match effective_mode {
            BudgetMode::Hard => (BudgetAcceptanceBasis::RefusedOverBudget, None, None),
            BudgetMode::Legacy => {
                let excuse = crate::gate_work::excuse(timing, b);
                if let Some(excuse) = excuse {
                    (
                        BudgetAcceptanceBasis::BusyHostExcused,
                        Some(Box::new(excuse)),
                        None,
                    )
                } else if let Some(suspension) = crate::gate_suspension::applicable(
                    effective_mode,
                    policy.surface,
                    policy.suspension,
                ) {
                    (
                        BudgetAcceptanceBasis::Suspended,
                        None,
                        Some(Box::new(suspension.clone())),
                    )
                } else {
                    (BudgetAcceptanceBasis::RefusedOverBudget, None, None)
                }
            }
            BudgetMode::Advisory => {
                // Preserve any valid busy-host explanation as attribution
                // evidence without changing the acceptance basis.
                let excuse = crate::gate_work::excuse(timing, b).map(Box::new);
                (BudgetAcceptanceBasis::AdvisoryOverrun, excuse, None)
            }
        },
    };

    DestinationBudgetDecision {
        raw_passed: true,
        timed_out: false,
        interrupted: false,
        declared_mode: policy.mode,
        effective_mode,
        surface: policy.surface,
        basis,
        budget_ms: policy.budget_ms,
        run_ms,
        excess_ms,
        sources: policy.budget_sources.to_vec(),
        mode_sources: policy.mode_sources.to_vec(),
        excuse,
        suspension,
        raise_allowance_ms: None,
        raise_budget_max_ms: None,
    }
}

/// Whether the recorded at-run budget judgement accepted an advisory overrun.
pub fn was_advisory_overrun(timing: &crate::verification_timing::VerificationTiming) -> bool {
    timing.budget_at_run.as_ref().is_some_and(|b| {
        b.verdict == BudgetVerdict::AdvisoryOverrun
            || b.budget_acceptance_basis == Some(BudgetAcceptanceBasis::AdvisoryOverrun)
    })
}

/// Whether `payload` carries budget-mode (`advisory`/`hard`) or advisory-overrun
/// semantics that older store readers (format <= 16) must not open.
pub fn payload_uses_budget_mode(payload: &crate::model::Payload) -> bool {
    use crate::model::Payload;
    let uses = |timing: &crate::verification_timing::VerificationTiming| {
        was_advisory_overrun(timing)
            || timing
                .budget_at_run
                .as_ref()
                .is_some_and(|judgement| judgement.uses_budget_mode())
    };
    let basis_uses = |basis: &crate::model::AuthorizationBasis| {
        basis
            .gate_budget_authorizations
            .values()
            .any(crate::model::GateBudgetAuthorization::uses_budget_mode_format)
            || basis
                .gates
                .values()
                .any(|gate| gate.budget_mode.is_some_and(|mode| !mode.is_legacy()))
    };
    match payload {
        Payload::VerificationRecorded { timing, .. }
        | Payload::CandidateVerified { timing, .. } => uses(timing),
        Payload::PublicationVerified { gates, .. } => {
            gates.values().any(|receipt| uses(&receipt.timing))
        }
        Payload::ChangeIntegrated {
            authorization: Some(basis),
            ..
        }
        | Payload::ChangeProvisionallyIntegrated {
            authorization: basis,
            ..
        }
        | Payload::ReadyToSend {
            authorization: basis,
            ..
        } => basis_uses(basis),
        Payload::LandingCompleted { members, .. } => members
            .iter()
            .any(|member| basis_uses(&member.authorization)),
        _ => false,
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetRules {
    #[serde(default, deserialize_with = "crate::gate_raise::percentage")]
    pub raise: Option<u64>,
    #[serde(default, deserialize_with = "crate::gate_raise::positive")]
    pub raise_per: Option<u64>,
    /// Generated and vendored paths excluded from allowance counting.
    #[serde(default)]
    pub exclude: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_ms")]
    pub total: Option<u64>,
    #[serde(default)]
    pub sources: Vec<BudgetSource>,
}

pub fn deserialize_ms<'de, D: Deserializer<'de>>(
    de: D,
) -> std::result::Result<Option<u64>, D::Error> {
    use serde::de::Error;
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Value {
        Text(String),
        Milliseconds(u64),
    }
    Option::<Value>::deserialize(de)?
        .map(|v| match v {
            Value::Text(s) => crate::commands::parse_duration_ms(&s).map_err(D::Error::custom),
            Value::Milliseconds(ms) if ms > 0 => Ok(ms),
            _ => Err(D::Error::custom("budget must be positive")),
        })
        .transpose()
}

fn budgeted_authorization(basis: &crate::model::AuthorizationBasis) -> bool {
    basis.budget_rules.is_some() || basis.gates.values().any(|g| g.budget_ms.is_some())
}

pub fn budgeted_payload(payload: &crate::model::Payload) -> bool {
    use crate::model::Payload;
    match payload {
        Payload::VerificationRecorded { timing, .. }
        | Payload::CandidateVerified { timing, .. } => timing.budget_at_run.is_some(),
        Payload::PublicationVerified {
            gates,
            budget_accepted,
            ..
        } => {
            budget_accepted.is_some()
                || gates
                    .values()
                    .any(|receipt| receipt.timing.budget_at_run.is_some())
        }
        Payload::ChangeIntegrated {
            authorization: Some(basis),
            ..
        }
        | Payload::ChangeProvisionallyIntegrated {
            authorization: basis,
            ..
        }
        | Payload::ReadyToSend {
            authorization: basis,
            ..
        } => budgeted_authorization(basis),
        Payload::LandingCompleted { members, .. } => members
            .iter()
            .any(|m| budgeted_authorization(&m.authorization)),
        Payload::GateBudgetRaised { .. } => true,
        Payload::PatchsetAdded {
            budget_raise_ids, ..
        } => !budget_raise_ids.is_empty(),
        _ => false,
    }
}

fn minimum(left: Option<u64>, right: Option<u64>) -> Option<u64> {
    match (left, right) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

pub fn removal_error(gate: Option<&str>) -> String {
    match gate {
        Some(name) => format!("budget: gate {name} keeps its declaration but removes its budget; restore the budget or remove the gate"),
        None => "budget: cannot remove [budget] total while gates remain; restore the total or remove every gate".into(),
    }
}

pub fn merge_probes(
    into: &mut Option<crate::gates::ProbeDefaults>,
    other: Option<crate::gates::ProbeDefaults>,
) {
    if let Some(other) = other {
        let current = into.get_or_insert_with(crate::gates::ProbeDefaults::default);
        current.budget = minimum(current.budget, other.budget);
        current.timeout = minimum(current.timeout, other.timeout);
        current.test_paths.extend(other.test_paths);
        current.test_paths.sort();
        current.test_paths.dedup();
        current.budget_sources.extend(other.budget_sources);
        current
            .budget_sources
            .sort_by(|a, b| (&a.source, a.milliseconds).cmp(&(&b.source, b.milliseconds)));
        current.budget_sources.dedup();
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EffectiveProbeBounds {
    pub budget_ms: Option<u64>,
    pub budget_sources: Vec<BudgetSource>,
    pub timeout_seconds: Option<u64>,
}

pub fn merge_rules(into: &mut Option<BudgetRules>, other: Option<BudgetRules>) {
    if let Some(other) = other {
        let current = into.get_or_insert_with(BudgetRules::default);
        current.total = minimum(current.total, other.total);
        current.raise = minimum(current.raise, other.raise);
        current.raise_per = current.raise_per.into_iter().chain(other.raise_per).max();
        current.exclude.extend(other.exclude);
        current.exclude.sort();
        current.exclude.dedup();
        current.sources.extend(other.sources);
        current
            .sources
            .sort_by(|a, b| (&a.source, a.milliseconds).cmp(&(&b.source, b.milliseconds)));
        current.sources.dedup();
    }
}

impl Gate {
    pub fn effective_budget(&self) -> Option<u64> {
        if self.gate_trailers.change_size == Some(crate::gate_trailers::ChangeSize::Interface) {
            self.interface_budget.or(self.budget)
        } else {
            self.budget
        }
    }

    pub fn effective_budget_sources(&self) -> &[BudgetSource] {
        if self.gate_trailers.change_size == Some(crate::gate_trailers::ChangeSize::Interface)
            && self.interface_budget.is_some()
        {
            &self.interface_budget_sources
        } else {
            &self.budget_sources
        }
    }

    /// Effective destination budget mode for this gate; unmarked gates default
    /// to `BudgetMode::Legacy`.
    pub fn effective_budget_mode(&self) -> BudgetMode {
        self.budget_mode.unwrap_or(BudgetMode::Legacy)
    }

    /// Effective budget mode for `surface`: publication always strips advisory
    /// acceptance while preserving `Hard`.
    pub fn effective_budget_mode_for(&self, surface: BudgetSurface) -> BudgetMode {
        self.effective_budget_mode().effective_for_surface(surface)
    }

    pub fn effective_budget_mode_sources(&self) -> &[BudgetModeSource] {
        &self.budget_mode_sources
    }

    /// Canonical destination budget decision for this gate on `surface`.
    pub fn destination_budget_decision(
        &self,
        outcome: ExecutionOutcome,
        surface: BudgetSurface,
        timing: &crate::verification_timing::VerificationTiming,
    ) -> DestinationBudgetDecision {
        let mut decision = decide_destination(
            outcome,
            &DestinationBudgetPolicy {
                budget_ms: self.effective_budget(),
                budget_sources: self.effective_budget_sources(),
                mode: self.effective_budget_mode(),
                mode_sources: self.effective_budget_mode_sources(),
                surface,
                suspension: crate::gate_suspension::current(self.budget_suspension.as_deref()),
            },
            timing,
        );
        decision.raise_allowance_ms = self.raise_allowance_ms;
        decision.raise_budget_max_ms = self.raise_budget_max_ms;
        decision
    }

    /// Project the canonical destination budget decision onto a `BudgetJudgement`.
    pub fn destination_budget_judgement(
        &self,
        outcome: ExecutionOutcome,
        surface: BudgetSurface,
        timing: &crate::verification_timing::VerificationTiming,
    ) -> BudgetJudgement {
        self.destination_budget_decision(outcome, surface, timing)
            .to_judgement()
    }

    pub fn absorb_budget(&mut self, other: &Gate) {
        // Merge effective caps for both ordinary and interface runs so neither
        // a branch change nor an operator policy can be bypassed by an omitted
        // `interface_budget` on the stricter layer.
        let any_interface = self.interface_budget.is_some() || other.interface_budget.is_some();
        if any_interface {
            let self_iface = self.interface_budget.or(self.budget);
            let other_iface = other.interface_budget.or(other.budget);
            if self.interface_budget.is_none() {
                self.interface_budget_sources
                    .extend(self.budget_sources.clone());
            }
            if other.interface_budget.is_some() {
                self.interface_budget_sources
                    .extend(other.interface_budget_sources.clone());
            } else {
                self.interface_budget_sources
                    .extend(other.budget_sources.clone());
            }
            self.interface_budget_sources
                .sort_by(|a, b| (&a.source, a.milliseconds).cmp(&(&b.source, b.milliseconds)));
            self.interface_budget_sources.dedup();
            self.interface_budget = minimum(self_iface, other_iface);
        }
        self.budget = minimum(self.budget, other.budget);
        self.budget_sources.extend(other.budget_sources.clone());
        self.budget_sources
            .sort_by(|a, b| (&a.source, a.milliseconds).cmp(&(&b.source, b.milliseconds)));
        self.budget_sources.dedup();
        self.budget_mode = BudgetMode::strictest_opt(self.budget_mode, other.budget_mode);
        self.budget_mode_sources
            .extend(other.budget_mode_sources.clone());
        self.budget_mode_sources
            .sort_by(|a, b| (&a.source, a.mode).cmp(&(&b.source, b.mode)));
        self.budget_mode_sources.dedup();
    }

    pub fn budget_judgement(
        &self,
        timing: &crate::verification_timing::VerificationTiming,
    ) -> BudgetJudgement {
        let mut judgement = judge(
            self.effective_budget(),
            self.effective_budget_sources(),
            crate::gate_suspension::current(self.budget_suspension.as_deref()),
            timing,
        );
        judgement.raise_allowance_ms = self.raise_allowance_ms;
        judgement.raise_budget_max_ms = self.raise_budget_max_ms;
        judgement
    }

    /// What a run started now is judged by once it ends.
    pub fn declared_budget(&self) -> Declared {
        Declared {
            budget_ms: self.effective_budget(),
            sources: self.effective_budget_sources().to_vec(),
            mode: self.effective_budget_mode(),
            mode_sources: self.effective_budget_mode_sources().to_vec(),
            surface: BudgetSurface::Integration,
            suspension: self.budget_suspension.clone(),
        }
    }

    pub fn execution_limit(&self) -> Result<(Option<u64>, Option<String>)> {
        if let Some(seconds) = self.timeout {
            Ok((
                Some(
                    seconds
                        .checked_mul(1000)
                        .ok_or_else(|| anyhow::anyhow!("gate timeout overflow"))?,
                ),
                Some("timeout".into()),
            ))
        } else if let Some(budget) = self.effective_budget() {
            Ok((
                Some(
                    budget
                        .checked_mul(10)
                        .ok_or_else(|| anyhow::anyhow!("ten-times budget overflow"))?,
                ),
                Some("budget-times-ten".into()),
            ))
        } else {
            Ok((None, None))
        }
    }
}

impl GatesFile {
    /// Resolve per-gate effective budget modes within one parsed declaration
    /// layer before layering or `owe_also`.
    ///
    /// Within a layer, an explicit per-gate `budget_mode` combines with the
    /// layer's `[budget] mode` under strictest-wins (`Hard` > `Legacy` >
    /// `Advisory`). An unmarked gate that declares a budget resolves to
    /// `Legacy`, preventing a later layer or proposing branch from relaxing it
    /// to `Advisory`.
    pub(crate) fn resolve_layer_budget_modes(&mut self) {
        let suite_mode = self.budget_mode;
        for gate in self.gates.values_mut() {
            let has_budget = gate.budget.is_some() || gate.interface_budget.is_some();
            gate.budget_mode = match (gate.declared_budget_mode, suite_mode) {
                (Some(a), Some(b)) => Some(a.strictest(b)),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => has_budget.then_some(BudgetMode::Legacy),
            };
        }
    }

    /// Propagate a suite-wide `[budget] mode` strictly across every gate after
    /// combining layers so an operator `[budget] mode = "hard"` or `"legacy"`
    /// governs gates declared in any layer.
    pub(crate) fn propagate_suite_budget_mode(&mut self) {
        let Some(suite_mode) = self.budget_mode else {
            return;
        };
        for gate in self.gates.values_mut() {
            gate.budget_mode = BudgetMode::strictest_opt(gate.budget_mode, Some(suite_mode));
            if !self.budget_mode_sources.is_empty() {
                gate.budget_mode_sources
                    .extend(self.budget_mode_sources.clone());
                gate.budget_mode_sources
                    .sort_by(|a, b| (&a.source, a.mode).cmp(&(&b.source, b.mode)));
                gate.budget_mode_sources.dedup();
            }
        }
    }

    pub fn name_budget_sources(&mut self, origin: &str) {
        self.budget_mode_sources.clear();
        if let Some(mode) = self.budget_mode {
            self.budget_mode_sources.push(BudgetModeSource {
                mode,
                source: format!("{origin} [budget]"),
            });
        }
        let suite_mode = self.budget_mode;
        for gate in self.gates.values_mut() {
            if let Some(milliseconds) = gate.budget {
                gate.budget_sources.push(BudgetSource {
                    milliseconds,
                    source: origin.into(),
                });
            }
            if let Some(milliseconds) = gate.interface_budget {
                gate.interface_budget_sources.push(BudgetSource {
                    milliseconds,
                    source: origin.into(),
                });
            }
            gate.budget_mode_sources.clear();
            let has_budget = gate.budget.is_some() || gate.interface_budget.is_some();
            if let Some(mode) = gate.declared_budget_mode {
                gate.budget_mode_sources.push(BudgetModeSource {
                    mode,
                    source: origin.into(),
                });
            }
            if let Some(mode) = suite_mode {
                gate.budget_mode_sources.push(BudgetModeSource {
                    mode,
                    source: format!("{origin} [budget]"),
                });
            }
            if gate.declared_budget_mode.is_none() && suite_mode.is_none() && has_budget {
                gate.budget_mode_sources.push(BudgetModeSource {
                    mode: BudgetMode::Legacy,
                    source: format!("{origin} (unmarked)"),
                });
            }
            gate.budget_mode_sources
                .sort_by(|a, b| (&a.source, a.mode).cmp(&(&b.source, b.mode)));
            gate.budget_mode_sources.dedup();
        }
        self.resolve_layer_budget_modes();
        if let Some(rules) = &mut self.budget {
            rules.sources.clear();
            if let Some(milliseconds) = rules.total {
                rules.sources.push(BudgetSource {
                    milliseconds,
                    source: origin.into(),
                });
            }
        }
        if let Some(probes) = &mut self.probes {
            probes.budget_sources.clear();
            if let Some(milliseconds) = probes.budget {
                probes.budget_sources.push(BudgetSource {
                    milliseconds,
                    source: origin.into(),
                });
            }
        }
    }

    pub fn effective_probe_bounds(
        &self,
        probe: &crate::model::AcceptanceProbe,
    ) -> EffectiveProbeBounds {
        let mut budget_ms = self.probes.as_ref().and_then(|p| p.budget);
        let mut budget_sources = self
            .probes
            .as_ref()
            .map(|p| p.budget_sources.clone())
            .unwrap_or_default();
        if let Some(milliseconds) = probe.budget_ms {
            budget_ms = minimum(budget_ms, Some(milliseconds));
            budget_sources.push(BudgetSource {
                milliseconds,
                source: "brief".into(),
            });
        }
        budget_sources
            .sort_by(|a, b| (&a.source, a.milliseconds).cmp(&(&b.source, b.milliseconds)));
        budget_sources.dedup();
        let timeout_seconds = minimum(
            self.probes.as_ref().and_then(|p| p.timeout),
            probe.timeout_seconds,
        );
        EffectiveProbeBounds {
            budget_ms,
            budget_sources,
            timeout_seconds,
        }
    }

    pub fn has_budgets(&self) -> bool {
        self.budget.is_some()
            || self
                .gates
                .values()
                .any(|g| g.budget.is_some() || g.interface_budget.is_some())
    }

    /// Validate the complete effective suite, including profiles other than the active one.
    pub fn budget_errors(&self) -> Vec<String> {
        let mut errors = self.pending_raises.iter().map(|gate| {
            let name = gate.as_deref().unwrap_or("total");
            format!("budget: {name} declaration increase requires an applicable accepted raise record")
        }).collect::<Vec<_>>();
        errors.extend(
            self.invalid_budget_removals
                .iter()
                .map(|gate| removal_error(gate.as_deref())),
        );
        if self.raise_snapshot_missing {
            errors
                .push("budget raise set needs a fresh snapshot and review or recorded debt".into());
        }
        for (name, gate) in &self.gates {
            match (gate.budget, gate.interface_budget) {
                (None, Some(_)) => errors.push(format!(
                    "budget: gate {name} declares interface_budget without budget"
                )),
                (Some(budget), Some(interface_budget)) if interface_budget < budget => {
                    errors.push(format!(
                        "budget: gate {name} interface_budget {} is less than budget {}",
                        duration(interface_budget),
                        duration(budget)
                    ));
                }
                _ => {}
            }
        }
        errors.extend(crate::gate_concurrency::lock_errors(self.gates.iter()));
        let Some(rules) = &self.budget else {
            return errors;
        };
        let mut profiles = std::collections::BTreeSet::from([String::new()]);
        profiles.extend(self.gates.values().flat_map(|g| g.profiles.clone()));
        for profile in profiles {
            let label = if profile.is_empty() {
                "unqualified"
            } else {
                &profile
            };
            let required = self.required_for(&profile);
            let sum = crate::gate_concurrency::total(&required);
            let missing_budget = required.iter().any(|(_, gate)| gate.budget.is_none());
            for (name, gate) in required {
                if gate.budget.is_none() {
                    errors.push(format!(
                        "budget: integration gate {name} needs a budget (profile {label}){}",
                        if gate.head_removes {
                            "; the head removes it and the destination still declares it, so \
                             land the gate replacement first with no total declared, then \
                             declare budgets and the total in a following change, once the \
                             destination holds only the gates it keeps"
                        } else {
                            ""
                        }
                    ));
                }
            }
            match (sum, rules.total) {
                (None, _) if !missing_budget => {
                    errors.push(format!("budget sum overflow (profile {label})"))
                }
                (Some(sum), Some(total)) if sum > total => errors.push(format!(
                    "budget: integration sum {} exceeds total {} (profile {label}; {})",
                    duration(sum),
                    duration(total),
                    sources(&rules.sources)
                )),
                _ => {}
            }
        }
        errors
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BudgetVerdict {
    Undeclared,
    WithinBudget,
    OverBudget,
    Excused,
    /// Over budget, accepted because a suspension covered the gate when judged.
    Suspended,
    /// Over budget, accepted on an ordinary integration surface under advisory
    /// budget mode while preserving the overrun for reporting.
    AdvisoryOverrun,
    Unmeasured,
}

/// The budget, its provenance, mode, surface and any covering suspension, taken before a run.
#[derive(Debug, Clone)]
pub struct Declared {
    pub budget_ms: Option<u64>,
    pub sources: Vec<BudgetSource>,
    pub mode: BudgetMode,
    pub mode_sources: Vec<BudgetModeSource>,
    pub surface: BudgetSurface,
    pub suspension: Option<std::sync::Arc<Suspension>>,
}

impl Declared {
    pub fn decide(
        &self,
        outcome: ExecutionOutcome,
        timing: &crate::verification_timing::VerificationTiming,
    ) -> DestinationBudgetDecision {
        decide_destination(
            outcome,
            &DestinationBudgetPolicy {
                budget_ms: self.budget_ms,
                budget_sources: &self.sources,
                mode: self.mode,
                mode_sources: &self.mode_sources,
                surface: self.surface,
                suspension: crate::gate_suspension::current(self.suspension.as_deref()),
            },
            timing,
        )
    }

    #[cfg(test)]
    pub fn judge(
        &self,
        timing: &crate::verification_timing::VerificationTiming,
    ) -> BudgetJudgement {
        self.decide(ExecutionOutcome::completed_pass(), timing)
            .to_judgement()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetJudgement {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excuse: Option<Box<crate::gate_work::Excuse>>,
    /// The suspension a `suspended` verdict rests on, and present only with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suspension: Option<Box<Suspension>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raise_allowance_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raise_budget_max_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_mode: Option<BudgetMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_acceptance_basis: Option<BudgetAcceptanceBasis>,
    pub verdict: BudgetVerdict,
    pub budget_ms: Option<u64>,
    pub run_ms: Option<u64>,
    pub excess_ms: Option<u64>,
    pub sources: Vec<BudgetSource>,
}

/// Decide whether a command time satisfies a budget. `suspension` is the one
/// covering the gate at this moment, on the ledger being judged; it accepts
/// an overrun nothing else does and changes no other verdict. A caller that
/// passes none judges strictly.
pub fn judge(
    budget_ms: Option<u64>,
    provenance: &[BudgetSource],
    suspension: Option<&Suspension>,
    timing: &crate::verification_timing::VerificationTiming,
) -> BudgetJudgement {
    let run_ms = timing.run_ms;
    let excuse = budget_ms.and_then(|b| crate::gate_work::excuse(timing, b));
    let verdict = match (budget_ms, run_ms) {
        (None, _) => BudgetVerdict::Undeclared,
        (Some(_), None) => BudgetVerdict::Unmeasured,
        (Some(b), Some(r)) if r > b && excuse.is_some() => BudgetVerdict::Excused,
        (Some(b), Some(r)) if r > b && suspension.is_some() => BudgetVerdict::Suspended,
        (Some(b), Some(r)) if r > b => BudgetVerdict::OverBudget,
        _ => BudgetVerdict::WithinBudget,
    };
    BudgetJudgement {
        excuse: if verdict == BudgetVerdict::Excused {
            excuse.map(Box::new)
        } else {
            None
        },
        suspension: suspension
            .filter(|_| verdict == BudgetVerdict::Suspended)
            .cloned()
            .map(Box::new),
        raise_allowance_ms: None,
        raise_budget_max_ms: None,
        budget_mode: None,
        budget_acceptance_basis: None,
        verdict,
        budget_ms,
        run_ms,
        excess_ms: run_ms.zip(budget_ms).map(|(r, b)| r.saturating_sub(b)),
        sources: provenance.to_vec(),
    }
}

impl BudgetJudgement {
    pub fn accepted(&self) -> bool {
        self.fits()
            || matches!(
                self.verdict,
                BudgetVerdict::Excused | BudgetVerdict::Suspended | BudgetVerdict::AdvisoryOverrun
            )
    }

    /// Whether this judgement records budget-mode (`advisory`/`hard`) or
    /// advisory-overrun semantics requiring store format 17.
    pub fn uses_budget_mode(&self) -> bool {
        self.verdict == BudgetVerdict::AdvisoryOverrun
            || matches!(
                self.budget_mode,
                Some(BudgetMode::Advisory | BudgetMode::Hard)
            )
            || self.budget_acceptance_basis == Some(BudgetAcceptanceBasis::AdvisoryOverrun)
    }

    /// No budget, or a command time inside it: the only runs later work may
    /// be measured against or inherit.
    pub fn fits(&self) -> bool {
        self.budget_acceptance_basis != Some(BudgetAcceptanceBasis::RefusedNotPassed)
            && matches!(
                self.verdict,
                BudgetVerdict::Undeclared | BudgetVerdict::WithinBudget
            )
    }

    pub fn reaches_double_target(&self) -> bool {
        self.run_ms
            .zip(self.budget_ms)
            .is_some_and(|(run, budget)| budget > 0 && u128::from(run) >= u128::from(budget) * 2)
    }

    pub fn reason(
        &self,
        timing: &crate::verification_timing::VerificationTiming,
        host: &str,
    ) -> Option<String> {
        if self.accepted()
            || self.budget_acceptance_basis == Some(BudgetAcceptanceBasis::RefusedNotPassed)
        {
            return None;
        }
        let budget = duration(self.budget_ms.expect("declared budget"));
        let reason = match self.run_ms {
            Some(run) => format!(
                "over budget, ran {} of {budget}; excess {}",
                duration(run),
                duration(self.excess_ms.unwrap_or_default())
            ),
            None => format!("unmeasured: run_ms is missing for budget {budget}"),
        };
        let mut reason = format!("{reason}; budget source {}; host {host}; load {:?}; cores {:?}; CPU user {:?}ms system {:?}ms; excluded wait {:?}ms preparation {:?}ms", sources(&self.sources), timing.load_average, timing.core_count, timing.cpu_user_ms, timing.cpu_system_ms, timing.wait_ms, timing.prepare_ms);
        if self.budget_mode == Some(BudgetMode::Hard) {
            reason.push_str(
                "; budget mode hard (hard performance limit; busy-host excuses and suspensions do not apply)",
            );
        }
        if timing
            .load_average
            .zip(timing.core_count)
            .is_some_and(|(load, cores)| load[0] > cores as f64)
        {
            reason.push_str("; possible host contention");
        }
        reason.push_str("; inspect arc gates over, make it faster, remove checks worth less, then arc gates raise GATE; allowance ");
        reason.push_str(
            &self
                .raise_allowance_ms
                .map(duration)
                .unwrap_or_else(|| "unavailable for this subject".into()),
        );
        if let Some(maximum) = self.raise_budget_max_ms {
            reason.push_str(&format!("; maximum {}", duration(maximum)));
        }
        Some(reason)
    }
}

/// Immediate visibility warning for a completed slow pass accepted under
/// advisory budget mode, highlighting single runs that reach at least twice
/// the declared target.
pub fn advisory_overrun_warning(subject: &str, judgement: &BudgetJudgement) -> Option<String> {
    if judgement.verdict != BudgetVerdict::AdvisoryOverrun {
        return None;
    }
    let line = acceptance_line(judgement)?;
    let prefix = if judgement.reaches_double_target() {
        "warning (priority: >=2x target)"
    } else {
        "warning"
    };
    Some(format!("{prefix}: {subject}: {line}"))
}

/// Why an over-budget pass was accepted: the advisory mode, suspension, or busy host.
pub fn acceptance_line(judgement: &BudgetJudgement) -> Option<String> {
    if judgement.verdict == BudgetVerdict::AdvisoryOverrun {
        let mut line = format!(
            "accepted over advisory budget, ran {} of {} (excess {})",
            duration(judgement.run_ms?),
            duration(judgement.budget_ms?),
            duration(judgement.excess_ms.unwrap_or_default()),
        );
        if let Some(work) = &judgement.excuse {
            line.push_str(&format!(
                "; busy-host evidence: work {} instructions against reference {} ({} instructions); other processes {:.2}% of host CPU capacity",
                work.instructions,
                work.reference_event_id,
                work.reference_instructions,
                work.other_cpu_basis_points as f64 / 100.0
            ));
        }
        return Some(line);
    }
    if let Some(suspension) = &judgement.suspension {
        return Some(format!(
            "accepted over budget, ran {} of {}: budgets suspended until {} by suspension {}: {}",
            duration(judgement.run_ms?),
            duration(judgement.budget_ms?),
            suspension
                .until
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            suspension.event_id,
            suspension.reason
        ));
    }
    let work = judgement.excuse.as_ref()?;
    Some(format!("accepted over budget: work {} instructions against reference {} ({} instructions); other processes {:.2}% of host CPU capacity",
        work.instructions, work.reference_event_id, work.reference_instructions, work.other_cpu_basis_points as f64 / 100.0))
}

pub fn sources(values: &[BudgetSource]) -> String {
    if values.is_empty() {
        return "declaration".into();
    }
    values
        .iter()
        .map(|s| format!("{} ({})", s.source, duration(s.milliseconds)))
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn duration(ms: u64) -> String {
    if ms.is_multiple_of(1000) {
        format!("{}s", ms / 1000)
    } else {
        format!(
            "{}s",
            format!("{:.3}", ms as f64 / 1000.0).trim_end_matches('0')
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Claim: budgets parse exactly to milliseconds and refuse overflow or lost
    /// precision. Rejects floating rounding and truncated fractional execution limits.
    #[test]
    fn checked_millisecond_parser_and_execution_limit() {
        for (raw, ms) in [
            ("10s", 10000),
            ("2.5s", 2500),
            ("500ms", 500),
            ("2m", 120000),
            ("0.001s", 1),
        ] {
            assert_eq!(crate::commands::parse_duration_ms(raw).unwrap(), ms);
        }
        for raw in [
            "0ms",
            "1.1ms",
            "18446744073709551615s",
            "1e3s",
            "1.s",
            "-1s",
        ] {
            assert!(crate::commands::parse_duration_ms(raw).is_err(), "{raw}");
        }
        let gates: GatesFile =
            toml::from_str("[gates.unit]\ncommand='true'\nbudget='2.5s'\n").unwrap();
        assert_eq!(
            gates.gates["unit"].execution_limit().unwrap().0,
            Some(25000)
        );
    }

    /// Claim: every target, change and operator minimum survives omissions, additions
    /// and staging unions. Rejects a missing declaration relaxing any existing ceiling.
    #[test]
    fn minima_and_effective_totals_survive_missing_declarations_and_additions() {
        let mut required: GatesFile =
            toml::from_str("[budget]\ntotal='10s'\n[gates.unit]\ncommand='true'\nbudget='8s'\n")
                .unwrap();
        required.name_budget_sources("target");
        for text in [
            "[gates.unit]\ncommand='true'\n",
            "[budget]\ntotal='20s'\n[gates.unit]\ncommand='true'\nbudget='9s'\n",
            "[gates.extra]\ncommand='true'\nbudget='3s'\n",
        ] {
            let mut own: GatesFile = toml::from_str(text).unwrap();
            own.name_budget_sources("head or staging");
            required.owe_also(own, "target", "head");
        }
        assert_eq!(required.gates["unit"].budget, Some(8000));
        assert_eq!(required.budget.as_ref().unwrap().total, Some(10000));
        assert!(!required.budget_errors().is_empty());
        let identity = crate::gates::declaration_identity(&required.gates["unit"]);
        required.gates.get_mut("unit").unwrap().budget = Some(7000);
        assert_eq!(
            identity,
            crate::gates::declaration_identity(&required.gates["unit"])
        );
    }

    /// Claim: a suspension accepts an overrun only while it is in force at
    /// the judgement and changes no other verdict. Rejects a run that began
    /// under a suspension being accepted after it ended, and a suspension
    /// loosening an unmeasured run or labelling one that fits.
    #[test]
    fn a_suspension_accepts_only_an_overrun_judged_while_it_is_in_force() {
        let now = chrono::Utc::now();
        let declared = |until| Declared {
            budget_ms: Some(1000),
            sources: Vec::new(),
            mode: BudgetMode::Legacy,
            mode_sources: Vec::new(),
            surface: BudgetSurface::Integration,
            suspension: Some(std::sync::Arc::new(Suspension {
                event_id: "01".into(),
                actor: "operator".into(),
                reason: "loaded host".into(),
                since: now - chrono::Duration::hours(2),
                until,
                gates: Vec::new(),
            })),
        };
        let ran = |ms| crate::verification_timing::VerificationTiming {
            run_ms: Some(ms),
            ..Default::default()
        };
        let live = declared(now + chrono::Duration::hours(1));
        let over = live.judge(&ran(1001));
        assert_eq!(over.verdict, BudgetVerdict::Suspended);
        assert!(over.accepted() && !over.fits() && over.suspension.is_some());
        let inside = live.judge(&ran(1000));
        assert_eq!(inside.verdict, BudgetVerdict::WithinBudget);
        assert!(inside.suspension.is_none());
        assert_eq!(
            live.judge(&Default::default()).verdict,
            BudgetVerdict::Unmeasured
        );
        let ended = declared(now - chrono::Duration::hours(1));
        assert_eq!(ended.judge(&ran(1001)).verdict, BudgetVerdict::OverBudget);
    }

    /// Claim: equality passes, one millisecond over fails, missing timing is unmeasured,
    /// and load only changes diagnostics. Rejects tolerance and load-dependent acceptance.
    #[test]
    fn boundary_and_load_do_not_change_the_judgement() {
        fn observed(ms: u64) -> crate::verification_timing::VerificationTiming {
            crate::verification_timing::VerificationTiming {
                run_ms: Some(ms),
                ..Default::default()
            }
        }
        assert!(judge(Some(10000), &[], None, &observed(10000)).accepted());
        assert!(!judge(Some(10000), &[], None, &observed(10001)).accepted());
        assert_eq!(
            judge(Some(10000), &[], None, &Default::default()).verdict,
            BudgetVerdict::Unmeasured
        );
        let b = judge(Some(10000), &[], None, &observed(11000));
        let low = crate::verification_timing::VerificationTiming {
            load_average: Some([0., 0., 0.]),
            core_count: Some(2),
            ..Default::default()
        };
        let high = crate::verification_timing::VerificationTiming {
            load_average: Some([10., 10., 10.]),
            ..low.clone()
        };
        assert!(!b
            .reason(&low, "host")
            .unwrap()
            .contains("possible host contention"));
        assert!(b
            .reason(&high, "host")
            .unwrap()
            .contains("possible host contention"));
        assert!(!b.accepted());
    }

    #[test]
    fn interface_budget_validation_selection_and_protection() {
        let mut gates: GatesFile =
            toml::from_str("[gates.unit]\ncommand='true'\nbudget='10s'\ninterface_budget='30s'\n")
                .unwrap();
        assert!(gates.budget_errors().is_empty());
        assert_eq!(gates.gates["unit"].effective_budget(), Some(10_000));
        gates.set_gate_trailers(crate::gate_trailers::GateTrailers {
            witnesses: None,
            change_size: Some(crate::gate_trailers::ChangeSize::Interface),
        });
        assert_eq!(gates.gates["unit"].effective_budget(), Some(30_000));

        let no_base: GatesFile =
            toml::from_str("[gates.unit]\ncommand='true'\ninterface_budget='30s'\n").unwrap();
        assert!(no_base
            .budget_errors()
            .iter()
            .any(|e| e.contains("interface_budget without budget")));

        let smaller: GatesFile =
            toml::from_str("[gates.unit]\ncommand='true'\nbudget='30s'\ninterface_budget='10s'\n")
                .unwrap();
        assert!(smaller
            .budget_errors()
            .iter()
            .any(|e| e.contains("is less than budget")));

        // Target with budget and no interface_budget cannot be widened by change.
        let mut target: GatesFile =
            toml::from_str("[gates.unit]\ncommand='true'\nbudget='10s'\n").unwrap();
        let own: GatesFile =
            toml::from_str("[gates.unit]\ncommand='true'\nbudget='10s'\ninterface_budget='30s'\n")
                .unwrap();
        target.owe_also(own, "target", "change");
        target.set_gate_trailers(crate::gate_trailers::GateTrailers {
            witnesses: None,
            change_size: Some(crate::gate_trailers::ChangeSize::Interface),
        });
        assert_eq!(target.gates["unit"].effective_budget(), Some(10_000));

        // Operator ordinary budget without interface_budget caps a target's wider interface_budget.
        let mut target_wide: GatesFile =
            toml::from_str("[gates.unit]\ncommand='true'\nbudget='10s'\ninterface_budget='30s'\n")
                .unwrap();
        target_wide.name_budget_sources("target");
        let mut operator_cap: GatesFile =
            toml::from_str("[gates.unit]\ncommand='true'\nbudget='10s'\n").unwrap();
        operator_cap.name_budget_sources("operator");
        target_wide.owe_also(operator_cap, "target", "operator");
        target_wide.set_gate_trailers(crate::gate_trailers::GateTrailers {
            witnesses: None,
            change_size: Some(crate::gate_trailers::ChangeSize::Interface),
        });
        assert_eq!(target_wide.gates["unit"].effective_budget(), Some(10_000));
        assert!(target_wide.gates["unit"]
            .effective_budget_sources()
            .iter()
            .any(|s| s.source == "operator" && s.milliseconds == 10_000));

        // Operator ordinary budget between target budget and target interface_budget
        // keeps ordinary changes at target's budget and caps interface changes at operator's.
        let mut target_mid: GatesFile =
            toml::from_str("[gates.unit]\ncommand='true'\nbudget='10s'\ninterface_budget='30s'\n")
                .unwrap();
        let operator_mid: GatesFile =
            toml::from_str("[gates.unit]\ncommand='true'\nbudget='20s'\n").unwrap();
        target_mid.owe_also(operator_mid, "target", "operator");
        assert_eq!(target_mid.gates["unit"].effective_budget(), Some(10_000));
        target_mid.set_gate_trailers(crate::gate_trailers::GateTrailers {
            witnesses: None,
            change_size: Some(crate::gate_trailers::ChangeSize::Interface),
        });
        assert_eq!(target_mid.gates["unit"].effective_budget(), Some(20_000));
    }

    fn busy_host_timing(
        run_ms: u64,
        budget_ms: u64,
    ) -> crate::verification_timing::VerificationTiming {
        let host = crate::gate_work::Host {
            logical_cpus: 4,
            cpu_model: "fixture-cpu".into(),
            unrestricted: true,
        };
        let identity = crate::gate_work::Identity {
            gate: "unit".into(),
            declaration: format!("sha256:{}", "a".repeat(64)),
            hostname: "fixture-host".into(),
            host: Some(host.clone()),
        };
        let tree_id = "b".repeat(40);
        let rev_id = "c".repeat(40);
        let work_tree = crate::gate_work::Tree {
            tree: tree_id.clone(),
            revision: Some(rev_id.clone()),
            clean: true,
            unmoved: true,
            parallel_probe: false,
        };
        let conditions = crate::gate_work::Conditions {
            rule: crate::gate_work::Rule::default(),
            prior: Some(crate::gate_work::Window {
                busy_ms: 800,
                capacity_ms: 1000,
                arc_cpu_ms: 0,
                elapsed_ms: 250,
            }),
            concurrent_unattributed: false,
            invocation_cpu_ms: Some(100),
        };
        let ref_timing = crate::verification_timing::VerificationTiming {
            run_ms: Some(budget_ms),
            cpu_user_ms: Some(100),
            cpu_system_ms: Some(20),
            tree_cpu_ms: Some(Box::new(120)),
            instructions: Some(10_000_000),
            host_busy_ms: Some(1000),
            host_capacity_ms: Some(4000),
            host_cpu: Some(Box::new(host.clone())),
            work_identity: Some(Box::new(identity.clone())),
            work_tree: Some(Box::new(work_tree.clone())),
            work_conditions: Some(Box::new(conditions.clone())),
            ..Default::default()
        };
        let ref_event: crate::model::Event = serde_json::from_value(serde_json::json!({
            "schema_version": crate::model::SCHEMA_VERSION,
            "event_id": "01J00000000000000000000001",
            "repository_id": "repo",
            "change_id": "chg",
            "actor": "tester",
            "created_at": "2026-10-01T00:00:00Z",
            "event_type": "verification-recorded",
            "gate": "unit",
            "revision": rev_id,
            "tree": tree_id,
            "tested_tree": tree_id,
            "declaration": identity.declaration,
            "command": "true",
            "result": "pass",
            "exit_code": 0,
            "attested": false,
            "worktree_dirty": false,
            "tree_moved": false,
            "timed_out": false,
            "hostname": "fixture-host",
            "run_ms": ref_timing.run_ms,
            "cpu_user_ms": ref_timing.cpu_user_ms,
            "cpu_system_ms": ref_timing.cpu_system_ms,
            "tree_cpu_ms": ref_timing.tree_cpu_ms,
            "instructions": ref_timing.instructions,
            "host_busy_ms": ref_timing.host_busy_ms,
            "host_capacity_ms": ref_timing.host_capacity_ms,
            "host_cpu": ref_timing.host_cpu,
            "work_identity": ref_timing.work_identity,
            "work_tree": ref_timing.work_tree,
            "work_conditions": ref_timing.work_conditions,
        }))
        .unwrap();
        let digest = crate::base_pass::digest(&serde_json::to_value(&ref_event).unwrap());
        crate::verification_timing::VerificationTiming {
            run_ms: Some(run_ms),
            cpu_user_ms: Some(100),
            cpu_system_ms: Some(20),
            tree_cpu_ms: Some(Box::new(120)),
            instructions: Some(10_000_000),
            host_busy_ms: Some(3000),
            host_capacity_ms: Some(4000),
            host_cpu: Some(Box::new(host)),
            work_identity: Some(Box::new(identity)),
            work_tree: Some(Box::new(work_tree)),
            work_conditions: Some(Box::new(conditions)),
            work_reference: Some(Box::new(crate::gate_work::Reference {
                execution: Box::new(ref_event),
                digest,
                instructions: 10_000_000,
                run_ms: budget_ms,
                ancestry: None,
            })),
            ..Default::default()
        }
    }

    fn active_suspension() -> Suspension {
        let now = chrono::Utc::now();
        Suspension {
            event_id: "01SUSP".into(),
            actor: "operator".into(),
            reason: "busy host".into(),
            since: now - chrono::Duration::hours(1),
            until: now + chrono::Duration::hours(1),
            gates: Vec::new(),
        }
    }

    /// Claim: destination decision separates outcome, fit (== vs +1ms), missing
    /// timing, timeout/interruption, busy-host/suspension, mode, and surface.
    #[test]
    fn destination_decision_matrix_boundaries_and_surface_strictness() {
        let timing = |run_ms| crate::verification_timing::VerificationTiming {
            run_ms,
            ..Default::default()
        };
        let susp = active_suspension();
        let busy = busy_host_timing(12_000, 10_000);
        assert!(crate::gate_work::excuse(&busy, 10_000).is_some());

        fn eval(
            outcome: ExecutionOutcome,
            mode: BudgetMode,
            surface: BudgetSurface,
            budget_ms: Option<u64>,
            suspension: Option<&Suspension>,
            t: &crate::verification_timing::VerificationTiming,
        ) -> DestinationBudgetDecision {
            decide_destination(
                outcome,
                &DestinationBudgetPolicy {
                    budget_ms,
                    budget_sources: &[],
                    mode,
                    mode_sources: &[],
                    surface,
                    suspension,
                },
                t,
            )
        }

        // 1. Exact equality fits in every mode and surface; +1 ms is an overrun.
        for mode in [BudgetMode::Advisory, BudgetMode::Legacy, BudgetMode::Hard] {
            for surface in [BudgetSurface::Integration, BudgetSurface::Publication] {
                let eq = eval(
                    ExecutionOutcome::completed_pass(),
                    mode,
                    surface,
                    Some(10_000),
                    None,
                    &timing(Some(10_000)),
                );
                assert_eq!(eq.basis, BudgetAcceptanceBasis::WithinBudget);
                assert!(eq.accepted() && eq.fits());
                assert_eq!(eq.excess_ms, Some(0));

                let unmeasured = eval(
                    ExecutionOutcome::completed_pass(),
                    mode,
                    surface,
                    Some(10_000),
                    Some(&susp),
                    &timing(None),
                );
                assert_eq!(unmeasured.basis, BudgetAcceptanceBasis::RefusedUnmeasured);
                assert!(!unmeasured.accepted() && !unmeasured.fits());

                // Failed, timed-out, interrupted, not-admitted, and bypassed runs are ALWAYS refused.
                for bad in [
                    ExecutionOutcome::from_receipt(crate::model::VerifyResult::Fail, false),
                    ExecutionOutcome::from_receipt(crate::model::VerifyResult::Fail, true),
                    ExecutionOutcome::from_receipt(crate::model::VerifyResult::Pass, true),
                    ExecutionOutcome {
                        result: crate::model::VerifyResult::Pass,
                        timed_out: false,
                        interrupted: true,
                    },
                    ExecutionOutcome::from_receipt(crate::model::VerifyResult::NotAdmitted, false),
                    ExecutionOutcome::from_receipt(crate::model::VerifyResult::Bypassed, false),
                ] {
                    let d = eval(
                        bad,
                        mode,
                        surface,
                        Some(10_000),
                        Some(&susp),
                        &timing(Some(500)),
                    );
                    assert_eq!(d.basis, BudgetAcceptanceBasis::RefusedNotPassed);
                    assert!(!d.accepted() && !d.fits());
                    let u = eval(bad, mode, surface, None, Some(&susp), &timing(Some(500)));
                    assert_eq!(u.basis, BudgetAcceptanceBasis::RefusedNotPassed);
                }

                // Unbudgeted completed passes are always accepted & fit, even without run_ms.
                let unbudgeted = eval(
                    ExecutionOutcome::completed_pass(),
                    mode,
                    surface,
                    None,
                    None,
                    &timing(None),
                );
                assert_eq!(unbudgeted.basis, BudgetAcceptanceBasis::Unbudgeted);
                assert!(unbudgeted.accepted() && unbudgeted.fits());
            }
        }

        // 2. +1 ms over budget on Integration:
        let adv_over = eval(
            ExecutionOutcome::completed_pass(),
            BudgetMode::Advisory,
            BudgetSurface::Integration,
            Some(10_000),
            None,
            &timing(Some(10_001)),
        );
        assert_eq!(adv_over.basis, BudgetAcceptanceBasis::AdvisoryOverrun);
        assert!(adv_over.accepted() && !adv_over.fits() && adv_over.is_advisory_overrun());
        assert_eq!(adv_over.excess_ms, Some(1));
        assert!(!adv_over.has_busy_host_explanation());
        let adv_judgement = adv_over.to_judgement();
        assert_eq!(adv_judgement.verdict, BudgetVerdict::AdvisoryOverrun);
        assert!(adv_judgement.accepted() && !adv_judgement.fits());
        assert!(adv_judgement.uses_budget_mode());

        // Advisory + busy host still records AdvisoryOverrun while preserving host explanation.
        let adv_busy = eval(
            ExecutionOutcome::completed_pass(),
            BudgetMode::Advisory,
            BudgetSurface::Integration,
            Some(10_000),
            Some(&susp),
            &busy,
        );
        assert_eq!(adv_busy.basis, BudgetAcceptanceBasis::AdvisoryOverrun);
        assert!(adv_busy.has_busy_host_explanation());
        assert!(adv_busy.suspension.is_none());

        // Legacy + Integration: plain overrun refused, busy host excused, active suspension accepted.
        let leg_over = eval(
            ExecutionOutcome::completed_pass(),
            BudgetMode::Legacy,
            BudgetSurface::Integration,
            Some(10_000),
            None,
            &timing(Some(10_001)),
        );
        assert_eq!(leg_over.basis, BudgetAcceptanceBasis::RefusedOverBudget);
        assert!(!leg_over.accepted());

        let leg_busy = eval(
            ExecutionOutcome::completed_pass(),
            BudgetMode::Legacy,
            BudgetSurface::Integration,
            Some(10_000),
            Some(&susp),
            &busy,
        );
        assert_eq!(leg_busy.basis, BudgetAcceptanceBasis::BusyHostExcused);
        assert!(leg_busy.accepted() && !leg_busy.fits());

        let leg_susp = eval(
            ExecutionOutcome::completed_pass(),
            BudgetMode::Legacy,
            BudgetSurface::Integration,
            Some(10_000),
            Some(&susp),
            &timing(Some(10_001)),
        );
        assert_eq!(leg_susp.basis, BudgetAcceptanceBasis::Suspended);
        assert!(leg_susp.accepted() && !leg_susp.fits());

        // Hard + Integration: refuses even with busy host AND active suspension.
        let hard_busy = eval(
            ExecutionOutcome::completed_pass(),
            BudgetMode::Hard,
            BudgetSurface::Integration,
            Some(10_000),
            Some(&susp),
            &busy,
        );
        assert_eq!(hard_busy.basis, BudgetAcceptanceBasis::RefusedOverBudget);
        assert!(
            !hard_busy.accepted() && hard_busy.excuse.is_none() && hard_busy.suspension.is_none()
        );

        // 3. Publication strictness: Advisory resolves to Legacy (no advisory, no suspension);
        // Hard stays Hard (no busy-host excuse, no suspension).
        let pub_adv = eval(
            ExecutionOutcome::completed_pass(),
            BudgetMode::Advisory,
            BudgetSurface::Publication,
            Some(10_000),
            Some(&susp),
            &timing(Some(10_001)),
        );
        assert_eq!(pub_adv.declared_mode, BudgetMode::Advisory);
        assert_eq!(pub_adv.effective_mode, BudgetMode::Legacy);
        assert_eq!(pub_adv.basis, BudgetAcceptanceBasis::RefusedOverBudget);
        assert!(!pub_adv.accepted());

        let pub_adv_busy = eval(
            ExecutionOutcome::completed_pass(),
            BudgetMode::Advisory,
            BudgetSurface::Publication,
            Some(10_000),
            Some(&susp),
            &busy,
        );
        assert_eq!(pub_adv_busy.effective_mode, BudgetMode::Legacy);
        assert_eq!(pub_adv_busy.basis, BudgetAcceptanceBasis::BusyHostExcused);
        assert!(pub_adv_busy.accepted() && !pub_adv_busy.fits());

        let pub_hard_busy = eval(
            ExecutionOutcome::completed_pass(),
            BudgetMode::Hard,
            BudgetSurface::Publication,
            Some(10_000),
            Some(&susp),
            &busy,
        );
        assert_eq!(pub_hard_busy.effective_mode, BudgetMode::Hard);
        assert_eq!(
            pub_hard_busy.basis,
            BudgetAcceptanceBasis::RefusedOverBudget
        );
        assert!(!pub_hard_busy.accepted());
    }

    /// Claim: strict precedence (Hard > Legacy > Advisory) governs layering,
    /// operator overrides, mixed landings, and branch self-relaxation refusal,
    /// while preserving execution limits, interface budgets, concurrent totals,
    /// and structural declaration identity.
    #[test]
    fn budget_mode_precedence_negative_control_and_batch_compatibility() {
        assert_eq!(
            BudgetMode::strictest_of([BudgetMode::Advisory, BudgetMode::Legacy]),
            Some(BudgetMode::Legacy)
        );
        assert_eq!(
            BudgetMode::strictest_of([BudgetMode::Advisory, BudgetMode::Hard, BudgetMode::Legacy]),
            Some(BudgetMode::Hard)
        );
        assert_eq!(
            BudgetMode::strictest_of([BudgetMode::Advisory, BudgetMode::Advisory]),
            Some(BudgetMode::Advisory)
        );

        // Negative control: unmarked target (Legacy) cannot be weakened by branch advisory.
        let mut target: GatesFile =
            toml::from_str("[gates.unit]\ncommand='true'\nbudget='10s'\n").unwrap();
        target.name_budget_sources("target");
        assert_eq!(
            target.gates["unit"].effective_budget_mode(),
            BudgetMode::Legacy
        );
        let mut branch: GatesFile = toml::from_str(
            "[budget]\nmode='advisory'\n[gates.unit]\ncommand='true'\nbudget='20s'\nbudget_mode='advisory'\n",
        )
        .unwrap();
        branch.name_budget_sources("branch");
        target.owe_also(branch, "target", "branch");
        assert_eq!(
            target.gates["unit"].effective_budget_mode(),
            BudgetMode::Legacy
        );
        assert_eq!(target.gates["unit"].effective_budget(), Some(10_000));
        assert_eq!(
            target.gates["unit"].execution_limit().unwrap().0,
            Some(100_000)
        );

        // Negative control: Hard target cannot be weakened by branch legacy or advisory,
        // even when branch changes the command (divergent gate).
        let mut hard_target: GatesFile =
            toml::from_str("[gates.perf]\ncommand='true'\nbudget='5s'\nbudget_mode='hard'\n")
                .unwrap();
        hard_target.name_budget_sources("target");
        let mut branch_div: GatesFile =
            toml::from_str("[gates.perf]\ncommand='false'\nbudget='5s'\nbudget_mode='advisory'\n")
                .unwrap();
        branch_div.name_budget_sources("branch");
        let divergences = hard_target.owe_also(branch_div, "target", "branch");
        assert_eq!(divergences.len(), 1);
        assert_eq!(hard_target.gates["perf"].command, "true");
        assert_eq!(
            hard_target.gates["perf"].effective_budget_mode(),
            BudgetMode::Hard
        );

        // Operator suite-wide mode = "hard" overrides project advisory without
        // falsely forcing budgets on unbudgeted gates.
        let mut proj: GatesFile = toml::from_str(
            "[gates.unit]\ncommand='true'\nbudget='10s'\nbudget_mode='advisory'\n\
             [gates.unbudgeted]\ncommand='true'\n",
        )
        .unwrap();
        proj.name_budget_sources("project");
        let mut op_hard: GatesFile =
            crate::gates::parse_operator_text("[budget]\nmode='hard'\n").unwrap();
        op_hard.name_budget_sources("operator");
        assert!(op_hard.budget.is_none());
        proj.owe_also(op_hard, "project", "operator");
        assert!(proj.budget_errors().is_empty());
        assert_eq!(proj.gates["unit"].effective_budget_mode(), BudgetMode::Hard);
        let unbudgeted_decision = proj.gates["unbudgeted"].destination_budget_decision(
            ExecutionOutcome::completed_pass(),
            BudgetSurface::Integration,
            &Default::default(),
        );
        assert_eq!(unbudgeted_decision.basis, BudgetAcceptanceBasis::Unbudgeted);

        // Operator unbudgeted lock does not override project advisory mode;
        // operator unmarked budget DOES override project advisory mode to Legacy.
        let mut proj_lock: GatesFile =
            toml::from_str("[gates.unit]\ncommand='true'\nbudget='10s'\nbudget_mode='advisory'\n")
                .unwrap();
        proj_lock.name_budget_sources("project");
        let mut op_lock: GatesFile =
            crate::gates::parse_operator_text("[gates.unit]\ncommand='true'\nexclusive='cargo'\n")
                .unwrap();
        op_lock.name_budget_sources("operator");
        proj_lock.owe_also(op_lock, "project", "operator");
        assert_eq!(
            proj_lock.gates["unit"].effective_budget_mode(),
            BudgetMode::Advisory
        );

        let mut op_cap: GatesFile =
            crate::gates::parse_operator_text("[gates.unit]\ncommand='true'\nbudget='8s'\n")
                .unwrap();
        op_cap.name_budget_sources("operator");
        proj_lock.owe_also(op_cap, "project", "operator");
        assert_eq!(
            proj_lock.gates["unit"].effective_budget_mode(),
            BudgetMode::Legacy
        );
        assert_eq!(proj_lock.gates["unit"].effective_budget(), Some(8_000));

        // Interface budget + changed budgets + concurrent batch independence + identity stability.
        let mut suite: GatesFile = toml::from_str(
            "[budget]\ntotal='20s'\n\
             [gates.a]\ncommand='true'\nconcurrent=true\nbudget='10s'\ninterface_budget='30s'\nbudget_mode='advisory'\n\
             [gates.b]\ncommand='true'\nconcurrent=true\nbudget='10s'\nbudget_mode='hard'\n",
        )
        .unwrap();
        assert!(suite.budget_errors().is_empty());
        let id_before = crate::gates::declaration_identity(&suite.gates["a"]);
        suite.gates.get_mut("a").unwrap().budget_mode = Some(BudgetMode::Hard);
        assert_eq!(
            id_before,
            crate::gates::declaration_identity(&suite.gates["a"])
        );
        suite.gates.get_mut("a").unwrap().budget_mode = Some(BudgetMode::Advisory);

        let run_15s = crate::verification_timing::VerificationTiming {
            run_ms: Some(15_000),
            ..Default::default()
        };
        assert_eq!(
            suite.gates["a"]
                .destination_budget_decision(
                    ExecutionOutcome::completed_pass(),
                    BudgetSurface::Integration,
                    &run_15s,
                )
                .basis,
            BudgetAcceptanceBasis::AdvisoryOverrun
        );
        assert_eq!(
            suite.gates["b"]
                .destination_budget_decision(
                    ExecutionOutcome::completed_pass(),
                    BudgetSurface::Integration,
                    &run_15s,
                )
                .basis,
            BudgetAcceptanceBasis::RefusedOverBudget
        );
        suite.set_gate_trailers(crate::gate_trailers::GateTrailers {
            witnesses: None,
            change_size: Some(crate::gate_trailers::ChangeSize::Interface),
        });
        assert_eq!(
            suite.gates["a"]
                .destination_budget_decision(
                    ExecutionOutcome::completed_pass(),
                    BudgetSurface::Integration,
                    &run_15s,
                )
                .basis,
            BudgetAcceptanceBasis::WithinBudget
        );
        // Re-evaluating the same 15s receipt after raising budget to 20s fits;
        // rolling back mode to Legacy refuses at 10s.
        suite.set_gate_trailers(Default::default());
        suite.gates.get_mut("a").unwrap().budget = Some(20_000);
        assert_eq!(
            suite.gates["a"]
                .destination_budget_decision(
                    ExecutionOutcome::completed_pass(),
                    BudgetSurface::Integration,
                    &run_15s,
                )
                .basis,
            BudgetAcceptanceBasis::WithinBudget
        );
        suite.gates.get_mut("a").unwrap().budget = Some(10_000);
        suite.gates.get_mut("a").unwrap().budget_mode = Some(BudgetMode::Legacy);
        assert_eq!(
            suite.gates["a"]
                .destination_budget_decision(
                    ExecutionOutcome::completed_pass(),
                    BudgetSurface::Integration,
                    &run_15s,
                )
                .basis,
            BudgetAcceptanceBasis::RefusedOverBudget
        );

        // Legacy reader rejection: pre-S2 declarations schema denies unknown keys.
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct LegacyGate {
            #[allow(dead_code)]
            command: String,
            #[allow(dead_code)]
            budget: Option<String>,
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct LegacyBudget {
            #[allow(dead_code)]
            total: Option<String>,
        }
        assert!(toml::from_str::<LegacyGate>(
            "command='true'\nbudget='10s'\nbudget_mode='advisory'\n"
        )
        .is_err());
        assert!(toml::from_str::<LegacyBudget>("total='10s'\nmode='advisory'\n").is_err());
    }
}
