use super::*;

/// What one verification establishes about its check.
///
/// Only `Pass` is evidence that the check holds, and only `Fail` that it does
/// not. The other two are evidence of nothing about the code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum VerifyResult {
    Pass,
    Fail,
    /// The command exited [`NOT_ADMITTED_EXIT`] within its timeout: it gave up
    /// before any check started, as a gate waiting in a host admission queue
    /// does. Nothing ran, so it is neither a pass nor a failure.
    #[value(skip)]
    NotAdmitted,
    /// Historical judgement in place of a run; satisfies no gate requirement.
    #[value(skip)]
    Bypassed,
}

/// The exit status a gate command reports when it did not run: `EX_TEMPFAIL`
/// from `sysexits.h`.
pub const NOT_ADMITTED_EXIT: i32 = 75;

impl VerifyResult {
    /// The result of a command arc ran. A timeout outranks every exit status,
    /// so a command that exits 75 after overrunning its timeout timed out.
    pub fn observed(success: bool, exit_code: Option<i32>, timed_out: bool) -> Self {
        if timed_out {
            Self::Fail
        } else if success {
            Self::Pass
        } else if exit_code == Some(NOT_ADMITTED_EXIT) {
            Self::NotAdmitted
        } else {
            Self::Fail
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::NotAdmitted => "not-admitted",
            Self::Bypassed => "bypassed",
        }
    }
}

#[derive(
    Debug,
    Default,
    Clone,
    Copy,
    Serialize,
    Deserialize,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    clap::ValueEnum,
)]
#[serde(rename_all = "kebab-case")]
pub enum GateEvent {
    #[default]
    Integration,
    Publication,
}

impl GateEvent {
    pub(super) fn is_integration(&self) -> bool {
        *self == Self::Integration
    }
}

impl Payload {
    /// The gate run and preparation time a verification receipt adds to a
    /// landing's gate and preparation time, as recorded, given the kind of
    /// its run: an executed, named integration gate that was admitted counts;
    /// any other event adds nothing (`None`).
    pub fn landing_gate_time(&self, kind: GateEvent) -> Option<(Option<u64>, Option<u64>)> {
        match self {
            Payload::VerificationRecorded {
                gate: Some(_),
                attested: false,
                result,
                timing,
                ..
            } if *result != VerifyResult::NotAdmitted && kind == GateEvent::Integration => {
                Some((timing.run_ms, timing.prepare_ms))
            }
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeltaSelection {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub against_target: Option<String>,
    pub source_tree: String,
    pub target_tree: String,
    pub declaration: String,
    pub selector: String,
    pub changed_paths: Vec<String>,
    pub selected_gates: Vec<String>,
    pub output_sha256: String,
    pub output: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublicationGateResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_artifact: Option<crate::verification_output::OutputArtifact>,
    #[serde(flatten)]
    pub timing: crate::verification_timing::VerificationTiming,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    pub command: String,
    pub timeout_seconds: Option<u64>,
    pub environment: Option<String>,
    pub result: VerifyResult,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum VerificationRunMode {
    Declared,
    Sequential,
    Parallel,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VerificationRunGate {
    pub name: String,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u64>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum ProbePhase {
    Baseline,
    Final,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProbeEvidenceRef {
    pub brief_event_id: String,
    pub name: String,
    pub phase: ProbePhase,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overlaid_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inconclusive_reason: Option<String>,
}

/// The environment a verification ran in, as its gate's declared probe
/// identifies it.
///
/// A receipt from one environment says nothing about another unless the two
/// are known to be the same. The probe's output is the identity evidence
/// carries, and the store that recorded it is provenance that travels with
/// the record.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct EnvironmentEvidence {
    /// The digest the declared probe yielded: `sha256:` over its combined
    /// output. Opaque to arc; only equality between digests is ever read.
    pub identity: String,
    /// The `repository_id` of the store that recorded the evidence. On
    /// attested evidence this names the recording store, not a runner arc
    /// has not been told about.
    pub producing_store: String,
}

/// The observed failure that a passing verification answers.
///
/// A gate that passed is not evidence that the gate could have failed. A check
/// watched to fail for a stated reason, then to pass once that reason was
/// removed, discriminates; a check first run after the code it checks does
/// not. In a record of passes alone the two are identical, and this reference
/// is what separates them. It is advisory: no readiness decision, gate result,
/// or exit code depends on its presence.
///
/// The reason is predicted, not observed. A reason read off the failure
/// afterwards restates the output; one stated beforehand is a claim that could
/// have turned out wrong.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Falsification {
    /// A failing `VerificationRecorded` event on the same change, carrying the
    /// same gate name or the same command.
    pub event_id: String,
    /// The revision that event was recorded at. Carried here so the reference
    /// reads without resolving it, and checked against the event on the way in
    /// so the two can never disagree.
    pub revision: String,
    /// Why the check was expected to fail, stated before it ran.
    pub predicted_reason: String,
}

/// The failure a pass follows, derived by arc rather than declared.
///
/// It is provenance, never a claim: it decides no gate result, readiness,
/// discrimination, or exit code, and it never stands in for a declared
/// [`Falsification`], which alone carries a predicted reason.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InferredFalsification {
    /// The newest failing `VerificationRecorded` event on the same change,
    /// before this one, of the same gate, or of the same command when the
    /// evidence names no gate.
    pub event_id: String,
    /// The revision that event was recorded at.
    pub revision: String,
    /// The rule that derived the reference.
    pub source: InferenceSource,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum InferenceSource {
    /// The newest earlier failure of the same check on the same change.
    PriorFailureSameChange,
}
