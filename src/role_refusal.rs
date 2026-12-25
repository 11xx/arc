use super::*;

pub(super) fn role_refusal(
    role: ExecutionRole,
    command: &Cmd,
    batch: &[commands::review::Resolution],
) -> Option<(&'static str, &'static str)> {
    if role == ExecutionRole::Lead {
        return None;
    }
    let is_implementer = role == ExecutionRole::Implementer;
    // Brief and changelog reads are open to every role, while writes check the
    // role in their handlers once flags are inspected.
    match command {
        Cmd::Guide { .. }
        | Cmd::Trailers { .. }
        | Cmd::List { .. }
        | Cmd::Show { .. }
        | Cmd::Explain { .. }
        | Cmd::Log { .. }
        | Cmd::Stats { .. }
        | Cmd::Diff { .. }
        | Cmd::Findings { .. }
        | Cmd::Brief { .. }
        | Cmd::Changelog { .. }
        | Cmd::Roles { .. }
        | Cmd::Message { .. }
        | Cmd::Chain { .. }
        | Cmd::Take { .. }
        | Cmd::Metadata { .. }
        | Cmd::Iterating { .. }
        | Cmd::Status { .. }
        | Cmd::IsBlocked { .. }
        | Cmd::Events { .. }
        | Cmd::Watch { .. }
        | Cmd::Check { .. }
        | Cmd::Claim { .. }
        | Cmd::Stage { .. }
        | Cmd::Snapshot { .. }
        | Cmd::Keep { .. }
        | Cmd::Verify { .. }
        | Cmd::Done { .. }
        | Cmd::Rebase { .. }
        | Cmd::Env
        | Cmd::Completions { .. }
        | Cmd::Mangen { .. }
        | Cmd::Config { .. }
        | Cmd::Doctor { .. }
        | Cmd::Restack { .. }
        | Cmd::HookRun { .. }
        | Cmd::Catchup { .. }
        | Cmd::Fr { .. }
        | Cmd::Feedback(_)
        | Cmd::Progress(_)
        | Cmd::Coordinate(_)
        | Cmd::Milestone(_)
        | Cmd::Journal { .. } => None,
        Cmd::Receipt { cmd } => match cmd {
            None | Some(ReceiptCmd::Template { .. }) => None,
        },
        Cmd::Ledger { cmd } => match cmd {
            None | Some(LedgerCmd::Status { .. }) => None,
        },
        Cmd::Instructions { cmd } => match cmd {
            None | Some(InstructionsCmd::Git { .. }) => None,
        },
        Cmd::Slots { command } => match command {
            None
            | Some(
                SlotsCmd::Status { .. }
                | SlotsCmd::Release { .. }
                | SlotsCmd::Warm { .. }
                | SlotsCmd::Recover { .. },
            ) => None,
        },
        Cmd::Fork { command } => match command {
            None
            | Some(
                ForkCmd::Begin { .. }
                | ForkCmd::Adopt { .. }
                | ForkCmd::Retire { .. }
                | ForkCmd::List { .. }
                | ForkCmd::Thread { .. },
            ) => None,
        },
        Cmd::Context { cmd } => match cmd {
            None
            | Some(
                ContextCmd::Read { .. } | ContextCmd::Declare { .. } | ContextCmd::Capture { .. },
            ) => None,
        },
        Cmd::Forge { cmd } => match cmd {
            None
            | Some(
                ForgeCmd::Show { .. }
                | ForgeCmd::Observe { .. }
                | ForgeCmd::Ingest(_)
                | ForgeCmd::Declare { .. }
                | ForgeCmd::Link { .. }
                | ForgeCmd::Checks { .. }
                | ForgeCmd::PrState { .. },
            ) => None,
        },
        Cmd::Begin {
            review_rounds,
            final_round_max_lines,
            ..
        } => {
            if review_rounds.is_some() {
                Some(("begin --review-rounds", "lead"))
            } else if final_round_max_lines.is_some() {
                Some(("begin --final-round-max-lines", "lead"))
            } else {
                None
            }
        }
        Cmd::Land { .. } => Some(("land", "lead")),
        Cmd::Debt { .. } => Some(("debt", "lead")),
        Cmd::Close { .. } => Some(("close", "lead")),
        Cmd::Publication { .. } => Some(("publication", "lead")),
        Cmd::Audit { .. } => is_implementer.then_some(("audit", "reviewer or lead")),
        Cmd::Hold { release, .. } => is_implementer.then_some((
            if *release { "hold --release" } else { "hold" },
            "reviewer or lead",
        )),
        Cmd::Review {
            verdict,
            start,
            receipt,
            ..
        } => {
            if !is_implementer {
                None
            } else if verdict.is_some() {
                Some(("review", "reviewer or lead"))
            } else if *start {
                Some(("review start", "reviewer or lead"))
            } else if receipt.is_some() {
                Some(("review --receipt", "reviewer or lead"))
            } else {
                None
            }
        }
        Cmd::Resolve { status, .. } => {
            if is_implementer {
                Some(("resolve", "reviewer or lead"))
            } else if *status == Some(DispositionStatus::Deferred)
                || batch
                    .iter()
                    .any(|item| item.status == DispositionStatus::Deferred)
            {
                Some(("resolve --status deferred", "lead"))
            } else {
                None
            }
        }
        Cmd::Policy { cmd } => match cmd {
            None | Some(PolicyCmd::Show | PolicyCmd::Path) => None,
            Some(PolicyCmd::Write { .. }) => Some(("policy write", "lead")),
        },
        Cmd::Gates { cmd, .. } => match cmd {
            None
            | Some(
                GatesCmd::Compare { .. }
                | GatesCmd::Paths { .. }
                | GatesCmd::Over { .. }
                | GatesCmd::Measure { .. }
                | GatesCmd::Pair { .. },
            ) => None,
            Some(GatesCmd::Admission { action, .. }) => match action {
                None => None,
                Some(AdmissionCmd::Cancel { .. }) => Some(("gates admission cancel", "lead")),
            },
            Some(GatesCmd::Raise { .. }) => Some(("gates raise", "lead")),
            Some(GatesCmd::Init { .. }) => Some(("gates init", "lead")),
            Some(GatesCmd::Suspend { .. }) => Some(("gates suspend", "lead")),
            Some(GatesCmd::Resume) => None,
        },
        Cmd::Rounds { cmd } => match cmd {
            None => None,
            Some(RoundsCmd::Limit { .. }) => Some(("rounds limit", "lead")),
            Some(RoundsCmd::Guard(_)) => Some(("rounds guard", "lead")),
            Some(RoundsCmd::Ladder { cmd }) => match cmd {
                None | Some(ReviewLadderCmd::Show { .. }) => None,
                Some(ReviewLadderCmd::Import { .. }) => Some(("rounds ladder import", "lead")),
            },
            Some(RoundsCmd::External { cmd: None }) => None,
            Some(RoundsCmd::External {
                cmd: Some(ExternalCmd::Verdict { .. }),
            }) => is_implementer.then_some(("rounds external verdict", "reviewer or lead")),
            Some(RoundsCmd::Finding { .. }) => {
                is_implementer.then_some(("rounds finding", "reviewer or lead"))
            }
            Some(RoundsCmd::Comment { .. }) => {
                is_implementer.then_some(("rounds comment", "reviewer or lead"))
            }
            Some(RoundsCmd::Reply { .. }) => {
                is_implementer.then_some(("rounds reply", "reviewer or lead"))
            }
            Some(RoundsCmd::Pass { cmd }) => match cmd {
                None | Some(PassCmd::List { .. }) => None,
                Some(PassCmd::Open { .. }) => {
                    is_implementer.then_some(("rounds pass open", "reviewer or lead"))
                }
                Some(PassCmd::Complete { .. }) => {
                    is_implementer.then_some(("rounds pass complete", "reviewer or lead"))
                }
                Some(PassCmd::Abandon { .. }) => {
                    is_implementer.then_some(("rounds pass abandon", "reviewer or lead"))
                }
            },
        },
        Cmd::History { cmd } => match cmd {
            None | Some(HistoryCmd::Resolve { .. }) => None,
            Some(HistoryCmd::Withdraw { .. }) => Some(("history withdraw", "lead")),
            Some(HistoryCmd::Rewrite { cmd, .. }) => match cmd {
                None => Some(("history rewrite", "lead")),
                Some(RewriteCmd::Sign { .. }) => Some(("history rewrite sign", "lead")),
                Some(RewriteCmd::Trailers { .. }) => Some(("history rewrite trailers", "lead")),
            },
        },
        Cmd::Candidate { cmd } => match cmd {
            None
            | Some(
                CandidateCmd::Show { .. }
                | CandidateCmd::List { .. }
                | CandidateCmd::Register { .. }
                | CandidateCmd::Verify { .. },
            ) => None,
            Some(CandidateCmd::Judge { .. }) => Some(("candidate judge", "lead")),
            Some(CandidateCmd::Retire { .. }) => Some(("candidate retire", "lead")),
            Some(CandidateCmd::Select { .. }) => Some(("candidate select", "lead")),
            Some(CandidateCmd::Promote { .. }) => Some(("candidate promote", "lead")),
        },
        Cmd::Replica { cmd } => match cmd {
            None
            | Some(ReplicaCmd::Id { .. } | ReplicaCmd::Export { .. } | ReplicaCmd::Status { .. }) => {
                None
            }
            Some(ReplicaCmd::Init { .. }) => Some(("replica init", "lead")),
            Some(ReplicaCmd::Pair { .. }) => Some(("replica pair", "lead")),
            Some(ReplicaCmd::Import { .. }) => Some(("replica import", "lead")),
            Some(ReplicaCmd::Accept(_)) => Some(("accept", "lead")),
            Some(ReplicaCmd::Provisional { cmd }) => match cmd {
                ReplicaProvisionalCmd::Resolve { .. } => {
                    Some(("replica provisional resolve", "lead"))
                }
            },
            Some(ReplicaCmd::Bundle { cmd }) => match cmd {
                None | Some(ReplicaBundleCmd::Export(_) | ReplicaBundleCmd::Import(_)) => None,
            },
            Some(ReplicaCmd::Authority { cmd }) => match cmd {
                ReplicaAuthorityCmd::Offer { .. } => Some(("replica authority offer", "lead")),
                ReplicaAuthorityCmd::Reclaim { .. } => Some(("replica authority reclaim", "lead")),
                ReplicaAuthorityCmd::ConfirmReturn => {
                    Some(("replica authority confirm-return", "lead"))
                }
            },
        },
        Cmd::Run { cmd } => match cmd {
            None | Some(RunCmd::List { .. } | RunCmd::Dispatch { .. }) => None,
            Some(RunCmd::Correction(_)) => Some(("run correction", "lead")),
            Some(RunCmd::Bind { .. }) => Some(("run bind", "lead")),
            Some(RunCmd::End { .. }) => Some(("run end", "lead")),
            Some(RunCmd::Cost { cmd }) => match cmd {
                None | Some(CostCmd::Show { .. } | CostCmd::Evidence { .. }) => None,
                Some(CostCmd::Retain { .. }) => Some(("run cost retain", "lead")),
                Some(CostCmd::Note { .. }) => Some(("run cost note", "lead")),
            },
        },
        Cmd::Checkpoint { cmd } => match cmd {
            None | Some(CheckpointCmd::Show { .. } | CheckpointCmd::List { .. }) => None,
            Some(CheckpointCmd::Record { .. }) => Some(("checkpoint record", "lead")),
        },
        Cmd::Hooks { cmd } => match cmd {
            None | Some(HooksCmd::Status) => None,
            Some(HooksCmd::Install { .. }) => Some(("hooks install", "lead")),
            Some(HooksCmd::Uninstall) => Some(("hooks uninstall", "lead")),
        },
        Cmd::Sandbox { cmd } => match cmd {
            None | Some(SandboxCmd::Diff { .. }) => None,
            Some(SandboxCmd::Clone { .. }) => Some(("sandbox clone", "lead")),
            Some(SandboxCmd::Discard { .. }) => Some(("sandbox discard", "lead")),
        },
        Cmd::Workspace { cmd } => match cmd {
            None
            | Some(
                WorkspaceCmd::Gates { .. }
                | WorkspaceCmd::List { .. }
                | WorkspaceCmd::Inbox { .. }
                | WorkspaceCmd::Pins { .. }
                | WorkspaceCmd::Progress { .. }
                | WorkspaceCmd::Milestones { .. }
                | WorkspaceCmd::Inventory { .. }
                | WorkspaceCmd::Backlog { .. }
                | WorkspaceCmd::Reconcile { .. }
                | WorkspaceCmd::Report { .. }
                | WorkspaceCmd::Watch { .. },
            ) => None,
            Some(WorkspaceCmd::Retire { .. }) => Some(("workspace retire", "lead")),
            Some(WorkspaceCmd::Restore { .. }) => Some(("workspace restore", "lead")),
        },
    }
}
