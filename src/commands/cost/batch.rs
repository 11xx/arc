//! Measurements shared by the changes of one note command. Only the
//! file-backed usage read is shared. Each view still selects its sources,
//! compares retained evidence, observes liveness and prices its own figures.

use super::{CostFacts, CostLineage, Plan, COST_CALCULATION, TAPES_READER};
use agent_tapes_core::ResolvedSession;
use sha2::{Digest, Sha256};
use std::fmt::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::Mutex;

/// Keep typed facts, including the per-request price inputs omitted from
/// retained ledger JSON. Charge their full debug representation to a
/// bounded counting sink without allocating or emitting that text.
const BUDGET: usize = 2 << 20;
const MAX_READS: usize = 64;

struct Charge(usize);

impl Write for Charge {
    fn write_str(&mut self, text: &str) -> std::fmt::Result {
        self.0 += text.len();
        if self.0 > BUDGET {
            return Err(std::fmt::Error);
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct Batch(Mutex<Vec<Held>>);

struct Held {
    key: [u8; 32],
    watch: OwnedFd,
    charge: usize,
    facts: CostFacts,
}

/// The same file revision the pinned tapes reader takes at open. A
/// different revision format simply disables sharing. A watch armed before
/// the stream also invalidates writes within one filesystem clock tick.
fn revision(path: &Path) -> Option<String> {
    let m = path.symlink_metadata().ok()?;
    m.is_file().then(|| {
        format!(
            "stat:{}:{}:{}:{}:{}:{}:{}",
            m.dev(),
            m.ino(),
            m.len(),
            m.mtime(),
            m.mtime_nsec(),
            m.ctime(),
            m.ctime_nsec()
        )
    })
}

fn watch(path: &Path) -> Option<OwnedFd> {
    let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).ok()?;
    // SAFETY: the call takes flags only and returns a new descriptor.
    let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
    if fd < 0 {
        return None;
    }
    // SAFETY: the successful call returned a fresh descriptor.
    let watch = unsafe { OwnedFd::from_raw_fd(fd) };
    let mask = libc::IN_MODIFY
        | libc::IN_ATTRIB
        | libc::IN_MOVE_SELF
        | libc::IN_DELETE_SELF
        | libc::IN_CLOSE_WRITE
        | libc::IN_DONT_FOLLOW;
    // SAFETY: watch owns fd and name is NUL-terminated.
    (unsafe { libc::inotify_add_watch(fd, name.as_ptr(), mask) } >= 0).then_some(watch)
}

/// Any notification (including overflow or watch removal) or probe
/// failure invalidates the measurement. Notifications are never consumed.
fn quiet(fd: &OwnedFd) -> bool {
    matches!(
        crate::exclusive::wait_readable(fd.as_raw_fd(), Some(std::time::Duration::ZERO)),
        Ok(false)
    )
}

pub(super) struct Candidate<'a> {
    batch: &'a Batch,
    path: &'a Path,
    revision: String,
    key: [u8; 32],
}

impl Batch {
    pub(super) fn candidate<'a>(
        &'a self,
        resolved: &'a ResolvedSession,
        harness: &str,
        plan: &Plan,
        idle_ms: u64,
        warnings: usize,
    ) -> Option<Candidate<'a>> {
        let session = &resolved.session;
        // Native children, family reconciliation, external descriptors and
        // message stores need evidence beyond one local file.
        if !matches!(harness, "pi" | "codex")
            || session.harness() != harness
            || session.source.kind != agent_tapes_core::model::SourceKind::InstalledRecording
            || session.source.replica.is_some()
            || session.occurrence.is_some()
        {
            return None;
        }
        let locator = session.locator()?;
        // A lossy display path cannot identify the reader's native file.
        let path = Path::new(locator);
        if !path.is_absolute() || locator.contains(char::REPLACEMENT_CHARACTER) {
            return None;
        }
        let revision = revision(path)?;
        let mut hash = Sha256::new();
        serde_json::to_writer(
            &mut hash,
            &(
                harness,
                &session.id,
                resolved.backend_index,
                &session.source,
                &revision,
                warnings,
                idle_ms,
                &plan.spans,
                &plan.events,
            ),
        )
        .ok()?;
        Some(Candidate {
            batch: self,
            path,
            revision,
            key: hash.finalize().into(),
        })
    }
}

impl<'a> Candidate<'a> {
    pub(super) fn lookup(&self) -> Option<CostFacts> {
        let held = self.batch.0.lock().ok()?;
        let entry = held.iter().find(|entry| entry.key == self.key)?;
        (entry.facts.reader == TAPES_READER
            && entry.facts.calculation == COST_CALCULATION
            && quiet(&entry.watch))
        .then(|| entry.facts.clone())
    }

    pub(super) fn arm(self) -> Option<Pending<'a>> {
        let watch = watch(self.path)?;
        Some(Pending {
            candidate: self,
            watch,
        })
    }
}

pub(super) struct Pending<'a> {
    candidate: Candidate<'a>,
    watch: OwnedFd,
}

impl Pending<'_> {
    pub(super) fn remember(self, facts: &CostFacts, opened: Option<&str>) {
        let candidate = self.candidate;
        if opened != Some(&candidate.revision)
            || facts.digest.is_none()
            || facts.lineage.as_ref() != Some(&CostLineage::default())
            || facts
                .spans
                .as_ref()
                .is_some_and(|spans| spans.unsplit.is_some())
            || revision(candidate.path).as_ref() != Some(&candidate.revision)
            || !quiet(&self.watch)
        {
            return;
        }
        let mut charge = Charge(0);
        if write!(charge, "{facts:?}").is_err() {
            return;
        }
        let Ok(mut held) = candidate.batch.0.lock() else {
            return;
        };
        held.retain(|entry| entry.key != candidate.key && quiet(&entry.watch));
        if held.len() < MAX_READS
            && held.iter().map(|entry| entry.charge).sum::<usize>() + charge.0 <= BUDGET
        {
            held.push(Held {
                key: candidate.key,
                watch: self.watch,
                charge: charge.0,
                facts: facts.clone(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Equal session names and equal byte counts do not justify sharing
    /// across stores, read options, reader or calculation versions. Price
    /// inputs that never enter ledger JSON still count against admission.
    #[test]
    fn incompatible_and_oversized_measurements_stay_individual() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let source = agent_tapes_core::model::SourceDescriptor::installed(
            "pi",
            file.path().to_str().unwrap(),
        );
        let mut resolved = ResolvedSession {
            backend_index: 0,
            session: serde_json::from_value(json!({"id":"one", "source":source})).unwrap(),
            diagnostics: Default::default(),
        };
        let mut facts: CostFacts = serde_json::from_value(json!({
            "reader": TAPES_READER, "calculation": COST_CALCULATION, "frontier":0,
            "digest":"sha256:00", "lineage":CostLineage::default(),
        }))
        .unwrap();
        let batch = Batch::default();
        let plan = Plan::default();
        let opened = revision(file.path()).unwrap();
        let candidate = || batch.candidate(&resolved, "pi", &plan, 1, 0).unwrap();
        let save = |facts: &CostFacts| candidate().arm().unwrap().remember(facts, Some(&opened));
        facts.request_terms.sole_raw = Some(("x".repeat(BUDGET), None));
        save(&facts);
        assert!(candidate().lookup().is_none());
        facts.request_terms.sole_raw = None;
        facts.reader = "another reader".into();
        save(&facts);
        assert!(candidate().lookup().is_none());
        facts.reader = TAPES_READER.into();
        facts.calculation = "another calculation".into();
        save(&facts);
        assert!(candidate().lookup().is_none());
        facts.calculation = COST_CALCULATION.into();
        save(&facts);
        assert!(candidate().lookup().is_some());
        for (idle, warnings) in [(2, 0), (1, 1)] {
            assert!(batch
                .candidate(&resolved, "pi", &plan, idle, warnings)
                .unwrap()
                .lookup()
                .is_none());
        }
        resolved.backend_index += 1;
        assert!(batch
            .candidate(&resolved, "pi", &plan, 1, 0)
            .unwrap()
            .lookup()
            .is_none());
    }
}
