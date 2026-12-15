//! A private, caller-pinned observation is useful only after a fresh read.
//! Only fixed fact names can flow from a prior view into the comparison.

use super::{ChangeState, Ctx, ExecutionRole, View, LIMIT, SCHEMA};
use crate::import_authorization::digest;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::PathBuf;

const OBSERVATION_SCHEMA: &str = "arc-observation/1";
const DAY_MS: i64 = 86_400_000;

#[derive(Debug, clap::Args)]
pub(crate) struct Comparison {
    /// Bind a private JSON observation to an explicit context generation.
    /// Supply fresh --actor, --harness and --session. See arc guide orient.
    #[arg(long, requires = "startup", value_name = "GENERATION")]
    startup_context: Option<String>,
    /// Compare a private startup JSON file with fresh facts. Requires the
    /// same --startup-context and an independently supplied --since-sha256.
    /// Unavailable comparisons retain current evidence. No authority transfers.
    #[arg(long, requires = "startup", value_name = "FILE")]
    since: Option<PathBuf>,
    /// Expected lowercase SHA-256 of the exact prior bytes authorized for
    /// this reader, including the newline. Never derive it from untrusted input.
    #[arg(long, requires = "startup", value_name = "HEX")]
    since_sha256: Option<String>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, Eq, PartialEq, Ord, PartialOrd)]
#[serde(rename_all = "kebab-case")]
pub(super) enum Fact {
    Claim,
    Checkout,
    Head,
    Target,
    Snapshot,
    Brief,
    Constraints,
    Routing,
    Proof,
    Gates,
    Review,
    Findings,
    GuardBasis,
    RoundLimit,
    ScopeGrowth,
    Sources,
    Items,
    Waits,
    Prerequisites,
    Activity,
    CorrectionStanding,
    CorrectionDelivery,
    CorrectionResult,
    Coverage,
}

#[derive(Default)]
pub(super) struct Evidence {
    context: Option<String>,
    subject: Option<String>,
    reader: String,
    groups: BTreeMap<Fact, Sha256>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Observation {
    schema: String,
    captured_ms: i64,
    binding: String,
    reader: String,
    facts: BTreeMap<Fact, String>,
}

#[derive(Deserialize)]
struct Prior {
    schema: String,
    incomplete: bool,
    observation: Observation,
}

fn fingerprint(value: impl Serialize) -> String {
    digest(&serde_json::to_vec(&value).expect("typed startup fact"))
}

// Bind the typed observation to its enclosing read, including the final
// omission counts. Substitution preserves the length of the 64-byte field.
// The caller's independent file pin remains necessary for provenance.
pub(super) fn bind_output(view: &View) -> String {
    let mut body = json!(view);
    body["observation"]["binding"] = json!(fingerprint(&body));
    body.to_string()
}

impl Evidence {
    pub(super) fn enabled(&self) -> bool {
        self.context.is_some()
    }

    pub(super) fn subject(&mut self, key: &impl Serialize) {
        if let Some(context) = &self.context {
            self.subject = Some(fingerprint((context, key)));
        }
    }

    // Compact JSON escapes newlines. Stream one record per line into each
    // accumulator even when a section counts more rows than it can display.
    pub(super) fn add(&mut self, fact: Fact, value: &impl Serialize) {
        if let Some(subject) = &self.subject {
            let group = self.groups.entry(fact).or_insert_with(|| {
                let mut hash = Sha256::new();
                hash.update(subject);
                serde_json::to_writer(&mut hash, &fact).expect("startup category");
                hash
            });
            serde_json::to_writer(&mut *group, value).expect("typed startup fact");
            group.update(b"\n");
        }
    }

    pub(super) fn question(&mut self, q: &crate::journal::QuestionFacts) {
        self.add(Fact::Waits, &(q, &q.settlement, &q.choice));
    }

    pub(super) fn claim(&mut self, state: &ChangeState) {
        self.add(
            Fact::Claim,
            &(
                &state.change_id,
                &state.assigned_to,
                state
                    .claim
                    .as_ref()
                    .map(|c| (&c.claim_id, &c.owner, c.last_activity_at, c.ttl_seconds)),
            ),
        );
    }

    pub(super) fn change(&mut self, state: &ChangeState) {
        if !self.enabled() {
            return;
        }
        self.claim(state);
        self.add(
            Fact::Constraints,
            &(&state.blocked_by, &state.lands_with, &state.pending_landing),
        );
        for hold in state.holds.keys() {
            self.add(Fact::Constraints, hold);
        }
        for verdict in &state.verdicts {
            self.add(Fact::Review, &(&verdict.event_id, &verdict.receipt));
        }
        for receipt in &state.verifications {
            let group = if receipt.probe.is_some() {
                Fact::Proof
            } else {
                Fact::Gates
            };
            self.add(group, &receipt.event_id);
        }
        if let Some(p) = state.latest_patchset() {
            self.add(
                Fact::Snapshot,
                &(&p.base, &p.approved_head, &p.contributors, &p.claim_id),
            );
        }
    }

    pub(super) fn report(&mut self, report: &crate::status::StatusReport) {
        if !self.enabled() {
            return;
        }
        self.add(
            Fact::Review,
            &(
                &report.recorded_verdict_tips,
                &report.eligible_verdict_tips,
                report.verdict.as_ref().map(|v| &v.event_id),
                report.has_valid_approval,
                report.verdict_contested,
            ),
        );
        for gate in &report.gates {
            self.add(
                Fact::Gates,
                &(
                    &gate.name,
                    &gate.evidence_event_id,
                    &gate.evaluated_tree,
                    gate.green_at_head,
                    gate.declaration_changed,
                    &gate.result,
                ),
            );
        }
        if report.proof_check_error.is_none() {
            self.add(Fact::Proof, &report.unproved_items.len());
            for item in &report.unproved_items {
                self.add(Fact::Proof, &(&item.series, &item.item));
            }
        }
    }

    fn observation(mut self, view: &View) -> Option<Observation> {
        self.subject.as_ref()?;
        for (name, fact) in [
            ("checkout", Fact::Checkout),
            ("head", Fact::Head),
            ("snapshot", Fact::Snapshot),
            ("brief", Fact::Brief),
            ("kept", Fact::Constraints),
            ("probes", Fact::Proof),
            ("findings", Fact::Findings),
            ("linked_changes", Fact::Claim),
            ("questions", Fact::Waits),
            ("sources", Fact::Sources),
            ("advisory_handoff", Fact::Sources),
            ("activity", Fact::Activity),
            ("recovery", Fact::Routing),
        ] {
            if let Some(value) = view.facts.get(name).filter(|v| !v.is_null()) {
                self.add(fact, value);
            }
        }
        if let Some(s) = view.facts.get("status").filter(|v| !v.is_null()) {
            self.add(
                Fact::Routing,
                &(
                    &s["action"],
                    &s["blockers"],
                    &s["needs_rebase"],
                    &s["provisional_pending"],
                    &s["landing_pending"],
                ),
            );
        }
        if let Some(g) = view.facts.get("guards") {
            self.add(
                Fact::RoundLimit,
                &(
                    &g["round_limit"],
                    &g["round_decision"],
                    &g["completed"],
                    &g["declared_limit"],
                    &g["routing_limit"],
                ),
            );
            self.add(
                Fact::ScopeGrowth,
                &(&g["scope_growth"], &g["growth_decision"]),
            );
            self.add(
                Fact::GuardBasis,
                &(&g["basis"], &g["unavailable"], &g["history_count"]),
            );
        }
        self.add(Fact::Coverage, &(view.journal, &view.gaps, &view.omitted));
        let facts = self
            .groups
            .into_iter()
            .map(|(key, hash)| (key, hex::encode(&hash.finalize()[..16])))
            .collect();
        Some(Observation {
            schema: OBSERVATION_SCHEMA.into(),
            captured_ms: chrono::Utc::now().timestamp_millis(),
            binding: self.subject?,
            reader: self.reader,
            facts,
        })
    }
}

impl Comparison {
    pub(crate) fn requested(&self) -> bool {
        self.startup_context.is_some() || self.since.is_some() || self.since_sha256.is_some()
    }

    pub(super) fn start(&self, ctx: &Ctx, role: ExecutionRole, scoped: bool) -> Evidence {
        let (Some(generation), Some(harness), Some(session)) =
            (&self.startup_context, &ctx.harness, &ctx.session)
        else {
            return Evidence::default();
        };
        if !matches!(ctx.actor_source, crate::model::ActorSource::Flag)
            || crate::coordinate::actor_defect(&ctx.actor).is_some()
            || [&ctx.actor, harness, session, generation]
                .into_iter()
                .any(|s| {
                    s.trim().is_empty() || s.len() > 512 || crate::coordinate::is_placeholder(s)
                })
        {
            return Evidence::default();
        }
        let context = fingerprint((
            ctx.cwd.as_os_str().as_encoded_bytes(),
            role.as_str(),
            scoped,
            &ctx.actor,
            &ctx.on_behalf_of,
            std::env::var_os("ARC_JOURNAL_DIR")
                .as_deref()
                .map(|s| s.as_encoded_bytes()),
            generation,
        ));
        Evidence {
            reader: fingerprint((&context, harness, session)),
            context: Some(context),
            ..Evidence::default()
        }
    }

    fn prior(&self, current: &Observation) -> Option<Prior> {
        let path = self.since.as_ref()?;
        let pin = self.since_sha256.as_deref()?;
        if pin.len() != 64 || !pin.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
            .open(path)
            .ok()?;
        let meta = file.metadata().ok()?;
        // SAFETY: geteuid takes no arguments and cannot fail.
        if !meta.is_file()
            || meta.mode() & 0o077 != 0
            || meta.uid() != unsafe { libc::geteuid() }
            || meta.len() > LIMIT as u64
        {
            return None;
        }
        let mut bytes = Vec::new();
        file.take(LIMIT as u64 + 1).read_to_end(&mut bytes).ok()?;
        if bytes.len() > LIMIT || digest(&bytes) != pin {
            return None;
        }
        let prior: Prior = serde_json::from_slice(&bytes).ok()?;
        let old = &prior.observation;
        let mut envelope: Value = serde_json::from_slice(&bytes).ok()?;
        *envelope.pointer_mut("/observation/binding")? = json!(current.binding);
        let age = current.captured_ms.checked_sub(old.captured_ms)?;
        let valid = |s: &str, n| s.len() == n && s.bytes().all(|b| b.is_ascii_hexdigit());
        (prior.schema == SCHEMA
            && old.schema == OBSERVATION_SCHEMA
            && old.binding == fingerprint(&envelope)
            && (0..=DAY_MS).contains(&age)
            && valid(&old.reader, 64)
            && old.facts.contains_key(&Fact::Coverage)
            && old.facts.values().all(|v| valid(v, 32)))
        .then_some(prior)
    }

    pub(super) fn finish(self, view: &mut View, json: bool) {
        let current = std::mem::take(&mut view.evidence).observation(view);
        let comparison = current
            .as_ref()
            .and_then(|now| {
                let prior = self.prior(now)?;
                let old = prior.observation;
                let mut invalidated = Vec::new();
                let mut unavailable = Vec::new();
                for (key, value) in &old.facts {
                    match now.facts.get(key) {
                        None => unavailable.push(key),
                        Some(new) if new != value => invalidated.push(key),
                        _ => {}
                    }
                }
                let added: Vec<_> = now
                    .facts
                    .keys()
                    .filter(|key| !old.facts.contains_key(key))
                    .collect();
                Some(json!({
                    "state":"observed-only", "reader_changed":old.reader != now.reader,
                    "prior_incomplete":prior.incomplete, "invalidated":invalidated,
                    "no_longer_observed":unavailable, "newly_observed":added
                }))
            })
            .unwrap_or_else(|| json!({"state":"unavailable"}));
        view.facts.insert("comparison", comparison);
        if json {
            if let Some(now) = current {
                view.facts.insert("observation", json!(now));
            }
        }
    }
}
