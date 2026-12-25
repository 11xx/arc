use super::*;

/// Claim: every callable command, including a parent with an optional subcommand,
/// has one I/O classification. Rejects unclassified report forms; mixed read/write
/// commands belong to the writing list because a form can change state.
#[test]
fn every_leaf_command_has_an_io_classification() {
    const WRITING_COMMANDS: &[&str] = &[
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
        "claim",
        "stage",
        "snapshot",
        "keep",
        "resolve",
        "review",
        "publication",
        "gates pair",
        "gates raise",
        "gates init",
        "gates suspend",
        "gates admission cancel",
        "gates resume",
        "verify",
        "done",
        "rebase",
        "hold",
        "land",
        "debt",
        "audit",
        "close",
        "replica init",
        "replica pair",
        "replica import",
        "replica bundle import",
        "replica accept",
        "replica provisional resolve",
        "replica authority offer",
        "replica authority reclaim",
        "replica authority confirm-return",
        "fork begin",
        "fork adopt",
        "fork retire",
        "history withdraw",
        "history rewrite",
        "history rewrite sign",
        "history rewrite trailers",
        "candidate register",
        "candidate judge",
        "candidate retire",
        "candidate verify",
        "candidate select",
        "candidate promote",
        "context read",
        "context declare",
        "context capture",
        "checkpoint record",
        "run dispatch",
        "run bind",
        "run correction",
        "run end",
        "run cost retain",
        "run cost note",
        "policy write",
        "rounds limit",
        "rounds ladder import",
        "rounds guard",
        "rounds external verdict",
        "rounds finding",
        "rounds comment",
        "rounds reply",
        "rounds pass open",
        "rounds pass complete",
        "rounds pass abandon",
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
        "journal discussion",
        "journal feature-request",
        "journal todo",
        "journal handoff",
        "journal link-handoff",
        "journal plan",
        "journal conclusion",
        "journal decision",
        "journal memory",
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
            let ladder = cli
                .find_subcommand("rounds")
                .unwrap()
                .find_subcommand("ladder")
                .unwrap();
            for verb in ["import", "show"] {
                assert!(ladder.find_subcommand(verb).is_some(), "{verb}");
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn short_help_hides_global_identity_and_selectors_while_long_help_keeps_them() {
    const HIDDEN_IN_SHORT: &[&str] = &[
        "--actor",
        "--harness",
        "--session",
        "--session-link",
        "--model",
        "--on-behalf-of",
        "--role",
        "--change",
        "--sandbox",
        "--get",
        "--fields",
    ];
    std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(|| {
            let mut root = cli_command();
            let root_short = root.render_help().to_string();
            let root_long = root.render_long_help().to_string();
            assert!(
                root_long.len() <= 12_288,
                "root --help exceeds 12,288 bytes: {}",
                root_long.len()
            );
            assert!(
                root_short.contains("arc guide identity-options"),
                "root -h omits identity-options footer:\n{root_short}"
            );
            for flag in HIDDEN_IN_SHORT {
                assert!(
                    !root_short.contains(&format!("  {flag}")),
                    "root -h should hide {flag}:\n{root_short}"
                );
                assert!(
                    root_long.contains(&format!("  {flag}")),
                    "root --help must keep {flag}:\n{root_long}"
                );
            }

            let mut begin = root.find_subcommand_mut("begin").unwrap().clone();
            let begin_short = begin.render_help().to_string();
            let begin_long = begin.render_long_help().to_string();
            assert!(
                begin_short.contains("arc guide identity-options"),
                "begin -h omits identity-options footer:\n{begin_short}"
            );
            for flag in HIDDEN_IN_SHORT {
                assert!(
                    !begin_short.contains(&format!("  {flag}")),
                    "begin -h should hide {flag}:\n{begin_short}"
                );
                assert!(
                    begin_long.contains(&format!("  {flag}")),
                    "begin --help must keep {flag}:\n{begin_long}"
                );
            }

            let track_add_short = root
                .find_subcommand_mut("milestone")
                .unwrap()
                .find_subcommand_mut("track")
                .unwrap()
                .find_subcommand_mut("add")
                .unwrap()
                .render_help()
                .to_string();
            assert!(
                track_add_short.contains("--execution-role"),
                "milestone track add -h should keep --execution-role:\n{track_add_short}"
            );
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn usage_errors_strip_dash_tip_and_add_canonical_usage_and_suggestions() {
    std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(|| {
            let root = cli_command();

            let cases: &[(&[&str], &[&str], &[&str])] = &[
                (
                    &["begin", "--bogus"],
                    &[
                        "error: unexpected argument '--bogus' found",
                        "Usage: arc begin",
                        "Run `arc begin --help` or `arc guide`.",
                    ],
                    &["to pass '--bogus' as a value, use '-- --bogus'"],
                ),
                (
                    &["status", "--startup"],
                    &[
                        "error: unexpected argument '--startup' found",
                        "Usage: arc status",
                        "Run `arc status --help` or `arc guide`.",
                    ],
                    &["to pass '--startup' as a value, use '-- --startup'"],
                ),
                (
                    &["list", "--formt", "compact"],
                    &[
                        "error: unexpected argument '--formt' found",
                        "a similar argument exists: '--format'",
                        "Usage: arc list",
                        "Run `arc list --help` or `arc guide`.",
                    ],
                    &["use '-- --formt'"],
                ),
                (
                    &["journal", "not"],
                    &[
                        "error: unrecognized subcommand 'not'",
                        "a similar subcommand exists: 'note'",
                        "Usage: arc journal",
                        "Run `arc journal --help` or `arc guide`.",
                    ],
                    &[],
                ),
                (
                    &["dir"],
                    &[
                        "error: unrecognized subcommand 'dir'",
                        "it lives under another command: 'arc journal dir'",
                        "Usage: arc journal dir",
                        "Run `arc journal dir --help` or `arc guide`.",
                    ],
                    &[],
                ),
                (
                    &["begin"],
                    &[
                        "required arguments were not provided",
                        "<SLUG>",
                        "Usage: arc begin",
                        "Run `arc begin --help` or `arc guide`.",
                    ],
                    &[],
                ),
                (
                    &[
                        "keep",
                        "keeper",
                        "--kind",
                        "rejected",
                        "--body",
                        "x",
                        "--evidence",
                        "--at foo",
                    ],
                    &[
                        "error: unexpected argument '--at foo' found",
                        "attach it: '--evidence=--at foo'",
                        "Usage: arc keep",
                    ],
                    &["use '-- --at foo'"],
                ),
            ];

            for (argv, required, forbidden) in cases {
                let mut full = vec!["arc".to_string()];
                let args: Vec<String> = argv.iter().map(|s| (*s).to_string()).collect();
                full.extend(args.iter().cloned());
                let err = root.clone().try_get_matches_from(full).unwrap_err();
                assert_eq!(err.exit_code(), 2, "{argv:?}");
                let rendered = format_usage_error(&err, &args, &root)
                    .unwrap_or_else(|| panic!("expected rewritten error for {argv:?}"));
                for needle in *required {
                    assert!(
                        rendered.contains(needle),
                        "{argv:?}: missing {needle:?} in:\n{rendered}"
                    );
                }
                for needle in *forbidden {
                    assert!(
                        !rendered.contains(needle),
                        "{argv:?}: forbidden {needle:?} in:\n{rendered}"
                    );
                }
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn bare_command_groups_are_read_only_and_fit_thirty_line_maps() {
    const GROUPS: &[&str] = &[
        "replica",
        "replica bundle",
        "receipt",
        "slots",
        "fork",
        "history",
        "candidate",
        "context",
        "checkpoint",
        "run",
        "run cost",
        "rounds",
        "rounds ladder",
        "rounds external",
        "rounds pass",
        "policy",
        "forge",
        "sandbox",
        "ledger",
        "hooks",
        "instructions",
        "workspace",
        "journal",
    ];
    std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(|| {
            let mut root = cli_command();
            root.build();
            for group in GROUPS {
                assert!(
                    commands::READ_ONLY_COMMANDS.contains(group),
                    "{group} must be classified read-only"
                );
                let argv: Vec<&str> = std::iter::once("arc")
                    .chain(group.split_whitespace())
                    .collect();
                let matches = root
                    .clone()
                    .try_get_matches_from(argv)
                    .unwrap_or_else(|err| panic!("bare `arc {group}` failed: {err}"));
                let cli = Cli::from_arg_matches(&matches).unwrap();
                assert_eq!(bare_group_name(&cli.cmd.unwrap()), Some(*group));

                let map = render_group_map(group);
                assert!(
                    map.lines().count() <= 30,
                    "{group} map exceeds 30 lines ({}):\n{map}",
                    map.lines().count()
                );
                assert!(
                    map.ends_with(&format!("Run `arc {group} <command> -h` for usage.")),
                    "{group} map missing usage footer:\n{map}"
                );
                assert!(
                    !map.contains('\u{2014}') && !map.contains('\u{00b7}'),
                    "{group} map contains forbidden punctuation:\n{map}"
                );
                let mut subcmd = &root;
                for segment in group.split_whitespace() {
                    subcmd = subcmd.find_subcommand(segment).unwrap();
                }
                for child in subcmd
                    .get_subcommands()
                    .filter(|c| !c.is_hide_set() && c.get_name() != "help")
                {
                    let name = child.get_name();
                    assert!(
                        map.contains(name),
                        "{group} map omits subcommand {name}:\n{map}"
                    );
                }
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn global_json_selectors_refuse_streaming_and_unflagged_writes() {
    std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(|| {
            let root = cli_command();
            let err = root
                .clone()
                .try_get_matches_from(["arc", "resume", "--startup", "--get", "schema"])
                .unwrap_err();
            assert_eq!(err.exit_code(), 2);

            let watch = Cli::from_arg_matches(
                &root
                    .clone()
                    .try_get_matches_from(["arc", "watch", "--until", "ready", "--get", "schema"])
                    .unwrap(),
            )
            .unwrap();
            assert!(
                selector_refusal(&watch.cmd, watch.get.as_deref(), None, true, false)
                    .is_some_and(|msg| msg.contains("streaming"))
            );

            let write_no_json = Cli::from_arg_matches(
                &root
                    .clone()
                    .try_get_matches_from(["arc", "begin", "demo", "--get", "schema"])
                    .unwrap(),
            )
            .unwrap();
            assert!(selector_refusal(
                &write_no_json.cmd,
                write_no_json.get.as_deref(),
                None,
                false,
                false
            )
            .is_some_and(|msg| msg.contains("pass --json")));

            let bare_group = Cli::from_arg_matches(
                &root
                    .clone()
                    .try_get_matches_from(["arc", "journal", "--get", "schema"])
                    .unwrap(),
            )
            .unwrap();
            assert!(selector_refusal(
                &bare_group.cmd,
                bare_group.get.as_deref(),
                None,
                true,
                false
            )
            .is_some_and(|msg| msg.contains("pass --json")));

            let status = Cli::from_arg_matches(
                &root
                    .clone()
                    .try_get_matches_from(["arc", "status", "--fields", "schema,change_id"])
                    .unwrap(),
            )
            .unwrap();
            assert!(is_json_by_default(&status.cmd));
            assert_eq!(
                selector_refusal(&status.cmd, None, status.fields.as_deref(), true, false),
                None
            );
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn gates_init_and_run_cost_note_are_not_read_only() {
    assert!(!commands::READ_ONLY_COMMANDS.contains(&"gates init"));
    assert!(!commands::READ_ONLY_COMMANDS.contains(&"run cost note"));
    assert!(!commands::SHARED_READ_COMMANDS.contains(&"run cost note"));
}

#[test]
fn role_refusal_blocks_lead_and_reviewer_only_mutations() {
    std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(|| {
            let root = cli_command();
            let parse = |argv: &[&str]| {
                let mut full = vec!["arc"];
                full.extend_from_slice(argv);
                let matches = root
                    .clone()
                    .try_get_matches_from(full)
                    .unwrap_or_else(|err| panic!("failed to parse {argv:?}: {err}"));
                Cli::from_arg_matches(&matches).unwrap().cmd.unwrap()
            };

            let lead_only: &[(&[&str], &str)] = &[
                (
                    &["policy", "write", "--body-file", "p.toml"],
                    "policy write",
                ),
                (&["gates", "init"], "gates init"),
                (&["gates", "raise", "unit", "--reason", "r"], "gates raise"),
                (
                    &["gates", "suspend", "--for", "1h", "--reason", "r"],
                    "gates suspend",
                ),
                (
                    &["rounds", "ladder", "import", "ladder.json"],
                    "rounds ladder import",
                ),
                (
                    &["history", "withdraw", "ev", "--reason", "r"],
                    "history withdraw",
                ),
                (
                    &["history", "rewrite", "--map", "m.json", "--reason", "r"],
                    "history rewrite",
                ),
                (
                    &[
                        "candidate",
                        "select",
                        "--chosen",
                        "cand",
                        "--into",
                        "master",
                        "--target",
                        "master",
                        "--evaluation",
                        "ev",
                        "--rationale",
                        "r",
                    ],
                    "candidate select",
                ),
                (&["candidate", "promote", "sel"], "candidate promote"),
                (
                    &["candidate", "judge", "cand", "--rejected", "--reason", "r"],
                    "candidate judge",
                ),
                (&["candidate", "retire", "cand"], "candidate retire"),
                (&["replica", "init", "node"], "replica init"),
                (
                    &[
                        "run",
                        "bind",
                        "ev",
                        "--executor-harness",
                        "pi",
                        "--executor-session",
                        "sess",
                    ],
                    "run bind",
                ),
                (&["run", "end", "ev", "--outcome", "completed"], "run end"),
                (&["checkpoint", "record", "cp"], "checkpoint record"),
                (&["hooks", "install"], "hooks install"),
                (&["hooks", "uninstall"], "hooks uninstall"),
                (
                    &["workspace", "retire", "proj", "--reason", "gone"],
                    "workspace retire",
                ),
                (
                    &["workspace", "restore", "proj", "--reason", "back"],
                    "workspace restore",
                ),
            ];
            for (argv, name) in lead_only {
                let cmd = parse(argv);
                assert_eq!(
                    role_refusal(ExecutionRole::Implementer, &cmd, &[]),
                    Some((*name, "lead")),
                    "implementer must be refused on {argv:?}"
                );
                assert_eq!(
                    role_refusal(ExecutionRole::Reviewer, &cmd, &[]),
                    Some((*name, "lead")),
                    "reviewer must be refused on {argv:?}"
                );
                assert_eq!(
                    role_refusal(ExecutionRole::Lead, &cmd, &[]),
                    None,
                    "lead must be allowed on {argv:?}"
                );
            }

            let reviewer_or_lead: &[(&[&str], &str)] = &[
                (
                    &["rounds", "finding", "chg", "--summary", "s"],
                    "rounds finding",
                ),
                (
                    &["rounds", "comment", "chg", "--body", "b"],
                    "rounds comment",
                ),
                (
                    &["rounds", "reply", "chg", "ev", "--body", "b"],
                    "rounds reply",
                ),
                (
                    &["rounds", "pass", "open", "--member", "m"],
                    "rounds pass open",
                ),
                (&["rounds", "pass", "complete", "p"], "rounds pass complete"),
                (
                    &["rounds", "pass", "abandon", "p", "--reason", "r"],
                    "rounds pass abandon",
                ),
            ];
            for (argv, name) in reviewer_or_lead {
                let cmd = parse(argv);
                assert_eq!(
                    role_refusal(ExecutionRole::Implementer, &cmd, &[]),
                    Some((*name, "reviewer or lead")),
                    "implementer must be refused on {argv:?}"
                );
                assert_eq!(
                    role_refusal(ExecutionRole::Reviewer, &cmd, &[]),
                    None,
                    "reviewer must be allowed on {argv:?}"
                );
                assert_eq!(
                    role_refusal(ExecutionRole::Lead, &cmd, &[]),
                    None,
                    "lead must be allowed on {argv:?}"
                );
            }

            for allowed in [
                &["policy", "show"][..],
                &["policy", "path"][..],
                &["rounds", "pass", "list"][..],
                &["rounds", "external"][..],
                &["review", "chg"][..],
                &["list", "--debt"][..],
            ] {
                let cmd = parse(allowed);
                for role in [
                    ExecutionRole::Implementer,
                    ExecutionRole::Reviewer,
                    ExecutionRole::Lead,
                ] {
                    assert_eq!(
                        role_refusal(role, &cmd, &[]),
                        None,
                        "{role:?} must be allowed on {allowed:?}"
                    );
                }
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn review_provisional_requires_verdict() {
    std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(|| {
            let root = cli_command();
            let err = root
                .clone()
                .try_get_matches_from(["arc", "review", "chg", "--provisional", "unproven"])
                .unwrap_err();
            assert_eq!(err.exit_code(), 2);
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn usage_error_redirects_nested_subcommand_after_global_flags() {
    std::thread::Builder::new()
        .stack_size(16 << 20)
        .spawn(|| {
            let root = cli_command();
            let args = vec![
                "--actor".to_string(),
                "alice".to_string(),
                "dir".to_string(),
            ];
            let mut full = vec!["arc".to_string()];
            full.extend(args.iter().cloned());
            let err = root.clone().try_get_matches_from(full).unwrap_err();
            assert_eq!(err.exit_code(), 2);
            let rendered = format_usage_error(&err, &args, &root)
                .expect("expected rewritten redirect for nested subcommand after global flags");
            assert!(
                rendered.contains("unrecognized subcommand 'dir'")
                    && rendered.contains("it lives under another command: 'arc journal dir'"),
                "{rendered}"
            );
        })
        .unwrap()
        .join()
        .unwrap();
}
