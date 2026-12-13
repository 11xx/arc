//! Read-only selection of owed reviews and their integrated audit subjects.

use super::*;
use crate::coordinate::{is_placeholder, model_recorded, session_subject};
use crate::state::Debt;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};

#[derive(clap::Args)]
pub(crate) struct Args {
    /// Effective importance rank (repeatable)
    #[arg(long, value_enum, value_name = "RANK")]
    importance: Vec<DebtImportance>,
    /// Minimum effective importance
    #[arg(long, value_enum, value_name = "RANK")]
    min_importance: Option<DebtImportance>,
    /// Missing review kind (repeatable). Legacy debt means independent-review
    #[arg(long, value_enum)]
    kind: Vec<DebtMissing>,
    /// Native session ID of a planner, implementer, orchestrator or
    /// integrator (repeatable). Global --session sets acting identity only
    #[arg(long, value_name = "ID", value_parser = clap::builder::NonEmptyStringValueParser::new())]
    production_session: Vec<String>,
    /// Ledger implementer model, at any effort unless #effort is given (repeatable)
    #[arg(long, value_name = "MODEL", value_parser = clap::builder::NonEmptyStringValueParser::new())]
    author: Vec<String>,
    /// Debts declared at or after this RFC 3339 timestamp
    #[arg(long, value_name = "TIMESTAMP")]
    since: Option<DateTime<Utc>>,
    /// Emit arc-debt-list/1 JSON
    #[arg(long)]
    json: bool,
    /// Export arc-audit-packet/1 JSON with the selected ranges, footprints,
    /// bound briefs and a ready-to-fill receipt. Refuse an unavailable range
    #[arg(long)]
    packet: bool,
}

#[derive(Default, Serialize)]
struct Origins {
    sessions: BTreeSet<String>,
    author_models: BTreeSet<String>,
    unknown_session: bool,
    unknown_author_model: bool,
}

impl Origins {
    fn session(&mut self, session: Option<&str>) {
        if let Some(id) = session.filter(|id| !id.trim().is_empty() && !is_placeholder(id)) {
            self.sessions.insert(id.to_owned());
        } else {
            self.unknown_session = true;
        }
    }

    fn participant(&mut self, identity: &DebtIdentity, author: bool) {
        // A bare harness:model role assertion is not evidence of a session.
        let subject = session_subject(identity.effective_actor())
            .filter(|(h, id, model)| model.is_some() || super::stats::is_harness_session_id(h, id));
        let session = identity.session.as_deref();
        if session.is_some() || subject.is_none() {
            self.session(session);
        }
        if let Some((_, id, _)) = subject {
            self.session(Some(id));
        }
        if author {
            let model = subject.and_then(|(_, _, model)| model).or_else(|| {
                identity.model.as_deref().filter(|model| {
                    !model.contains(':') && subject.is_none_or(|(_, id, _)| id != *model)
                })
            });
            if let Some(model) =
                model.filter(|m| model_recorded(Some(m), subject.map(|(_, id, _)| id).or(session)))
            {
                self.author_models.insert(model.to_owned());
            } else {
                self.unknown_author_model = true;
            }
        }
    }

    fn of(state: &ChangeState, debt: &Debt) -> Self {
        let mut origins = Self::default();
        let patchset = state.debt_subject_patchset();
        let fallback;
        let production = match (&debt.production, patchset) {
            (None, Some(ps)) => {
                fallback = state.debt_production_for(ps, None);
                Some(&fallback)
            }
            (recorded, _) => recorded.as_ref(),
        };
        if let Some(p) = production {
            for participant in p.planner.iter().chain(&p.orchestrator).chain(&p.integrator) {
                origins.participant(participant, false);
            }
            origins.participant(&p.implementer, true);
        } else {
            origins.unknown_author_model = true;
        }
        if production.is_none_or(|p| p.integrator.is_none()) {
            origins.session(
                state
                    .closure
                    .as_ref()
                    .and_then(|c| c.integrator.as_ref())
                    .and_then(|i| i.session.as_deref()),
            );
        }
        if let Some(ps) = patchset {
            for author in state
                .authoring_identities(ps, debt.production.as_ref())
                .iter()
                .chain(&ps.inherited_authors)
            {
                origins.participant(author, true);
            }
            if let Some(plan) = state.brief_for(ps).and_then(|b| b.plan_source.as_ref()) {
                for planner in &plan.planners {
                    origins.session(planner.session.as_deref());
                }
            }
        }
        origins
    }

    /// A missing coordinate can leave a match undecided, never establish one.
    fn matches(&self, args: &Args) -> Option<bool> {
        let session = args.production_session.is_empty()
            || args
                .production_session
                .iter()
                .any(|id| self.sessions.contains(id));
        let author = args.author.is_empty()
            || self.author_models.iter().any(|model| {
                args.author.iter().any(|wanted| {
                    wanted == model
                        || model
                            .split_once('#')
                            .is_some_and(|(base, _)| base == wanted)
                })
            });
        if session && author {
            Some(true)
        } else if (!session && !self.unknown_session) || (!author && !self.unknown_author_model) {
            Some(false)
        } else {
            None
        }
    }
}

fn audit_context(cwd: &Path, state: &ChangeState, item: &mut Value) -> Result<()> {
    let closure = state.closure.as_ref().context("missing closure")?;
    let base = closure
        .range_base()
        .context("no recorded integration base")?;
    let head = closure
        .integrated_commit
        .as_deref()
        .context("no integrated revision")?;
    item["range"] = json!(format!("{base}..{head}"));
    item["base"] = json!(base);
    item["head"] = json!(head);
    item["footprint"] = json!(gitio::diff_footprint_between(cwd, base, head)
        .with_context(|| format!("cannot read integrated range {base}..{head}"))?);
    let patchset = state
        .debt_subject_patchset()
        .context("shipped patchset is unavailable")?;
    let brief = state.brief_for(patchset);
    if patchset.brief_ref.is_some() && brief.is_none() {
        bail!("bound brief is unavailable");
    }
    item["brief"] = json!(brief.map(|brief| json!({
        "event_id": brief.event_id,
        "version": patchset.brief_version,
        "title": brief.title,
        "body": brief.body,
        "base_revision": brief.base_revision,
    })));
    Ok(())
}

fn skeleton(store: &Store, selected: &[&ChangeState]) -> Result<Value> {
    // The packet's issue point is the newest fact in the selected histories,
    // including any closure derived from a repository landing.
    let read = store.read()?;
    let mut issued = None;
    for state in selected {
        let events = read.held_events(&state.change_id)?;
        issued = issued
            .max(events.iter().map(|e| e.created_at).max())
            .max(state.closure.as_ref().map(|c| c.created_at));
    }
    let Some(issued) = issued else {
        return Ok(Value::Null);
    };
    let issued = issued.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true);
    let items = selected
        .iter()
        .map(|st| {
            receipt::template_item(&store.repository_id, st, receipt::ItemKind::Audit, &issued)
        })
        .collect::<Result<_>>()?;
    Ok(receipt::envelope(&issued, items))
}

pub(crate) fn run(ctx: &Ctx, args: Args) -> Result<()> {
    // Match the inbox's clearance policy without initializing or repairing a store.
    let mut store = Store::discover_existing_for_reading(&ctx.cwd)?;
    let states = if let Some(store) = &mut store {
        if let Ok(top) = gitio::toplevel(&ctx.cwd) {
            store.review_clearance = crate::policy::load(&top)
                .map(|policy| policy.policy.review_clearance)
                .unwrap_or(crate::policy::ReviewClearance::Assessed);
        }
        let (states, warnings) = if args.packet {
            store.read_states()?
        } else {
            store.read_orientation_states()?
        };
        if !warnings.is_empty() {
            bail!("cannot establish the owed queue:\n{}", warnings.join("\n"));
        }
        states
    } else {
        let root = Store::resolve_root(&ctx.cwd)?;
        for dir in ["changes", "imports", "repository"] {
            if root.join(dir).try_exists()? {
                bail!("cannot establish the owed queue: ledger history has no config.json");
            }
        }
        BTreeMap::new()
    };

    let mut owed = Vec::new();
    for state in states.values().filter(|st| st.debt_outstanding()) {
        let debt = state.debt.as_ref().expect("outstanding debt");
        let rank = debt.importance.rank;
        let kind = debt.missing.unwrap_or(DebtMissing::IndependentReview);
        if (args.importance.is_empty() || args.importance.contains(&rank))
            && args
                .min_importance
                .is_none_or(|min| rank.meets_minimum(min))
            && (args.kind.is_empty() || args.kind.contains(&kind))
            && args.since.is_none_or(|since| debt.declared_at >= since)
        {
            let key = crate::inbox::debt_sort_key(
                rank,
                debt.missing,
                debt.ineligible.as_ref(),
                Some(debt.declared_at),
                &state.change_id,
            );
            owed.push((key, state, debt, rank, kind));
        }
    }
    owed.sort_by_key(|(key, ..)| *key);
    let mut selected = Vec::new();
    let mut items = Vec::new();
    let mut unresolved = Vec::new();
    for (_, state, debt, rank, kind) in owed {
        let origins = Origins::of(state, debt);
        match origins.matches(&args) {
            Some(false) => continue,
            None => {
                unresolved.push(&state.change_id);
                continue;
            }
            Some(true) => {}
        }
        if !args.json && !args.packet {
            println!(
                "{} [{}] {}  {}",
                state.change_id,
                rank.as_str(),
                kind.as_str(),
                render::one_line(&state.title)
            );
            continue;
        }
        let mut item = json!({
            "change_id": state.change_id,
            "title": state.title,
            "kind": kind,
            "origins": origins,
            "debt": {
                "event_id": debt.event_id,
                "declared_at": debt.declared_at,
                "standing": debt.standing,
                "importance": debt.importance,
                "missing": debt.missing,
                "production": debt.production,
                "coverage": debt.coverage,
                "reason": debt.reason,
                "extent": debt.extent,
            },
        });
        if args.packet {
            audit_context(&ctx.cwd, state, &mut item)
                .with_context(|| format!("cannot export audit for {}", state.change_id))?;
            selected.push(state);
        }
        items.push(item);
    }
    if args.json || args.packet {
        let mut result =
            json!({"schema":"arc-debt-list/1", "items": items, "unresolved": unresolved});
        if args.packet {
            result["schema"] = json!("arc-audit-packet/1");
            result["receipt"] = match store {
                Some(store) => skeleton(&store, &selected)?,
                None => Value::Null,
            };
        }
        println!("{}", serde_json::to_string_pretty(&result)?);
    } else {
        for id in unresolved {
            eprintln!("unresolved production filter: {id}");
        }
    }
    Ok(())
}
