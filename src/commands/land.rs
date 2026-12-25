//! Must-land-together relations, and `arc land`: several changes installed on
//! their target by one guarded transition.

use crate::gitio;
use crate::landing::{self, CrossRepoLandsWithPartner, Landings};
use crate::model::{Closure, Payload};
use crate::state::ChangeState;
use crate::store::Store;
use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};

use super::Ctx;

mod preview;

mod attempts;
mod members;
mod multi_repo;
mod planning;
mod publishing;
mod recovery;
use attempts::*;
pub use members::*;
use multi_repo::*;
pub use planning::*;
use publishing::*;
use recovery::*;

/// Everything `arc land` was asked for.
pub struct LandArgs {
    pub changes: Vec<String>,
    pub target: Option<String>,
    pub debt: Option<String>,
    pub dry_run: bool,
    pub preview: bool,
    pub diagnose: Option<String>,
    pub max_comparisons: Option<u8>,
    pub evidence: Vec<String>,
    pub json: bool,
    pub recover: Option<String>,
    pub abandon: Option<String>,
    pub reason: Option<String>,
    /// How many attempts a landing may make, its first included.
    pub max_attempts: u32,
    /// Skip automatic contribution trailer stamping for every landed member.
    pub no_trailers: bool,
    /// Post-landing member cleanup override (`Some(true)` from `arc land --together --cleanup` or `--discard`).
    pub cleanup: Option<bool>,
    /// Discard scope override paired with `cleanup`.
    pub discard: Option<crate::style::Discard>,
}

/// Stop a test run at a named point, as a crash there would.
fn crash_point(phase: &str) {
    #[cfg(debug_assertions)]
    if std::env::var("ARC_TEST_LANDING_CRASH").as_deref() == Ok(phase) {
        eprintln!("arc test: landing stopped at {phase}");
        std::process::exit(86);
    }
    let _ = phase;
}

/// Missing receipts block authorization; observed cost refusals also stop splitting.
enum BudgetRefusal {
    MissingReceipt(String),
    Observed(String),
}

/// Evidence receipts keyed by `(gate_name, declaration_identity)` for composed
/// landings (so distinct per-member witness/change-size inputs retain distinct
/// receipts) or by `gate_name` for stacked landings.
#[derive(Clone)]
enum SelectedEvidence {
    Composed(super::gatekeeping::LandingEvidence),
    Stack(BTreeMap<String, String>),
}

impl SelectedEvidence {
    fn get(&self, gate: &str, identity: &str) -> Option<&String> {
        match self {
            SelectedEvidence::Composed(map) => map.get(&(gate.to_string(), identity.to_string())),
            SelectedEvidence::Stack(map) => map.get(gate),
        }
    }
}

/// Judge the selected receipts against each member's effective obligations.
fn budget_refusal(
    plan: &Plan,
    top: &ChangeState,
    evidence: &SelectedEvidence,
) -> Option<BudgetRefusal> {
    let mut missing = None;
    for member in &plan.members {
        for (name, gate) in &member.gate_budgets {
            let Some(budget) = gate.budget_ms else {
                continue;
            };
            let identity = member.gates.get(name).map(String::as_str).unwrap_or("");
            let receipt = evidence.get(name, identity).and_then(|id| {
                top.verifications
                    .iter()
                    .find(|receipt| &receipt.event_id == id)
            });
            match receipt {
                Some(receipt) => {
                    let decision = crate::gate_budget::decide_destination(
                        crate::gate_budget::ExecutionOutcome::from_receipt(
                            receipt.result,
                            receipt.timed_out,
                        ),
                        &crate::gate_budget::DestinationBudgetPolicy {
                            budget_ms: Some(budget),
                            budget_sources: &gate.sources,
                            mode: gate.budget_mode,
                            mode_sources: &gate.budget_mode_sources,
                            surface: crate::gate_budget::BudgetSurface::Integration,
                            suspension: crate::gate_suspension::current(gate.suspension.as_deref()),
                        },
                        &receipt.timing,
                    );
                    if decision.raw_passed && !decision.accepted() {
                        let reason = decision
                            .to_judgement()
                            .reason(&receipt.timing, &receipt.hostname)
                            .unwrap_or_else(|| {
                                format!("budget decision refused ({})", decision.basis.as_str())
                            });
                        return Some(BudgetRefusal::Observed(format!(
                            "{}: gate {name}: {reason}",
                            member.change_id
                        )));
                    }
                }
                None => {
                    missing.get_or_insert_with(|| {
                        let selected = evidence
                            .get(name, identity)
                            .map(|id| format!(" {id}"))
                            .unwrap_or_default();
                        BudgetRefusal::MissingReceipt(format!(
                            "{}: gate {name}: no selected receipt{selected} in top change {}; run_ms is missing for budget {}; budget source {}",
                            member.change_id, top.change_id, crate::gate_budget::duration(budget),
                            crate::gate_budget::sources(&gate.sources),
                        ))
                    });
                }
            }
        }
    }
    missing
}

fn reported_evidence(report: &crate::status::StatusReport) -> BTreeMap<String, String> {
    report
        .gates
        .iter()
        .filter_map(|gate| {
            gate.evidence_event_id
                .as_ref()
                .map(|id| (gate.name.clone(), id.clone()))
        })
        .collect()
}

/// Run `arc land`.
pub fn land(ctx: &Ctx, args: LandArgs) -> Result<i32> {
    if args.preview {
        return preview::run(ctx, &args);
    }
    if args.diagnose.is_some() || args.max_comparisons.is_some() || !args.evidence.is_empty() {
        bail!("composition diagnosis requires --preview");
    }
    if let Some(attempt) = args.recover.as_deref() {
        if !args.changes.is_empty() || args.abandon.is_some() || args.debt.is_some() {
            bail!("--recover takes only the attempt it finishes");
        }
        return recover(ctx, attempt);
    }
    if let Some(attempt) = args.abandon.as_deref() {
        let reason = args
            .reason
            .as_deref()
            .map(str::trim)
            .filter(|reason| !reason.is_empty())
            .context("--abandon needs --reason: say why the attempt will not finish")?;
        if !args.changes.is_empty() || args.debt.is_some() {
            bail!("--abandon takes only the attempt it abandons");
        }
        return abandon_command(ctx, attempt, reason);
    }
    if args.reason.is_some() {
        bail!("--reason explains --abandon");
    }
    if args.json && !args.dry_run {
        bail!("--json prints the plan; pass it with --dry-run");
    }
    if args.max_attempts == 0 {
        bail!("--max-attempts counts the first attempt, so it is at least 1");
    }
    if args
        .changes
        .iter()
        .any(|change| change.contains(crate::journal::REFERENCE_SEPARATOR))
    {
        return land_cross_repo_or_dispatch(ctx, args);
    }
    let store = ctx.store()?;
    ctx.ensure_declared_actor(&store)?;
    if let Some(refusal) = crate::replica::integration_refusal(&store)? {
        eprintln!("Cannot land: {refusal}");
        return Ok(crate::replica::INTEGRATION_AUTHORITY_EXIT_CODE);
    }
    if args.dry_run {
        return match plan(
            ctx,
            &store,
            &args.changes,
            args.target.as_deref(),
            args.debt.as_deref(),
            None,
            args.no_trailers,
        )? {
            Ok(planned) => {
                print_plan(&planned.plan, args.json)?;
                Ok(0)
            }
            Err(refusal) => {
                eprintln!("Cannot land: {}", refusal.message);
                Ok(refusal.code)
            }
        };
    }
    let mut first = Attempted::default();
    let code = run_attempt(ctx, &store, &args, &args.changes, None, &mut first)?;
    if code == 0 || !first.gate_failed {
        return Ok(code);
    }
    split(ctx, &store, &args, first, code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{DangerRule, DangerScope, Event, Payload};
    use chrono::Utc;

    fn init_repo(dir: &Path) {
        gitio::git(dir, &["init", "-q", "-b", "master"]).unwrap();
        gitio::git(dir, &["config", "user.name", "Test"]).unwrap();
        gitio::git(dir, &["config", "user.email", "test@example.com"]).unwrap();
    }

    fn commit_file(dir: &Path, name: &str, body: &str, msg: &str) -> String {
        std::fs::write(dir.join(name), body).unwrap();
        gitio::git(dir, &["add", name]).unwrap();
        gitio::git(dir, &["commit", "-q", "-m", msg]).unwrap();
        gitio::git(dir, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string()
    }

    fn make_event(payload: Payload, harness: Option<&str>, model: Option<&str>) -> Event {
        Event {
            schema_version: crate::model::SCHEMA_VERSION,
            event_id: crate::ids::new_identifier(),
            repository_id: "repo".to_string(),
            change_id: "chg-scoped".to_string(),
            created_at: Utc::now(),
            actor: "Lead <lead@example.com>".to_string(),
            actor_source: Some(crate::model::ActorSource::Flag),
            operator: None,
            on_behalf_of: None,
            harness: harness.map(str::to_string),
            session: harness.map(|_| "sess-1".to_string()),
            model: model.map(str::to_string),
            model_provenance: Default::default(),
            session_link: None,
            session_resolution: None,
            session_resolution_reason: None,
            invocation_id: None,
            invocation_elapsed_ms: None,
            invocation_gated_ms: None,
            payload,
        }
    }

    #[test]
    fn composed_landing_scopes_contribution_trailers_per_commit() {
        let dir = tempfile::tempdir().unwrap();
        init_repo(dir.path());
        let base = commit_file(dir.path(), "root.txt", "root\n", "chore: root");

        // Advance master so the branch must be replayed during composed landing.
        let target_head = commit_file(dir.path(), "upstream.txt", "up\n", "chore: upstream");

        gitio::git(dir.path(), &["checkout", "-q", "-b", "arc/scoped", &base]).unwrap();
        let c1 = commit_file(dir.path(), "c1.txt", "one\n", "feat: first phase");
        let c2 = commit_file(dir.path(), "c2.txt", "two\n", "fix: repair phase");

        let opened: Payload = serde_json::from_value(serde_json::json!({
            "event_type": "change-opened",
            "slug": "scoped",
            "title": "Scoped trailers",
            "profile": "default",
            "target_branch": "master",
            "branch": "arc/scoped",
            "base": base,
        }))
        .unwrap();
        let ps1: Payload = serde_json::from_value(serde_json::json!({
            "event_type": "patchset-added",
            "patchset_id": "ps-01",
            "base": base,
            "head": c1,
            "contributors": ["codex:gpt-5#high"],
        }))
        .unwrap();
        let ps2: Payload = serde_json::from_value(serde_json::json!({
            "event_type": "patchset-added",
            "patchset_id": "ps-02",
            "base": base,
            "head": c2,
            "contributors": ["claude:sonnet#high"],
        }))
        .unwrap();
        let orch_phase2: Payload = serde_json::from_value(serde_json::json!({
            "event_type": "change-roles-asserted",
            "asserted": {
                "Orchestrated-by": ["antigravity:neon#high"]
            },
            "withdrawn": {},
        }))
        .unwrap();
        let verdict: Payload = serde_json::from_value(serde_json::json!({
            "event_type": "verdict-recorded",
            "patchset_id": "ps-02",
            "verdict": "approved",
            "body": "looks good",
        }))
        .unwrap();

        let events = vec![
            make_event(opened, None, None),
            make_event(ps1, Some("codex"), Some("gpt-5#high")),
            make_event(orch_phase2, None, None),
            make_event(ps2, Some("claude"), Some("sonnet#high")),
            make_event(verdict, Some("claude"), Some("opus#high")),
        ];
        let state = crate::state::reduce(&events).unwrap();
        let policy = crate::policy::PolicyFile::default();
        let danger = DangerScope {
            dangerous: false,
            rule: DangerRule::NotDeclared,
            paths: Vec::new(),
            opening_range: None,
            effective_range: None,
        };

        // Preview for a replayed landing withholds `Reviewed-by:` and scopes
        // each commit's `Implemented-by:` and `Orchestrated-by:` to its phase.
        let preview = crate::commands::rewrite::preview_range_trailers_for_landing(
            dir.path(),
            &state,
            &policy,
            &danger,
            &base,
            &c2,
            false,
        )
        .unwrap();
        let c1_lines = preview.per_commit.get(&c1).cloned().unwrap_or_default();
        let c2_lines = preview.per_commit.get(&c2).cloned().unwrap_or_default();
        assert!(
            c1_lines
                .iter()
                .any(|l| l == "Implemented-by: codex:gpt-5#high"),
            "c1 should carry phase-1 implementer: {c1_lines:?}"
        );
        assert!(
            !c1_lines.iter().any(|l| l.contains("claude:sonnet#high")),
            "c1 must not receive repair contributor: {c1_lines:?}"
        );
        assert!(
            !c1_lines.iter().any(|l| l.starts_with("Orchestrated-by:")),
            "c1 must not receive phase-2 orchestrator: {c1_lines:?}"
        );
        assert!(
            !c1_lines.iter().any(|l| l.starts_with("Reviewed-by:")),
            "replayed c1 must not receive Reviewed-by: {c1_lines:?}"
        );
        assert!(
            c2_lines
                .iter()
                .any(|l| l == "Implemented-by: claude:sonnet#high"),
            "c2 should carry repair implementer: {c2_lines:?}"
        );
        assert!(
            c2_lines
                .iter()
                .any(|l| l == "Orchestrated-by: antigravity:neon#high"),
            "c2 should carry phase-2 orchestrator: {c2_lines:?}"
        );
        assert!(
            !c2_lines.iter().any(|l| l.contains("codex:gpt-5#high")),
            "c2 must not receive phase-1 implementer: {c2_lines:?}"
        );

        // Run `calculate` on a replayed member and verify the actual landed
        // commits keep per-commit scoped trailers.
        let plan = Plan {
            schema: "arc-land-plan/1",
            shape: Shape::Composed,
            target_branch: "master".to_string(),
            target_before: target_head.clone(),
            target_after: None,
            tree: None,
            members: vec![MemberPin {
                change_id: "chg-scoped".to_string(),
                slug: "scoped".to_string(),
                patchset_id: "ps-02".to_string(),
                base: base.clone(),
                head: c2.clone(),
                replayed: true,
                replayed_approval: None,
                branch_head: Some(c2.clone()),
                brief_digest: None,
                verdicts: Vec::new(),
                external_verdicts: Vec::new(),
                approval: ApprovalPin {
                    reviewed_with_findings: None,
                    replayed_approval: None,
                    verdict_event_id: None,
                    external_verdict_event_id: None,
                    debt_event_id: None,
                },
                holds: Vec::new(),
                blocking_findings: Vec::new(),
                debt: None,
                planned_debt: None,
                lands_with: Vec::new(),
                cross_repo_lands_with: Vec::new(),
                prerequisites: Vec::new(),
                gates: BTreeMap::new(),
                gate_budgets: BTreeMap::new(),
                budget_rules: None,
                policy: serde_json::json!({}),
                danger: danger.clone(),
                iterating: false,
                auto_trailers: preview.trailers.clone(),
            }],
            components: vec![vec!["chg-scoped".to_string()]],
            gates: BTreeMap::new(),
            budget_rules: None,
        };
        let mut composed = Vec::new();
        let landed_tip = calculate(
            dir.path(),
            &plan,
            &[preview.per_commit],
            None,
            &mut composed,
            None,
        )
        .unwrap()
        .unwrap_or_else(|r| panic!("unexpected refusal ({}): {}", r.code, r.message));
        assert_eq!(composed.len(), 1);
        assert_eq!(composed[0].commits.len(), 2);
        let landed_c1 = &composed[0].commits[0].1;
        let landed_c2 = &composed[0].commits[1].1;
        assert_eq!(landed_c2, &landed_tip);
        let msg_c1 = gitio::git(dir.path(), &["log", "-1", "--format=%B", landed_c1]).unwrap();
        let msg_c2 = gitio::git(dir.path(), &["log", "-1", "--format=%B", landed_c2]).unwrap();
        assert!(
            msg_c1.contains("Implemented-by: codex:gpt-5#high"),
            "{msg_c1}"
        );
        assert!(!msg_c1.contains("claude:sonnet#high"), "{msg_c1}");
        assert!(!msg_c1.contains("Orchestrated-by:"), "{msg_c1}");
        assert!(!msg_c1.contains("Reviewed-by:"), "{msg_c1}");
        assert!(
            msg_c2.contains("Implemented-by: claude:sonnet#high"),
            "{msg_c2}"
        );
        assert!(
            msg_c2.contains("Orchestrated-by: antigravity:neon#high"),
            "{msg_c2}"
        );
        assert!(!msg_c2.contains("codex:gpt-5#high"), "{msg_c2}");
        assert!(!msg_c2.contains("Reviewed-by:"), "{msg_c2}");
    }
}
