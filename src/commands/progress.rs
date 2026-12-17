//! `arc progress`: where each series of work stands, read on request.
//!
//! The list of items is the journal's (see `journal::series`). Everything
//! else a report shows is what the ledger has recorded when it is asked: a
//! linked item's stage, who holds its change, and when it was integrated. A
//! stage is a record, never a live judgement; `arc status` is the live
//! reading. Nothing here runs unless a caller asks for it.

use super::Ctx;
use crate::journal::series::{self, ItemLink, ItemSource, Placement, RelatedSeries, ResolvedBy};
use crate::model::Closure;
use crate::store::Store;
use anyhow::{bail, Context, Result};
use chrono::Utc;
use clap::{Args, Subcommand};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::Path;

pub(crate) mod reader;
pub(super) mod settlement;
mod view;

use reader::{build, own_slug, same_dir, series_of, settle_mutual, Ledger, Registry};
pub(crate) use reader::{
    project_series, Counts, Integration, ItemRow, ProgressFailure, ProgressReport, ProjectProgress,
    RelatedReport, SeriesReport, WaitingQuestion,
};

/// The schema `arc workspace progress --json` prints.
const WORKSPACE_PROGRESS_SCHEMA: &str = "arc-workspace-progress/1";

#[derive(Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct ProgressArgs {
    #[command(subcommand)]
    command: Option<ProgressCmd>,
    /// A series, by filename or topic. Omitted, every unretired series of this
    /// project, ordered newest-activity-first; series with 0 open and 0 in
    /// flight collapse into a `ready to retire` section after active work
    series: Option<String>,
    /// Print the complete text, one fact per line and never painted,
    /// instead of the terminal view
    #[arg(long, conflicts_with = "json")]
    plain: bool,
    /// Emit structured JSON (arc-progress/1) instead of text
    #[arg(long)]
    json: bool,
    /// Show only currently ready items (unlinked, unblocked, unclaimed, and
    /// not waiting on a person)
    #[arg(long)]
    ready: bool,
    /// Expand retired-candidate series (`0 open`, `0 in flight`) and folded
    /// settled items in the terminal listing instead of collapsing them
    #[arg(long, conflicts_with = "settlement")]
    all: bool,
    /// Trace intent for one named series, including removed items and
    /// exact prerequisites. See `arc guide settlement` (JSON: arc-settlement/1)
    #[arg(long, requires = "series", conflicts_with = "ready")]
    settlement: bool,
}

/// The form a report is printed in.
#[derive(Clone, Copy)]
pub(crate) enum Form {
    /// For a person at a terminal: shortened, and painted when standard
    /// output is one.
    Terminal,
    /// Every recorded fact as line-oriented text.
    Plain,
    Json,
}

impl Form {
    pub(crate) fn of(plain: bool, json: bool) -> Self {
        match (json, plain) {
            (true, _) => Self::Json,
            (false, true) => Self::Plain,
            (false, false) => Self::Terminal,
        }
    }
}

#[derive(Subcommand)]
pub enum ProgressCmd {
    /// List every active (non-retired) series of this project, newest-activity-first
    ///
    /// Equivalent to bare `arc progress`, accepting `--plain`, `--json`,
    /// `--ready`, and `--all`. In the default terminal view, series with
    /// remaining open or in-flight work appear first (folding settled rows
    /// when listing multiple active series or many settled items), and
    /// unretired `0 open` / `0 in flight` series collapse into a separate
    /// `ready to retire` section.
    List {
        /// Print the complete text, one fact per line and never painted,
        /// instead of the terminal view
        #[arg(long, conflicts_with = "json")]
        plain: bool,
        /// Emit structured JSON (arc-progress/1) instead of text
        #[arg(long)]
        json: bool,
        /// Show only currently ready items (unlinked, unblocked, unclaimed, and
        /// not waiting on a person)
        #[arg(long)]
        ready: bool,
        /// Expand retired-candidate series (`0 open`, `0 in flight`) and folded
        /// settled items in the terminal listing instead of collapsing them
        #[arg(long)]
        all: bool,
    },
    /// Start a series: write a `progress` artifact and declare its items
    ///
    /// Prints the series' filename, one line per declared item with its id,
    /// and last the `arc begin` call that links a change to an item as the
    /// change opens. Items declared here are the start that later edits are
    /// counted from. A series needs no plan; `--follows` records the plan it
    /// follows when there is one.
    Start {
        /// Kebab-case topic slug
        topic: String,
        /// The series' title
        #[arg(long)]
        title: String,
        /// The plan artifact this series follows, by its bare filename in
        /// this journal
        #[arg(long)]
        follows: Option<String>,
        /// An item's title; repeat once per item, in order
        #[arg(long = "item")]
        items: Vec<String>,
        /// Bind a declared item to its originating journal artifact
        /// (`<item>=<file>` such as `i1=2026...todo.md`, or `<file>` when one
        /// item is declared; cross-project as `<project>::<file>`)
        #[arg(long = "from")]
        from: Vec<String>,
        /// Declare waves as barriers by default (earlier waves must finish
        /// before items in later waves become ready)
        #[arg(long)]
        gated_waves: bool,
        /// Declare a wave in order (`<id>` or `<id>=<title>`, append `:gated`
        /// or `:advisory` on the id to override `--gated-waves`); repeatable
        #[arg(long = "wave")]
        waves: Vec<String>,
        /// Assign a declared item to a declared wave (`<item>=<wave>`, such as
        /// `i1=w0`); repeatable
        #[arg(long = "item-wave")]
        item_waves: Vec<String>,
        /// Default proof mode for standing items in this series (`required`
        /// enforces a covering, discriminating acceptance probe before
        /// integration; `none` leaves proof off by default)
        #[arg(long, value_enum)]
        proof: Option<crate::journal::ProofMode>,
    },
    /// Add one item (or bulk-import many atomically with `--from-tsv`); prints assigned ids
    ///
    /// Adds a single item at the end (or placed with `--before`/`--after`), or
    /// imports many items atomically from a UTF-8 tab-separated file (or `-`
    /// for stdin) with `--from-tsv`. TSV columns are `title`, `source`,
    /// `wave`, `depends` (comma-separated item references in the file, series,
    /// or another series), and `proof` (`required`, `none`, or empty); blank
    /// lines and `#` comments are skipped, and an optional header row maps
    /// columns by name. Every row and dependency cycle is validated before any
    /// event is written; any error refuses the whole file. Pass `--dry-run`
    /// with `--from-tsv` to validate and print prospective items without
    /// writing.
    Add {
        /// Series filename or topic
        series: String,
        /// The item's title, one line (required unless `--from-tsv` is passed)
        #[arg(required_unless_present = "from_tsv")]
        title: Option<String>,
        /// Place the new item directly before this item
        #[arg(long, conflicts_with = "after")]
        before: Option<String>,
        /// Place the new item directly after this item
        #[arg(long)]
        after: Option<String>,
        /// Originating journal artifact (`todo`, `feature-request`, `plan`, or
        /// `handoff`), bare filename in this journal or `<project>::<file>`
        #[arg(long)]
        from: Option<String>,
        /// Assign the new item to a declared wave
        #[arg(long)]
        wave: Option<String>,
        /// Prerequisite item (`<item>`, `<series>:<item>`, or
        /// `<project>::<series>:<item>`); repeatable
        #[arg(long = "on")]
        depends_on: Vec<String>,
        /// Override the series proof mode for this item (`required` or `none`)
        #[arg(long, value_enum)]
        proof: Option<crate::journal::ProofMode>,
        /// Import items atomically from a UTF-8 TSV file (or `-` for stdin)
        #[arg(
            long = "from-tsv",
            value_name = "FILE",
            conflicts_with_all = ["title", "before", "after", "from", "wave", "depends_on", "proof"]
        )]
        from_tsv: Option<String>,
        /// Validate `--from-tsv` against the live series and print prospective
        /// items without writing any journal events
        #[arg(
            long,
            requires = "from_tsv",
            conflicts_with_all = ["title", "before", "after", "from", "wave", "depends_on", "proof"]
        )]
        dry_run: bool,
    },
    /// Rename an item; its id stays
    Rename {
        /// Series filename or topic
        series: String,
        /// Item id, such as i3
        item: String,
        /// The new title, one line
        title: String,
    },
    /// Move an item before or after another
    Move {
        /// Series filename or topic
        series: String,
        /// Item id, such as i3
        item: String,
        /// Put the item directly before this item
        #[arg(long, conflicts_with = "after", required_unless_present = "after")]
        before: Option<String>,
        /// Put the item directly after this item
        #[arg(long)]
        after: Option<String>,
    },
    /// Drop an item with a reason; it stays visible and leaves the count
    Drop {
        /// Series filename or topic
        series: String,
        /// Item id, such as i3
        item: String,
        /// Why the item no longer belongs to the series, one line
        #[arg(long)]
        reason: String,
    },
    /// Mark done an item no change carries
    ///
    /// A linked item's stage is read from its change and is never marked;
    /// unlink it first. Optional `--by` cites the resolving conclusion or
    /// decision artifact (bare filename in this journal) or recorded
    /// checkpoint name.
    Done {
        /// Series filename or topic
        series: String,
        /// Item id, such as i3
        item: String,
        /// Resolving conclusion or decision filename of this journal, or a
        /// recorded checkpoint name
        #[arg(long)]
        by: Option<String>,
        /// What finished it, one line
        #[arg(long)]
        note: Option<String>,
    },
    /// Reopen a done or dropped item, linked or not
    ///
    /// Undoes `drop` and `done` alike. A reopened item that is linked to a
    /// change reads its stage from that change again.
    Reopen {
        /// Series filename or topic
        series: String,
        /// Item id, such as i3
        item: String,
        /// Why it is open again, one line
        #[arg(long)]
        note: Option<String>,
    },
    /// Link one or more items of one or more local series to a change, of this
    /// project's ledger or another's
    ///
    /// Each item's stage then follows the change, read from the ledger that
    /// holds it. Pass additional items with repeatable `--item <ITEM>` (in the
    /// same series) or `--item <SERIES:ITEM>` (in another local series; never
    /// comma-separated lists); every item is validated before any event is
    /// written. An item already linked takes a new link only when its change
    /// closed without integrating, and only while its link is still the one
    /// this command read. `arc begin <slug> --item <series>:<item>`
    /// (repeatable) links at the moment a change of this project is opened.
    Link {
        /// Series filename or topic for the first item (and bare `--item` ids)
        series: String,
        /// Item id, such as i3
        item: String,
        /// Additional item id (`ITEM` in the same series, or `SERIES:ITEM` in
        /// another local series; repeatable; comma-separated lists are refused)
        #[arg(long = "item", value_name = "ITEM|SERIES:ITEM")]
        extra_items: Vec<String>,
        /// Change ID or unique prefix; `<project>::<change>` names a change
        /// of another registered project, by slug or label
        change: String,
    },
    /// Remove an item's link to its change
    Unlink {
        /// Series filename or topic
        series: String,
        /// Item id, such as i3
        item: String,
    },
    /// Set the proof requirement on a series default or a single standing item
    ///
    /// Sets the series' default proof mode (`arc progress proof <SERIES>
    /// <required|none>`) or overrides a single standing item's proof mode
    /// independently of the series default (`arc progress proof <SERIES> <ITEM>
    /// <required|none>` or `--item <ITEM>`). Proof enforcement is
    /// local-journal-only: only active, unretired progress series in this
    /// project's journal block readiness when a linked standing item requires
    /// proof.
    Proof {
        /// Series filename or topic
        series: String,
        /// Standing item id (such as `i3`) when followed by MODE, or the proof
        /// mode (`required` or `none`) when setting the series default
        #[arg(value_name = "ITEM|MODE")]
        first: String,
        /// Proof mode (`required` or `none`) when a positional item id precedes it
        #[arg(value_enum, value_name = "MODE", conflicts_with = "item")]
        mode: Option<crate::journal::ProofMode>,
        /// Override a single item's proof mode instead of the series default
        #[arg(long)]
        item: Option<String>,
    },
    /// Bind an item to its originating journal artifact (`todo`,
    /// `feature-request`, `plan`, or `handoff`)
    Source {
        /// Series filename or topic
        series: String,
        /// Item id, such as i3
        item: String,
        /// Bare artifact filename of this journal, or `<project>::<file>` for
        /// another registered project
        artifact: String,
    },
    /// Remove an item's originating journal artifact link
    Unsource {
        /// Series filename or topic
        series: String,
        /// Item id, such as i3
        item: String,
    },
    /// Manage declared waves on a series (add, rename, move, remove)
    Waves {
        #[command(subcommand)]
        command: WavesCmd,
    },
    /// Assign a standing item to a declared wave
    Wave {
        /// Series filename or topic
        series: String,
        /// Item id, such as i3
        item: String,
        /// Declared wave id, such as w0
        wave: String,
    },
    /// Remove an item's wave assignment
    Unwave {
        /// Series filename or topic
        series: String,
        /// Item id, such as i3
        item: String,
    },
    /// Record an explicit prerequisite on a standing item (refuses cycles)
    Depend {
        /// Series filename or topic
        series: String,
        /// Item id, such as i3
        item: String,
        /// Prerequisite item (`<item>`, `<series>:<item>`, or
        /// `<project>::<series>:<item>`)
        #[arg(long = "on")]
        on: String,
    },
    /// Remove a recorded prerequisite from an item
    Undepend {
        /// Series filename or topic
        series: String,
        /// Item id, such as i3
        item: String,
        /// Prerequisite item reference to remove
        #[arg(long = "on")]
        on: String,
    },
    /// Say an item waits on a question of this journal
    ///
    /// The item shows the wait while the question is open and waits on a
    /// person, and nothing of it once the question is settled; its stage is
    /// unchanged either way. A new wait replaces the item's earlier one.
    Wait {
        /// Series filename or topic
        series: String,
        /// Item id, such as i3
        item: String,
        /// The discussion holding the question, by its bare filename in this
        /// journal
        discussion: String,
        /// The question's id in that discussion
        #[arg(long)]
        question: String,
    },
    /// Remove the question an item was said to wait on
    Unwait {
        /// Series filename or topic
        series: String,
        /// Item id, such as i3
        item: String,
    },
    /// Split an item into several; the original shows as split and leaves the count
    Split {
        /// Series filename or topic
        series: String,
        /// Item id, such as i3
        item: String,
        /// A new item's title; repeat once per item, at least twice
        #[arg(long = "into", required = true)]
        into: Vec<String>,
        /// Why the item is split, one line
        #[arg(long)]
        reason: String,
        /// Assign the split parts to a declared wave (defaults to the original
        /// item's wave)
        #[arg(long)]
        wave: Option<String>,
    },
    /// Transfer or defer an item to another progress series (local or cross-project)
    ///
    /// Preserves the item's title, originating `--from` source link, active
    /// change link, and wave (when declared in the destination, or given by
    /// `--wave`). The source item remains visible as `transferred` pointing to
    /// its destination and leaves the source series' active count; prerequisites
    /// targeting it follow the transfer to the destination item.
    #[command(visible_alias = "defer")]
    Transfer {
        /// Source series filename or topic
        series: String,
        /// Item id, such as i3
        item: String,
        /// Destination series: `<series>` in this journal, or
        /// `<project>::<series>` in another registered project
        #[arg(long)]
        to: String,
        /// Wave in the destination series (defaults to the source wave when
        /// declared there)
        #[arg(long)]
        wave: Option<String>,
        /// Why the item is being transferred or deferred, one line
        #[arg(long)]
        reason: String,
    },
    /// Relate a series to a series in another project
    ///
    /// The relation is recorded in this project's journal only. It is mutual
    /// once the same call is made in the other project, and the report says
    /// when it is one-sided.
    Relate {
        /// Series filename or topic in this project
        series: String,
        /// `<project>::<series>`: a registered project by slug or label, and
        /// a series of its journal by filename or topic
        target: String,
    },
    /// Remove a relation this project's series records
    ///
    /// Only this journal changes; the other project's relation, if it made
    /// one, stays until the same call is made there.
    Unrelate {
        /// Series filename or topic in this project
        series: String,
        /// `<project>::<series>` as the relation names it: the project by
        /// slug or label, the series by filename or topic
        target: String,
    },
    /// Retire a series as superseded by its conclusion
    ///
    /// Records `consumed` with outcome `superseded`, naming the conclusion
    /// as what resolved it. A retired series leaves the default listing,
    /// stays readable by name, and refuses further `arc progress` edits. The
    /// journal's own amendments still apply to it, as to every consumed
    /// artifact (see `arc guide progress`).
    Retire {
        /// Series filename or topic
        series: String,
        /// The conclusion artifact's bare filename in this journal; a path,
        /// another journal's reference or a symbolic link is refused
        #[arg(long)]
        by: String,
    },
}

#[derive(Subcommand)]
pub enum WavesCmd {
    /// Declare a wave on a series
    Add {
        /// Series filename or topic
        series: String,
        /// Wave identifier, such as w0 or phase-1
        id: String,
        /// Optional human title, one line
        #[arg(long)]
        title: Option<String>,
        /// Place directly before another declared wave
        #[arg(long, conflicts_with = "after")]
        before: Option<String>,
        /// Place directly after another declared wave
        #[arg(long)]
        after: Option<String>,
        /// Gate items in this wave until all standing items in earlier waves complete
        #[arg(long, conflicts_with = "advisory")]
        gated: bool,
        /// Mark this wave advisory (visual grouping only, overrides --gated-waves)
        #[arg(long)]
        advisory: bool,
    },
    /// Rename a declared wave's title
    Rename {
        /// Series filename or topic
        series: String,
        /// Wave identifier
        id: String,
        /// New title, one line
        title: String,
    },
    /// Move a declared wave before or after another wave
    Move {
        /// Series filename or topic
        series: String,
        /// Wave identifier
        id: String,
        /// Place directly before another declared wave
        #[arg(long, conflicts_with = "after", required_unless_present = "after")]
        before: Option<String>,
        /// Place directly after another declared wave
        #[arg(long)]
        after: Option<String>,
    },
    /// Remove a declared wave (refused while standing items belong to it)
    Remove {
        /// Series filename or topic
        series: String,
        /// Wave identifier
        id: String,
    },
}

fn placement<'a>(before: &'a Option<String>, after: &'a Option<String>) -> Placement<'a> {
    match (before.as_deref(), after.as_deref()) {
        (Some(item), _) => Placement::Before(item),
        (None, Some(item)) => Placement::After(item),
        (None, None) => Placement::End,
    }
}

pub fn run(ctx: &Ctx, args: ProgressArgs) -> Result<i32> {
    if args.settlement {
        return settlement::report(
            ctx,
            settlement::Root::Series(args.series.as_deref().context("missing series")?),
            args.json,
        );
    }
    let Some(command) = args.command else {
        return report(
            ctx,
            args.series.as_deref(),
            args.ready,
            args.all,
            Form::of(args.plain, args.json),
        );
    };
    match command {
        ProgressCmd::List {
            plain,
            json,
            ready,
            all,
        } => {
            return report(ctx, None, ready, all, Form::of(plain, json));
        }
        ProgressCmd::Start {
            topic,
            title,
            follows,
            items,
            from,
            gated_waves,
            waves,
            item_waves,
            proof,
        } => {
            let sources = parse_start_sources(&from, items.len())?;
            let wave_specs = parse_start_waves(&waves)?;
            let mapped_waves = parse_item_waves(&item_waves, items.len())?;
            let file = series::start(
                ctx,
                &topic,
                &title,
                follows.as_deref(),
                &items,
                &sources,
                gated_waves,
                &wave_specs,
                &mapped_waves,
                proof,
            )?;
            println!("{file}");
            for (index, item) in items.iter().enumerate() {
                println!("  i{}  {}", index + 1, item.trim());
            }
            println!("a change joins as it opens: arc begin <slug> --item {topic}:<item>");
        }
        ProgressCmd::Add {
            series: name,
            title,
            before,
            after,
            from,
            wave,
            depends_on,
            proof,
            from_tsv,
            dry_run,
        } => {
            if let Some(tsv_path) = from_tsv {
                series::preflight_writable(ctx, &name)?;
                let content = read_tsv_input(&tsv_path)?;
                let outcome = series::add_from_tsv(ctx, &name, &content, dry_run)?;
                if dry_run {
                    let noun = if outcome.items.len() == 1 {
                        "item"
                    } else {
                        "items"
                    };
                    println!(
                        "dry-run: would add {} {noun} to {} (no events written):",
                        outcome.items.len(),
                        outcome.series_file
                    );
                    for item in &outcome.items {
                        println!(
                            "  {}: {}{}",
                            item.id,
                            item.title,
                            format_tsv_item_detail(item)
                        );
                    }
                } else {
                    for item in &outcome.items {
                        println!(
                            "added {}: {}{}",
                            item.id,
                            item.title,
                            format_tsv_item_detail(item)
                        );
                    }
                }
            } else {
                if dry_run {
                    bail!("--dry-run requires --from-tsv <FILE>");
                }
                let title = title.context("provide an item title or `--from-tsv <FILE>`")?;
                let id = series::add(
                    ctx,
                    &name,
                    &title,
                    placement(&before, &after),
                    from.as_deref(),
                    wave.as_deref(),
                    &depends_on,
                    proof,
                )?;
                println!("added {id}: {}", title.trim());
            }
        }
        ProgressCmd::Rename {
            series: name,
            item,
            title,
        } => {
            series::rename(ctx, &name, &item, &title)?;
            println!("renamed {item}: {}", title.trim());
        }
        ProgressCmd::Move {
            series: name,
            item,
            before,
            after,
        } => {
            series::move_item(ctx, &name, &item, placement(&before, &after))?;
            println!("moved {item}");
        }
        ProgressCmd::Drop {
            series: name,
            item,
            reason,
        } => {
            series::drop_item(ctx, &name, &item, &reason)?;
            println!("dropped {item}");
        }
        ProgressCmd::Done {
            series: name,
            item,
            by,
            note,
        } => {
            let resolved_by = by
                .as_deref()
                .map(|target| resolve_done_by(ctx, target))
                .transpose()?;
            series::done(ctx, &name, &item, resolved_by.clone(), note.as_deref())?;
            match resolved_by {
                Some(by) => println!("done {item} by {by}"),
                None => println!("done {item}"),
            }
        }
        ProgressCmd::Reopen {
            series: name,
            item,
            note,
        } => {
            series::reopen(ctx, &name, &item, note.as_deref())?;
            println!("reopened {item}");
        }
        ProgressCmd::Link {
            series: name,
            item,
            extra_items,
            change,
        } => {
            if item.contains(',') {
                bail!(
                    "comma-separated item lists are not accepted ({item:?}); pass each \
                     additional item with its own repeatable `--item <ITEM|SERIES:ITEM>` flag"
                );
            }
            let mut specs: Vec<(String, String, String)> =
                Vec::with_capacity(1 + extra_items.len());
            specs.push((name.clone(), item.clone(), item));
            for raw in extra_items {
                if raw.contains(',') {
                    bail!(
                        "comma-separated item lists are not accepted ({raw:?}); pass each \
                         additional item with its own repeatable `--item <ITEM|SERIES:ITEM>` flag"
                    );
                }
                if raw.contains(crate::journal::REFERENCE_SEPARATOR) {
                    bail!(
                        "cross-project series reference {raw:?} is not allowed in `arc progress link`; \
                         name a local series as `SERIES:ITEM`"
                    );
                }
                if let Some((other_series, other_item)) = raw.rsplit_once(':') {
                    if other_series.is_empty()
                        || other_item.is_empty()
                        || other_series.contains(':')
                    {
                        bail!(
                            "invalid `--item` target {raw:?}; pass `<ITEM>` in `{name}` or `<SERIES>:<ITEM>`"
                        );
                    }
                    specs.push((other_series.to_string(), other_item.to_string(), raw));
                } else {
                    specs.push((name.clone(), raw.clone(), raw));
                }
            }
            let targets: Vec<ItemTarget> = specs
                .iter()
                .map(|(series_ref, id, _)| preflight_item(ctx, series_ref, id))
                .collect::<Result<Vec<_>>>()?;
            let mut seen = std::collections::BTreeSet::new();
            for target in &targets {
                if !seen.insert((target.series.as_str(), target.item.as_str())) {
                    bail!(
                        "duplicate item {}:{} in `arc progress link`",
                        target.series,
                        target.item
                    );
                }
            }
            let (link, shown) = resolve_link(ctx, &change)?;
            let batch: Vec<series::HeldLinkTarget<'_>> = targets
                .iter()
                .map(|target| series::HeldLinkTarget {
                    series: target.series.as_str(),
                    item: target.item.as_str(),
                    expected: target.expected.as_ref(),
                    expected_source: None,
                    replaceable: target.replaceable,
                })
                .collect();
            series::link_many(ctx, &batch, &link)?;
            for (_, _, display) in &specs {
                println!("linked {display} to {shown}");
            }
        }
        ProgressCmd::Unlink { series: name, item } => {
            let link = series::unlink(ctx, &name, &item)?;
            println!("unlinked {item} from {link}");
        }
        ProgressCmd::Proof {
            series: name,
            first,
            mode,
            item,
        } => {
            let (target_item, proof_mode) = match mode {
                Some(proof_mode) => (Some(first), proof_mode),
                None => {
                    let proof_mode = <crate::journal::ProofMode as clap::ValueEnum>::from_str(
                        &first, true,
                    )
                    .map_err(|_| {
                        anyhow::anyhow!(
                            "invalid proof mode {first:?}: expected `required` or `none` \
                             (to override an item, pass `arc progress proof {name} <ITEM> <required|none>` \
                             or `--item <ITEM>`)"
                        )
                    })?;
                    (item, proof_mode)
                }
            };
            let changed = series::set_proof(ctx, &name, target_item.as_deref(), proof_mode)?;
            let suffix = if changed { "" } else { " (unchanged)" };
            match target_item {
                Some(id) => println!("proof {id}: {proof_mode}{suffix}"),
                None => println!("proof {name}: {proof_mode}{suffix}"),
            }
        }
        ProgressCmd::Source {
            series: name,
            item,
            artifact,
        } => {
            let source = series::set_source(ctx, &name, &item, &artifact)?;
            println!("sourced {item} from {source}");
        }
        ProgressCmd::Unsource { series: name, item } => {
            let source = series::clear_source(ctx, &name, &item)?;
            println!("unsourced {item} from {source}");
        }
        ProgressCmd::Waves { command } => match command {
            WavesCmd::Add {
                series: name,
                id,
                title,
                before,
                after,
                gated,
                advisory,
            } => {
                let policy = match (gated, advisory) {
                    (true, _) => Some(true),
                    (_, true) => Some(false),
                    (false, false) => None,
                };
                series::wave_declare(
                    ctx,
                    &name,
                    &id,
                    title.as_deref(),
                    before.as_deref(),
                    after.as_deref(),
                    policy,
                )?;
                println!("declared wave {id}");
            }
            WavesCmd::Rename {
                series: name,
                id,
                title,
            } => {
                series::wave_rename(ctx, &name, &id, &title)?;
                println!("renamed wave {id}: {}", title.trim());
            }
            WavesCmd::Move {
                series: name,
                id,
                before,
                after,
            } => {
                series::wave_move(ctx, &name, &id, before.as_deref(), after.as_deref())?;
                println!("moved wave {id}");
            }
            WavesCmd::Remove { series: name, id } => {
                series::wave_remove(ctx, &name, &id)?;
                println!("removed wave {id}");
            }
        },
        ProgressCmd::Wave {
            series: name,
            item,
            wave,
        } => {
            series::set_wave(ctx, &name, &item, &wave)?;
            println!("assigned {item} to wave {wave}");
        }
        ProgressCmd::Unwave { series: name, item } => {
            let wave = series::clear_wave(ctx, &name, &item)?;
            println!("removed {item} from wave {wave}");
        }
        ProgressCmd::Depend {
            series: name,
            item,
            on,
        } => {
            let prereq = series::depend(ctx, &name, &item, &on)?;
            println!("{item} depends on {prereq}");
        }
        ProgressCmd::Undepend {
            series: name,
            item,
            on,
        } => {
            let prereq = series::undepend(ctx, &name, &item, &on)?;
            println!("{item} no longer depends on {prereq}");
        }
        ProgressCmd::Wait {
            series: name,
            item,
            discussion,
            question,
        } => {
            series::wait(ctx, &name, &item, &discussion, &question)?;
            println!("{item} waits on {question} of {discussion}");
        }
        ProgressCmd::Unwait { series: name, item } => {
            let wait = series::unwait(ctx, &name, &item)?;
            println!(
                "{item} waits no longer on {} of {}",
                wait.question, wait.file
            );
        }
        ProgressCmd::Split {
            series: name,
            item,
            into,
            reason,
            wave,
        } => {
            let parts = series::split(ctx, &name, &item, &into, &reason, wave.as_deref())?;
            println!("split {item} into {}", parts.join(", "));
        }
        ProgressCmd::Transfer {
            series: name,
            item,
            to,
            wave,
            reason,
        } => {
            let outcome = series::transfer(ctx, &name, &item, &to, wave.as_deref(), &reason)?;
            for warning in &outcome.warnings {
                eprintln!("warning: {warning}");
            }
            let dest = match &outcome.target_project_label {
                Some(label) => {
                    format!("{label}::{}:{}", outcome.target_series, outcome.target_item)
                }
                None => format!("{}:{}", outcome.target_series, outcome.target_item),
            };
            let wave_suffix = outcome
                .wave
                .as_deref()
                .map(|w| format!(" (wave {w})"))
                .unwrap_or_default();
            println!("transferred {} -> {dest}{wave_suffix}", outcome.source_item);
        }
        ProgressCmd::Relate {
            series: name,
            target,
        } => relate(ctx, &name, &target)?,
        ProgressCmd::Unrelate {
            series: name,
            target,
        } => {
            let relation = recorded_relation(ctx, &name, &target)?;
            series::unrelate(ctx, &name, relation.clone())?;
            println!("unrelated {}::{}", relation.project, relation.file);
        }
        ProgressCmd::Retire { series: name, by } => {
            let file = series::retire(ctx, &name, &by)?;
            println!("retired {file}: superseded by {by}");
        }
    }
    Ok(0)
}

fn read_tsv_input(path: &str) -> Result<String> {
    if path == "-" {
        let mut buf = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut buf)
            .context("cannot read TSV from stdin")?;
        Ok(buf)
    } else {
        std::fs::read_to_string(path).with_context(|| format!("cannot read TSV file {path:?}"))
    }
}

fn format_tsv_item_detail(item: &series::TsvAddedItem) -> String {
    let mut detail = Vec::new();
    if let Some(wave) = &item.wave {
        detail.push(format!("wave {wave}"));
    }
    if let Some(source) = &item.source {
        detail.push(format!("from {source}"));
    }
    if !item.depends_on.is_empty() {
        let deps: Vec<String> = item.depends_on.iter().map(ToString::to_string).collect();
        detail.push(format!("depends on {}", deps.join(", ")));
    }
    if let Some(proof) = item.proof {
        detail.push(format!("proof {proof}"));
    }
    if detail.is_empty() {
        String::new()
    } else {
        format!("  [{}]", detail.join("; "))
    }
}

fn parse_start_waves(specs: &[String]) -> Result<Vec<series::WaveSpec>> {
    specs
        .iter()
        .map(|spec| {
            let (raw_id, title) = match spec.split_once('=') {
                Some((id, title)) => (id, Some(title.to_string())),
                None => (spec.as_str(), None),
            };
            let (id, gated) = if let Some(id) = raw_id.strip_suffix(":gated") {
                (id, Some(true))
            } else if let Some(id) = raw_id.strip_suffix(":advisory") {
                (id, Some(false))
            } else {
                (raw_id, None)
            };
            Ok(series::WaveSpec {
                id: id.to_string(),
                title,
                gated,
            })
        })
        .collect()
}

fn parse_item_waves(specs: &[String], item_count: usize) -> Result<BTreeMap<usize, String>> {
    let mut mapped = BTreeMap::new();
    for spec in specs {
        let Some((id, wave)) = spec.split_once('=') else {
            bail!("--item-wave takes <item>=<wave> (such as i1=w0); got {spec:?}");
        };
        let number: usize = id
            .strip_prefix('i')
            .and_then(|digits| digits.parse().ok())
            .filter(|&n| n >= 1)
            .with_context(|| format!("--item-wave takes <item>=<wave>; got {spec:?}"))?;
        if number > item_count {
            bail!("--item-wave names item i{number}, but start declared only {item_count} item(s)");
        }
        if mapped.insert(number - 1, wave.to_string()).is_some() {
            bail!("--item-wave names item i{number} more than once");
        }
    }
    Ok(mapped)
}

fn parse_start_sources(specs: &[String], item_count: usize) -> Result<BTreeMap<usize, String>> {
    let mut mapped = BTreeMap::new();
    for spec in specs {
        let (index, artifact) = if let Some((id, file)) = spec.split_once('=') {
            let number: usize = id
                .strip_prefix('i')
                .and_then(|digits| digits.parse().ok())
                .filter(|&n| n >= 1)
                .with_context(|| {
                    format!("--from takes <item>=<file> (such as i1=2026...todo.md); got {spec:?}")
                })?;
            (number - 1, file.to_string())
        } else if item_count == 1 {
            (0, spec.clone())
        } else {
            bail!(
                "--from takes <item>=<file> when start declares more than one item; got {spec:?}"
            );
        };
        if mapped.insert(index, artifact).is_some() {
            bail!("--from names item i{} more than once", index + 1);
        }
    }
    Ok(mapped)
}

fn resolve_done_by(ctx: &Ctx, target: &str) -> Result<ResolvedBy> {
    let dir = crate::journal::resolve_dir(&ctx.cwd)?;
    if let Some(artifact) = series::resolve_journal_resolution(&dir, target, "--by")? {
        return Ok(artifact);
    }
    let store = Store::discover_existing_for_reading(&ctx.cwd)?
        .with_context(|| format!("--by {target:?} is neither a conclusion/decision filename nor a checkpoint (no ledger here)"))?;
    let checkpoint = super::checkpoint::find(&store, target).with_context(|| {
        format!(
            "--by takes a bare conclusion or decision filename of this journal, or a recorded checkpoint name; {target:?} matched neither"
        )
    })?;
    Ok(ResolvedBy {
        kind: "checkpoint".to_string(),
        target: checkpoint.name,
    })
}

/// An item `begin --item` or `progress link` will link, checked before
/// anything is written. `expected` is the link read here; the write compares
/// it under the journal's lock.
pub(crate) struct ItemTarget {
    series: String,
    item: String,
    expected: Option<ItemLink>,
    source: Option<ItemSource>,
    replaceable: bool,
}

impl ItemTarget {
    pub(crate) fn series(&self) -> &str {
        &self.series
    }

    pub(crate) fn item(&self) -> &str {
        &self.item
    }

    pub(crate) fn source_spec(&self) -> Option<&ItemSource> {
        self.source.as_ref()
    }
}

/// Format an item's recorded `--from` source as a `--from-journal` reference
/// (`<file>` for this journal, or `<journal-dir>::<file>` for a registered
/// foreign project; `None` when a foreign project is no longer registered).
pub(crate) fn item_source_journal_ref(source: &ItemSource) -> Result<Option<String>> {
    let Some(slug) = source.project.as_deref() else {
        return Ok(Some(source.file.clone()));
    };
    let registry = Registry::read()?;
    Ok(registry
        .get(slug)
        .map(|project| format!("{}::{}", project.journal_dir.display(), source.file)))
}

/// Check an item for a link. Only the journal is read, and a ledger only
/// when the item already carries a link: the one holding that link's
/// change, through discovery that creates nothing, so a refused item leaves
/// no ledger behind.
fn preflight_item(ctx: &Ctx, name: &str, item: &str) -> Result<ItemTarget> {
    let (file, current, source) = series::linkable(ctx, name, item)?;
    let replaceable = match &current {
        None => true,
        Some(link) => {
            let state = match &link.project {
                None => Store::discover_existing_for_reading(&ctx.cwd)?
                    .and_then(|store| store.state(&link.change).ok()),
                Some(slug) => Registry::read()?
                    .get(slug)
                    .and_then(|project| project.ledger.state(&link.change).ok().flatten()),
            };
            state
                .and_then(|state| state.closure)
                .is_some_and(|closure| closure.outcome != Closure::Integrated)
        }
    };
    Ok(ItemTarget {
        series: file,
        item: item.to_string(),
        expected: current,
        source,
        replaceable,
    })
}

/// Check `<series>:<item>` for `begin --item` before the change is opened.
pub(crate) fn preflight_begin_item(ctx: &Ctx, spec: &str) -> Result<ItemTarget> {
    let Some((name, item)) = spec.rsplit_once(':') else {
        bail!("--item takes <series>:<item>, such as my-series:i3; got {spec:?}");
    };
    let target = preflight_item(ctx, name, item)?;
    if !target.replaceable {
        bail!(
            "item {item} of {} is linked to a change that is open or integrated; \
             `arc progress unlink` it first",
            target.series
        );
    }
    Ok(target)
}

/// Check every `--item` passed to `arc begin` before anything is written,
/// refusing duplicates that resolve to the same `(series_file, item_id)`.
pub(crate) fn preflight_begin_items(ctx: &Ctx, specs: &[String]) -> Result<Vec<ItemTarget>> {
    let mut targets = Vec::with_capacity(specs.len());
    let mut seen = std::collections::BTreeSet::new();
    for spec in specs {
        let target = preflight_begin_item(ctx, spec)?;
        let key = (target.series.clone(), target.item.clone());
        if !seen.insert(key) {
            bail!("duplicate --item target {}:{}", target.series, target.item);
        }
        targets.push(target);
    }
    Ok(targets)
}

/// Revalidate that the item's recorded link and source still match `target`
/// (called under the journal transition lock before promoting a source).
pub(crate) fn revalidate_begin_item(ctx: &Ctx, target: &ItemTarget) -> Result<()> {
    let (_, current_link, current_source) = series::linkable(ctx, &target.series, &target.item)?;
    if current_link != target.expected {
        bail!(
            "item {} of {} changed its link since preflight; retry `arc begin`",
            target.item,
            target.series
        );
    }
    if current_source != target.source {
        bail!(
            "item {} of {} changed its source since preflight; retry `arc begin`",
            target.item,
            target.series
        );
    }
    Ok(())
}

/// Link the item a `begin --item` named to the change it opened, using the
/// item journal transition lock already held by `begin`.
pub(crate) fn link_opened_many(
    ctx: &Ctx,
    targets: &[ItemTarget],
    change_id: &str,
    item_lock: &crate::journal::JournalTransitionLock,
) -> Result<()> {
    let link = ItemLink {
        project: None,
        change: change_id.to_string(),
    };
    let batch: Vec<series::HeldLinkTarget<'_>> = targets
        .iter()
        .map(|target| series::HeldLinkTarget {
            series: target.series.as_str(),
            item: target.item.as_str(),
            expected: target.expected.as_ref(),
            expected_source: Some(target.source.as_ref()),
            replaceable: target.replaceable,
        })
        .collect();
    series::link_many_with_held_lock(ctx, &batch, &link, item_lock)?;
    for target in targets {
        println!("item: {}:{}", target.series, target.item);
    }
    Ok(())
}

/// The change a `link` names, and how to print it: a change of this
/// project's ledger, or `<project>::<change>` for one of another registered
/// project's, resolved in that project's ledger.
fn resolve_link(ctx: &Ctx, spec: &str) -> Result<(ItemLink, String)> {
    let Some((prefix, change)) = spec.split_once("::") else {
        let change = ctx.store()?.resolve_change(spec)?;
        return Ok((
            ItemLink {
                project: None,
                change: change.clone(),
            },
            change,
        ));
    };
    let here = crate::journal::resolve_dir(&ctx.cwd)?;
    let project = crate::journal::registered_project(prefix)?;
    if same_dir(&project.journal_dir, &here) {
        bail!("{prefix} is this project; name its change without a project");
    }
    let store = project
        .anchor
        .as_deref()
        .map(|anchor| Ledger::at(anchor).opened())
        .transpose()?
        .flatten()
        .with_context(|| format!("{} has no ledger to hold {change}", project.label()))?;
    let change = store.resolve_change(change)?;
    let shown = format!("{}::{change}", project.label());
    Ok((
        ItemLink {
            project: Some(project.slug),
            change,
        },
        shown,
    ))
}

fn relate(ctx: &Ctx, name: &str, target: &str) -> Result<()> {
    let Some((prefix, other)) = target.split_once("::") else {
        bail!("relate takes <project>::<series>, naming a registered project; got {target:?}");
    };
    let here = crate::journal::resolve_dir(&ctx.cwd)?;
    let project = crate::journal::registered_project(prefix)?;
    if same_dir(&project.journal_dir, &here) {
        bail!("{prefix} is this project; relate names a series in another project");
    }
    let remote = series::named_series(&project.journal_dir, other)
        .with_context(|| format!("cannot read a series {other:?} in {}", project.label()))?;
    let local = series::named_series(&here, name)?;
    let related = RelatedSeries {
        project: project.slug.clone(),
        file: remote.file.clone(),
    };
    let recorded = series::relate(ctx, name, related)?;
    let own_slug = own_slug(&crate::config::load()?, &here);
    let mutual = own_slug.as_deref().is_some_and(|slug| {
        remote
            .related
            .iter()
            .any(|back| back.project == slug && back.file == local.file)
    });
    println!(
        "{} {} -> {}::{} ({})",
        if recorded {
            "related"
        } else {
            "already related"
        },
        local.file,
        project.label(),
        remote.file,
        if mutual {
            "mutual".to_string()
        } else {
            format!(
                "one-sided until the same call is made in {}",
                project.label()
            )
        }
    );
    Ok(())
}

/// The relation a series records that `target` names. The project matches
/// the recorded slug, or else the slug the registry gives a project of that
/// label; the series matches the recorded filename or its topic. Neither the
/// other project's journal events nor its ledger is read, so a relation to a
/// project that is gone can still be removed by its slug.
fn recorded_relation(ctx: &Ctx, name: &str, target: &str) -> Result<RelatedSeries> {
    let Some((prefix, other)) = target.split_once("::") else {
        bail!("unrelate takes <project>::<series>; got {target:?}");
    };
    let here = crate::journal::resolve_dir(&ctx.cwd)?;
    let local = series::named_series(&here, name)?;
    let names_series = |relation: &&RelatedSeries| {
        relation.file == other
            || crate::journal::parse_artifact_name(&relation.file)
                .is_some_and(|(_, topic, _)| topic == other)
    };
    let mut matches: Vec<&RelatedSeries> = local
        .related
        .iter()
        .filter(|relation| relation.project == prefix)
        .filter(names_series)
        .collect();
    // A label is not what the relation records, so only then is the
    // registry asked which slug it names.
    if matches.is_empty() {
        if let Ok(project) = crate::journal::registered_project(prefix) {
            matches = local
                .related
                .iter()
                .filter(|relation| relation.project == project.slug)
                .filter(names_series)
                .collect();
        }
    }
    match matches.as_slice() {
        [one] => Ok((*one).clone()),
        [] => bail!("{} does not relate to {target}", local.file),
        _ => bail!(
            "{target} names several relations of {}; name the series by file",
            local.file
        ),
    }
}

// --- Reporting -----------------------------------------------------------

fn report(ctx: &Ctx, name: Option<&str>, ready_only: bool, all: bool, form: Form) -> Result<i32> {
    let report = build(ctx, name, ready_only)?;
    match form {
        Form::Json => println!("{}", serde_json::to_string_pretty(&report)?),
        Form::Plain => render_report(&report),
        Form::Terminal => {
            let mut view = view::View::new(crate::terminal::Look::of_stdout(), Utc::now());
            view.project(&report, name.is_none() && !all);
            println!("{}", view.finish());
        }
    }
    Ok(0)
}

fn render_report(report: &ProgressReport) {
    if report.series.is_empty() {
        println!("no active progress series; start one with `arc progress start <topic> --title <title>`");
    }
    for (index, series) in report.series.iter().enumerate() {
        if index > 0 {
            println!();
        }
        render_series(series);
    }
    for related in &report.related {
        println!();
        render_related(related);
    }
    if !report.waiting_on_person.is_empty() {
        println!();
        println!("waiting on a person ({}):", report.waiting_on_person.len());
        for question in &report.waiting_on_person {
            println!(
                "  {} {}{}",
                question.file,
                question.question,
                question
                    .heading
                    .as_deref()
                    .map(|heading| format!(": {heading}"))
                    .unwrap_or_default()
            );
        }
    }
}

fn render_series(series: &SeriesReport) {
    let series_proof_required = series.proof == Some(crate::journal::ProofMode::Required);
    let proof_tag = if series_proof_required {
        " [proof: required]"
    } else {
        ""
    };
    println!("== {} ({}){proof_tag}", series.title, series.file);
    if !series.related.is_empty() {
        let named: Vec<String> = series
            .related
            .iter()
            .map(|relation| {
                format!(
                    "{}::{} ({})",
                    relation.project,
                    relation.file,
                    match relation.mutual {
                        Some(true) => "mutual",
                        Some(false) => "one-sided",
                        None => "unread",
                    }
                )
            })
            .collect();
        println!("related: {}", named.join(", "));
    }
    if let Some(plan) = &series.follows {
        println!("follows: {plan}");
    }
    if !series.waves.is_empty() {
        let named: Vec<String> = series
            .waves
            .iter()
            .map(|wave| {
                let mut label = wave.id.clone();
                if let Some(title) = &wave.title {
                    label.push_str(&format!(" ({title})"));
                }
                if wave.gated {
                    label.push_str(" [gated]");
                }
                label
            })
            .collect();
        println!("waves: {}", named.join(", "));
    }
    if let Some(retired) = &series.retired {
        println!(
            "retired {}{}",
            retired.at,
            retired
                .by
                .as_deref()
                .map(|by| format!(" by {by}"))
                .unwrap_or_default()
        );
    }
    let width = series
        .items
        .iter()
        .map(|row| row.stage.len())
        .max()
        .unwrap_or(0);
    for row in &series.items {
        render_row(row, width, series_proof_required);
    }
    render_counts(&series.counts, true);
    render_last_integration(series.last_integration.as_ref());
}

fn render_row(row: &ItemRow, width: usize, series_proof_required: bool) {
    let mut detail = Vec::new();
    if let Some(change) = &row.change {
        match (&row.project, &row.project_slug) {
            (Some(project), Some(slug)) => {
                detail.push(format!("change {project}::{change} (project {slug})"))
            }
            _ => detail.push(format!("change {change}")),
        }
    }
    if row.changes_requested_rounds > 0 {
        detail.push(format!(
            "{} round{} asked for changes",
            row.changes_requested_rounds,
            if row.changes_requested_rounds == 1 {
                ""
            } else {
                "s"
            }
        ));
    }
    if let Some(holder) = &row.held_by {
        detail.push(format!("held by {holder}"));
    }
    if let Some(verdict) = row.verdict {
        detail.push(verdict.to_string());
    }
    if let Some(at) = &row.integrated_at {
        detail.push(format!(
            "integrated {at}{}",
            row.revision
                .as_deref()
                .map(|revision| format!(" at {}", &revision[..revision.len().min(12)]))
                .unwrap_or_default()
        ));
    }
    if row.proved && !row.proved_by.is_empty() {
        detail.push(format!("proved by {}", row.proved_by.join(", ")));
    }
    if !matches!(row.stage, "dropped" | "split" | "transferred") {
        if row.proof_required && !series_proof_required {
            detail.push("[proof: required]".to_string());
        } else if !row.proof_required && series_proof_required {
            detail.push("[proof: none]".to_string());
        }
    }
    if let Some(dispatch) = &row.dispatch {
        detail.push(format!(
            "dispatched to {} at {}{}{}",
            dispatch.to,
            dispatch.at,
            if dispatch.to == dispatch.route {
                String::new()
            } else {
                format!(" via route {}", dispatch.route)
            },
            if dispatch.bound { "" } else { ", unbound" }
        ));
    }
    if let Some(waiting) = &row.waiting {
        detail.push(format!(
            "waiting on {} {}{}",
            waiting.file,
            waiting.question,
            waiting
                .heading
                .as_deref()
                .map(|heading| format!(": {heading}"))
                .unwrap_or_default()
        ));
    }
    if let Some(claim) = &row.claimed {
        detail.push(format!(
            "claimed by {} at {} via {}{}",
            claim.owner,
            claim.at,
            claim.via,
            claim
                .lane
                .as_deref()
                .map(|lane| format!(" ({lane})"))
                .unwrap_or_default()
        ));
    }
    if let Some(by) = &row.resolved_by {
        detail.push(format!("by {by}"));
    }
    if let Some(source) = &row.source {
        let named = match (&source.project, &source.project_slug) {
            (Some(project), Some(slug)) => {
                format!("{project}::{} (project {slug})", source.file)
            }
            _ => source.file.clone(),
        };
        let drift = if source.drift {
            ", drift: source still open"
        } else {
            ""
        };
        detail.push(format!("from {named} ({}{drift})", source.status));
    }
    if let Some(wave) = &row.wave {
        detail.push(format!("wave {wave}"));
    }
    if !row.depends_on.is_empty() {
        detail.push(format!("depends on {}", row.depends_on.join(", ")));
    }
    if !row.blocked_by.is_empty() {
        let blockers: Vec<String> = row
            .blocked_by
            .iter()
            .map(reader::Blocker::display_short)
            .collect();
        detail.push(format!("blocked by {}", blockers.join(", ")));
    }
    if !row.split_into.is_empty() {
        detail.push(format!("into {}", row.split_into.join(", ")));
    }
    if let Some(dest) = &row.transferred_to {
        detail.push(format!("-> {dest}"));
    }
    if let Some(src) = &row.transferred_from {
        detail.push(format!("transferred from {src}"));
    }
    if let Some(note) = &row.note {
        detail.push(note.clone());
    }
    let detail = if detail.is_empty() {
        String::new()
    } else {
        format!("  [{}]", detail.join("; "))
    };
    println!(
        "  {:<4} {:<width$}  {}{detail}",
        row.id, row.stage, row.title
    );
}

fn render_counts(counts: &Counts, since: bool) {
    let mut line = format!(
        "  {} of {} complete ({} integrated, {} done)",
        counts.complete, counts.items, counts.integrated, counts.done
    );
    if let Some(percent) = counts.percent {
        line.push_str(&format!(", {percent}% by count of items"));
    }
    line.push_str(&format!("; {} in flight", counts.in_flight));
    if counts.claimed > 0 {
        line.push_str(&format!("; {} claimed", counts.claimed));
    }
    if counts.blocked > 0 {
        line.push_str(&format!("; {} blocked", counts.blocked));
    }
    if counts.waiting > 0 {
        line.push_str(&format!("; {} waiting", counts.waiting));
    }
    line.push_str(&format!("; {} open", counts.open));
    if counts.blocked > 0 && counts.ready > 0 {
        line.push_str(&format!(" ({} ready)", counts.ready));
    }
    if counts.closed > 0 {
        line.push_str(&format!("; {} closed without integrating", counts.closed));
    }
    println!("{line}");
    if since {
        let start = counts.since_start;
        let transferred = if start.transferred > 0 {
            format!(", {} transferred", start.transferred)
        } else {
            String::new()
        };
        println!(
            "  {} items; {} declared at the start; since then {} added, {} dropped, {} split{transferred}",
            counts.items, start.declared, start.added, start.dropped, start.split
        );
    }
}

fn render_last_integration(landing: Option<&Integration>) {
    match landing {
        Some(landing) => println!(
            "  last integrated: {} at {}{}",
            landing.item,
            landing.at,
            landing
                .revision
                .as_deref()
                .map(|revision| format!(", {}", &revision[..revision.len().min(12)]))
                .unwrap_or_default()
        ),
        None => println!("  last integrated: none"),
    }
}

fn render_related(related: &RelatedReport) {
    let Some(counts) = &related.counts else {
        println!(
            "related {}::{}: unavailable ({})",
            related.project,
            related.file,
            related.unavailable.as_deref().unwrap_or("unread")
        );
        return;
    };
    println!(
        "-- {}: {} ({}){}",
        related.project,
        related.title.as_deref().unwrap_or_default(),
        related.file,
        if related.retired.is_some() {
            ", retired"
        } else {
            ""
        }
    );
    render_counts(counts, false);
    render_last_integration(related.last_integration.as_ref());
    let width = related
        .in_flight
        .iter()
        .map(|row| row.stage.len())
        .max()
        .unwrap_or(0);
    for row in &related.in_flight {
        render_row(row, width, false);
    }
}

// --- Workspace -----------------------------------------------------------

/// `arc workspace progress`: every registered project's active series.
pub(crate) fn workspace(
    includes: impl Fn(Option<&Path>) -> bool,
    scope: impl Serialize,
    form: Form,
) -> Result<i32> {
    let now = Utc::now();
    let cfg = crate::config::load()?;
    let mut projects = Vec::new();
    let mut failures = Vec::new();
    let registered = crate::registry::journal_projects(&cfg)?;
    let registry = Registry::of(registered.clone());
    for project in registered {
        if project.retired.is_some() || !includes(project.anchor.as_deref()) {
            continue;
        }
        let read = series_of(
            &project.journal_dir,
            project.anchor.as_deref(),
            Some((&registry, &project.slug)),
            now,
        );
        match read {
            Ok(series) if series.is_empty() => {}
            Ok(series) => projects.push(ProjectProgress {
                project: project.label(),
                slug: project.slug.clone(),
                anchor: project
                    .anchor
                    .as_ref()
                    .map(|path| path.display().to_string()),
                series,
            }),
            Err(error) => failures.push(ProgressFailure {
                project: project.label(),
                reason: format!("{error:#}"),
            }),
        }
    }
    settle_mutual(&mut projects);
    match form {
        Form::Json => println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "schema": WORKSPACE_PROGRESS_SCHEMA,
                "scope": scope,
                "projects": projects,
                "failures": failures,
            }))?
        ),
        Form::Plain => {
            if projects.is_empty() {
                println!("no active progress series");
            }
            for (index, project) in projects.iter().enumerate() {
                if index > 0 {
                    println!();
                }
                println!("{} ({}):", project.project, project.series.len());
                for series in &project.series {
                    render_series(series);
                }
            }
        }
        Form::Terminal => {
            let mut view = view::View::new(crate::terminal::Look::of_stdout(), now);
            view.workspace(&projects);
            println!("{}", view.finish());
        }
    }
    for failure in &failures {
        eprintln!(
            "{}: unavailable ({})",
            failure.project,
            failure.reason.replace(['\n', '\r'], " ")
        );
    }
    Ok(if failures.is_empty() { 0 } else { 16 })
}
