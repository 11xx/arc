//! Built-in capability map and compiled workflow guide.
//!
//! `arc` with no arguments prints [`MAP`], which fits inside 80 lines and
//! 6,144 UTF-8 bytes. Topic bodies live under `src/guide/topics/*.md` and are
//! embedded at compile time through [`index`], each bounded to 16,384 bytes.

mod index;

use index::{families, family_title, topic_routes, topics};

pub const MAP: &str = r#"arc keeps the shared account of agentic work over plain Git: what is in progress,
what was decided, what remains, and what is safe to integrate. Git owns content,
branches and history; arc owns changes, patchsets, the journal, findings, verdicts,
gate evidence and guarded integration.

This map is complete in under 80 lines: read all of it. Depth comes one topic at a
time. `arc guide` lists the topics; `arc <command> --help` is a command's full contract.

SAY WHO YOU ARE
  eval "$(arc env)"              before writing, in every shell
  Leave out any value nobody established. Details: arc guide identity

FIND YOUR BEARINGS
  arc catchup [CHANGE]           project view (+ worktree hint), or 4-part change summary
  arc catchup --startup          bounded arc-startup/1 (--session, --journal, --here); onboarding: arc guide orient
  arc journal bind [<dir>]       create a journal project outside Git
  arc workspace backlog --here   above several projects
  arc journal open               work waiting for a session
  arc claim <change> --take      take over a stale claim; --release releases a claim
  arc journal show <file.md>     known artifact, live then archived; --global for operator
  arc journal dir                only when a path itself is needed

RUN A CHANGE
  arc begin <slug>               open it
  arc brief <change>             record what it must do, then edit and commit
  arc snapshot                   record the patchset; --squash -m squashes first
  arc gates [measure|compare|pair]  costs, measurements, receipts and paired runs
  arc verify --all               run the gates and record the evidence
  arc check                      preflight integration
  arc land                       queue mode; --together lands atomically by flag
  arc close <change> --abandoned   stop without landing
  Readiness is computed, not declared: nothing marks a change ready.

REVIEW
  Read the diff and record your verdict with arc review. If you contributed, or
  policy refuses your approval, record arc debt instead. Ask for an independent
  reviewer only when policy or someone requires one.
  Under forbid_self_approval a dangerous path needs somebody else's verdict, or
  a debt that stays owed.
  Approval binds its patchset. An identical replay can carry it.
  Gates must cover the tree that will ship. See arc guide repair.
  Owed reviews: arc list --debt [--packet], arc status --line. Use arc audit --actor.
  Findings: arc findings <change> (--audit after integration); arc resolve disposes.
  A read-only reviewer's reading: arc receipt template, then --receipt.
  arc rounds                     limits, ladder, guard, external, notes, passes

WORK BESIDE OTHERS
  arc claim takes work. Each writer uses its own branch or worktree.
  Snapshots attribute completed bound executor work; `arc guide debt-review`
  defines the evidence. Override with --contributors, --solo or --on-behalf-of.
  arc roles records planners and orchestrators.
  ARC_ROLE (implementer|reviewer|lead) bounds a delegated run; lead integrates.

KEEP WHAT YOU LEARN
  arc keep                       a checked premise or rejected approach, as it arises
  arc journal todo, arc fr       separate work; `arc journal note --kind discussion` opens a discussion; arc feedback <project>
  arc journal memory             project facts; --global for operator practices
  arc journal workbench <slug>   working material for later sessions; cache dirs are rebuildable
  arc coordinate                 assignments, leases and dependencies in one scope
  arc progress, arc milestone    series and multi-track milestones, on request

END A SESSION
  arc journal handoff <topic> --derive   for unfinished work
  arc journal conclusion <topic>         for a completed outcome
  arc checkpoint record <name>           a revision handed over for testing
  Release your claims when you stop.

GO DEEPER
  arc guide                      every topic and command contract
  arc guide <topic>              one topic
  arc guide --search "TEXT"      literal, case-insensitive search
  arc guide --all                the full workflow depth
  arc <command> --help           the full contract; -h is its summary
  arc --help                     every root command
  arc instructions git           contribution rules for Git
  Topics: overview identity workspace orient sandbox questions change delivery
  replicas journal ending profiles forge debt repair contributions
  rewrites history candidates context rules cost probes cleanup exit-codes files
  gates gates-together base-passes slots progress milestones schemas boundaries
"#;

pub fn print() {
    print!("{MAP}");
}

/// Instruction routes follow already-established blockers and never affect readiness.
pub(crate) fn blocker_pointers(blockers: &[crate::blockers::Blocker]) -> String {
    use crate::blockers::Blocker;
    let mut topics = Vec::new();
    for blocker in blockers {
        let topic = match blocker {
            Blocker::IntegrationMode => "replicas",
            Blocker::NeedsRebase | Blocker::ReservedIdentity => "change-integration",
            Blocker::LandingPending | Blocker::LandsWith => "change-landing",
            Blocker::MergedTreeUnevaluated | Blocker::GatesNotGreen => "rules-evidence",
            Blocker::BlockingFindings => "repair",
            Blocker::NoValidApproval => "debt",
            Blocker::AcceptanceProbesNotGreen
            | Blocker::SiblingsUnchanged
            | Blocker::SiblingsExcluded => "probes",
            Blocker::ItemsUnproved => "progress",
            Blocker::Closed
            | Blocker::BranchMissing
            | Blocker::TargetUnreadable
            | Blocker::ForkBranch
            | Blocker::Iterating
            | Blocker::BlockedByChanges
            | Blocker::HoldActive => "change",
        };
        if !topics.contains(&topic) {
            topics.push(topic);
        }
    }
    if topics.is_empty() {
        return String::new();
    }
    format!(
        "Read: {}\n",
        topics
            .iter()
            .map(|topic| format!("arc guide {topic}"))
            .collect::<Vec<_>>()
            .join("; ")
    )
}

fn read_only_commands() -> String {
    let mut lines: Vec<String> = Vec::new();
    for name in crate::commands::READ_ONLY_COMMANDS {
        match lines.last_mut() {
            Some(line) if line.len() + 2 + name.len() <= 76 => {
                line.push_str("  ");
                line.push_str(name);
            }
            _ => lines.push(format!("    {name}")),
        }
    }
    lines.join("\n")
}

const TOPIC_LIMIT: usize = 16_384;

fn instruction_commands(mut command: clap::Command, path: &str, out: &mut Vec<(String, String)>) {
    command = command.mut_args(|arg| arg.hide_env_values(true));
    command.build();
    for child in command.get_subcommands_mut() {
        *child = child.clone().mut_args(|arg| arg.hide_env_values(true));
    }
    out.push((
        format!("{path} --help"),
        command.clone().render_long_help().to_string(),
    ));
    for child in command
        .get_subcommands()
        .filter(|child| child.get_name() != "help")
    {
        instruction_commands(child.clone(), &format!("{path} {}", child.get_name()), out);
    }
}

/// Reserve topic routes and hyphen-joined command paths, including aliases.
pub(crate) fn reserved_topic(name: &str) -> bool {
    static RESERVED: std::sync::OnceLock<std::collections::BTreeSet<String>> =
        std::sync::OnceLock::new();
    RESERVED
        .get_or_init(|| {
            let topics = topics(&read_only_commands());
            let mut names: std::collections::BTreeSet<String> = topics
                .iter()
                .flat_map(|topic| [topic.name.to_string(), topic.family.to_string()])
                .collect();
            fn commands(
                command: &clap::Command,
                prefix: &str,
                names: &mut std::collections::BTreeSet<String>,
            ) {
                for child in command.get_subcommands() {
                    for name in std::iter::once(child.get_name()).chain(child.get_all_aliases()) {
                        let route = if prefix.is_empty() {
                            name.to_string()
                        } else {
                            format!("{prefix}-{name}")
                        };
                        names.insert(route.clone());
                        commands(child, &route, names);
                    }
                }
            }
            let mut command = crate::cli_command();
            command.build();
            commands(&command, "", &mut names);
            names
        })
        .contains(name)
}

fn runtime_notice(topic: &crate::journal::guide_topics::GuideTopic) -> String {
    if topic.body.len() > TOPIC_LIMIT {
        format!(
            "; size notice: {} UTF-8 bytes exceeds the {TOPIC_LIMIT}-byte built-in topic ceiling",
            topic.body.len()
        )
    } else {
        String::new()
    }
}

fn print_runtime(topic: &crate::journal::guide_topics::GuideTopic) {
    let owner = if topic.scope == "project" {
        "Project's"
    } else {
        "Operator's"
    };
    println!(
        "{owner} text (not arc's contract): arc guide {}",
        topic.name
    );
    println!("Artifact: {}", topic.file);
    println!(
        "Last edit: {}{}\n",
        topic.age(chrono::Utc::now()),
        runtime_notice(topic)
    );
    print!("{}", topic.body);
}

/// Every command repeats the shared options, so their rows are not search results.
const SHARED_OPTION_POINTER: &str = "see `arc guide identity-options`";

fn context(text: &str, needle: &str) -> Option<String> {
    let folded = text.to_lowercase();
    let offset = folded.find(needle)?;
    let line = folded[..offset]
        .bytes()
        .filter(|byte| *byte == b'\n')
        .count();
    let compact = text
        .lines()
        .skip(line)
        .take(3)
        .flat_map(str::split_whitespace)
        .collect::<Vec<_>>()
        .join(" ");
    let mut chars = compact.chars();
    let mut snippet: String = chars.by_ref().take(140).collect();
    if chars.next().is_some() {
        snippet.push('…');
    }
    Some(snippet)
}

/// Rank actual routes only. Bound the spelling comparison and the number
/// of hints, and break ties by name independent of journal load order.
fn topic_suggestions<'a>(name: &str, names: impl Iterator<Item = &'a str>) -> String {
    if !(2..=64).contains(&name.len()) {
        return String::new();
    }
    let name = name.to_ascii_lowercase();
    let audit = strsim::osa_distance(&name, "audit") <= 1;
    let mut matches = std::collections::BTreeSet::new();
    for candidate in names.filter(|candidate| candidate.len() <= 64) {
        let rank = match candidate {
            "debt-recovery" if audit => 0,
            "debt-review" if audit => 1,
            _ if candidate.split('-').any(|word| word == name) => 2,
            _ if candidate.len().abs_diff(name.len()) <= 2 => {
                let distance = strsim::osa_distance(&name, candidate);
                if distance > 2 || (distance == 2 && name.len() < 5) {
                    continue;
                }
                distance
            }
            _ => continue,
        };
        matches.insert((rank, candidate));
        if matches.len() > 3 {
            matches.pop_last();
        }
    }
    matches
        .into_iter()
        .map(|(_, topic)| format!("\n  arc guide {topic}"))
        .collect()
}

pub fn show(
    topic: Option<&str>,
    all: bool,
    search: Option<&str>,
    command: clap::Command,
) -> anyhow::Result<()> {
    let topics = topics(&read_only_commands());
    if all {
        for (i, topic) in topics.iter().enumerate() {
            if i > 0 {
                println!();
            }
            print!("{}", topic.text);
        }
        for topic in crate::journal::guide_topics::load(&std::env::current_dir()?) {
            println!();
            print_runtime(&topic);
        }
        return Ok(());
    }
    let routes = topic_routes(&topics);
    if let Some(search) = search {
        anyhow::ensure!(
            !search.is_empty(),
            "search text must not be empty; use `arc guide` for the index"
        );
        let needle = search.to_lowercase();
        let mut routes = routes;
        instruction_commands(command, "arc", &mut routes);
        let mut found = false;
        for (route, body) in routes {
            let body: String = body
                .lines()
                .filter(|line| !line.contains(SHARED_OPTION_POINTER))
                .fold(String::new(), |text, line| text + line + "\n");
            if let Some(context) = context(&body, &needle) {
                println!("{route}: {context}");
                found = true;
            }
        }
        for topic in crate::journal::guide_topics::load(&std::env::current_dir()?) {
            let text = format!("{}\n{}\n{}", topic.name, topic.title, topic.body);
            if let Some(context) = context(&text, &needle) {
                println!(
                    "arc guide {} [{}; {}]: {context}",
                    topic.name, topic.scope, topic.file
                );
                found = true;
            }
        }
        if !found {
            println!("No instruction matches; use `arc guide` for the index.");
        }
        return Ok(());
    }
    if let Some(name) = topic {
        if let Some((_, body)) = routes
            .iter()
            .find(|(route, _)| route == &format!("arc guide {name}"))
        {
            anyhow::ensure!(
                body.len() <= TOPIC_LIMIT,
                "compiled topic exceeds its byte budget"
            );
            print!("{body}");
            return Ok(());
        }
        let runtime = crate::journal::guide_topics::load(&std::env::current_dir()?);
        if let Some(topic) = runtime.iter().find(|topic| topic.name == name) {
            print_runtime(topic);
            return Ok(());
        }
        let names = routes
            .iter()
            .filter_map(|(route, _)| route.strip_prefix("arc guide "))
            .chain(runtime.iter().map(|topic| topic.name.as_str()));
        let suggestions = topic_suggestions(name, names);
        anyhow::bail!("unknown guide topic {name:?}; use `arc guide` for the index{suggestions}");
    }
    println!("Workflow topics:");
    let width = topics
        .iter()
        .map(|topic| topic.name.len())
        .max()
        .unwrap_or(0)
        + 2;
    for family in families(&topics) {
        let standalone = topics.iter().any(|topic| topic.name == family);
        if !standalone {
            println!("  arc guide {family:<width$}  {}", family_title(family));
        }
        for topic in topics.iter().filter(|topic| topic.family == family) {
            if standalone {
                println!("  arc guide {:<width$}  {}", topic.name, topic.title);
            } else {
                println!(
                    "    arc guide {:<child$}  {}",
                    topic.name,
                    topic.title,
                    child = width - 2
                );
            }
        }
    }
    println!("\nBy task:");
    println!("  Record a patchset       arc snapshot --help");
    println!("  Preflight integration   arc check --help");
    println!("  Claim work              arc claim --help");
    println!("  Project records         arc journal --help");
    println!("  Review owed             arc list --debt --help, arc debt --help, arc audit --help");
    println!("  Read findings           arc findings --help");
    println!("  Contribution rules      arc instructions git");
    println!("\nEverything at once: arc guide --all");
    println!("Literal search:     arc guide --search TEXT");
    println!("\nCommand contracts:");
    let mut routes = Vec::new();
    instruction_commands(command, "arc", &mut routes);
    for (route, _) in routes {
        println!("  {route}");
    }
    let runtime = crate::journal::guide_topics::load(&std::env::current_dir()?);
    if !runtime.is_empty() {
        println!("\nRun-time topics (operator and project text, not arc's contract):");
        let now = chrono::Utc::now();
        for topic in runtime {
            println!(
                "  arc guide {} [{}]  {} (last edit: {}){}",
                topic.name,
                topic.scope,
                topic.title,
                topic.age(now),
                runtime_notice(&topic)
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod topic_tests {
    use super::*;
    use std::collections::BTreeSet;

    /// Every compiled topic has a unique name, non-empty body, fits the
    /// 16,384-byte ceiling, and belongs to a family indexed in `MAP`.
    #[test]
    fn compiled_topics_are_unique_nonempty_and_obey_budgets() {
        assert!(
            MAP.lines().count() <= 80,
            "MAP lines: {}",
            MAP.lines().count()
        );
        assert!(MAP.len() <= 6_144, "MAP bytes: {}", MAP.len());
        let topics = topics(&read_only_commands());
        let mut seen = BTreeSet::new();
        for topic in &topics {
            assert!(seen.insert(topic.name), "duplicate topic {}", topic.name);
            assert!(!topic.text.trim().is_empty(), "empty topic {}", topic.name);
            assert!(
                !topic.text.contains("{READ_ONLY_COMMANDS}"),
                "unexpanded placeholder in {}",
                topic.name
            );
        }
        for (route, body) in topic_routes(&topics) {
            assert!(body.len() <= TOPIC_LIMIT, "{route}: {} bytes", body.len());
        }
        for family in families(&topics) {
            assert!(
                MAP.split_whitespace().any(|word| word == family),
                "map omits {family}"
            );
        }
    }
}

#[cfg(test)]
mod route_tests {
    use super::*;
    use clap::error::ErrorKind;
    use std::collections::BTreeSet;

    fn instruction_stack(work: impl FnOnce() + Send + 'static) {
        std::thread::Builder::new()
            .stack_size(16 << 20)
            .spawn(work)
            .unwrap()
            .join()
            .unwrap();
    }

    fn command_routes(command: &clap::Command, path: &str, paths: &mut BTreeSet<String>) {
        paths.insert(format!("{path} --help"));
        for child in command
            .get_subcommands()
            .filter(|child| child.get_name() != "help")
        {
            command_routes(child, &format!("{path} {}", child.get_name()), paths);
        }
    }

    /// Every operation has an indexed help route; parsing help proves reachability without executing it.
    #[test]
    fn command_index_reaches_every_leaf_without_dispatch() {
        instruction_stack(|| {
            let mut command = crate::cli_command();
            command.build();
            let mut expected = BTreeSet::new();
            command_routes(&command, "arc", &mut expected);
            let mut rendered = Vec::new();
            instruction_commands(command.clone(), "arc", &mut rendered);
            let actual: BTreeSet<_> = rendered.iter().map(|(route, _)| route.clone()).collect();
            assert!(expected.len() > 200);
            assert_eq!(actual, expected);
            for (route, _) in rendered {
                let error = command
                    .clone()
                    .try_get_matches_from(route.split_whitespace())
                    .unwrap_err();
                assert_eq!(error.kind(), ErrorKind::DisplayHelp, "{route}: {error}");
            }
        });
    }

    /// A printed command or topic typo must fail in the command tree before any mutation can run.
    #[test]
    fn printed_instruction_routes_resolve_in_the_command_tree() {
        instruction_stack(|| {
            let mut command = crate::cli_command();
            command.build();
            let topics = topics(&read_only_commands());
            let mut surfaces = topic_routes(&topics);
            surfaces.push(("map".into(), MAP.into()));
            surfaces.push((
                "blocker pointers".into(),
                blocker_pointers(&crate::blockers::PRIORITY),
            ));
            instruction_commands(command.clone(), "arc", &mut surfaces);
            let topic_names: BTreeSet<_> = topic_routes(&topics)
                .into_iter()
                .map(|(route, _)| route.trim_start_matches("arc guide ").to_owned())
                .collect();
            fn flags(command: &clap::Command, names: &mut BTreeSet<String>) {
                for arg in command.get_arguments() {
                    if let Some(long) = arg.get_long() {
                        names.insert(long.to_string());
                    }
                    if let Some(aliases) = arg.get_visible_aliases() {
                        names.extend(aliases.iter().map(|name| name.to_string()));
                    }
                }
                for child in command
                    .get_subcommands()
                    .filter(|child| child.get_name() != "help")
                {
                    flags(child, names);
                }
            }
            let mut flag_names = BTreeSet::new();
            flags(&command, &mut flag_names);
            let mut checked = 0;
            let mut gaps = Vec::new();
            for (home, body) in &surfaces {
                let spans = body
                    .split('`')
                    .skip(1)
                    .step_by(2)
                    .filter_map(|code| code.trim().strip_prefix("arc "));
                let rows = body
                    .lines()
                    .filter_map(|line| line.trim().strip_prefix("arc "))
                    .filter(|tail| {
                        tail.split_whitespace().next().is_some_and(|word| {
                            command.find_subcommand(word).is_some() || word.starts_with(['<', '-'])
                        })
                    })
                    .map(|tail| tail.split("  ").next().unwrap_or(tail));
                for tail in spans.chain(rows) {
                    let compact = tail.split_whitespace().collect::<Vec<_>>().join(" ");
                    if let Err(reason) = validate_command(&command, &compact, &topic_names) {
                        gaps.push(format!("{home}: `arc {compact}`: {reason}"));
                    }
                    checked += 1;
                }
                for tail in body.split("--").skip(1) {
                    let flag: String = tail
                        .chars()
                        .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '-')
                        .collect();
                    if !flag.is_empty()
                        && flag
                            .chars()
                            .next()
                            .is_some_and(|ch| ch.is_ascii_alphabetic())
                        && !flag_names.contains(&flag)
                        // Git and tapes options and the schematic --flag placeholder have separate namespaces.
                        && ![
                            "flag",
                            "continue",
                            "recurse-submodules",
                            "no-checkout",
                            "onto",
                            "latest",
                            "notes",
                            "abort",
                            "ff-only",
                            "batch-command",
                            "git-common-dir",
                            "no-renames",
                            "numstat",
                            "delegates",
                        ]
                        .contains(&flag.as_str())
                    {
                        gaps.push(format!("{home}: unknown flag --{flag}"));
                    }
                }
                for tail in body.split("arc guide ").skip(1) {
                    // A gap of further spaces ends a route and starts its description.
                    if tail.starts_with(' ') {
                        continue;
                    }
                    let name = tail
                        .split_whitespace()
                        .next()
                        .unwrap_or("")
                        .trim_end_matches(['`', '.', ',', ';', ')', ':']);
                    if name.starts_with(['<', '-', '(', '[']) || name.is_empty() {
                        continue;
                    }
                    assert!(topic_names.contains(name), "{home}: unknown topic {name}");
                }
            }
            assert!(checked > 300, "only {checked} command examples checked");
            assert!(gaps.is_empty(), "{}", gaps.join("\n"));
        });
    }

    fn validate_command(
        command: &clap::Command,
        tail: &str,
        topics: &BTreeSet<String>,
    ) -> Result<(), String> {
        let mut current = command;
        let mut words = tail.split_whitespace().peekable();
        let mut path = vec!["arc"];
        while let Some(word) = words.next() {
            let word = word.trim_matches(['[', ']', ',', '`']);
            if word == "--help" || word == "-h" {
                return Ok(());
            }
            if word == "<kind>" && current.get_name() == "journal" {
                current = current.find_subcommand("note").unwrap();
                path.push("note");
                continue;
            }
            if word.starts_with('<')
                || word.starts_with('"')
                || word.starts_with('\'')
                || word == "..."
            {
                continue;
            }
            if let Some(child) = current.find_subcommand(word).or_else(|| {
                current
                    .get_subcommands()
                    .find(|sub| sub.get_all_aliases().any(|alias| alias == word))
            }) {
                current = child;
                path.push(word);
                if word == "guide" {
                    if let Some(name) = words.peek().filter(|name| !name.starts_with(['<', '-'])) {
                        if !topics.contains(*name) {
                            return Err(format!("unknown topic {name}"));
                        }
                    }
                }
                continue;
            }
            if word.starts_with('-') {
                for flag in word.split('|') {
                    let flag = flag
                        .split('=')
                        .next()
                        .unwrap_or(flag)
                        .trim_end_matches(['.', ':', ')']);
                    let found = current.get_arguments().find(|arg| {
                        flag.strip_prefix("--").is_some_and(|name| {
                            arg.get_long() == Some(name)
                                || arg
                                    .get_visible_aliases()
                                    .is_some_and(|aliases| aliases.contains(&name))
                        }) || flag.strip_prefix('-').is_some_and(|short| {
                            short.len() == 1
                                && arg.get_short().is_some_and(|ch| short.starts_with(ch))
                        })
                    });
                    let Some(arg) = found else {
                        return Err(format!("unknown flag {flag} on {}", path.join(" ")));
                    };
                    if arg.get_action().takes_values() && !word.contains('=') {
                        words.next();
                    }
                }
            } else if current.has_subcommands() && !word.contains('|') {
                return Err(format!("unknown root command {word}"));
            }
        }
        Ok(())
    }

    /// Child listings are single rows and long contracts remain available on each operation.
    #[test]
    fn help_summaries_and_inherited_environment_entries_are_concise() {
        instruction_stack(|| {
            fn walk(command: &clap::Command) {
                for arg in command
                    .get_arguments()
                    .filter(|arg| arg.get_env().is_some())
                {
                    assert!(
                        arg.is_hide_env_values_set(),
                        "{}: {}",
                        command.get_name(),
                        arg.get_id()
                    );
                }
                for child in command.get_subcommands() {
                    if let Some(about) = child.get_about() {
                        assert!(!about.to_string().contains('\n'), "{}", child.get_name());
                        if child.get_long_about().is_some_and(|long| long != about) {
                            assert!(
                                child.clone().render_help().to_string().len()
                                    < child.clone().render_long_help().to_string().len(),
                                "{}",
                                child.get_name()
                            );
                        }
                    }
                    walk(child);
                }
            }
            let mut command = crate::cli_command();
            command.build();
            walk(&command);
        });
    }
}
