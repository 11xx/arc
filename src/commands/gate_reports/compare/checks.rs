//! Private, explicit runner observations. A digest over the whole command
//! output binds the file without opening a retained log or trusting its tail.

use super::{valid_digest, Comparison, Endpoint, Reasons, Store};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

const SCHEMA: &str = "arc-checks/1";
const LIMIT: u64 = 1 << 20;
const WEEK_MS: i64 = 7 * 86_400_000;
type Key = (String, String);
type Checked<T> = Result<T, &'static str>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema: String,
    tested_tree: String,
    captured_ms: i64,
    runner: String,
    profile: String,
    scope: String,
    workers: u32,
    order: Order,
    complete: bool,
    interruption: Option<Interruption>,
    inventory_count: usize,
    checks: Vec<Check>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Interruption {
    phase: Phase,
    exit_code: Option<u8>,
    signal: Option<u8>,
}

#[derive(Deserialize, Serialize, Debug)]
#[serde(rename_all = "kebab-case")]
enum Phase {
    Build,
    Setup,
    Lock,
    Timeout,
    Resource,
    Parser,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "kebab-case")]
enum Order {
    Isolated,
    Unknown,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Debug)]
#[serde(rename_all = "kebab-case")]
enum Outcome {
    Pass,
    Fail,
    Excluded,
    Ignored,
    Zero,
    Unexecuted,
    Aborted,
    Build,
    Setup,
    Lock,
    Timeout,
    Resource,
    Parser,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Check {
    target: String,
    name: String,
    requested: bool,
    definition: Option<String>,
    outcome: Outcome,
    exit_code: Option<u8>,
    signal: Option<u8>,
    observed_sha256: Option<String>,
    truncated: bool,
    diagnostic: Option<Diagnostic>,
}

// The enclosing schema versions this signature. Free text stays private.
// The runner supplies a checkout-relative source location when known.
#[derive(Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct Diagnostic {
    kind: String,
    location: String,
    assertion: String,
    expected: String,
    actual: String,
}

#[derive(Serialize)]
pub(in crate::commands::gate_reports) struct Report {
    attribution: &'static str,
    base: Source,
    head: Source,
    reasons: Reasons,
    coverage: &'static str,
    unmatched: usize,
    pairs: Vec<Row>,
}

#[derive(Serialize, Default)]
pub(in crate::commands::gate_reports) struct Source {
    pub(in crate::commands::gate_reports) status: &'static str,
    gate: Option<String>,
    event_id: Option<String>,
    manifest_sha256: Option<String>,
    observed_sha256: Option<String>,
    captured_ms: Option<i64>,
    runner: Option<String>,
    profile: Option<String>,
    scope: Option<String>,
    workers: Option<u32>,
    order: Option<Order>,
    inventory_count: Option<usize>,
    interruption: Option<Interruption>,
    requested: usize,
    finished: usize,
    #[serde(skip)]
    inventory: BTreeMap<Key, Check>,
}

#[derive(Serialize)]
struct Row {
    target: String,
    name: String,
    base: Option<Fact>,
    head: Option<Fact>,
    outcome: &'static str,
    reasons: Reasons,
}

#[derive(Serialize)]
struct Fact {
    requested: bool,
    outcome: Outcome,
    definition: Option<String>,
    exit_code: Option<u8>,
    signal: Option<u8>,
    observed_sha256: Option<String>,
    truncated: bool,
    kind: Option<String>,
    signature: Option<String>,
    expected: Option<i64>,
    actual: Option<i64>,
}

pub(in crate::commands::gate_reports) fn token(s: &str) -> bool {
    !s.is_empty() && s.len() <= 512 && s.chars().all(|c| c.is_alphanumeric() || "_:-".contains(c))
}

fn read_file(path: &str) -> Checked<Vec<u8>> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| "unavailable")?;
    let meta = file.metadata().map_err(|_| "unavailable")?;
    if !meta.is_file() || meta.mode() & 0o077 != 0 || meta.uid() != effective_uid() {
        return Err("not-private");
    }
    let mut bytes = Vec::new();
    file.take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "unavailable")?;
    if bytes.len() as u64 > LIMIT {
        return Err("oversized");
    }
    Ok(bytes)
}

fn effective_uid() -> u32 {
    // SAFETY: geteuid takes no arguments and cannot fail.
    unsafe { libc::geteuid() }
}

fn load(side: &Endpoint, spec: Option<&str>, store: Option<&Store>, now: i64) -> Checked<Source> {
    let mut parts = spec.ok_or("not-supplied")?.splitn(4, ':');
    let (Some(owner), Some(run), Some(event), Some(path)) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err("invalid-reference");
    };
    if store.map(|s| s.repository_id.as_str()) != Some(owner) {
        return Err("foreign-store");
    }
    if side.run_id.as_deref() != Some(run) {
        return Err("wrong-run");
    }
    let (gate, fact) = side
        .observations
        .iter()
        .find(|(_, f)| f.event_id.as_deref() == Some(event))
        .ok_or("wrong-terminal")?;
    if fact.kind != "direct" || !fact.observed || fact.timed_out {
        return Err("no-direct-execution");
    }
    let output = fact.output.as_ref().ok_or("missing-output-digest")?;
    if fact.producing_store.as_deref() != Some(owner)
        || output.producing_store != owner
        || fact.reasons.contains(&"run-producer-mismatch")
    {
        return Err("foreign-store");
    }
    let bytes = read_file(path)?;
    validate(
        &bytes,
        Stream {
            gate,
            event: Some(event),
            tree: fact.tested_tree.as_deref(),
            started: side.started_ms,
            finished: fact.recorded_ms,
            exit: fact.exit_code,
            bytes: output.observed_bytes,
            sha256: &output.observed_sha256,
        },
        now,
    )
}

/// A transient observation has a bounded stream and time span but no ledger event.
pub(in crate::commands::gate_reports) struct Stream<'a> {
    pub gate: &'a str,
    pub event: Option<&'a str>,
    pub tree: Option<&'a str>,
    pub started: Option<i64>,
    pub finished: i64,
    pub exit: Option<i32>,
    pub bytes: u64,
    pub sha256: &'a str,
}

pub(in crate::commands::gate_reports) fn validate(
    bytes: &[u8],
    run: Stream<'_>,
    now: i64,
) -> Checked<Source> {
    if bytes.len() as u64 > LIMIT {
        return Err("oversized");
    }
    let sha = hex::encode(Sha256::digest(bytes));
    let line = format!("{SCHEMA} {sha}\n");
    if run.bytes != line.len() as u64 || run.sha256 != hex::encode(Sha256::digest(line)) {
        return Err("digest-mismatch");
    }
    let m: Manifest = serde_json::from_slice(bytes).map_err(|_| "invalid-manifest")?;
    if m.schema != SCHEMA
        || !valid_digest(&m.runner)
        || !token(&m.scope)
        || !token(&m.profile)
        || m.workers == 0
        || m.checks.len() > 512
        || m.inventory_count > 512
    {
        return Err("invalid-manifest");
    }
    if run.event.is_none() && m.workers != 1 {
        return Err("worker-mismatch");
    }
    if run.tree != Some(&m.tested_tree) || !crate::gitio::is_full_object_id(&m.tested_tree) {
        return Err("wrong-tree");
    }
    if m.captured_ms < now - WEEK_MS {
        return Err("expired");
    }
    if m.captured_ms > now
        || m.captured_ms > run.finished
        || run.started.is_none_or(|start| m.captured_ms < start)
    {
        return Err("outside-run");
    }
    if let Some(error) = &m.interruption {
        if error.signal == Some(0) || (error.signal.is_some() && error.exit_code.is_some()) {
            return Err("invalid-interruption");
        }
    }
    let mut source = Source {
        status: "complete",
        gate: Some(run.gate.to_string()),
        event_id: run.event.map(str::to_owned),
        manifest_sha256: Some(sha),
        observed_sha256: Some(run.sha256.to_owned()),
        captured_ms: Some(m.captured_ms),
        runner: Some(m.runner),
        profile: Some(m.profile),
        scope: Some(m.scope),
        workers: Some(m.workers),
        order: Some(m.order),
        inventory_count: Some(m.inventory_count),
        interruption: m.interruption,
        ..Default::default()
    };
    let mut failed = false;
    for mut c in m.checks {
        if !matches!(c.target.as_str(), "cli" | "unit")
            || !token(&c.name)
            || !c
                .name
                .split("::")
                .all(|part| !part.is_empty() && !part.contains(':'))
            || c.definition.as_deref().is_some_and(|s| !valid_digest(s))
            || c.observed_sha256
                .as_ref()
                .is_some_and(|s| s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()))
            || c.requested == (c.outcome == Outcome::Excluded)
            || (c.signal.is_some() && c.exit_code.is_some())
            || c.signal == Some(0)
            || (c.diagnostic.is_some() && c.outcome != Outcome::Fail)
        {
            return Err("invalid-check");
        }
        if c.requested {
            source.requested += 1;
        }
        if matches!(c.outcome, Outcome::Pass | Outcome::Fail) {
            if c.observed_sha256.is_none()
                || (c.exit_code.is_none() && c.signal.is_none())
                || (c.outcome == Outcome::Pass) != (c.exit_code == Some(0))
            {
                return Err("invalid-terminal");
            }
            source.finished += 1;
            failed |= c.outcome == Outcome::Fail;
        }
        let key = (std::mem::take(&mut c.target), std::mem::take(&mut c.name));
        if source.inventory.insert(key, c).is_some() {
            return Err("duplicate-check");
        }
    }
    source.status = if source.interruption.is_some() {
        "interrupted"
    } else if !m.complete || source.inventory.len() != m.inventory_count {
        "incomplete-inventory"
    } else if source.requested == 0 {
        "empty-selection"
    } else if source.finished != source.requested {
        "incomplete-run"
    } else if (run.exit == Some(0)) == failed {
        "exit-mismatch"
    } else {
        "complete"
    };
    Ok(source)
}

fn numeric(value: &str) -> Option<i64> {
    // serde_json::Value assertions print integer operands as Number(n).
    value
        .strip_prefix("Number(")
        .and_then(|n| n.strip_suffix(')'))
        .unwrap_or(value)
        .parse()
        .ok()
}

impl Check {
    fn fact(&self, key: &Key) -> Fact {
        let diagnostic = self.diagnostic.as_ref().filter(|d| {
            self.outcome == Outcome::Fail
                && !self.truncated
                && matches!(d.kind.as_str(), "assertion" | "refusal")
                && [&d.location, &d.assertion, &d.expected, &d.actual]
                    .iter()
                    .all(|v| !v.trim().is_empty() && v.len() <= 4096)
        });
        Fact {
            requested: self.requested,
            outcome: self.outcome,
            definition: self.definition.clone(),
            exit_code: self.exit_code,
            signal: self.signal,
            observed_sha256: self.observed_sha256.clone(),
            truncated: self.truncated,
            kind: diagnostic.map(|d| d.kind.clone()),
            signature: diagnostic
                .map(|d| super::digest(&(SCHEMA, key, "test", d, self.exit_code, self.signal))),
            expected: diagnostic.and_then(|d| numeric(&d.expected)),
            actual: diagnostic.and_then(|d| numeric(&d.actual)),
        }
    }
}

fn classify(a: &Fact, b: &Fact, comparable: bool, reasons: &mut Reasons) -> &'static str {
    use Outcome::{Fail, Pass};
    if a.definition.is_none() || b.definition.is_none() {
        reasons.push("unknown-definition");
    } else if a.definition != b.definition {
        reasons.push("changed-test");
        return "unresolved";
    }
    if !a.requested || !b.requested {
        reasons.push("excluded");
        return "unresolved";
    }
    if a.truncated || b.truncated {
        reasons.push("truncated");
        return "unresolved";
    }
    if [a, b]
        .iter()
        .any(|c| c.outcome == Fail && c.signature.is_none())
    {
        reasons.push("missing-diagnostic");
        return "unresolved";
    }
    if !comparable {
        return "unresolved";
    }
    match (a.outcome, b.outcome) {
        (Pass, Pass) => "both-passed",
        (Pass, Fail) => "new-failure-candidate",
        (Fail, Pass) => "recovery-candidate",
        (Fail, Fail) if a.signature == b.signature => "matching-failure-symptom",
        (Fail, Fail) => "changed-failure",
        _ => "unresolved",
    }
}

fn differences(base: &Source, head: &Source, pairs: &[super::Pair]) -> Reasons {
    let mut reasons = vec![];
    if base.status != "complete" || head.status != "complete" {
        reasons.push("incomplete-evidence");
    }
    if let (Some(a), Some(b)) = (&base.gate, &head.gate) {
        if a != b {
            reasons.push("gate-mismatch");
        } else if let Some(gate) = pairs.iter().find(|p| &p.name == a) {
            reasons.extend_from_slice(&gate.reasons);
        }
        for (differs, reason) in [
            (base.runner != head.runner, "check-runner-mismatch"),
            (base.profile != head.profile, "check-profile-mismatch"),
            (base.workers != head.workers, "worker-mismatch"),
            (
                base.order != Some(Order::Isolated) || head.order != Some(Order::Isolated),
                "unknown-order",
            ),
            (base.scope != head.scope, "scope-mismatch"),
            (
                base.inventory
                    .iter()
                    .filter(|(_, c)| c.requested)
                    .map(|(k, _)| k)
                    .ne(head
                        .inventory
                        .iter()
                        .filter(|(_, c)| c.requested)
                        .map(|(k, _)| k)),
                "selection-mismatch",
            ),
        ] {
            if differs && !reasons.contains(&reason) {
                reasons.push(reason);
            }
        }
    }
    reasons
}

pub(super) fn report(
    parent: &Comparison,
    files: [Option<&str>; 2],
    store: Option<&Store>,
) -> Report {
    let now = chrono::Utc::now().timestamp_millis();
    let read = |side, file| {
        load(side, file, store, now).unwrap_or_else(|status| Source {
            status,
            ..Default::default()
        })
    };
    let base = read(&parent.base, files[0]);
    let head = read(&parent.head, files[1]);
    reduce(base, head, &parent.pairs, "explicit", vec![])
}

pub(in crate::commands::gate_reports) fn transient(
    sources: [Option<Source>; 2],
    reasons: Reasons,
) -> Report {
    let [base, head] = sources.map(|s| {
        s.unwrap_or_else(|| Source {
            status: "missing",
            ..Default::default()
        })
    });
    reduce(base, head, &[], "diagnostic", reasons)
}

fn reduce(
    base: Source,
    head: Source,
    pairs: &[super::Pair],
    attribution: &'static str,
    mut reasons: Reasons,
) -> Report {
    reasons.extend(differences(&base, &head, pairs));
    let mut pairs = Vec::new();
    let mut unmatched = 0;
    for key in base
        .inventory
        .keys()
        .chain(head.inventory.keys())
        .collect::<BTreeSet<_>>()
    {
        let a = base.inventory.get(key).map(|c| c.fact(key));
        let b = head.inventory.get(key).map(|c| c.fact(key));
        let mut local = vec![];
        let outcome = if let (Some(a), Some(b)) = (&a, &b) {
            classify(a, b, reasons.is_empty(), &mut local)
        } else {
            unmatched += 1;
            local.push(if a.is_none() {
                "missing-base"
            } else {
                "missing-head"
            });
            "unresolved"
        };
        pairs.push(Row {
            target: key.0.clone(),
            name: key.1.clone(),
            base: a,
            head: b,
            outcome,
            reasons: local,
        });
    }
    let coverage = if base.status == "complete"
        && head.status == "complete"
        && unmatched == 0
        && base.scope == head.scope
        && !reasons.contains(&"selection-mismatch")
    {
        "requested-only"
    } else {
        "incomplete"
    };
    Report {
        attribution,
        base,
        head,
        reasons,
        coverage,
        unmatched,
        pairs,
    }
}

impl Report {
    pub(in crate::commands::gate_reports) fn render(&self) {
        println!(
            "{} checks  base {}  head {}  coverage {}  unmatched {}  {}",
            self.attribution,
            self.base.status,
            self.head.status,
            self.coverage,
            self.unmatched,
            self.reasons.join(", ")
        );
        let process = |exit: Option<u8>, signal: Option<u8>| match (exit, signal) {
            (Some(code), _) => format!(" exit {code}"),
            (_, Some(number)) => format!(" signal {number}"),
            _ => String::new(),
        };
        for (label, source) in [("base", &self.base), ("head", &self.head)] {
            if let Some(error) = &source.interruption {
                println!(
                    "{label} {:?} interruption{}",
                    error.phase,
                    process(error.exit_code, error.signal)
                );
            }
        }
        for row in &self.pairs {
            let describe = |fact: &Option<Fact>| match fact {
                None => "missing".to_owned(),
                Some(f) => {
                    let mut text = format!("{:?}", f.outcome).to_ascii_lowercase();
                    text.push_str(&process(f.exit_code, f.signal));
                    if let Some(kind) = &f.kind {
                        text.push_str(&format!(" {kind}"));
                    }
                    if let Some(n) = f.actual {
                        text.push_str(&format!(" actual {n}"));
                    }
                    if let Some(n) = f.expected {
                        text.push_str(&format!(" expected {n}"));
                    }
                    text
                }
            };
            println!(
                "{}:{}  {} -> {}  {}  {}",
                row.target,
                row.name,
                describe(&row.base),
                describe(&row.head),
                row.outcome,
                row.reasons.join(", ")
            );
        }
    }
}

/// A selected check and the exact projection its terminal must answer.
/// The empty member list describes the unchanged destination.
pub(in crate::commands) struct Expected<'a> {
    pub gate: &'a str,
    pub target: &'a str,
    pub name: &'a str,
    pub branch: &'a str,
    pub destination: &'a str,
    pub tree: &'a str,
    pub commit: Option<&'a str>,
    pub members: &'a [crate::model::LandingPin],
    pub require_attempt: bool,
}

/// One validated private manifest, held for comparison without reopening it.
/// Only the selected check can speak for the supplied test name.
pub(in crate::commands) struct BoundCheck {
    endpoint: Endpoint,
    source: Source,
    fact: Fact,
    key: Key,
    pub attempt: Option<String>,
    pub declaration: String,
    pub recorded_ms: i64,
    pub event: String,
}

impl BoundCheck {
    pub(in crate::commands) fn read(
        store: &Store,
        read: &crate::store::LedgerRead<'_>,
        cwd: &std::path::Path,
        reference: &str,
        expected: &Expected<'_>,
    ) -> Checked<Self> {
        use crate::gate_budget::BudgetVerdict;
        use crate::model::{GateEvent, Payload, VerifyResult};
        let (change, spec) = reference.split_once(':').ok_or("invalid-reference")?;
        crate::ids::validate_id_component(change).map_err(|_| "invalid-reference")?;
        let mut parts = spec.splitn(4, ':');
        let (Some(owner), Some(run), Some(event), Some(_)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err("invalid-reference");
        };
        if owner != store.repository_id {
            return Err("foreign-store");
        }
        let events = read.held_events(change).map_err(|_| "unavailable-change")?;
        let terminal = events
            .iter()
            .find(|e| e.event_id == event)
            .ok_or("missing-terminal")?;
        let Payload::VerificationRecorded { revision, .. } = &terminal.payload else {
            return Err("no-direct-execution");
        };
        if terminal.repository_id != owner {
            return Err("foreign-store");
        }
        if super::run_of(terminal) != Some(run) {
            return Err("wrong-run");
        }
        let state = read.project(&events).map_err(|_| "unreadable-history")?;
        let mut endpoint = Endpoint::default();
        endpoint
            .resolve(
                cwd,
                event,
                &events,
                &state,
                read.rewrites().map_err(|_| "unavailable-rewrites")?,
            )
            .map_err(|_| "unavailable-receipt")?;
        if endpoint.revision != *revision || endpoint.event != Some(GateEvent::Integration) {
            return Err("run-mismatch");
        }
        if !endpoint
            .selected
            .as_ref()
            .is_some_and(|gates| gates.iter().filter(|g| *g == expected.gate).count() == 1)
        {
            return Err("gate-mismatch");
        }
        let obs = endpoint
            .observations
            .get_mut(expected.gate)
            .ok_or("gate-mismatch")?;
        let attempt = obs.landing.clone();
        if let Some(id) = &attempt {
            let history = read.landings().map_err(|_| "unavailable-attempt")?;
            let start = history.prepared(id).ok_or("missing-attempt")?;
            let end = history.abandonment(id).ok_or("not-abandoned")?;
            let Payload::LandingPrepared {
                target_branch,
                target_before,
                members,
                ..
            } = &start.payload
            else {
                return Err("missing-attempt");
            };
            if start.repository_id != store.repository_id
                || end.repository_id != store.repository_id
                || history.completion(id).is_some()
                || members != expected.members
                || members.last().is_none_or(|m| m.change_id != change)
                || target_branch != expected.branch
                || target_before != expected.destination
                || endpoint
                    .started_ms
                    .is_none_or(|ms| ms < start.created_at.timestamp_millis())
                || terminal.created_at > end.created_at
            {
                return Err("attempt-mismatch");
            }
            // Composed terminals carry their destination through the prepared
            // event. Normalize only this private view after matching every pin.
            if obs.target_revision.is_none() {
                obs.target_revision = Some(target_before.clone());
                obs.reasons.retain(|r| *r != "missing-target");
            }
            obs.landing = None;
        } else if expected.require_attempt {
            return Err("missing-attempt");
        }
        if obs.against_target.is_some()
            || obs.target_revision.as_deref() != Some(expected.destination)
        {
            return Err("target-mismatch");
        }
        if obs.kind == "not-admitted" {
            return Err("not-admitted");
        }
        if matches!(
            obs.budget_verdict,
            Some(BudgetVerdict::OverBudget | BudgetVerdict::Unmeasured)
        ) {
            return Err("budget-refusal");
        }
        if obs.tested_tree.as_deref() != Some(expected.tree) {
            return Err("tree-mismatch");
        }
        if expected.commit.is_some_and(|commit| commit != revision) {
            return Err("commit-mismatch");
        }
        if let Some(reason) = endpoint.reasons.first().or(obs.reasons.first()) {
            return Err(reason);
        }
        let declaration = obs.declaration.clone().ok_or("missing-declaration")?;
        let recorded_ms = obs.recorded_ms;
        let result = obs.result;
        let source = load(
            &endpoint,
            Some(spec),
            Some(store),
            chrono::Utc::now().timestamp_millis(),
        )?;
        if source.status != "complete" {
            return Err(source.status);
        }
        if source.order != Some(Order::Isolated) {
            return Err("unknown-order");
        }
        let key = (expected.target.to_owned(), expected.name.to_owned());
        let fact = source
            .inventory
            .get(&key)
            .ok_or("missing-check")?
            .fact(&key);
        if !fact.requested {
            return Err("excluded");
        }
        if fact.truncated {
            return Err("truncated");
        }
        if fact.outcome == Outcome::Fail && fact.signature.is_none() {
            return Err("missing-diagnostic");
        }
        if expected.require_attempt
            && (result != Some(VerifyResult::Fail) || fact.outcome != Outcome::Fail)
        {
            return Err("no-observed-failure");
        }
        Ok(Self {
            endpoint,
            source,
            fact,
            key,
            attempt,
            declaration,
            recorded_ms,
            event: event.to_owned(),
        })
    }

    pub(in crate::commands) fn signature(&self) -> Option<&str> {
        self.fact.signature.as_deref()
    }

    pub(in crate::commands) fn compare(&self, other: &Self) -> (&'static str, Reasons) {
        let pairs = super::pairs(&self.endpoint, &other.endpoint);
        let mut reasons = differences(&self.source, &other.source, &pairs);
        if self.fact.definition.is_some() != other.fact.definition.is_some() {
            reasons.push("definition-coverage-mismatch");
        }
        if self.key != other.key {
            reasons.push("check-mismatch");
        }
        let outcome = classify(&self.fact, &other.fact, reasons.is_empty(), &mut reasons);
        (outcome, reasons)
    }
}
