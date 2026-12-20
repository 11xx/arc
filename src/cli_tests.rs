use super::*;

/// Claim: every callable command, including a parent with an optional subcommand,
/// has one I/O classification. Rejects unclassified report forms; mixed read/write
/// commands belong to the writing list because a form can change state.
#[test]
fn every_leaf_command_has_an_io_classification() {
    const WRITING_COMMANDS: &[&str] = &[
        "accept",
        "slots release",
        "slots recover",
        "slots warm",
        "begin",
        "roles",
        "brief",
        "changelog",
        "message",
        "take",
        "metadata",
        "iterating",
        "guard-decision",
        "review-rounds",
        "import",
        "claim",
        "release-claim",
        "stage",
        "squash",
        "snapshot",
        "keep",
        "comment",
        "finding",
        "reply",
        "resolve",
        "review",
        "external verdict",
        "publication",
        "gates pair",
        "gates raise",
        "gates suspend",
        "gates admission cancel",
        "gates resume",
        "verify",
        "done",
        "rebase",
        "rescue",
        "hold",
        "release-hold",
        "integrate",
        "land",
        "debt",
        "audit",
        "close",
        "replica init",
        "replica pair",
        "replica import",
        "replica provisional resolve",
        "replica authority offer",
        "replica authority reclaim",
        "replica authority confirm-return",
        "fork begin",
        "fork adopt",
        "fork retire",
        "history withdraw",
        "history rewrite",
        "rewrite sign",
        "rewrite trailers",
        "candidate register",
        "candidate judge",
        "candidate retire",
        "candidate verify",
        "candidate select",
        "candidate promote",
        "context read",
        "context declare",
        "context capture",
        "pass open",
        "checkpoint record",
        "pass complete",
        "pass abandon",
        "run dispatch",
        "run bind",
        "run correction",
        "run end",
        "cost retain",
        "policy write",
        "review-ladder import",
        "forge observe",
        "forge ingest",
        "forge declare",
        "forge link",
        "forge checks",
        "forge pr-state",
        "sandbox clone",
        "sandbox discard",
        "workspace retire",
        "workspace restore",
        "hooks install",
        "hooks uninstall",
        "hook-run",
        "fr",
        "feedback",
        "progress start",
        "progress add",
        "progress rename",
        "progress move",
        "progress drop",
        "progress done",
        "progress reopen",
        "progress link",
        "progress unlink",
        "progress proof",
        "progress source",
        "progress unsource",
        "progress waves add",
        "progress waves rename",
        "progress waves move",
        "progress waves remove",
        "progress wave",
        "progress unwave",
        "progress depend",
        "progress undepend",
        "progress wait",
        "progress unwait",
        "progress split",
        "progress transfer",
        "progress relate",
        "progress unrelate",
        "progress retire",
        "milestone start",
        "milestone wave add",
        "milestone wave rename",
        "milestone wave move",
        "milestone wave remove",
        "milestone track add",
        "milestone track role",
        "milestone track move",
        "milestone track remove",
        "milestone defer",
        "milestone checkpoint",
        "milestone close",
        "journal bind",
        "journal spool",
        "journal note",
        "journal feature-request",
        "journal todo",
        "journal handoff",
        "journal link-handoff",
        "journal plan",
        "journal conclusion",
        "journal decision",
        "journal incident",
        "journal memory",
        "journal later",
        "journal review",
        "journal feedback",
        "journal log",
        "journal source-attach",
        "journal position",
        "journal evidence",
        "journal verified",
        "journal pin",
        "journal unpin",
        "journal published",
        "journal question",
        "journal checkpoint",
        "journal answer",
        "journal suggest",
        "journal delivered",
        "journal correct",
        "journal retract",
        "journal reattribute",
        "journal rebind",
        "journal lane open",
        "journal lane renew",
        "journal lane close",
        "journal workbench",
        "journal workbench link",
        "journal workbench close",
        "journal workbench adopt",
        "journal consume",
        "journal reopen",
        "journal park",
        "journal unpark",
        "journal transition",
        "journal promote",
        "journal archive",
        "journal unarchive",
        "journal relocate",
        "journal redact",
        "journal import",
    ];
    fn leaves(command: &clap::Command, prefix: &str, out: &mut Vec<String>) {
        for child in command.get_subcommands() {
            let path = if prefix.is_empty() {
                child.get_name().to_string()
            } else {
                format!("{prefix} {}", child.get_name())
            };
            if child.has_subcommands() {
                if !child.is_subcommand_required_set() {
                    out.push(path.clone());
                }
                leaves(child, &path, out);
            } else {
                out.push(path);
            }
        }
    }
    std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(|| {
            let mut paths = Vec::new();
            leaves(&Cli::command(), "", &mut paths);
            let read = commands::READ_ONLY_COMMANDS;
            let unclassified: Vec<_> = paths
                .iter()
                .filter(|path| {
                    !read.contains(&path.as_str()) && !WRITING_COMMANDS.contains(&path.as_str())
                })
                .collect();
            assert!(
                unclassified.is_empty(),
                "unclassified leaves: {unclassified:?}"
            );
            for name in read.iter().chain(WRITING_COMMANDS) {
                assert_eq!(
                    paths.iter().filter(|path| path.as_str() == *name).count(),
                    1,
                    "{name} must name one leaf"
                );
                assert_ne!(
                    read.contains(name),
                    WRITING_COMMANDS.contains(name),
                    "{name} must have exactly one classification"
                );
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn journal_questions_and_answer_help_document_wait_reporting() {
    std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(|| {
            let mut root = Cli::command();
            let journal = root.find_subcommand_mut("journal").unwrap();
            let questions_help = journal
                .find_subcommand_mut("questions")
                .unwrap()
                .render_long_help()
                .to_string();
            assert!(
                questions_help.contains("waited_by")
                    && questions_help.contains("waited on by:")
                    && questions_help.contains("--handle")
                    && questions_help.contains("suggestion_summary")
                    && questions_help.contains("--html")
                    && questions_help.contains("--out")
                    && questions_help.contains("--fragment")
                    && questions_help.contains("--strip-private")
                    && questions_help.contains("--keep-private"),
                "journal questions --help must document waited_by, handle ballots, and HTML rendering:\n{questions_help}"
            );
            let answer_help = journal
                .find_subcommand_mut("answer")
                .unwrap()
                .render_long_help()
                .to_string();
            assert!(
                answer_help.contains("no longer waits on")
                    && answer_help.contains("derived post-answer")
                    && answer_help.contains("--handle")
                    && answer_help.contains("--batch")
                    && answer_help.contains("--on-behalf-of")
                    && answer_help.contains(
                        "validated as a whole, applied in slot order, safe to re-run"
                    ),
                "journal answer --help must document wait release and batch answering:\n{answer_help}"
            );
            assert!(
                !answer_help.to_ascii_lowercase().contains("atomic"),
                "journal answer --help must not claim atomicity:\n{answer_help}"
            );
            let delivered_help = journal
                .find_subcommand_mut("delivered")
                .unwrap()
                .render_long_help()
                .to_string();
            assert!(
                delivered_help.contains("numbered ballot in first-delivery order"),
                "journal delivered --help must document handle ballot grouping:\n{delivered_help}"
            );
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn review_and_audit_direct_readers_to_the_target_ladder() {
    std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(|| {
            let mut cli = Cli::command();
            for name in ["review", "audit"] {
                let help = cli
                    .find_subcommand_mut(name)
                    .unwrap()
                    .render_long_help()
                    .to_string();
                assert!(
                    help.contains("ladder") && help.contains("arc guide debt-clearance"),
                    "{name}: {help}"
                );
            }
            let ladder = cli.find_subcommand("review-ladder").unwrap();
            for verb in ["import", "show"] {
                assert!(ladder.find_subcommand(verb).is_some(), "{verb}");
            }
        })
        .unwrap()
        .join()
        .unwrap();
}
