//! `arc explain`: what one change knew and what it was accepted on.
//!
//! A read-only projection over the change's ledger and the journal. It
//! appends no event, moves no ref, writes nothing to the journal, and takes no
//! lock. Every row carries a standing no stronger than its source: a value an
//! event records is `recorded`, one somebody stated without arc checking it
//! is `declared`, one arc derived from other records is `inferred`, and an
//! empty slot says why it is `absent` or `unavailable` instead of vanishing.

use crate::commands::{self, Ctx};
use crate::model::{
    AuditAssessment, AuthorizationBasis, BriefCause, CaptureState, DebtCoverage, DebtMissing,
    DebtProduction, DeclaredRelation, DeclaredTarget, Event, JournalRefVia, Payload,
    PlannerIdentity, ReadCoverage, RelationSubject,
};
use crate::relations::Relations;
use crate::state::{
    ChangeState, DebtStanding, Patchset, VerificationEntry, VerificationRunTerminal,
};
use crate::store::Store;
use anyhow::{bail, Result};
use serde::Serialize;
use sha2::{Digest, Sha256};

pub const EXPLAIN_SCHEMA: &str = "arc-explain/2";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum StandingKind {
    Recorded,
    Declared,
    Inferred,
    Absent,
    Unavailable,
}

impl StandingKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Recorded => "recorded",
            Self::Declared => "declared",
            Self::Inferred => "inferred",
            Self::Absent => "absent",
            Self::Unavailable => "unavailable",
        }
    }
}

/// How strongly a row is known. A reason accompanies every standing except
/// `recorded`, so a weaker standing always says what it rests on.
#[derive(Debug, Clone, Serialize)]
pub struct Standing {
    pub standing: StandingKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl Standing {
    fn recorded() -> Self {
        Self {
            standing: StandingKind::Recorded,
            reason: None,
        }
    }

    fn with(standing: StandingKind, reason: impl Into<String>) -> Self {
        Self {
            standing,
            reason: Some(reason.into()),
        }
    }

    fn declared(reason: impl Into<String>) -> Self {
        Self::with(StandingKind::Declared, reason)
    }

    fn inferred(reason: impl Into<String>) -> Self {
        Self::with(StandingKind::Inferred, reason)
    }

    fn absent(reason: impl Into<String>) -> Self {
        Self::with(StandingKind::Absent, reason)
    }

    fn unavailable(reason: impl Into<String>) -> Self {
        Self::with(StandingKind::Unavailable, reason)
    }
}

/// One slot of the projection. An empty slot carries its `absence` instead of
/// being left out.
#[derive(Debug, Clone, Serialize)]
pub struct Slot {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub basis: Option<String>,
    pub rows: Vec<Row>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub absence: Option<Standing>,
}

impl Slot {
    fn of(rows: Vec<Row>, when_empty: Standing) -> Self {
        let absence = rows.is_empty().then_some(when_empty);
        Self {
            basis: None,
            rows,
            absence,
        }
    }

    fn empty(absence: Standing) -> Self {
        Self::of(Vec::new(), absence)
    }

    fn with_basis(mut self, basis: impl Into<String>) -> Self {
        self.basis = Some(basis.into());
        self
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Row {
    #[serde(flatten)]
    pub standing: Standing,
    #[serde(flatten)]
    pub detail: Detail,
}

fn row(standing: Standing, detail: Detail) -> Row {
    Row { standing, detail }
}

/// Whether a journal reference still names the body it named when recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Resolution {
    /// The current body digest equals the recorded one.
    Same,
    /// A body exists under the name and its digest differs.
    Amended,
    /// A body exists under the name; nothing recorded a digest to compare.
    Current,
    /// The name resolves to no body, hot or cold.
    Missing,
    /// The journal could not be read.
    Unavailable,
}

/// Falsification of a gate's counted pass. A pass may carry a declared one,
/// the failure arc inferred it follows, or both; each is its own entry, and
/// `none` stands alone when neither was recorded. Nothing here derives an
/// inference: `inferred` renders the one the verification event recorded.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "standing", rename_all = "kebab-case")]
pub enum FalsificationRow {
    Declared {
        event_id: String,
        revision: String,
        predicted_reason: String,
    },
    Inferred {
        event_id: String,
        revision: String,
        /// The rule that derived the reference.
        source: String,
    },
    None,
}

#[derive(Debug, Clone, Serialize)]
pub struct Reuse {
    pub reuse_event_id: String,
    pub run_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum DebtUse {
    /// The integration's authorization names the debt.
    WaiverUsed,
    /// A debt stood on the change at integration and authorized nothing.
    RecordedUnused,
}

/// What a row is about. A row flattens its standing beside this, so no field
/// here may be named `item`, `standing`, or `reason`.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "item", rename_all = "kebab-case")]
pub enum Detail {
    Brief {
        event_id: String,
        version: usize,
        body_digest: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
    Planner {
        #[serde(skip_serializing_if = "Option::is_none")]
        planner: Option<PlannerIdentity>,
        #[serde(skip_serializing_if = "Option::is_none")]
        planner_status: Option<String>,
    },
    Plan {
        #[serde(skip_serializing_if = "Option::is_none")]
        plan_ref: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        plan_slice: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        plan_sha256: Option<String>,
    },
    BaseRevision {
        #[serde(skip_serializing_if = "Option::is_none")]
        revision: Option<String>,
    },
    Cause {
        #[serde(skip_serializing_if = "Option::is_none")]
        cause: Option<BriefCause>,
    },
    OpeningReference {
        file: String,
        /// The body digest `ChangeOpened` recorded; absent on changes opened
        /// before arc recorded one.
        #[serde(skip_serializing_if = "Option::is_none")]
        recorded_digest: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        current_digest: Option<String>,
        resolution: Resolution,
    },
    PatchsetReference {
        patchset_id: String,
        file: String,
        recorded_digest: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        current_digest: Option<String>,
        resolution: Resolution,
        /// The framing operation that supplied the link; `null` on links
        /// recorded before arc named their source.
        via: Option<JournalRefVia>,
    },
    Thread {
        patchset_id: String,
        scheme: String,
        id: String,
    },
    /// The selection and promotion a patchset was recorded from.
    Promotion {
        patchset_id: String,
        candidate_id: String,
        selection: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        promotion_event_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        selector: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        rationale: Option<String>,
    },
    /// A registration answering the same brief version as a promoted one.
    Alternative {
        candidate_id: String,
        tree: String,
        producers: Vec<String>,
        /// The promoted registration it stood beside.
        promoted: String,
        judgements: Vec<String>,
    },
    Kept {
        event_id: String,
        kind: String,
        body: String,
        /// `evidence` when the fact names its evidence, `claim` when not.
        basis: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        evidence: Option<String>,
        /// Events the fact cites. A citation names a record; it does not
        /// make the fact recorded.
        #[serde(skip_serializing_if = "Vec::is_empty")]
        cites: Vec<String>,
    },
    Gate {
        #[serde(skip_serializing_if = "Option::is_none")]
        base_pass: Option<crate::base_pass::Accounting>,
        gate: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        evidence_event_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        result: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        revision: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        tree: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        environment: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        timeout_seconds: Option<u64>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        reused: Vec<Reuse>,
        #[serde(skip_serializing_if = "Option::is_none")]
        falsification: Option<Vec<FalsificationRow>>,
        /// The judgement recorded in place of a run, on a bypassed gate.
        #[serde(skip_serializing_if = "Option::is_none")]
        bypass: Option<crate::state::BypassEntry>,
    },
    Verdict {
        #[serde(skip_serializing_if = "Option::is_none")]
        event_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        verdict: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        patchset_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        reviewer: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        model_recorded: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        session: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        provisional: Option<String>,
    },
    ExternalVerdict {
        event_id: String,
        verdict: String,
        revision: String,
        decided_by: String,
        reference: String,
    },
    Debt {
        #[serde(skip_serializing_if = "Option::is_none")]
        event_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        used: Option<DebtUse>,
        #[serde(skip_serializing_if = "Option::is_none")]
        debt_reason: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        missing: Option<DebtMissing>,
        #[serde(skip_serializing_if = "Option::is_none")]
        coverage: Option<Vec<DebtCoverage>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        production: Option<Box<DebtProduction>>,
        /// The read an `ineligible-review` debt names, and why routing did
        /// not count it.
        #[serde(skip_serializing_if = "Option::is_none")]
        ineligible: Option<Box<crate::state::DebtRead>>,
        /// The later-knowledge event that discharged this debt after the
        /// integration. The acceptance values above are unchanged by it.
        #[serde(skip_serializing_if = "Option::is_none")]
        discharged_later_by: Option<String>,
        /// Where the debt stands at the explained boundary: `declared` on a
        /// change that has not integrated; on one that has, `owed`, or
        /// `discharged` by a review in force at the integration or recorded
        /// since (`discharged_later_by`).
        #[serde(skip_serializing_if = "Option::is_none")]
        debt_standing: Option<DebtStanding>,
        /// Effective importance rank at the explained boundary, derived from
        /// recorded importance declarations and ledger danger facts alone.
        #[serde(skip_serializing_if = "Option::is_none")]
        importance: Option<Box<crate::state::DebtImportanceView>>,
    },
    AuditVerdict {
        event_id: String,
        verdict: String,
        revision: String,
        reviewer: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        model_recorded: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        session: Option<String>,
        /// Routing's assessment of the auditor, when the audit carried one.
        #[serde(skip_serializing_if = "Option::is_none")]
        assessment: Option<AuditAssessment>,
    },
    AuditFinding {
        event_id: String,
        finding_id: String,
        severity: String,
        blocking: bool,
        summary: String,
    },
    AuditDisposition {
        event_id: String,
        finding_id: String,
        status: String,
    },
    /// A finding's disposition recorded after integration, beside the state
    /// it shipped in.
    PostIntegrationDisposition {
        event_id: String,
        finding_id: String,
        status: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        commit: Option<String>,
    },
    /// A check observed after integration. It sits here rather than in
    /// evaluation, which holds only what the integration counted.
    PostIntegrationVerification {
        event_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        gate: Option<String>,
        command: String,
        revision: String,
        tree: String,
        integrated_commit: String,
        result: String,
        hostname: String,
        runner: String,
        producer: String,
    },
    /// Ledger-only contribution-role correction recorded after integration.
    RoleCorrectionRecorded {
        event_id: String,
        scope: String,
        #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
        asserted: std::collections::BTreeMap<String, Vec<String>>,
        #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
        withdrawn: std::collections::BTreeMap<String, Vec<String>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// Withdrawal of a post-integration contribution-role correction.
    RoleCorrectionWithdrawn {
        event_id: String,
        correction_event_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    DebtDeclared {
        event_id: String,
        debt_reason: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        missing: Option<DebtMissing>,
    },
    DebtImportanceDeclared {
        event_id: String,
        rank: crate::model::DebtImportance,
        #[serde(skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        against: String,
    },
    ReviewRoundsSet {
        event_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        rounds: Option<u32>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        unlimited: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    Read {
        event_id: String,
        record: String,
        episode: String,
        path: String,
        digest: String,
        coverage: ReadCoverage,
        /// The revision the returned bytes were compared against.
        #[serde(skip_serializing_if = "Option::is_none")]
        compared_at: Option<String>,
        /// The blob the bytes equal at `compared_at`, standing `inferred`.
        #[serde(skip_serializing_if = "Option::is_none")]
        blob: Option<BlobRow>,
        #[serde(skip_serializing_if = "Option::is_none")]
        artifact: Option<ArtifactRow>,
        capture: CaptureRow,
    },
    Declaration {
        event_id: String,
        relation: DeclaredRelation,
        target: DeclaredTarget,
        #[serde(skip_serializing_if = "Option::is_none")]
        citation: Option<String>,
        disclosure: Option<Box<crate::forge_round_trip::Disclosure>>,
        origin: Option<crate::forge_round_trip::SourceGeneration>,
        declarant: String,
    },
    DebtDischarge {
        debt_event_id: String,
        by_event_id: String,
        verdict: String,
        reviewer: String,
        /// `approved`, or `fulfilled, not approved` when the discharging
        /// review did not approve.
        outcome: &'static str,
    },
}

/// A blob inferred for a read, with the standing of that inference.
#[derive(Debug, Clone, Serialize)]
pub struct BlobRow {
    #[serde(flatten)]
    pub standing: Standing,
    pub revision: String,
    pub path: String,
    pub blob: String,
}

/// The journal artifact a read's path names, and how the read's digest
/// compares with the artifact body's digest at recording.
#[derive(Debug, Clone, Serialize)]
pub struct ArtifactRow {
    pub file: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body_digest: Option<String>,
    /// `body matches`, `body differs`, or `body unreadable when recorded`.
    pub comparison: &'static str,
}

/// The standing capture report for a read's recording. `at_risk` holds
/// unless the latest report is `pinned`.
#[derive(Debug, Clone, Serialize)]
pub struct CaptureRow {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capture: Option<CaptureState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub declarant: Option<String>,
    pub at_risk: bool,
}

#[derive(Debug, Serialize)]
pub struct Explanation {
    pub historical_budget_authorization: Option<crate::model::AuthorizationBasis>,
    pub current_budget_applicability: Vec<crate::status::GateStatus>,
    pub current_budget_errors: Vec<String>,
    pub current_budget_raises: Vec<crate::gate_raise::Applicability>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub forge_view: Option<serde_json::Value>,
    pub schema: &'static str,
    pub change_id: String,
    pub slug: String,
    pub title: String,
    /// `open`, `integrated`, `abandoned`, or `superseded`, from the whole
    /// ledger.
    pub outcome: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub integration_event_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    pub contract: Slot,
    pub supplied_context: Slot,
    pub declared_facts: Slot,
    pub observed_reads: Slot,
    pub rejected_alternatives: Slot,
    pub evaluation: Slot,
    pub coverage_at_acceptance: Slot,
    pub later_knowledge: Slot,
}

pub fn explain(ctx: &Ctx, reference: &str, at: Option<&str>, json: bool) -> Result<()> {
    let explanation = build(ctx, reference, at)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&explanation)?);
    } else {
        for gate in &explanation.current_budget_applicability {
            println!(
                "current budget applicability, gate {}: {}",
                gate.name,
                crate::render::gate_line(gate)
            );
        }
        if let Some(basis) = &explanation.historical_budget_authorization {
            println!(
                "historical authorization budgets: {:?}; total {:?}",
                basis
                    .gates
                    .iter()
                    .map(|(n, g)| (n, g.budget_ms))
                    .collect::<Vec<_>>(),
                basis.budget_rules
            );
        }
        for error in &explanation.current_budget_errors {
            println!("current budget applicability: {error}");
        }
        print!(
            "{}{}",
            render(&explanation),
            explanation
                .forge_view
                .as_ref()
                .map(crate::forge_view::render)
                .unwrap_or_default()
        );
    }
    Ok(())
}

fn build(ctx: &Ctx, reference: &str, at: Option<&str>) -> Result<Explanation> {
    let store = ctx.store()?;
    let change_id = store.resolve_change(reference)?;
    let events = store.load_events(&change_id)?;
    let at_position = match at {
        Some(at) => match events.iter().position(|event| event.event_id == at) {
            Some(position) => Some(position),
            None => bail!("event {at} is not on change {change_id}"),
        },
        None => None,
    };
    let full = store.state(&change_id)?;
    let in_view = match at_position {
        Some(position) => &events[..=position],
        None => &events[..],
    };
    let relations = commands::relations::change_relations(in_view)?;
    let subject = RelationSubject::Change {
        change_id: change_id.clone(),
    };
    let integration = full
        .closure
        .as_ref()
        .filter(|closure| closure.outcome == crate::model::Closure::Integrated);
    // A landing derives the member's closure from a repository event. Its ID
    // still separates earlier and later change events in replay order.
    let accepted_len = integration.map_or(events.len(), |closure| {
        events.partition_point(|event| event.event_id <= closure.event_id)
    });
    let outcome = match &full.closure {
        None => "open".to_string(),
        Some(closure) => kebab(&closure.outcome),
    };

    let candidates = commands::candidate::load_ledger(&store)?;
    let (subject_state, mut contract, evaluation, coverage, later) = match integration {
        Some(closure) => {
            let integration_id = &closure.event_id;
            let at_integration = match &closure.landing {
                Some(landing) => store.project_state_before(
                    &events[..accepted_len],
                    &store.rewrites()?,
                    &landing.completion_event_id,
                )?,
                None => commands::reduce_at(&store, &change_id, integration_id)?,
            };
            let boundary_state = match at {
                Some(at) => commands::reduce_at(&store, &change_id, at)?,
                None => full.clone(),
            };
            let later_events = match at_position {
                Some(position) if position < accepted_len => None,
                _ => Some(&in_view[accepted_len..]),
            };
            let at_acceptance = discharge(&at_integration, &events).map(|(found, _)| found);
            let discharge = discharge(&boundary_state, &events)
                .filter(|(_, position)| *position >= accepted_len)
                .map(|(found, _)| found);
            let authorization = closure.authorization.as_ref();
            let shipped = closure
                .source_patchset_id
                .as_deref()
                .and_then(|id| full.patchsets.iter().find(|patchset| patchset.id == id));
            let later = match later_events {
                None => Slot::empty(Standing::absent(format!(
                    "--at {} is not after the integration event {integration_id}, so no later \
                     knowledge is in view",
                    at.unwrap_or_default()
                ))),
                Some(later_events) => later_knowledge(later_events, discharge.as_ref(), at),
            };
            (
                boundary_state.clone(),
                contract_slot(&full, shipped),
                integrated_evaluation(&full, authorization, integration_id),
                coverage_slot(
                    &at_integration,
                    authorization,
                    integration_id,
                    at_acceptance.as_ref(),
                    discharge.as_ref(),
                ),
                later,
            )
        }
        None => {
            let state = match at {
                Some(at) => commands::reduce_at(&store, &change_id, at)?,
                None => full.clone(),
            };
            let not_accepted = match &full.closure {
                None => "the change is not integrated, so nothing was accepted".to_string(),
                Some(_) => format!("the change was {outcome}, so nothing was accepted"),
            };
            (
                state.clone(),
                contract_slot(&state, state.latest_patchset()),
                open_evaluation(ctx, &store, &state, at)?,
                unintegrated_debt_slot(&state, &not_accepted),
                Slot::empty(Standing::absent(format!(
                    "{not_accepted}; nothing is later than an acceptance"
                ))),
            )
        }
    };

    contract
        .rows
        .extend(promotion_rows(&subject_state, &candidates));
    if !contract.rows.is_empty() {
        contract.absence = None;
    }

    let current_applicability = (|| -> Result<_> {
        let mut current_subject = subject_state.clone();
        current_subject.target_branch =
            crate::declarations::accepted_target(&subject_state).to_owned();
        let target = crate::gitio::branch_head(&ctx.cwd, &current_subject.target_branch)?;
        let declarations =
            crate::declarations::for_change_at(&ctx.cwd, &current_subject, Some(&target))?;
        let dependencies = crate::status::BlockerStatus {
            schema: crate::status::BLOCKER_STATUS_SCHEMA,
            blocked: false,
            blockers_ready: Vec::new(),
        };
        let report = crate::status::build(
            &current_subject,
            &ctx.cwd,
            &declarations,
            dependencies,
            Vec::new(),
            None,
        )?;
        Ok((report.gates, report.budget_errors, report.budget_raises))
    })();
    let (current_budget_applicability, current_budget_errors, current_budget_raises) =
        match current_applicability {
            Ok(report) => report,
            Err(error) => (
                Vec::new(),
                vec![format!(
                    "current budget applicability unavailable: {error:#}"
                )],
                Vec::new(),
            ),
        };
    Ok(Explanation {
        historical_budget_authorization: full
            .closure
            .as_ref()
            .and_then(|c| c.authorization.clone()),
        current_budget_applicability,
        current_budget_errors,
        current_budget_raises,
        forge_view: if crate::forge_round_trip::applies(&subject_state) {
            Some(crate::forge_view::build(
                &store,
                &ctx.cwd,
                &subject_state,
                &crate::forge_view::Options {
                    change_at: at.map(str::to_string),
                    ..Default::default()
                },
            )?)
        } else {
            None
        },
        schema: EXPLAIN_SCHEMA,
        change_id: full.change_id.clone(),
        slug: full.slug.clone(),
        title: full.title.clone(),
        outcome,
        integration_event_id: integration.map(|closure| closure.event_id.clone()),
        at: at.map(str::to_string),
        contract,
        supplied_context: supplied_context(ctx, &subject_state),
        declared_facts: declared_facts(
            &subject_state,
            &relations,
            &subject,
            &in_view[..accepted_len.min(in_view.len())],
        ),
        observed_reads: observed_reads(&relations, &subject),
        rejected_alternatives: rejected_alternatives(&subject_state, &candidates),
        evaluation,
        coverage_at_acceptance: coverage,
        later_knowledge: later,
    })
}

fn kebab<T: Serialize>(value: &T) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(text)) => text,
        Ok(other) => other.to_string(),
        Err(_) => "unknown".to_string(),
    }
}

fn sha256(text: &str) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(text.as_bytes())))
}

fn contract_slot(state: &ChangeState, subject: Option<&Patchset>) -> Slot {
    let bound = subject.and_then(|patchset| state.brief_for(patchset));
    let (brief, brief_standing) = match (bound, state.latest_brief()) {
        (Some(brief), _) => (brief, Standing::recorded()),
        (None, Some(latest)) => {
            let standing = match subject {
                Some(patchset) => Standing::inferred(format!(
                    "patchset {} names no brief; the latest brief is shown",
                    patchset.id
                )),
                None => Standing::recorded(),
            };
            (latest, standing)
        }
        (None, None) => return Slot::empty(Standing::absent("no brief recorded")),
    };
    let version = state
        .briefs
        .iter()
        .position(|candidate| candidate.event_id == brief.event_id)
        .map_or(0, |index| index + 1);
    let mut rows = vec![row(
        brief_standing,
        Detail::Brief {
            event_id: brief.event_id.clone(),
            version,
            body_digest: sha256(&brief.body),
            title: brief.title.clone(),
        },
    )];

    match &brief.plan_source {
        Some(source) if source.planners.is_empty() => rows.push(row(
            Standing::absent(format!(
                "the plan source names no planner (planner status {})",
                source.planner_status
            )),
            Detail::Planner {
                planner: None,
                planner_status: Some(source.planner_status.clone()),
            },
        )),
        Some(source) => {
            for planner in &source.planners {
                rows.push(row(
                    Standing::declared(format!(
                        "planner coordinates the plan header states (planner status {})",
                        source.planner_status
                    )),
                    Detail::Planner {
                        planner: Some(planner.clone()),
                        planner_status: Some(source.planner_status.clone()),
                    },
                ));
            }
        }
        None => rows.push(row(
            Standing::absent("the brief carries no plan source"),
            Detail::Planner {
                planner: None,
                planner_status: None,
            },
        )),
    }

    let plan = Detail::Plan {
        plan_ref: brief.plan_ref.clone(),
        plan_slice: brief.plan_slice.clone(),
        plan_sha256: brief
            .plan_source
            .as_ref()
            .map(|source| source.sha256.clone()),
    };
    rows.push(match &brief.plan_ref {
        Some(_) => row(Standing::recorded(), plan),
        None => row(Standing::absent("the brief names no plan"), plan),
    });

    let base = Detail::BaseRevision {
        revision: brief.base_revision.clone(),
    };
    rows.push(match &brief.base_revision {
        Some(_) => row(Standing::recorded(), base),
        None => row(Standing::absent("the brief records no base revision"), base),
    });

    if brief.caused_by.is_empty() {
        rows.push(row(
            Standing::absent("the brief names no cause"),
            Detail::Cause { cause: None },
        ));
    }
    for cause in &brief.caused_by {
        let standing = match cause {
            BriefCause::Operator { .. } => Standing::declared(
                "operator source recorded on the brief; inspect status for current standing",
            ),
            BriefCause::External { .. } => {
                Standing::declared("an external cause is a note arc cannot check")
            }
            _ => Standing::recorded(),
        };
        rows.push(row(
            standing,
            Detail::Cause {
                cause: Some(cause.clone()),
            },
        ));
    }
    Slot::of(rows, Standing::absent("no brief recorded"))
}

/// The body digest a name resolves to now, compared the way `snapshot
/// --journal-ref` computed the recorded one.
fn resolve_reference(ctx: &Ctx, file: &str) -> std::result::Result<String, (Resolution, String)> {
    match crate::journal::artifact_digest(ctx, file) {
        Ok(digest) => Ok(digest),
        Err(error) => {
            let location = match crate::journal::locate_artifact(ctx, file) {
                Ok(location) => location,
                Err(resolve) => {
                    return Err((
                        Resolution::Unavailable,
                        format!("the journal cannot be resolved: {resolve:#}"),
                    ))
                }
            };
            let (hot, name) = (&location.hot, location.file.as_str());
            let cold = crate::journal::archive_dir(hot);
            let exists = |path: std::path::PathBuf| path.try_exists().unwrap_or(true);
            if !exists(hot.join(name)) && !exists(cold.join(name)) {
                Err((
                    Resolution::Missing,
                    format!("{file} resolves to nothing in the journal or its cold archive"),
                ))
            } else {
                Err((
                    Resolution::Unavailable,
                    format!("{file} cannot be read: {error:#}"),
                ))
            }
        }
    }
}

/// A recorded digest compared with the body its name resolves to now.
fn compare_reference(
    ctx: &Ctx,
    file: &str,
    recorded: &str,
) -> (Standing, Option<String>, Resolution) {
    match resolve_reference(ctx, file) {
        Ok(digest) if digest == recorded => (Standing::recorded(), Some(digest), Resolution::Same),
        Ok(digest) => (Standing::recorded(), Some(digest), Resolution::Amended),
        Err((Resolution::Missing, _)) => (Standing::recorded(), None, Resolution::Missing),
        Err((resolution, why)) => (Standing::unavailable(why), None, resolution),
    }
}

fn supplied_context(ctx: &Ctx, state: &ChangeState) -> Slot {
    let mut rows = Vec::new();
    if let Some(file) = &state.journal_ref {
        let (standing, current_digest, resolution) = match &state.journal_ref_digest {
            Some(recorded) => compare_reference(ctx, file, recorded),
            None => match resolve_reference(ctx, file) {
                Ok(digest) => (
                    Standing::declared(
                        "the change was opened from this artifact and no digest was recorded; \
                         the digest shown is the body's now",
                    ),
                    Some(digest),
                    Resolution::Current,
                ),
                Err((resolution, why)) => (
                    Standing::declared(format!(
                        "the change was opened from this artifact and no digest was recorded; \
                         {why}"
                    )),
                    None,
                    resolution,
                ),
            },
        };
        rows.push(row(
            standing,
            Detail::OpeningReference {
                file: file.clone(),
                recorded_digest: state.journal_ref_digest.clone(),
                current_digest,
                resolution,
            },
        ));
    }
    for patchset in &state.patchsets {
        for reference in &patchset.journal_refs {
            let (standing, current_digest, resolution) =
                compare_reference(ctx, &reference.file, &reference.digest);
            rows.push(row(
                standing,
                Detail::PatchsetReference {
                    patchset_id: patchset.id.clone(),
                    file: reference.file.clone(),
                    recorded_digest: reference.digest.clone(),
                    current_digest,
                    resolution,
                    via: reference.via,
                },
            ));
        }
        if let Some(thread) = &patchset.thread {
            rows.push(row(
                Standing::recorded(),
                Detail::Thread {
                    patchset_id: patchset.id.clone(),
                    scheme: thread.scheme.clone(),
                    id: thread.id.clone(),
                },
            ));
        }
    }
    Slot::of(
        rows,
        Standing::absent("no journal reference or thread was recorded on the change"),
    )
}

fn kept_row(kept: &crate::state::KeptContext) -> Row {
    let reason = match &kept.evidence {
        Some(_) => "kept by a session with the evidence it names; arc did not check it",
        None => "kept by a session as a claim, with no evidence named",
    };
    row(
        Standing::declared(reason),
        Detail::Kept {
            event_id: kept.event_id.clone(),
            kind: kept.kind.as_str().to_string(),
            body: kept.body.clone(),
            basis: if kept.evidence.is_some() {
                "evidence"
            } else {
                "claim"
            },
            evidence: kept.evidence.clone(),
            cites: kept.cites.clone(),
        },
    )
}

fn declared_facts(
    state: &ChangeState,
    relations: &Relations,
    subject: &RelationSubject,
    before_integration: &[Event],
) -> Slot {
    let mut kept: Vec<_> = state.kept.iter().collect();
    kept.sort_by_key(|kept| kept.kind.as_str());
    let mut rows: Vec<Row> = kept.into_iter().map(kept_row).collect();
    rows.extend(relations.declarations_of(subject).map(|declaration| {
        row(
            Standing::declared(format!(
                "declared by {}; a declaration is never a read",
                declaration.declarant
            )),
            Detail::Declaration {
                event_id: declaration.event_id.clone(),
                relation: declaration.relation,
                target: declaration.target.clone(),
                citation: declaration.citation.clone(),
                disclosure: declaration.disclosure.clone().map(Box::new),
                origin: declaration.origin.clone(),
                declarant: declaration.declarant.clone(),
            },
        )
    }));
    rows.extend(before_integration.iter().filter_map(importance_row));
    Slot::of(
        rows,
        Standing::absent("no kept fact, relation or debt importance declaration in view"),
    )
}

/// The change's read records, each with its inferred blob and the capture
/// report standing for its recording.
fn observed_reads(relations: &Relations, subject: &RelationSubject) -> Slot {
    let rows = relations
        .reads_of(subject)
        .map(|read| {
            let capture = relations.capture_of(read);
            row(
                Standing::recorded(),
                Detail::Read {
                    event_id: read.event_id.clone(),
                    record: read.record.clone(),
                    episode: read.episode.clone(),
                    path: read.path.clone(),
                    digest: read.digest.clone(),
                    coverage: read.coverage,
                    compared_at: read.compared_at.clone(),
                    blob: read.blob.as_ref().map(|blob| BlobRow {
                        standing: Standing::inferred(blob.inference.clone()),
                        revision: blob.revision.clone(),
                        path: blob.path.clone(),
                        blob: blob.blob.clone(),
                    }),
                    artifact: read.artifact.as_ref().map(|artifact| ArtifactRow {
                        file: artifact.file.clone(),
                        body_digest: artifact.body_digest.clone(),
                        comparison: commands::relations::artifact_match(&read.digest, artifact),
                    }),
                    capture: CaptureRow {
                        capture: capture.map(|capture| capture.capture),
                        event_id: capture.map(|capture| capture.event_id.clone()),
                        declarant: capture.map(|capture| capture.declarant.clone()),
                        at_risk: capture
                            .is_none_or(|capture| capture.capture != CaptureState::Pinned),
                    },
                },
            )
        })
        .collect();
    Slot::of(
        rows,
        Standing::absent("no tool record of a read was recorded on the change"),
    )
}

/// Alternatives kept as facts on the change, then every registration
/// answering the same brief version as a candidate promoted into it, with
/// its judgements. A judgement is its declarant's claim; an unjudged
/// sibling is an alternative only by inference.
fn rejected_alternatives(state: &ChangeState, candidates: &crate::candidate::Ledger) -> Slot {
    let mut rows: Vec<Row> = state
        .kept
        .iter()
        .filter(|kept| kept.kind == crate::model::KeptKind::Rejected)
        .map(kept_row)
        .collect();
    let mut shown = std::collections::BTreeSet::new();
    for promoted in promoted_candidates(state) {
        let Some(registration) = candidates.registration(promoted) else {
            continue;
        };
        for sibling in candidates.siblings(registration) {
            if !shown.insert(sibling.candidate_id.clone()) || sibling.candidate_id == promoted {
                continue;
            }
            let judgements: Vec<String> = candidates
                .judgements_of(&sibling.candidate_id)
                .into_iter()
                .map(|judgement| {
                    let judged = match &judgement.judgement {
                        crate::model::CandidateJudgement::Rejected => "rejected".to_string(),
                        crate::model::CandidateJudgement::SupersededBy { candidate_id } => {
                            format!("superseded by {candidate_id}")
                        }
                    };
                    format!("{judged} by {}: {}", judgement.declarant, judgement.reason)
                })
                .collect();
            let standing = if judgements.is_empty() {
                Standing::inferred(format!(
                    "a registration answering the same brief version as the promoted {promoted}; \
                     nobody has judged it"
                ))
            } else {
                Standing::declared("judged by its declarant; a judgement is a claim")
            };
            rows.push(row(
                standing,
                Detail::Alternative {
                    candidate_id: sibling.candidate_id.clone(),
                    tree: sibling.tree.clone(),
                    producers: sibling.producers.clone(),
                    promoted: promoted.to_string(),
                    judgements,
                },
            ));
        }
    }
    Slot::of(
        rows,
        Standing::absent("no rejected alternative was kept on the change"),
    )
}

/// The candidates promoted into the change, in patchset order, each once.
fn promoted_candidates(state: &ChangeState) -> Vec<&str> {
    let mut seen = Vec::new();
    for patchset in &state.patchsets {
        if let Some(link) = &patchset.candidate {
            if !seen.contains(&link.candidate_id.as_str()) {
                seen.push(link.candidate_id.as_str());
            }
        }
    }
    seen
}

/// One row per patchset a promotion recorded, naming the selection that
/// permitted it and the promotion event that observed it.
fn promotion_rows(state: &ChangeState, candidates: &crate::candidate::Ledger) -> Vec<Row> {
    state
        .patchsets
        .iter()
        .filter_map(|patchset| {
            let link = patchset.candidate.as_ref()?;
            let selection = candidates.selection(&link.selection);
            let promotion = candidates.promotion_of(&link.selection);
            let standing = match promotion {
                Some(_) => Standing::recorded(),
                None => Standing::unavailable(format!(
                    "no candidate-promoted event records selection {} in this repository",
                    link.selection
                )),
            };
            Some(row(
                standing,
                Detail::Promotion {
                    patchset_id: patchset.id.clone(),
                    candidate_id: link.candidate_id.clone(),
                    selection: link.selection.clone(),
                    promotion_event_id: promotion.map(|promotion| promotion.event_id.clone()),
                    selector: selection.map(|selection| selection.selector.clone()),
                    rationale: selection.map(|selection| selection.rationale.clone()),
                },
            ))
        })
        .collect()
}

fn gate_row(
    state: &ChangeState,
    gate: &str,
    evidence_event_id: &str,
    declared_timeout: Option<u64>,
) -> Row {
    let Some(entry) = state
        .verifications
        .iter()
        .find(|entry| entry.event_id == evidence_event_id)
    else {
        return row(
            Standing::unavailable(format!(
                "evidence {evidence_event_id} is not on this change's ledger"
            )),
            Detail::Gate {
                base_pass: None,
                gate: gate.to_string(),
                evidence_event_id: Some(evidence_event_id.to_string()),
                result: None,
                revision: None,
                tree: None,
                environment: None,
                timeout_seconds: declared_timeout,
                reused: Vec::new(),
                falsification: None,
                bypass: None,
            },
        );
    };
    row(Standing::recorded(), gate_detail(state, gate, entry))
}

fn gate_detail(state: &ChangeState, gate: &str, entry: &VerificationEntry) -> Detail {
    let reused = state
        .verification_runs
        .iter()
        .flat_map(|run| {
            run.terminals
                .iter()
                .filter_map(move |terminal| match terminal {
                    VerificationRunTerminal::Reused {
                        gate: reused_gate,
                        evidence_event_id,
                        reuse_event_id,
                    } if reused_gate == gate && evidence_event_id == &entry.event_id => {
                        Some(Reuse {
                            reuse_event_id: reuse_event_id.clone(),
                            run_id: run.run_id.clone(),
                        })
                    }
                    _ => None,
                })
        })
        .collect();
    Detail::Gate {
        base_pass: entry.base_pass.clone(),
        gate: gate.to_string(),
        evidence_event_id: Some(entry.event_id.clone()),
        result: Some(kebab(&entry.result)),
        revision: Some(entry.revision.clone()),
        tree: entry.tree.clone().or_else(|| entry.tested_tree.clone()),
        environment: entry
            .environment
            .as_ref()
            .map(|environment| environment.identity.clone()),
        timeout_seconds: entry.timeout_seconds,
        reused,
        // A bypass is not a pass, so it has no falsification to report.
        falsification: entry.bypass.is_none().then(|| falsification_rows(entry)),
        bypass: entry.bypass.clone(),
    }
}

fn falsification_rows(entry: &VerificationEntry) -> Vec<FalsificationRow> {
    let mut rows = Vec::new();
    if let Some(declared) = &entry.falsification {
        rows.push(FalsificationRow::Declared {
            event_id: declared.event_id.clone(),
            revision: declared.revision.clone(),
            predicted_reason: declared.predicted_reason.clone(),
        });
    }
    if let Some(inferred) = &entry.falsification_inferred {
        rows.push(FalsificationRow::Inferred {
            event_id: inferred.event_id.clone(),
            revision: inferred.revision.clone(),
            source: kebab(&inferred.source),
        });
    }
    if rows.is_empty() {
        rows.push(FalsificationRow::None);
    }
    rows
}

fn integrated_evaluation(
    state: &ChangeState,
    authorization: Option<&AuthorizationBasis>,
    integration_id: &str,
) -> Slot {
    let Some(authorization) = authorization else {
        return Slot::empty(Standing::unavailable(no_basis(state)));
    };
    let rows = authorization
        .gate_evidence
        .iter()
        .map(|(gate, evidence)| {
            let timeout = authorization
                .gates
                .get(gate)
                .and_then(|declared| declared.timeout);
            gate_row(state, gate, evidence, timeout)
        })
        .collect();
    Slot::of(
        rows,
        Standing::absent("the integration's authorization required no gate"),
    )
    .with_basis(format!(
        "gates the authorization on {integration_id} counted"
    ))
}

fn open_evaluation(
    ctx: &Ctx,
    store: &Store,
    state: &ChangeState,
    at: Option<&str>,
) -> Result<Slot> {
    let Some(patchset) = state.latest_patchset() else {
        return Ok(Slot::empty(Standing::absent(
            "no patchset recorded, so no tree to evaluate",
        )));
    };
    let report = ctx.report_as_of(store, state, at)?;
    let rows = report
        .gates
        .iter()
        .map(|gate| match gate.evidence_event_id.as_deref() {
            Some(evidence) => gate_row(state, &gate.name, evidence, None),
            None => row(
                Standing::absent(format!(
                    "no evidence for gate {} at patchset {}",
                    gate.name, patchset.id
                )),
                Detail::Gate {
                    base_pass: None,
                    gate: gate.name.clone(),
                    evidence_event_id: None,
                    result: None,
                    revision: None,
                    tree: None,
                    environment: None,
                    timeout_seconds: None,
                    reused: Vec::new(),
                    falsification: None,
                    bypass: None,
                },
            ),
        })
        .collect();
    let basis = match at {
        Some(at) => format!(
            "gates required at patchset {} as of {at}, replayed from the ledger",
            patchset.id
        ),
        None => format!(
            "gates required at patchset {}, replayed from the ledger",
            patchset.id
        ),
    };
    Ok(Slot::of(rows, Standing::absent("no gate is declared")).with_basis(basis))
}

fn no_basis(state: &ChangeState) -> String {
    let Some(closure) = state.closure.as_ref() else {
        return "the integration event recorded no authorization basis".to_string();
    };
    match closure.integration {
        Some(crate::state::IntegrationKind::Asserted) if !closure.correspondence.is_empty() => {
            format!(
                "the integration was asserted, not performed by arc, so no authorization basis \
                 was recorded; it asserts that the {} source commits landed as {}",
                closure.correspondence.len(),
                closure
                    .correspondence
                    .iter()
                    .map(|pair| format!(
                        "{}->{}",
                        crate::render::short_sha(&pair.source),
                        crate::render::short_sha(&pair.landed)
                    ))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
        Some(crate::state::IntegrationKind::Asserted) => {
            "the integration was asserted, not performed by arc, so no authorization basis was \
             recorded"
                .to_string()
        }
        _ => "the integration event recorded no authorization basis".to_string(),
    }
}

/// A debt discharge arc derives from a review. No event records one.
struct Discharge {
    debt_event_id: String,
    by_event_id: String,
    verdict: crate::model::Verdict,
    reviewer: String,
}

/// Name the review behind `debt.discharged_by`, with its position on the
/// ledger. The state preserves the exact eligible witness, including when
/// several reviews share an attributed identity and model.
fn discharge(state: &ChangeState, events: &[Event]) -> Option<(Discharge, usize)> {
    let debt = state.debt.as_ref()?;
    let coverage = debt.discharged_by.as_ref()?;
    let by_event_id = debt.discharged_by_event_id.clone()?;
    let verdict = state
        .audit_verdicts
        .iter()
        .find(|audit| audit.event_id == by_event_id)
        .map(|audit| audit.verdict)
        .or_else(|| {
            state
                .verdicts
                .iter()
                .find(|verdict| verdict.event_id == by_event_id)
                .map(|verdict| verdict.verdict)
        })?;
    let position = events
        .iter()
        .position(|event| event.event_id == by_event_id)?;
    Some((
        Discharge {
            debt_event_id: debt.event_id.clone(),
            by_event_id,
            verdict,
            reviewer: coverage.reviewer.clone(),
        },
        position,
    ))
}

fn coverage_slot(
    at_integration: &ChangeState,
    authorization: Option<&AuthorizationBasis>,
    integration_id: &str,
    at_acceptance: Option<&Discharge>,
    later: Option<&Discharge>,
) -> Slot {
    let Some(authorization) = authorization else {
        return Slot::empty(Standing::unavailable(no_basis(at_integration)));
    };
    let mut rows = Vec::new();
    match &authorization.verdict_event_id {
        Some(event_id) => {
            let verdict = at_integration
                .verdicts
                .iter()
                .find(|verdict| &verdict.event_id == event_id);
            rows.push(match verdict {
                Some(verdict) => row(
                    Standing::recorded(),
                    Detail::Verdict {
                        event_id: Some(event_id.clone()),
                        verdict: Some(kebab(&verdict.verdict)),
                        patchset_id: Some(verdict.patchset_id.clone()),
                        reviewer: Some(verdict.effective_author().to_string()),
                        model: verdict.model.clone(),
                        model_recorded: (!crate::coordinate::model_recorded(
                            verdict.model.as_deref(),
                            verdict.session.as_deref(),
                        ))
                        .then_some(false),
                        session: verdict.session.clone(),
                        provisional: authorization.verdict_provisional.clone(),
                    },
                ),
                None => row(
                    Standing::unavailable(format!(
                        "verdict {event_id} is not on this change's ledger"
                    )),
                    Detail::Verdict {
                        event_id: Some(event_id.clone()),
                        verdict: None,
                        patchset_id: None,
                        reviewer: None,
                        model: None,
                        model_recorded: None,
                        session: None,
                        provisional: authorization.verdict_provisional.clone(),
                    },
                ),
            });
        }
        None if authorization.external_verdict.is_none() => rows.push(row(
            Standing::absent("no verdict authorized the integration"),
            Detail::Verdict {
                event_id: None,
                verdict: None,
                patchset_id: None,
                reviewer: None,
                model: None,
                model_recorded: None,
                session: None,
                provisional: None,
            },
        )),
        None => {}
    }
    if let Some(external) = &authorization.external_verdict {
        rows.push(row(
            Standing::recorded(),
            Detail::ExternalVerdict {
                event_id: external.event_id.clone(),
                verdict: kebab(&external.verdict),
                revision: external.revision.clone(),
                decided_by: external.decided_by.clone(),
                reference: external.reference.clone(),
            },
        ));
    }
    let debt = match (&authorization.audit_debt_event_id, &at_integration.debt) {
        (Some(event_id), Some(debt)) if &debt.event_id == event_id => {
            Some((DebtUse::WaiverUsed, Some(debt)))
        }
        (Some(_), _) => Some((DebtUse::WaiverUsed, None)),
        (None, Some(debt)) => Some((DebtUse::RecordedUnused, Some(debt))),
        (None, None) => None,
    };
    match debt {
        Some((used, Some(debt))) => {
            let discharged_later_by = later
                .filter(|discharge| discharge.debt_event_id == debt.event_id)
                .map(|discharge| discharge.by_event_id.clone());
            let debt_standing = if discharged_later_by.is_some() {
                Some(DebtStanding::Discharged)
            } else {
                at_integration.debt_standing()
            };
            rows.push(row(
                Standing::recorded(),
                Detail::Debt {
                    event_id: Some(debt.event_id.clone()),
                    used: Some(used),
                    debt_reason: Some(debt.reason.clone()),
                    missing: debt.missing,
                    coverage: debt.coverage.clone(),
                    production: debt.production.clone().map(Box::new),
                    ineligible: debt.ineligible.clone().map(Box::new),
                    discharged_later_by,
                    debt_standing,
                    importance: Some(Box::new(debt.importance.clone())),
                },
            ));
            if let Some(discharge) =
                at_acceptance.filter(|discharge| discharge.debt_event_id == debt.event_id)
            {
                rows.push(discharge_row(discharge));
            }
        }
        Some((used, None)) => rows.push(row(
            Standing::unavailable(
                "the authorization names a debt the replayed state does not hold",
            ),
            Detail::Debt {
                event_id: authorization.audit_debt_event_id.clone(),
                used: Some(used),
                debt_reason: None,
                missing: None,
                coverage: None,
                production: None,
                ineligible: None,
                discharged_later_by: None,
                debt_standing: None,
                importance: None,
            },
        )),
        None => rows.push(row(
            Standing::absent("no debt was declared by the integration"),
            Detail::Debt {
                event_id: None,
                used: None,
                debt_reason: None,
                missing: None,
                coverage: None,
                production: None,
                ineligible: None,
                discharged_later_by: None,
                debt_standing: None,
                importance: None,
            },
        )),
    }
    Slot::of(rows, Standing::absent("the authorization names nothing"))
        .with_basis(format!("as of the integration event {integration_id}"))
}

/// What a change that has not integrated holds of an obligation: the debt as
/// declared, standing on its own, with nothing accepted beside it.
fn unintegrated_debt_slot(state: &ChangeState, not_accepted: &str) -> Slot {
    let Some(debt) = &state.debt else {
        return Slot::empty(Standing::absent(not_accepted));
    };
    Slot::of(
        vec![row(
            Standing::recorded(),
            Detail::Debt {
                event_id: Some(debt.event_id.clone()),
                used: None,
                debt_reason: Some(debt.reason.clone()),
                missing: debt.missing,
                coverage: debt.coverage.clone(),
                production: debt.production.clone().map(Box::new),
                ineligible: debt.ineligible.clone().map(Box::new),
                discharged_later_by: None,
                debt_standing: state.debt_standing(),
                importance: Some(Box::new(debt.importance.clone())),
            },
        )],
        Standing::absent(not_accepted),
    )
    .with_basis("declared on a change that has not integrated")
}

fn importance_row(event: &Event) -> Option<Row> {
    let Payload::DebtImportanceDeclared {
        rank,
        note,
        debt_event_id,
    } = &event.payload
    else {
        return None;
    };
    Some(row(
        Standing::recorded(),
        Detail::DebtImportanceDeclared {
            event_id: event.event_id.clone(),
            rank: *rank,
            note: note.clone(),
            against: debt_event_id.clone(),
        },
    ))
}

fn later_knowledge(events: &[Event], discharge: Option<&Discharge>, at: Option<&str>) -> Slot {
    let mut rows = Vec::new();
    for event in events {
        if let Some(importance) = importance_row(event) {
            rows.push(importance);
            continue;
        }
        let reviewer = event
            .on_behalf_of
            .clone()
            .unwrap_or_else(|| event.actor.clone());
        match &event.payload {
            Payload::AuditVerdictRecorded {
                revision,
                verdict,
                findings,
                assessment,
                ..
            } => {
                rows.push(row(
                    Standing::recorded(),
                    Detail::AuditVerdict {
                        event_id: event.event_id.clone(),
                        verdict: kebab(verdict),
                        revision: revision.clone(),
                        reviewer,
                        model: event.model.clone(),
                        model_recorded: (!crate::coordinate::model_recorded(
                            event.model.as_deref(),
                            event.session.as_deref(),
                        ))
                        .then_some(false),
                        session: event.session.clone(),
                        assessment: assessment.clone(),
                    },
                ));
                for finding in findings {
                    rows.push(row(
                        Standing::recorded(),
                        Detail::AuditFinding {
                            event_id: event.event_id.clone(),
                            finding_id: finding.finding_id.clone(),
                            severity: kebab(&finding.severity),
                            blocking: finding.blocking,
                            summary: finding.summary.clone(),
                        },
                    ));
                }
                if let Some(discharge) =
                    discharge.filter(|discharge| discharge.by_event_id == event.event_id)
                {
                    rows.push(discharge_row(discharge));
                }
            }
            Payload::AuditFindingAdded {
                finding_id,
                blocking,
                severity,
                summary,
                ..
            } => rows.push(row(
                Standing::recorded(),
                Detail::AuditFinding {
                    event_id: event.event_id.clone(),
                    finding_id: finding_id.clone(),
                    severity: kebab(severity),
                    blocking: *blocking,
                    summary: summary.clone(),
                },
            )),
            Payload::AuditDispositionRecorded {
                finding_id, status, ..
            } => rows.push(row(
                Standing::recorded(),
                Detail::AuditDisposition {
                    event_id: event.event_id.clone(),
                    finding_id: finding_id.clone(),
                    status: kebab(status),
                },
            )),
            Payload::PostIntegrationDispositionRecorded {
                finding_id,
                status,
                commit,
                ..
            } => rows.push(row(
                Standing::recorded(),
                Detail::PostIntegrationDisposition {
                    event_id: event.event_id.clone(),
                    finding_id: finding_id.clone(),
                    status: kebab(status),
                    commit: commit.clone(),
                },
            )),
            Payload::PostIntegrationVerificationRecorded {
                gate,
                command,
                revision,
                tree,
                integrated_commit,
                result,
                hostname,
                runner,
                ..
            } => rows.push(row(
                Standing::declared("its producer reported the result; arc did not run the command"),
                Detail::PostIntegrationVerification {
                    event_id: event.event_id.clone(),
                    gate: gate.clone(),
                    command: command.clone(),
                    revision: revision.clone(),
                    tree: tree.clone(),
                    integrated_commit: integrated_commit.clone(),
                    result: kebab(result),
                    hostname: hostname.clone(),
                    runner: runner.clone(),
                    producer: reviewer.clone(),
                },
            )),
            Payload::RoleCorrectionRecorded {
                scope,
                asserted,
                withdrawn,
                reason,
            } => rows.push(row(
                Standing::recorded(),
                Detail::RoleCorrectionRecorded {
                    event_id: event.event_id.clone(),
                    scope: scope.describe(),
                    asserted: asserted.clone(),
                    withdrawn: withdrawn.clone(),
                    reason: reason.clone(),
                },
            )),
            Payload::RoleCorrectionWithdrawn {
                correction_event_id,
                reason,
            } => rows.push(row(
                Standing::recorded(),
                Detail::RoleCorrectionWithdrawn {
                    event_id: event.event_id.clone(),
                    correction_event_id: correction_event_id.clone(),
                    reason: reason.clone(),
                },
            )),
            Payload::DebtDeclared {
                reason, missing, ..
            } => rows.push(row(
                Standing::recorded(),
                Detail::DebtDeclared {
                    event_id: event.event_id.clone(),
                    debt_reason: reason.clone(),
                    missing: Some(*missing),
                },
            )),
            Payload::AuditDebtDeclared { reason, .. } => rows.push(row(
                Standing::recorded(),
                Detail::DebtDeclared {
                    event_id: event.event_id.clone(),
                    debt_reason: reason.clone(),
                    missing: None,
                },
            )),
            Payload::ReviewRoundsSet {
                rounds,
                unlimited,
                reason,
            } => rows.push(row(
                Standing::recorded(),
                Detail::ReviewRoundsSet {
                    event_id: event.event_id.clone(),
                    rounds: rounds.map(std::num::NonZeroU32::get),
                    unlimited: *unlimited,
                    reason: reason.clone(),
                },
            )),
            _ => {}
        }
    }
    let absence = match at {
        Some(at) => format!("nothing was recorded after the integration by {at}"),
        None => "nothing was recorded after the integration".to_string(),
    };
    Slot::of(rows, Standing::absent(absence))
}

fn discharge_row(discharge: &Discharge) -> Row {
    row(
        Standing::inferred(format!(
            "no event records a discharge; arc's discharge rule reads one from {}",
            discharge.by_event_id
        )),
        Detail::DebtDischarge {
            debt_event_id: discharge.debt_event_id.clone(),
            by_event_id: discharge.by_event_id.clone(),
            verdict: kebab(&discharge.verdict),
            reviewer: discharge.reviewer.clone(),
            outcome: if discharge.verdict == crate::model::Verdict::Approved {
                "approved"
            } else {
                "fulfilled, not approved"
            },
        },
    )
}

fn render(explanation: &Explanation) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# {} ({}): {}",
        explanation.slug, explanation.change_id, explanation.title
    );
    let _ = writeln!(out);
    match &explanation.integration_event_id {
        Some(event) => {
            let _ = writeln!(out, "- Outcome: integrated at `{event}`");
        }
        None => {
            let _ = writeln!(out, "- Outcome: {}", explanation.outcome);
        }
    }
    if let Some(at) = &explanation.at {
        let _ = writeln!(out, "- As of: `{at}`");
    }
    for (title, slot) in [
        ("Contract", &explanation.contract),
        ("Supplied context", &explanation.supplied_context),
        ("Declared facts", &explanation.declared_facts),
        ("Observed reads", &explanation.observed_reads),
        ("Rejected alternatives", &explanation.rejected_alternatives),
        ("Evaluation", &explanation.evaluation),
        (
            "Coverage at acceptance",
            &explanation.coverage_at_acceptance,
        ),
        ("Later knowledge", &explanation.later_knowledge),
    ] {
        let _ = writeln!(out, "\n## {title}\n");
        if let Some(basis) = &slot.basis {
            let _ = writeln!(out, "Basis: {basis}\n");
        }
        for row in &slot.rows {
            let _ = writeln!(
                out,
                "- {}{}",
                standing_label(&row.standing),
                describe(&row.detail)
            );
        }
        if let Some(absence) = &slot.absence {
            let _ = writeln!(out, "- {}", standing_label(absence).trim_end());
        }
    }
    out
}

fn standing_label(standing: &Standing) -> String {
    match &standing.reason {
        Some(reason) => format!("[{}: {reason}] ", standing.standing.as_str()),
        None => format!("[{}] ", standing.standing.as_str()),
    }
}

fn opt(value: &Option<String>) -> &str {
    value.as_deref().unwrap_or("none")
}

fn describe(detail: &Detail) -> String {
    match detail {
        Detail::Brief {
            event_id,
            version,
            body_digest,
            title,
        } => format!(
            "brief v{version} `{event_id}`{}, body {body_digest}",
            title
                .as_deref()
                .map(|title| format!(" \"{title}\""))
                .unwrap_or_default()
        ),
        Detail::Planner {
            planner,
            planner_status,
        } => match planner {
            Some(planner) => format!(
                "planner {} ({}), plan status {}",
                opt(&planner.actor),
                crate::coordinate::display_model(
                    planner.harness.as_deref(),
                    planner.model.as_deref(),
                    planner.session.as_deref(),
                    crate::coordinate::ModelStyle::Coordinate
                ),
                opt(planner_status)
            ),
            None => "planner".to_string(),
        },
        Detail::Plan {
            plan_ref,
            plan_slice,
            plan_sha256,
        } => match plan_ref {
            Some(plan_ref) => format!(
                "plan {plan_ref} slice {} (plan sha256 {})",
                opt(plan_slice),
                plan_sha256.as_deref().unwrap_or("unrecorded")
            ),
            None => "plan".to_string(),
        },
        Detail::BaseRevision { revision } => format!("base revision {}", opt(revision)),
        Detail::Cause { cause } => match cause {
            Some(BriefCause::Operator { source }) => format!(
                "operator answer {} on {} replacing {}",
                source.question, source.file, source.previous
            ),
            Some(BriefCause::Finding { finding_id }) => format!("caused by finding {finding_id}"),
            Some(BriefCause::Verdict { event_id }) => format!("caused by verdict {event_id}"),
            Some(BriefCause::BlockedOnStage { event_id }) => {
                format!("caused by blocked-on stage {event_id}")
            }
            Some(BriefCause::Forge { source }) => format!(
                "caused by forge {}:{}",
                source.observation_id, source.generation_id
            ),
            Some(BriefCause::External { summary }) => format!("caused by: {summary}"),
            None => "cause".to_string(),
        },
        Detail::OpeningReference {
            file,
            recorded_digest,
            current_digest,
            resolution,
        } => match recorded_digest {
            Some(recorded) => format!(
                "opened from {file}: {}",
                compared(recorded, current_digest, *resolution)
            ),
            None => format!(
                "opened from {file}: {}, current digest {}",
                kebab(resolution),
                opt(current_digest)
            ),
        },
        Detail::PatchsetReference {
            patchset_id,
            file,
            recorded_digest,
            current_digest,
            resolution,
            via,
        } => format!(
            "{patchset_id} journal ref {file}: {}, via {}",
            compared(recorded_digest, current_digest, *resolution),
            via.map_or("unrecorded", JournalRefVia::as_str)
        ),
        Detail::Thread {
            patchset_id,
            scheme,
            id,
        } => format!("{patchset_id} thread {scheme}:{id}"),
        Detail::Promotion {
            patchset_id,
            candidate_id,
            selection,
            promotion_event_id,
            selector,
            ..
        } => format!(
            "{patchset_id} promoted from candidate {candidate_id} by selection `{selection}` \
             (selector {}, promotion {})",
            opt(selector),
            promotion_event_id
                .as_deref()
                .map(|id| format!("`{id}`"))
                .unwrap_or_else(|| "unrecorded".to_string())
        ),
        Detail::Alternative {
            candidate_id,
            producers,
            promoted,
            judgements,
            ..
        } => format!(
            "candidate {candidate_id} by {} beside promoted {promoted}: {}",
            producers.join(", "),
            if judgements.is_empty() {
                "unjudged".to_string()
            } else {
                judgements.join("; ")
            }
        ),
        Detail::Kept {
            event_id,
            kind,
            body,
            basis,
            evidence,
            cites,
        } => {
            let first = body.lines().next().unwrap_or_default();
            let cites = crate::render::kept_citations(cites);
            match evidence {
                Some(evidence) => {
                    format!("{kind} `{event_id}`: {first} (evidence: {evidence}){cites}")
                }
                None => format!("{kind} `{event_id}`: {first} ({basis}){cites}"),
            }
        }
        Detail::Gate {
            base_pass,
            gate,
            evidence_event_id,
            result,
            revision,
            tree,
            environment,
            timeout_seconds,
            reused,
            falsification,
            bypass,
        } => {
            let Some(evidence) = evidence_event_id else {
                return format!("gate {gate}");
            };
            if let Some(bypass) = bypass {
                return format!(
                    "gate {gate}: bypassed by `{evidence}` at {}, tree {}: judged by {}: {} \
                     (the gate declared: {}); nothing ran; historical bypass satisfies no requirement",
                    opt(revision),
                    tree.as_deref().unwrap_or("unrecorded"),
                    bypass.actor,
                    bypass.reason,
                    bypass.qualification
                );
            }
            let mut text = format!(
                "gate {gate}: {} by `{evidence}` at {}, tree {}, environment {}, timeout {}",
                opt(result),
                opt(revision),
                tree.as_deref().unwrap_or("unrecorded"),
                environment.as_deref().unwrap_or("unrecorded"),
                timeout_seconds
                    .map(|seconds| format!("{seconds}s"))
                    .unwrap_or_else(|| "unrecorded".to_string())
            );
            if let Some(base) = base_pass {
                text.push_str(&format!(
                    ", base pass from {} at {}; executed {}",
                    base.baseline_event_id, base.revision, base.executed_at
                ));
            }
            for reuse in reused {
                let _ = std::fmt::Write::write_fmt(
                    &mut text,
                    format_args!(
                        ", reused from `{evidence}` by `{}` (run {})",
                        reuse.reuse_event_id, reuse.run_id
                    ),
                );
            }
            let falsification = falsification.as_deref().unwrap_or_default();
            for entry in falsification {
                text.push_str(&match entry {
                    FalsificationRow::Declared {
                        event_id,
                        predicted_reason,
                        ..
                    } => format!(
                        ", falsification declared: {predicted_reason} (failing `{event_id}`)"
                    ),
                    FalsificationRow::Inferred {
                        event_id,
                        revision,
                        source,
                    } => format!(
                        ", falsification inferred by {source}: failing `{event_id}` at {revision}"
                    ),
                    FalsificationRow::None => ", falsification none".to_string(),
                });
            }
            let declared = falsification
                .iter()
                .any(|entry| matches!(entry, FalsificationRow::Declared { .. }));
            let inferred = falsification
                .iter()
                .any(|entry| matches!(entry, FalsificationRow::Inferred { .. }));
            if inferred && !declared {
                text.push_str(", none declared");
            }
            text
        }
        Detail::Verdict {
            event_id,
            verdict,
            patchset_id,
            reviewer,
            model,
            session,
            provisional,
            ..
        } => match event_id {
            Some(event_id) => format!(
                "verdict {} `{event_id}` on {} by {}{}{}",
                opt(verdict),
                opt(patchset_id),
                opt(reviewer),
                format_args!(
                    " ({})",
                    crate::coordinate::display_model(
                        None,
                        model.as_deref(),
                        session.as_deref(),
                        crate::coordinate::ModelStyle::Coordinate
                    )
                ),
                provisional
                    .as_deref()
                    .map(|why| format!(", provisional: {why}"))
                    .unwrap_or_default()
            ),
            None => "verdict".to_string(),
        },
        Detail::ExternalVerdict {
            event_id,
            verdict,
            revision,
            decided_by,
            reference,
        } => format!(
            "external verdict {verdict} `{event_id}` at {revision} by {decided_by} ({reference})"
        ),
        Detail::Debt {
            event_id,
            used,
            debt_reason,
            missing,
            coverage,
            production,
            ineligible,
            discharged_later_by,
            debt_standing,
            importance,
        } => {
            let Some(event_id) = event_id else {
                return "debt".to_string();
            };
            let used = match used {
                Some(DebtUse::WaiverUsed) => "waiver used",
                Some(DebtUse::RecordedUnused) => "debt recorded, unused",
                None => "debt",
            };
            let mut text = format!("{used} `{event_id}`: {}", opt(debt_reason));
            text.push_str(&format!(
                "; missing {}",
                missing
                    .map(|missing| missing.as_str().to_string())
                    .unwrap_or_else(|| "not recorded (legacy debt)".to_string())
            ));
            if let Some(importance) = importance {
                text.push_str(&format!(
                    "; importance {}",
                    importance.label(Some(event_id))
                ));
            }
            text.push_str(&format!(
                "; coverage {}",
                match coverage {
                    None => "not recorded (legacy debt)".to_string(),
                    Some(coverage) if coverage.is_empty() => "none".to_string(),
                    Some(coverage) => coverage
                        .iter()
                        .map(coverage_label)
                        .collect::<Vec<_>>()
                        .join(", "),
                }
            ));
            text.push_str(&format!(
                "; production {}",
                production
                    .as_ref()
                    .map(|production| production_label(production))
                    .unwrap_or_else(|| "not recorded".to_string())
            ));
            if let Some(read) = ineligible {
                text.push_str(&format!("; {}", read.label()));
            }
            if let Some(standing) = debt_standing {
                text.push_str(&format!("; standing: {}", standing.label()));
            }
            if let Some(later) = discharged_later_by {
                text.push_str(&format!(
                    "; discharged later by `{later}`, see later knowledge"
                ));
            }
            text
        }
        Detail::AuditVerdict {
            event_id,
            verdict,
            revision,
            reviewer,
            model,
            session,
            assessment,
            ..
        } => format!(
            "audit {verdict} `{event_id}` at {revision} by {reviewer} ({}){}",
            crate::coordinate::display_model(
                None,
                model.as_deref(),
                session.as_deref(),
                crate::coordinate::ModelStyle::Coordinate
            ),
            assessment
                .as_ref()
                .map(|assessment| format!(
                    "; routing assessed {}{}",
                    assessment.independence.as_str(),
                    assessment
                        .binding
                        .and_then(|binding| binding.failure_note(&assessment.uncovered_authors))
                        .map(|note| format!(", but the assessment is {note}"))
                        .unwrap_or_default()
                ))
                .unwrap_or_default()
        ),
        Detail::AuditFinding {
            event_id,
            finding_id,
            severity,
            blocking,
            summary,
        } => format!(
            "audit finding {finding_id} ({severity}{}) `{event_id}`: {summary}",
            if *blocking { ", blocking" } else { "" }
        ),
        Detail::AuditDisposition {
            event_id,
            finding_id,
            status,
        } => format!("audit disposition {status} on {finding_id} `{event_id}`"),
        Detail::PostIntegrationDisposition {
            event_id,
            finding_id,
            status,
            commit,
        } => match commit {
            Some(commit) => format!(
                "post-integration disposition {status} on {finding_id} at {commit} `{event_id}`"
            ),
            None => format!("post-integration disposition {status} on {finding_id} `{event_id}`"),
        },
        Detail::PostIntegrationVerification {
            event_id,
            gate,
            command,
            revision,
            tree,
            integrated_commit,
            result,
            hostname,
            runner,
            producer,
        } => format!(
            "verification after integration {result}: {} `{command}` at `{revision}` (tree \
             `{tree}`, integrated commit `{integrated_commit}`) on {hostname} by {runner}, \
             reported by {producer} `{event_id}`",
            gate.as_deref().unwrap_or("(ad hoc)")
        ),
        Detail::RoleCorrectionRecorded {
            event_id,
            scope,
            asserted,
            withdrawn,
            reason,
        } => {
            let mut changes = Vec::new();
            for (role, values) in asserted {
                for value in values {
                    changes.push(format!("{role}: {value}"));
                }
            }
            for (role, values) in withdrawn {
                for value in values {
                    changes.push(format!("withdraw {role}: {value}"));
                }
            }
            match reason {
                Some(reason) => format!(
                    "post-integration role correction `{event_id}` on {scope}: {} ({reason})",
                    changes.join(", ")
                ),
                None => format!(
                    "post-integration role correction `{event_id}` on {scope}: {}",
                    changes.join(", ")
                ),
            }
        }
        Detail::RoleCorrectionWithdrawn {
            event_id,
            correction_event_id,
            reason,
        } => match reason {
            Some(reason) => format!(
                "post-integration role correction `{correction_event_id}` withdrawn `{event_id}`: {reason}"
            ),
            None => format!(
                "post-integration role correction `{correction_event_id}` withdrawn `{event_id}`"
            ),
        },
        Detail::DebtDeclared {
            event_id,
            debt_reason,
            missing,
        } => format!(
            "debt declared `{event_id}`: {debt_reason}{}",
            missing
                .map(|missing| format!(" (missing {})", missing.as_str()))
                .unwrap_or_default()
        ),
        Detail::DebtImportanceDeclared {
            event_id,
            rank,
            note,
            against,
        } => match note {
            Some(note) => format!(
                "debt importance declared `{event_id}`: {} (against `{against}`): {note}",
                rank.as_str()
            ),
            None => format!(
                "debt importance declared `{event_id}`: {} (against `{against}`)",
                rank.as_str()
            ),
        },
        Detail::ReviewRoundsSet {
            event_id,
            rounds,
            unlimited,
            reason,
        } => {
            let value = if *unlimited {
                "unlimited".to_string()
            } else if let Some(n) = rounds {
                n.to_string()
            } else {
                "unset".to_string()
            };
            match reason {
                Some(reason) => format!("review-rounds set `{event_id}`: {value}: {reason}"),
                None => format!("review-rounds set `{event_id}`: {value}"),
            }
        }
        Detail::Read {
            event_id,
            record,
            episode,
            path,
            digest,
            coverage,
            compared_at,
            blob,
            artifact,
            capture,
        } => {
            let mut text =
                format!("read `{record}` of {path} ({coverage}), {digest}, episode {episode}");
            match (blob, compared_at) {
                (Some(blob), _) => text.push_str(&format!(
                    "; blob {} at {} {}",
                    blob.blob,
                    blob.revision,
                    standing_label(&blob.standing).trim_end()
                )),
                (None, Some(revision)) => text.push_str(&format!(
                    "; no blob: the returned bytes do not match {revision}"
                )),
                (None, None) => {}
            }
            if let Some(artifact) = artifact {
                text.push_str(&format!(
                    "; artifact {} ({})",
                    artifact.file, artifact.comparison
                ));
            }
            text.push_str(&format!(" (event `{event_id}`)"));
            match (&capture.capture, &capture.declarant) {
                (Some(CaptureState::Pinned), Some(declarant)) => {
                    text.push_str(&format!("; recording pinned, reported by {declarant}"))
                }
                (Some(CaptureState::Unpinned), Some(declarant)) => text.push_str(&format!(
                    " — at risk: recording reported unpinned by {declarant}"
                )),
                _ => text.push_str(" — at risk: no capture report pins the recording"),
            }
            text
        }
        Detail::Declaration {
            event_id,
            relation,
            target,
            citation,
            ..
        } => format!(
            "{} {target}{} (event `{event_id}`)",
            relation.as_str(),
            citation
                .as_deref()
                .map(|citation| format!(", citing read `{citation}`"))
                .unwrap_or_default()
        ),
        Detail::DebtDischarge {
            debt_event_id,
            by_event_id,
            verdict,
            reviewer,
            outcome,
        } => format!(
            "debt `{debt_event_id}` {outcome}: discharged by {verdict} `{by_event_id}` from \
             {reviewer}"
        ),
    }
}

/// A recorded digest against the body its name resolves to now.
fn compared(recorded: &str, current: &Option<String>, resolution: Resolution) -> String {
    match resolution {
        Resolution::Same => format!("same, {recorded}"),
        Resolution::Amended => format!("amended, recorded {recorded}, current {}", opt(current)),
        other => format!("{}, recorded {recorded}", kebab(&other)),
    }
}

fn coverage_label(coverage: &DebtCoverage) -> String {
    format!(
        "{} ({})",
        coverage.reviewer,
        crate::coordinate::display_model(
            None,
            coverage.model.as_deref(),
            coverage.session.as_deref(),
            crate::coordinate::ModelStyle::Coordinate,
        )
    )
}

fn production_label(production: &DebtProduction) -> String {
    crate::render::debt_production_label(production)
}

#[cfg(test)]
mod recorded_model_tests {
    use super::*;

    #[test]
    fn coverage_session_relative_model_is_unrecorded() {
        let coverage: crate::model::DebtCoverage = serde_json::from_value(serde_json::json!({
            "reviewer": "reader", "model": "fixture-recording#high",
            "session": "fixture-recording", "effort": "high"
        }))
        .unwrap();
        assert_eq!(coverage_label(&coverage), "reader (model not recorded)");
    }

    #[test]
    fn producer_placeholders_are_unattributed() {
        for model in [
            Some("unknown"),
            Some("m#none"),
            Some("recording-key#low"),
            Some(""),
            None,
        ] {
            let production = DebtProduction {
                planner: None,
                brief_version: None,
                implementer: crate::model::DebtIdentity::new(
                    "codex:unknown".into(),
                    None,
                    Some("codex".into()),
                    model.map(str::to_string),
                    Some("recording-key".into()),
                ),
                orchestrator: None,
                integrator: None,
                trailer_implementers: None,
                following_brief: false,
            };
            let label = production_label(&production);
            assert_eq!(label, "implemented by codex (model not recorded)");
            let mut absent = production;
            absent.implementer.harness = None;
            assert_eq!(
                production_label(&absent),
                "implemented by model not recorded"
            );
        }
    }
}
