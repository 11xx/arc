//! Gate verification keeps observed process evidence distinct from attestation.
//! Executed gates run in a process group, retain private combined diagnostics
//! and a bounded output tail, and honor an optional timeout; attested gates carry only the
//! externally supplied result. Declared gates may run concurrently, but their
//! evidence is appended afterward in deterministic gate-name order.

use super::*;
mod cleanup;
mod together;
use crate::integration::{
    self, Decision, IntegrationFacts, IntegrationPlan, Refusal, TargetCheckout,
};
use crate::process_group::join_before_deadline;
use std::collections::BTreeMap;
use std::process::{ExitStatus, Stdio};
use std::sync::mpsc::{self, TryRecvError};

mod baseline;
mod checks;
mod closing;
mod evidence_record;
mod gate_exec;
mod integrating;
mod landing_evidence;
mod parallel;
mod rebasing;
mod recorded;
mod scratch;
mod verification;
mod verify_preview;
pub(in crate::commands) use baseline::*;
pub use checks::*;
pub use closing::*;
use evidence_record::*;
pub(in crate::commands) use gate_exec::*;
pub use integrating::*;
pub use landing_evidence::*;
use parallel::*;
pub use rebasing::*;
pub use recorded::*;
pub(in crate::commands) use scratch::*;
pub use verification::*;
use verify_preview::*;

pub const VERIFY_PREVIEW_SCHEMA: &str = "arc-verify-preview/1";

#[cfg(test)]
mod verification_pin_tests;

#[cfg(test)]
mod pipe_deadline_tests;
