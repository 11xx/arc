//! Mechanics for the cross-harness project journal.
//!
//! The ledger is authoritative and gating; the journal is advisory and
//! contextual. Artifacts stay freeform Markdown and remain readable and
//! writable by a tool-less agent; the append-only event log is versioned
//! JSONL (`journal-events/2` in `events.jsonl`; `journal-events/1` is still
//! read). `arc journal` only encodes
//! the invariants that drift in practice — directory resolution, timestamped
//! filenames, position identity and lifecycle, and journal event semantics.
//! It is a convenience and
//! correctness layer, never a gatekeeper, and it is intentionally decoupled
//! from the change ledger.
//!
//! Lanes are advisory occupancy announced through journal events. Their
//! liveness follows the owner's latest journal activity; they are never locks.

use crate::commands::Ctx;
use crate::config;
use crate::gitio;
use crate::model::{
    BlockerRef, ClaimStage, DisplacedClaim, JournalArtifactRef, JournalRefVia, PlanSource,
    PlannerIdentity,
};
use crate::perf::Counted;
use crate::replica::ReplicaIdentity;
use crate::state::{self, ChangeState, ClaimIdentity, ClaimState, StageProgress};
use crate::store::Store;
use anyhow::{bail, Context, Result};
use chrono::{DateTime, NaiveDateTime, SecondsFormat, Utc};
use clap::{Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::path::{Path, PathBuf};

pub(crate) mod attachments;
pub(crate) mod deployment;
mod disposition;
pub(crate) mod guide_topics;
pub(crate) mod handoffs;
pub(crate) mod milestone;
mod page;
mod pins;
mod private_text;
mod projection_cache;
mod reattribute;
mod reconcile;
pub(crate) use reconcile::recurrence;
pub(crate) mod relations;
pub(crate) mod series;
pub use series::ProofMode;
mod workbench;
pub(crate) use workbench::{
    copy_for_sandbox as copy_workbenches_for_sandbox, copy_open as copy_open_file,
    refuse_unreal_holding as refuse_unreal_workbench_holding, SandboxCopy as WorkbenchSandboxCopy,
    WorkbenchRow, HOLDING_DIR as WORKBENCH_DIR,
};

pub(crate) use pins::{pin_rows, render_pin_row, PinRow};

mod address;
mod amendments;
mod answers;
mod claims;
mod cli;
mod convergence;
mod decision_basis;
mod delivery;
mod discussion;
mod doctor;
mod entries;
mod entry_blocks;
mod exchange;
mod feedback;
mod inventory;
mod lanes;
mod lifecycle;
mod listing;
mod locks;
mod memories;
mod open_items;
mod orientation;
mod planners;
mod positions;
mod question_facts;
mod questions;
mod registration;
mod relocation;
mod replay;
mod resolution;
mod schema;
mod session_state;
mod sessions;
mod show;
mod sources;
mod spool;
mod storage;
mod transition;
mod vocabulary;
mod writing;
pub use address::*;
use amendments::*;
use answers::*;
pub use claims::*;
pub use cli::*;
pub(crate) use convergence::*;
pub(crate) use decision_basis::*;
pub(crate) use delivery::*;
use discussion::*;
use doctor::*;
pub(crate) use entries::*;
use entry_blocks::*;
pub(crate) use exchange::*;
pub use feedback::*;
pub(crate) use inventory::*;
pub(crate) use lanes::*;
pub(crate) use lifecycle::*;
pub(crate) use listing::*;
pub(crate) use locks::*;
pub(crate) use memories::*;
pub(crate) use open_items::*;
pub(crate) use orientation::*;
use planners::*;
use positions::*;
pub(crate) use question_facts::*;
pub(crate) use questions::*;
pub(crate) use registration::*;
pub(crate) use relocation::*;
pub(crate) use replay::*;
pub use resolution::*;
pub(crate) use schema::*;
pub(crate) use session_state::*;
pub(crate) use sessions::*;
use show::*;
pub(crate) use sources::*;
pub use spool::*;
use storage::*;
pub use transition::*;
pub use vocabulary::*;
pub(crate) use writing::*;

const JOURNAL_LOCK_DIR: &str = ".locks";
const JOURNAL_TRANSITION_LOCK: &str = "transition.lock";
const JOURNAL_EVENTS_LOCK: &str = "events.lock";

/// Where a provenance repair keeps the bytes it replaced. The name is fixed
/// so one repair always leaves the immediately previous log recoverable and
/// the backup never accumulates; `journal doctor` ignores it because it is
/// bookkeeping about the log rather than a record in it.
const PROVENANCE_BACKUP: &str = "events.jsonl.bak";

/// Where a provenance repair stages its replacement before publishing it.
/// Keeping the temporary inside a directory means a crash leaves a file no
/// reader or health check sees, and the replace itself is still one atomic
/// rename on the journal's own filesystem.
const REPAIR_STAGING_DIR: &str = ".repair-staging";

thread_local! {
    static HELD_TRANSITION_LOCKS: std::cell::RefCell<HashMap<PathBuf, usize>> =
        std::cell::RefCell::new(HashMap::new());
}

/// Derive the cold sibling by appending `-archive` to the hot directory's
/// final path component, regardless of how the hot directory was configured.
pub fn archive_dir(hot: &Path) -> PathBuf {
    let mut cold = hot.as_os_str().to_os_string();
    cold.push("-archive");
    PathBuf::from(cold)
}

// ---------------------------------------------------------------------------
// Selected journal exchange
// ---------------------------------------------------------------------------

// --- Ledger bridge: begin --from-journal, lifecycle auto-log, annotation ---

#[cfg(test)]
mod tests;

#[cfg(test)]
mod question_text_tests;

#[cfg(test)]
mod heading_id_tests;

#[cfg(test)]
mod timestamp_tests;

#[cfg(test)]
mod exchange_refusal_tests;

#[cfg(test)]
mod append_order_tests;

#[cfg(test)]
mod ownership_regressions;

#[cfg(test)]
mod durability_and_naming_tests;
