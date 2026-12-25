use super::*;

pub(super) struct ReworkStats {
    pub(super) changes_requested_rounds: usize,
    pub(super) completed_rework_rounds: usize,
    pub(super) first_pass_approval: bool,
    /// The patchsets whose rounds completed, so a round can be attributed to
    /// whoever contributed the work it asked to be revised.
    pub(super) reworked_patchsets: Vec<String>,
}

pub(super) fn derive_rework(events: &[Event]) -> ReworkStats {
    let patchsets: BTreeMap<&str, usize> = events
        .iter()
        .enumerate()
        .filter_map(|(index, event)| match &event.payload {
            Payload::PatchsetAdded { patchset_id, .. } => Some((patchset_id.as_str(), index)),
            _ => None,
        })
        .collect();
    // Re-snapshotting at the same head is how a patchset binds to a corrected
    // brief. Counting that as a revision cycle would inflate the rework signal
    // for exactly the leads careful enough to correct a brief. What answers a
    // request is the next patchset after it, so that is the one compared —
    // not whichever patchset was eventually approved, which may be a later
    // round's or may coincidentally share the requested head.
    let ordered: Vec<(usize, &str, &str)> = events
        .iter()
        .enumerate()
        .filter_map(|(index, event)| match &event.payload {
            Payload::PatchsetAdded {
                patchset_id, head, ..
            } => Some((index, patchset_id.as_str(), head.as_str())),
            _ => None,
        })
        .collect();
    let head_of = |wanted: &str| {
        ordered
            .iter()
            .find(|(_, id, _)| *id == wanted)
            .map(|(_, _, head)| *head)
    };
    let answering_head = |after: usize| {
        ordered
            .iter()
            .find(|(index, _, _)| *index > after)
            .map(|(_, _, head)| *head)
    };
    // A round is a revision cycle, not a verdict event. Several
    // changes-requested verdicts on one patchset are answered by one revision,
    // so they open one round, dated from the first of them.
    let mut requested: BTreeMap<&str, usize> = BTreeMap::new();
    for (index, event) in events.iter().enumerate() {
        if let Payload::VerdictRecorded {
            patchset_id,
            verdict: Verdict::ChangesRequested,
            ..
        } = &event.payload
        {
            requested.entry(patchset_id.as_str()).or_insert(index);
        }
    }
    let approvals: Vec<(usize, &str)> = events
        .iter()
        .enumerate()
        .filter_map(|(index, event)| match &event.payload {
            Payload::VerdictRecorded {
                patchset_id,
                verdict: Verdict::Approved,
                ..
            } => Some((index, patchset_id.as_str())),
            _ => None,
        })
        .collect();

    let reworked_patchsets: Vec<String> = requested
        .iter()
        .filter(|(requested_id, request_index)| {
            // The revision that answers this request moved the code, and some
            // later approval closed the round it opened.
            answering_head(**request_index) != head_of(requested_id)
                && approvals.iter().any(|(approval_index, patchset_id)| {
                    approval_index > *request_index
                        && patchsets
                            .get(patchset_id)
                            .is_some_and(|patchset_index| patchset_index > *request_index)
                })
        })
        .map(|(patchset_id, _)| (*patchset_id).to_string())
        .collect();
    let completed_rework_rounds = reworked_patchsets.len();
    let first_patchset = patchsets
        .iter()
        .min_by_key(|(_, index)| *index)
        .map(|(id, _)| *id);
    let first_pass_approval = completed_rework_rounds == 0
        && first_patchset.is_some_and(|first_patchset| {
            !requested.contains_key(first_patchset)
                && approvals
                    .iter()
                    .find(|(_, patchset_id)| *patchset_id == first_patchset)
                    .is_some_and(|(approval_index, _)| {
                        requested
                            .values()
                            .all(|request_index| request_index > approval_index)
                    })
        });

    ReworkStats {
        changes_requested_rounds: requested.len(),
        completed_rework_rounds,
        first_pass_approval,
        reworked_patchsets,
    }
}

/// A cause explains the round it belongs to, not each verdict that mentions it,
/// so a cause repeated across several verdicts on one patchset counts once. A
/// round citing two causes counts under both, so this tally sums above the
/// round count by design.
pub(super) fn review_rounds_by_cause(events: &[Event]) -> BTreeMap<String, usize> {
    let mut by_round: BTreeMap<&str, BTreeSet<&'static str>> = BTreeMap::new();
    for event in events {
        if let Payload::VerdictRecorded {
            patchset_id,
            verdict: Verdict::ChangesRequested,
            causes,
            ..
        } = &event.payload
        {
            let round = by_round.entry(patchset_id.as_str()).or_default();
            round.extend(causes.iter().map(|cause| review_cause_name(*cause)));
        }
    }
    let mut rounds = BTreeMap::new();
    for causes in by_round.values() {
        for cause in causes {
            *rounds.entry((*cause).to_string()).or_default() += 1;
        }
    }
    rounds
}

pub(super) fn review_cause_name(cause: ReviewCause) -> &'static str {
    match cause {
        ReviewCause::Brief => "brief",
        ReviewCause::Executor => "executor",
        ReviewCause::IntegrationStaleness => "integration-staleness",
    }
}
