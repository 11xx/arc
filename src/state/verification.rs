use super::*;

/// A check run against the integrated tree after the change integrated.
///
/// Kept apart from `verifications`, which hold the gate evidence a decision
/// can count, so a receipt never reads as evidence the integration had.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PostIntegrationVerificationEntry {
    pub event_id: String,
    /// Always true: every reader that labels evidence by when it was observed
    /// finds it here without knowing which list it came from.
    pub after_integration: bool,
    pub gate: Option<String>,
    pub command: String,
    /// The revision the producer tested.
    pub revision: String,
    /// That revision's tree, which equalled the integrated commit's tree.
    pub tree: String,
    pub integrated_commit: String,
    pub result: VerifyResult,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u64>,
    pub hostname: String,
    pub runner: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub environment: Option<crate::model::EnvironmentEvidence>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub actor: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_behalf_of: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// When the receipt was recorded, which is when arc observed it.
    pub created_at: chrono::DateTime<chrono::Utc>,
}

impl PostIntegrationVerificationEntry {
    pub fn effective_producer(&self) -> &str {
        self.on_behalf_of.as_deref().unwrap_or(&self.actor)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct VerificationEntry {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_pass: Option<crate::base_pass::Accounting>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub declaration: Option<String>,
    pub event_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta: Option<crate::model::DeltaSelection>,
    pub run_id: Option<String>,
    pub probe: Option<ProbeEvidenceRef>,
    pub gate: Option<String>,
    /// The command that ran. Empty, and omitted, on a bypass, where nothing
    /// ran.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub command: String,
    /// The timeout the gate declared when this ran. `None` predates the field
    /// or means the gate declared none — unknown, not unlimited.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u64>,
    pub revision: String,
    /// The commit the evidence was recorded at. `revision` follows recorded
    /// rewrites to the successor; this stays where the run or judgement was
    /// recorded.
    #[serde(skip)]
    pub recorded_revision: String,
    /// The commit this evidence still binds to for commit-bound gates:
    /// `recorded_revision` followed only through `signature_only` and
    /// `role_additions` rewrites. Content-changing or non-role message
    /// rewrites stop here, leaving commit-bound gates stale.
    #[serde(skip)]
    pub approved_revision: String,
    pub result: VerifyResult,
    pub attested: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(flatten)]
    pub timing: crate::verification_timing::VerificationTiming,
    pub output_tail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_artifact: Option<crate::verification_output::OutputArtifact>,
    pub timed_out: bool,
    /// Where the command ran. Empty, and omitted, on a bypass.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub hostname: String,
    pub runner: Option<String>,
    /// The judgement recorded in place of a run, present exactly when
    /// `result` is `bypassed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bypass: Option<BypassEntry>,
    /// The tree the command ran against, and whether it differed from the
    /// revision's own. `None` is unknown — attested evidence, or an event
    /// written before arc recorded it — never a claim that the tree was clean.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tested_tree: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_dirty: Option<bool>,
    /// Which kind of dirt the tree carried. Absent on evidence recorded
    /// before the split, which is not the same as clean.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_dirty_tracked: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_dirty_untracked: Option<bool>,
    #[serde(default, skip_serializing_if = "is_false_ref")]
    pub tree_moved: bool,
    /// The tree of the revision this evidence names, which is the content the
    /// gate holds for. `None` on evidence written before arc recorded it; the
    /// revision resolves it while the commit is reachable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree: Option<String>,
    /// The target head this evidence's tree was merged against, on evidence
    /// for a synthesized merge. A target that has moved since makes a
    /// different merge, and this evidence is about the earlier one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub against_target: Option<String>,
    /// The immutable target head recorded when this synthesized-merge evidence
    /// was created. `against_target` follows recorded rewrites for display;
    /// this keeps the original destination parent for commit-bound provenance.
    #[serde(skip)]
    pub recorded_against_target: Option<String>,
    /// The change's target head observed when direct (non-merge) verification
    /// ran. Absent on older records, attestations, and runs without a separate
    /// target branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_revision: Option<String>,
    /// Immutable copy of `target_revision` as recorded, used to prove exact
    /// destination equality when carrying commit-bound direct evidence.
    #[serde(skip)]
    pub recorded_target_revision: Option<String>,
    /// The recorded failure this evidence answers, absent when the check was
    /// never seen to fail before it passed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub falsification: Option<Falsification>,
    /// The failure arc derived this pass follows, kept apart from the declared
    /// `falsification` because it decides nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub falsification_inferred: Option<InferredFalsification>,
    /// The environment this evidence was produced in, when the gate declared
    /// an environment probe. `None` on evidence written before arc recorded
    /// environments, which satisfies only probe-less gates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<crate::model::EnvironmentEvidence>,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

/// Who judged a gate not to need its run, and why.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BypassEntry {
    pub actor: String,
    pub reason: String,
    /// Historical qualification text recorded with the bypass.
    pub qualification: String,
}

/// Why a falsification reference cannot stand, phrased for whoever offered it.
///
/// A reference that names a pass, a different check, or a revision other than
/// the one the referenced failure was recorded at asserts a discrimination
/// that did not happen; admitting it would make the record weaker than no
/// record, because it would read as established. `None` means it holds.
///
/// `prior` is the evidence recorded on this change before the evidence being
/// judged, so a reference can only ever point backwards.
pub fn falsification_mismatch(
    prior: &[VerificationEntry],
    gate: Option<&str>,
    command: &str,
    falsification: &Falsification,
) -> Option<String> {
    let Some(referenced) = prior
        .iter()
        .find(|entry| entry.event_id == falsification.event_id)
    else {
        return Some(format!(
            "{} names no earlier verification on this change",
            falsification.event_id
        ));
    };
    if referenced.result != VerifyResult::Fail {
        return Some(format!(
            "{} recorded a pass; only an observed failure can be answered",
            falsification.event_id
        ));
    }
    // A gate keeps its identity when its command is edited, so a name match is
    // enough; two ad hoc runs have no name and must agree on the command.
    let same_check = matches!(
        (gate, referenced.gate.as_deref()),
        (Some(offered), Some(referenced)) if offered == referenced
    ) || command == referenced.command;
    if !same_check {
        return Some(format!(
            "{} recorded {}, not {}",
            falsification.event_id,
            check_label(referenced.gate.as_deref(), &referenced.command),
            check_label(gate, command)
        ));
    }
    if falsification.revision != referenced.revision {
        return Some(format!(
            "{} was recorded at {}, not at {}",
            falsification.event_id, referenced.revision, falsification.revision
        ));
    }
    None
}

/// The failure a pass of this check follows, derived from `prior`: the newest
/// failing gate evidence of the same gate, or of the same command when the
/// check is unnamed. Probe evidence answers to its own baseline and final
/// contract, so it is never a source.
pub fn infer_falsification(
    prior: &[VerificationEntry],
    gate: Option<&str>,
    command: &str,
) -> Option<InferredFalsification> {
    prior
        .iter()
        .rev()
        .filter(|entry| entry.result == VerifyResult::Fail && entry.probe.is_none())
        .find(|entry| match gate {
            Some(gate) => entry.gate.as_deref() == Some(gate),
            None => entry.command == command,
        })
        .map(|entry| InferredFalsification {
            event_id: entry.event_id.clone(),
            revision: entry.revision.clone(),
            source: InferenceSource::PriorFailureSameChange,
        })
}

pub(super) fn check_label(gate: Option<&str>, command: &str) -> String {
    match gate {
        Some(gate) => format!("gate {gate:?}"),
        None => format!("command {command:?}"),
    }
}

impl VerificationEntry {
    /// Whether this evidence can satisfy a gate at its recorded revision.
    /// Passing output is not reproducible when local provenance is unknown,
    /// the tested tree was not retained, the worktree was dirty, or it
    /// changed while the command ran. Attested evidence carries an external
    /// execution context instead of local tree provenance, so a passing
    /// attestation remains eligible.
    ///
    /// A waiver excuses dirt that was *observed*, and only at the revision it
    /// names. Evidence whose cleanliness was never observed (`None`) cannot be
    /// vouched for by a waiver. A tree that moved mid-run is never excused
    /// either: that evidence describes no single tree, so there is nothing to
    /// vouch for.
    pub fn green_at_head(&self, waiver: Option<&DirtyTreeWaiver>) -> bool {
        let dirt_excused = match self.worktree_dirty {
            Some(false) => true,
            Some(true) => waiver.is_some_and(|waiver| waiver.revision == self.revision),
            None => false,
        };
        self.result == VerifyResult::Pass
            && self.timing.concurrent_batch.as_ref().is_none_or(|batch| {
                self.worktree_dirty == Some(false)
                    && !self.attested
                    && crate::gate_concurrency::receipt_matches(
                        batch,
                        self.gate.as_deref(),
                        self.declaration.as_deref(),
                    )
            })
            && !self.tree_moved
            && (self.attested || (self.tested_tree.is_some() && dirt_excused))
    }

    /// The content key available to replay without consulting Git.
    pub fn recorded_tree(&self) -> Option<&str> {
        self.tree.as_deref().or(self.tested_tree.as_deref())
    }

    /// Whether this evidence is about the given tree.
    ///
    /// Evidence recorded before arc kept the tree beside the revision still
    /// describes one, and `resolve` reads it back from the revision. A
    /// revision whose commit is gone answers `None` and matches nothing.
    pub fn describes_tree(&self, tree: &str, resolve: &dyn Fn(&str) -> Option<String>) -> bool {
        match self.tree.as_deref() {
            Some(recorded) => recorded == tree,
            None => resolve(&self.revision).as_deref() == Some(tree),
        }
    }
}

pub(super) fn valid_delta_selection(delta: &crate::model::DeltaSelection) -> bool {
    use sha2::{Digest, Sha256};
    let Ok(answer) = serde_json::from_str::<serde_json::Value>(&delta.output) else {
        return false;
    };
    let selected = answer
        .get("gates")
        .and_then(serde_json::Value::as_array)
        .and_then(|gates| {
            gates
                .iter()
                .map(|name| name.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
        });
    delta.output.len() <= 65536
        && answer.get("schema").and_then(serde_json::Value::as_str) == Some("arc-gate-selection/1")
        && answer.get("complete").and_then(serde_json::Value::as_bool) == Some(true)
        && answer.get("request").is_some_and(|request| {
            request.get("schema").and_then(serde_json::Value::as_str) == Some("arc-gate-delta/1")
                && request
                    .get("source_tree")
                    .and_then(serde_json::Value::as_str)
                    == Some(delta.source_tree.as_str())
                && request
                    .get("target_tree")
                    .and_then(serde_json::Value::as_str)
                    == Some(delta.target_tree.as_str())
                && request.get("paths") == Some(&serde_json::json!(delta.changed_paths))
                && request
                    .get("gates")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|gates| {
                        gates.iter().all(serde_json::Value::is_string)
                            && delta
                                .selected_gates
                                .iter()
                                .all(|gate| gates.contains(&serde_json::json!(gate)))
                    })
        })
        && selected.as_deref() == Some(delta.selected_gates.as_slice())
        && delta.output_sha256
            == format!(
                "sha256:{}",
                hex::encode(Sha256::digest(delta.output.as_bytes()))
            )
}

pub fn verification_event(
    state: &ChangeState,
    evidence: &VerificationEntry,
) -> crate::model::GateEvent {
    evidence
        .run_id
        .as_deref()
        .and_then(|id| state.verification_runs.iter().find(|run| run.run_id == id))
        .map(|run| run.event)
        .unwrap_or_default()
}

pub(super) fn is_false_ref(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerificationRunEntry {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    pub run_id: String,
    pub event: crate::model::GateEvent,
    pub revision: String,
    pub mode: VerificationRunMode,
    pub skip_green: bool,
    pub gates: Vec<VerificationRunGate>,
    pub terminals: Vec<VerificationRunTerminal>,
    pub missing_gates: Vec<String>,
    pub complete: bool,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum VerificationRunTerminal {
    Recorded {
        gate: String,
        evidence_event_id: String,
        result: VerifyResult,
    },
    Reused {
        gate: String,
        evidence_event_id: String,
        reuse_event_id: String,
    },
}

impl VerificationRunTerminal {
    pub(super) fn gate(&self) -> &str {
        match self {
            Self::Recorded { gate, .. } | Self::Reused { gate, .. } => gate,
        }
    }
}
