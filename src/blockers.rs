//! The integration blockers, and the one pure function that derives them from
//! facts about a change already read from Git, the ledger, and policy.
//!
//! [`PRIORITY`] is the only statement of blocker order. The derivation lists
//! blockers in that order, and `arc check` exits with the code of the first one
//! present, so the list a report prints and the code a caller branches on can
//! never disagree. Nothing here reads Git, the store, or the clock: every input
//! is a fact the caller has already computed, and the same facts always yield
//! the same blockers.

use serde::Serialize;

/// A reason a change cannot integrate. Declared in [`PRIORITY`] order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Blocker {
    IntegrationMode,
    Closed,
    BranchMissing,
    TargetUnreadable,
    LandingPending,
    ForkBranch,
    Iterating,
    BlockedByChanges,
    LandsWith,
    ReservedIdentity,
    NeedsRebase,
    MergedTreeUnevaluated,
    BlockingFindings,
    NoValidApproval,
    GatesNotGreen,
    AcceptanceProbesNotGreen,
    SiblingsUnchanged,
    SiblingsExcluded,
    ItemsUnproved,
    HoldActive,
}

/// Every blocker, highest precedence first.
pub const PRIORITY: [Blocker; 20] = [
    Blocker::IntegrationMode,
    Blocker::Closed,
    Blocker::BranchMissing,
    Blocker::TargetUnreadable,
    Blocker::LandingPending,
    Blocker::ForkBranch,
    Blocker::Iterating,
    Blocker::BlockedByChanges,
    Blocker::LandsWith,
    Blocker::ReservedIdentity,
    Blocker::NeedsRebase,
    Blocker::MergedTreeUnevaluated,
    Blocker::BlockingFindings,
    Blocker::NoValidApproval,
    Blocker::GatesNotGreen,
    Blocker::AcceptanceProbesNotGreen,
    Blocker::SiblingsUnchanged,
    Blocker::SiblingsExcluded,
    Blocker::ItemsUnproved,
    Blocker::HoldActive,
];

impl Blocker {
    pub fn exit_code(self) -> i32 {
        match self {
            Blocker::IntegrationMode => 17,
            Blocker::Closed | Blocker::BranchMissing | Blocker::TargetUnreadable => 6,
            Blocker::ForkBranch => 15,
            Blocker::Iterating => 13,
            Blocker::BlockedByChanges => 7,
            Blocker::LandingPending => 20,
            Blocker::LandsWith => 19,
            Blocker::ReservedIdentity => 21,
            Blocker::NeedsRebase => 11,
            Blocker::MergedTreeUnevaluated => 14,
            Blocker::BlockingFindings => 2,
            Blocker::NoValidApproval => 3,
            Blocker::GatesNotGreen => 5,
            Blocker::AcceptanceProbesNotGreen => 12,
            Blocker::SiblingsUnchanged => 22,
            Blocker::SiblingsExcluded => 24,
            Blocker::ItemsUnproved => 23,
            Blocker::HoldActive => 4,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Blocker::IntegrationMode => "integration-mode",
            Blocker::Closed => "closed",
            Blocker::BranchMissing => "branch-missing",
            Blocker::TargetUnreadable => "target-unreadable",
            Blocker::ForkBranch => "fork-branch",
            Blocker::Iterating => "iterating",
            Blocker::BlockedByChanges => "blocked-by-changes",
            Blocker::LandingPending => "landing-pending",
            Blocker::LandsWith => "lands-with",
            Blocker::ReservedIdentity => "reserved-identity",
            Blocker::NeedsRebase => "needs-rebase",
            Blocker::MergedTreeUnevaluated => "merged-tree-unevaluated",
            Blocker::BlockingFindings => "blocking-findings",
            Blocker::NoValidApproval => "no-valid-approval",
            Blocker::GatesNotGreen => "gates-not-green",
            Blocker::AcceptanceProbesNotGreen => "acceptance-probes-not-green",
            Blocker::SiblingsUnchanged => "siblings-unchanged",
            Blocker::SiblingsExcluded => "siblings-excluded",
            Blocker::ItemsUnproved => "items-unproved",
            Blocker::HoldActive => "hold-active",
        }
    }
}

/// What the derivation reads of one declared gate.
#[derive(Debug, Clone, Copy)]
pub struct GateFact {
    pub green_at_head: bool,
    /// Some run is counted for this gate at the tree it answers for.
    pub evidence_recorded: bool,
}

/// The facts a change's blockers follow from.
#[derive(Debug, Clone)]
pub struct BlockerFacts {
    pub invalid_gate_budget: bool,
    pub mode_refused: bool,
    pub closed: bool,
    pub branch_missing: bool,
    /// The change's target branch cannot be resolved, so the declarations it
    /// is judged by cannot be read either.
    pub target_unreadable: bool,
    /// The change's branch is a fork's, where work stays unintegrated on
    /// purpose.
    pub on_fork: bool,
    pub iterating: bool,
    pub blocked_by_changes: bool,
    /// A landing attempt holds the change until it completes or is
    /// abandoned.
    pub landing_pending: bool,
    /// Its must-land-together component has another open member, or one that
    /// closed without integrating.
    pub lands_with: bool,
    /// The patchset that would ship holds a commit whose raw author or
    /// committer address uses a reserved domain, which integration refuses.
    pub reserved_identity: bool,
    pub needs_rebase: bool,
    /// The gates answer for a merged tree rather than the head's own.
    pub merged_tree_evaluated: bool,
    pub gates: Vec<GateFact>,
    pub open_blocking_findings: bool,
    pub approval_valid: bool,
    pub waiver_satisfies_approval: bool,
    /// Whether each acceptance probe discriminates at the head.
    pub probes_discriminating: Vec<bool>,
    /// Whether the bound brief enforces checked siblings and at least one
    /// declared `changed` path was untouched in the patchset's own diff.
    pub siblings_unchanged: bool,
    /// Whether the effective enforced `siblings` contract has at least one
    /// touched excluded (`unaffected` or `deferred`) path in the patchset's
    /// own diff.
    pub siblings_excluded: bool,
    /// Whether any standing local progress item linked to this change requires
    /// proof and lacks a covering, discriminating acceptance probe at head.
    pub unproved_items: bool,
    pub hold_active: bool,
}

impl BlockerFacts {
    fn raises(&self, blocker: Blocker) -> bool {
        match blocker {
            Blocker::IntegrationMode => self.mode_refused,
            Blocker::Closed => self.closed,
            Blocker::BranchMissing => self.branch_missing,
            Blocker::TargetUnreadable => self.target_unreadable,
            Blocker::ForkBranch => self.on_fork,
            Blocker::Iterating => self.iterating,
            Blocker::BlockedByChanges => self.blocked_by_changes,
            Blocker::LandingPending => self.landing_pending,
            Blocker::LandsWith => self.lands_with,
            Blocker::ReservedIdentity => self.reserved_identity,
            Blocker::NeedsRebase => self.needs_rebase,
            // Nothing has been run against the content that would ship. A
            // tree some gates have answered for and others have not is an
            // ordinary red gate; this is the case where the whole evaluation
            // is missing, and where running a gate at the head would record
            // it against the wrong tree.
            Blocker::MergedTreeUnevaluated => {
                self.merged_tree_evaluated
                    && !self.gates.is_empty()
                    && !self.gates.iter().any(|gate| gate.evidence_recorded)
            }
            Blocker::BlockingFindings => self.open_blocking_findings,
            Blocker::NoValidApproval => {
                !self.iterating && !self.approval_valid && !self.waiver_satisfies_approval
            }
            Blocker::GatesNotGreen => {
                self.invalid_gate_budget || self.gates.iter().any(|gate| !gate.green_at_head)
            }
            Blocker::AcceptanceProbesNotGreen => {
                self.probes_discriminating.iter().any(|probe| !probe)
            }
            Blocker::SiblingsUnchanged => self.siblings_unchanged,
            Blocker::SiblingsExcluded => self.siblings_excluded,
            Blocker::ItemsUnproved => self.unproved_items,
            Blocker::HoldActive => self.hold_active,
        }
    }
}

/// Every blocker the facts raise, in [`PRIORITY`] order.
pub fn derive(facts: &BlockerFacts) -> Vec<Blocker> {
    PRIORITY
        .into_iter()
        .filter(|blocker| facts.raises(*blocker))
        .collect()
}

/// The code `arc check` exits with: the highest-precedence blocker's, or 0
/// when there is none.
pub fn exit_code(blockers: &[Blocker]) -> i32 {
    PRIORITY
        .into_iter()
        .find(|blocker| blockers.contains(blocker))
        .map_or(0, Blocker::exit_code)
}

/// The exit status `arc check --help` states, rendered from [`PRIORITY`] so
/// the table a caller reads is the one the command exits by, in the order
/// that picks the code when several blockers are present.
pub fn exit_status_help() -> String {
    let mut rows: Vec<(i32, Vec<&str>)> = Vec::new();
    for blocker in PRIORITY {
        match rows.last_mut() {
            Some((code, names)) if *code == blocker.exit_code() => names.push(blocker.as_str()),
            _ => rows.push((blocker.exit_code(), vec![blocker.as_str()])),
        }
    }
    let mut help =
        String::from("Exit status, with blockers in precedence order:\n  0   ready to integrate\n");
    for (code, names) in rows {
        help.push_str(&format!("  {code:<3} {}\n", names.join(", ")));
    }
    help.push_str("  1   an error, named on stderr\n");
    help.push_str("  2   also a usage error, refused before any change is read\n");
    help.push_str("A change with several blockers exits with the first one's code. With --tag, the command exits with the code of the first blocked change it lists, or 0 when every match is ready or closed.");
    help
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clear() -> BlockerFacts {
        BlockerFacts {
            invalid_gate_budget: false,
            mode_refused: false,
            closed: false,
            branch_missing: false,
            target_unreadable: false,
            on_fork: false,
            iterating: false,
            blocked_by_changes: false,
            landing_pending: false,
            lands_with: false,
            reserved_identity: false,
            needs_rebase: false,
            merged_tree_evaluated: false,
            gates: Vec::new(),
            open_blocking_findings: false,
            approval_valid: true,
            waiver_satisfies_approval: false,
            probes_discriminating: Vec::new(),
            siblings_unchanged: false,
            siblings_excluded: false,
            unproved_items: false,
            hold_active: false,
        }
    }

    const GREEN_WITH_EVIDENCE: GateFact = GateFact {
        green_at_head: true,
        evidence_recorded: true,
    };

    #[test]
    fn clear_facts_raise_nothing() {
        assert_eq!(derive(&clear()), Vec::<Blocker>::new());
    }

    type Raise = fn(&mut BlockerFacts);

    #[test]
    fn each_fact_alone_raises_its_blocker() {
        let cases: [(Raise, Blocker); 20] = [
            (|f| f.mode_refused = true, Blocker::IntegrationMode),
            (|f| f.closed = true, Blocker::Closed),
            (|f| f.branch_missing = true, Blocker::BranchMissing),
            (|f| f.target_unreadable = true, Blocker::TargetUnreadable),
            (|f| f.on_fork = true, Blocker::ForkBranch),
            (|f| f.iterating = true, Blocker::Iterating),
            (|f| f.landing_pending = true, Blocker::LandingPending),
            (|f| f.blocked_by_changes = true, Blocker::BlockedByChanges),
            (|f| f.lands_with = true, Blocker::LandsWith),
            (|f| f.reserved_identity = true, Blocker::ReservedIdentity),
            (|f| f.needs_rebase = true, Blocker::NeedsRebase),
            (
                |f| {
                    f.merged_tree_evaluated = true;
                    f.gates = vec![GateFact {
                        green_at_head: true,
                        evidence_recorded: false,
                    }];
                },
                Blocker::MergedTreeUnevaluated,
            ),
            (
                |f| f.open_blocking_findings = true,
                Blocker::BlockingFindings,
            ),
            (|f| f.approval_valid = false, Blocker::NoValidApproval),
            (
                |f| {
                    f.gates = vec![
                        GREEN_WITH_EVIDENCE,
                        GateFact {
                            green_at_head: false,
                            evidence_recorded: true,
                        },
                    ]
                },
                Blocker::GatesNotGreen,
            ),
            (
                |f| f.probes_discriminating = vec![true, false],
                Blocker::AcceptanceProbesNotGreen,
            ),
            (|f| f.siblings_unchanged = true, Blocker::SiblingsUnchanged),
            (|f| f.siblings_excluded = true, Blocker::SiblingsExcluded),
            (|f| f.unproved_items = true, Blocker::ItemsUnproved),
            (|f| f.hold_active = true, Blocker::HoldActive),
        ];
        for (raise, expected) in cases {
            let mut facts = clear();
            raise(&mut facts);
            assert_eq!(derive(&facts), vec![expected]);
        }
    }

    #[test]
    fn all_facts_raise_every_blocker_in_priority_order() {
        let facts = BlockerFacts {
            invalid_gate_budget: true,
            mode_refused: true,
            closed: true,
            branch_missing: true,
            target_unreadable: true,
            on_fork: true,
            iterating: false,
            blocked_by_changes: true,
            landing_pending: true,
            lands_with: true,
            reserved_identity: true,
            needs_rebase: true,
            merged_tree_evaluated: true,
            gates: vec![GateFact {
                green_at_head: false,
                evidence_recorded: false,
            }],
            open_blocking_findings: true,
            approval_valid: false,
            waiver_satisfies_approval: false,
            probes_discriminating: vec![false],
            siblings_unchanged: true,
            siblings_excluded: true,
            unproved_items: true,
            hold_active: true,
        };
        // Iterating suspends the approval requirement, so the two cannot be
        // raised together; each is shown in its own list.
        let without_iterating: Vec<Blocker> = PRIORITY
            .into_iter()
            .filter(|blocker| *blocker != Blocker::Iterating)
            .collect();
        assert_eq!(derive(&facts), without_iterating);

        let iterating = BlockerFacts {
            iterating: true,
            ..facts
        };
        let without_approval: Vec<Blocker> = PRIORITY
            .into_iter()
            .filter(|blocker| *blocker != Blocker::NoValidApproval)
            .collect();
        assert_eq!(derive(&iterating), without_approval);
    }

    #[test]
    fn priority_names_every_blocker_once() {
        let mut seen = PRIORITY.to_vec();
        seen.sort_by_key(|blocker| blocker.as_str());
        seen.dedup();
        assert_eq!(seen.len(), PRIORITY.len());
        assert_eq!(PRIORITY.len(), 20);
    }

    #[test]
    fn probes_siblings_items_hold_precedence_is_12_22_24_23_4() {
        let all_five = BlockerFacts {
            probes_discriminating: vec![false],
            siblings_unchanged: true,
            siblings_excluded: true,
            unproved_items: true,
            hold_active: true,
            ..clear()
        };
        let derived = derive(&all_five);
        assert_eq!(
            derived,
            vec![
                Blocker::AcceptanceProbesNotGreen,
                Blocker::SiblingsUnchanged,
                Blocker::SiblingsExcluded,
                Blocker::ItemsUnproved,
                Blocker::HoldActive,
            ]
        );
        assert_eq!(exit_code(&derived), 12);
        assert_eq!(exit_code(&derived[1..]), 22);
        assert_eq!(exit_code(&derived[2..]), 24);
        assert_eq!(exit_code(&derived[3..]), 23);
        assert_eq!(exit_code(&derived[4..]), 4);
    }

    #[test]
    fn waiver_satisfies_a_missing_approval() {
        let facts = BlockerFacts {
            invalid_gate_budget: false,
            approval_valid: false,
            waiver_satisfies_approval: true,
            ..clear()
        };
        assert_eq!(derive(&facts), Vec::<Blocker>::new());
    }

    #[test]
    fn merged_tree_is_evaluated_once_any_gate_has_evidence() {
        let unevaluated = GateFact {
            green_at_head: true,
            evidence_recorded: false,
        };
        let facts = BlockerFacts {
            invalid_gate_budget: false,
            merged_tree_evaluated: true,
            gates: vec![unevaluated, GREEN_WITH_EVIDENCE],
            ..clear()
        };
        assert_eq!(derive(&facts), Vec::<Blocker>::new());

        // No declared gate leaves nothing to evaluate.
        let no_gates = BlockerFacts {
            merged_tree_evaluated: true,
            ..clear()
        };
        assert_eq!(derive(&no_gates), Vec::<Blocker>::new());

        // The head's own tree is what ships, so missing evidence there is a
        // red gate, not an unevaluated merge.
        let at_head = BlockerFacts {
            gates: vec![unevaluated],
            ..clear()
        };
        assert_eq!(derive(&at_head), Vec::<Blocker>::new());
    }

    /// Closed, BranchMissing and TargetUnreadable share 6: each means the
    /// change is not in a workable state, and a caller acts identically on
    /// them. Every other blocker a caller can branch on by code alone.
    #[test]
    fn every_blocker_in_priority_has_a_distinct_exit_code() {
        const UNWORKABLE: [Blocker; 3] = [
            Blocker::Closed,
            Blocker::BranchMissing,
            Blocker::TargetUnreadable,
        ];
        let mut seen: Vec<(i32, Blocker)> = Vec::new();
        for blocker in PRIORITY {
            let code = blocker.exit_code();
            if UNWORKABLE.contains(&blocker) {
                assert_eq!(code, 6, "{} left the shared code", blocker.as_str());
                continue;
            }
            assert_ne!(code, 6, "{} took the shared code", blocker.as_str());
            assert_ne!(code, 0, "{} took the ready code", blocker.as_str());
            if let Some((_, other)) = seen.iter().find(|(seen, _)| *seen == code) {
                panic!(
                    "exit {code} is shared by {} and {}",
                    other.as_str(),
                    blocker.as_str()
                );
            }
            seen.push((code, blocker));
        }
        assert_eq!(seen.len() + UNWORKABLE.len(), PRIORITY.len());
    }

    #[test]
    fn exit_code_is_the_first_blocker_in_priority_order() {
        let facts = BlockerFacts {
            invalid_gate_budget: false,
            needs_rebase: true,
            open_blocking_findings: true,
            approval_valid: false,
            hold_active: true,
            ..clear()
        };
        let blockers = derive(&facts);
        assert_eq!(
            blockers,
            vec![
                Blocker::NeedsRebase,
                Blocker::BlockingFindings,
                Blocker::NoValidApproval,
                Blocker::HoldActive,
            ]
        );
        assert_eq!(exit_code(&blockers), Blocker::NeedsRebase.exit_code());
        assert_eq!(exit_code(&[Blocker::HoldActive, Blocker::Closed]), 6);
    }

    #[test]
    fn exit_code_is_zero_exactly_when_no_blocker_is_present() {
        assert_eq!(exit_code(&[]), 0);
        for blocker in PRIORITY {
            assert_eq!(exit_code(&[blocker]), blocker.exit_code());
            assert_ne!(exit_code(&[blocker]), 0, "{}", blocker.as_str());
        }
    }
}
