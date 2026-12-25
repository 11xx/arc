use super::{ensure_append_allowed, locked_state, parse_duration, write_atomically, Ctx, FileMode};
use crate::changelog_render;
use crate::gitio;
use crate::model::{Closure, Payload};
use crate::perf::Counted;
use crate::state::{ChangeState, ChangelogEntry};
use crate::ExecutionRole;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

const CHANGELOG_SCHEMA: &str = "arc-changelog/1";
const RENDER_REQUEST_SCHEMA: &str = "arc-changelog-render-request/1";
const CHANGELOG_CONFIG: &str = ".arc/changelog.toml";
const DEFAULT_CHANGELOG_TARGET: &str = "CHANGELOG.md";
const CHANGELOG_RENDERER: &str = "keep-a-changelog";
const COMMAND_RENDERER: &str = "command";
const DEFAULT_RENDERER_TIMEOUT: &str = "60s";
/// Introduces the lines a release block holds that no recorded entry
/// produced, so a later projection can tell them from its own output and
/// carry them forward unchanged.
const UNRECORDED_MARKER: &str = "<!-- unrecorded -->";

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ChangelogConfig {
    none: Option<String>,
    target: Option<String>,
    renderer: Option<String>,
    renderer_command: Option<Vec<String>>,
    renderer_timeout: Option<String>,
}

/// A validated `.arc/changelog.toml`: the target, the renderer's name as the
/// projection reports it, and the command when the project selected one.
struct Changelog {
    target: String,
    renderer: String,
    command: Option<CommandRenderer>,
}

struct CommandRenderer {
    argv: Vec<String>,
    timeout: Duration,
}

/// What a command renderer reads on stdin.
#[derive(Serialize)]
struct RenderRequest<'a> {
    schema: &'static str,
    operation: &'static str,
    target: &'a str,
    target_content: Option<&'a str>,
    include_provenance: bool,
    projection: serde_json::Value,
}

#[derive(Serialize)]
struct ProjectedEntry<'a> {
    change_id: &'a str,
    change: &'a str,
    category: &'a str,
    body: &'a str,
    integrated_commit: Option<&'a str>,
    integrated_at: Option<&'a chrono::DateTime<chrono::Utc>>,
    recorded: RecordedProvenance<'a>,
}

#[derive(Serialize)]
struct RecordedProvenance<'a> {
    event_id: &'a str,
    actor: &'a str,
    on_behalf_of: Option<&'a str>,
    effective_author: &'a str,
    harness: Option<&'a str>,
    session: Option<&'a str>,
    created_at: &'a chrono::DateTime<chrono::Utc>,
}

#[derive(Serialize)]
struct ChangelogProjection<'a> {
    schema: &'static str,
    boundary: Option<&'a str>,
    target: &'a str,
    renderer: &'a str,
    entries: Vec<ProjectedEntry<'a>>,
}

#[allow(clippy::too_many_arguments)]
pub fn changelog(
    ctx: &Ctx,
    role: ExecutionRole,
    reference: Option<&str>,
    category: Option<String>,
    body_file: Option<String>,
    no_entry_reason: Option<String>,
    json: bool,
    provenance: bool,
    since: Option<String>,
    write: bool,
    keep_unrecorded: bool,
) -> Result<i32> {
    if keep_unrecorded && !write {
        bail!("--keep-unrecorded applies only to --write");
    }
    if category.is_some() || body_file.is_some() || no_entry_reason.is_some() {
        if json || provenance || since.is_some() || write {
            bail!(
                "--json, --provenance, --since, and --write cannot be used when recording an entry"
            );
        }
        let no_entry_reason = no_entry_reason
            .as_deref()
            .map(validate_reason)
            .transpose()?;
        let entry = match no_entry_reason {
            Some(_) if category.is_some() || body_file.is_some() => {
                bail!("--none records no entry; it cannot be given --category or --body-file")
            }
            Some(_) => None,
            None => Some((
                category.context("--body-file requires --category")?,
                body_file.context("--category requires --body-file")?,
            )),
        };
        if role == ExecutionRole::Reviewer {
            eprintln!("role refusal: reviewer may not changelog (requires implementer or lead)");
            return Ok(9);
        }
        let (category, body) = match entry {
            Some((category, body_file)) => {
                refuse_declared_none_write(&ctx.cwd)?;
                (
                    validate_category(&category)?,
                    super::read_body_file_verbatim(&body_file)?,
                )
            }
            None => (String::new(), String::new()),
        };
        let store = ctx.store()?;
        let change = crate::context::resolve_change_or_infer(&store, &ctx.cwd, reference)?;
        let (change_id, _transition, state) = locked_state(&store, &change)?;
        // Recording a second entry replaced the first with no event saying
        // it did, an identical success message both times, and no way to see
        // what was lost. The edge is what makes the replacement inspectable;
        // the projection still emits one entry, which is a granularity
        // question this deliberately leaves where it is.
        let superseded = state.changelog.as_ref().map(|entry| entry.event_id.clone());
        let recorded = if no_entry_reason.is_some() {
            "no entry".to_owned()
        } else {
            category.clone()
        };
        let payload = Payload::ChangelogRecorded {
            category,
            body,
            supersedes: superseded.clone(),
            no_entry_reason,
        };
        ensure_append_allowed(&state, &payload)?;
        let mut event = ctx.event(&store, &change_id, payload)?;
        store.append_local_event(&mut event)?;
        match superseded {
            Some(superseded) => println!("changelog: {recorded} (supersedes {superseded})"),
            None => println!("changelog: {recorded}"),
        }
        println!("event: {}", event.event_id);
        return Ok(0);
    }

    if write {
        refuse_declared_none_write(&ctx.cwd)?;
    }
    let config = load_changelog_config(ctx)?;

    if let Some(reference) = reference {
        if write {
            bail!("--write cannot be used with CHANGE");
        }
        let store = ctx.store()?;
        let (_, state) = ctx.load_state(&store, reference)?;
        if json {
            let entries = state
                .changelog_entry()
                .map(|entry| projected_state_entry(&state, entry))
                .into_iter()
                .collect();
            let projection = ChangelogProjection {
                schema: CHANGELOG_SCHEMA,
                boundary: None,
                target: &config.target,
                renderer: &config.renderer,
                entries,
            };
            println!("{}", serde_json::to_string_pretty(&projection)?);
        } else if let Some(entry) = state.changelog {
            print_entry(&state.slug, &entry, provenance);
        }
        return Ok(0);
    }

    if provenance && write {
        bail!("--provenance cannot be used with --write");
    }
    let store = ctx.store()?;
    let boundary = match since {
        Some(revision) => Some(gitio::rev_parse(&ctx.cwd, &revision)?),
        None => latest_release_tag(&ctx.cwd)?
            .map(|tag| gitio::rev_parse(&ctx.cwd, &format!("refs/tags/{tag}")))
            .transpose()?,
    };
    let states = if write {
        ctx.load_all_states(&store)?
    } else {
        store.readable_states()?
    };
    let mut entries = states
        .values()
        .filter_map(|state| projected_entry(&ctx.cwd, state, boundary.as_deref()))
        .collect::<Result<Vec<_>>>()?;
    entries.sort_by(|(left_event, _), (right_event, _)| right_event.cmp(left_event));
    let entries = entries
        .into_iter()
        .map(|(_, entry)| entry)
        .collect::<Vec<_>>();

    let projection = ChangelogProjection {
        schema: CHANGELOG_SCHEMA,
        boundary: boundary.as_deref(),
        target: &config.target,
        renderer: &config.renderer,
        entries,
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&projection)?);
        return Ok(0);
    }
    if let Some(command) = &config.command {
        if keep_unrecorded {
            bail!("--keep-unrecorded applies only to the {CHANGELOG_RENDERER} renderer");
        }
        return render_with_command(ctx, &config, command, &projection, provenance, write);
    }

    let rendered = render_unreleased(&projection.entries, provenance);
    if !write {
        print!("{rendered}");
        return Ok(0);
    }
    match write_changelog(ctx, &config, &rendered, keep_unrecorded)? {
        WriteOutcome::Written => Ok(0),
        WriteOutcome::Unwritable(reason) => {
            eprintln!("{} {reason}; nothing was written", config.target);
            eprintln!(
                "a project whose file follows another convention can select renderer = \
                 \"{COMMAND_RENDERER}\" with a renderer_command in {CHANGELOG_CONFIG}"
            );
            Ok(1)
        }
        WriteOutcome::Unrecorded(paragraphs) => {
            eprintln!(
                "{} holds prose no recorded changelog entry produced; nothing was written:",
                config.target
            );
            for paragraph in &paragraphs {
                eprintln!("  {paragraph}");
            }
            eprintln!(
                "record each on the change that made it with arc changelog CHANGE --category \
                 CATEGORY --body-file FILE, or keep them with --keep-unrecorded"
            );
            Ok(1)
        }
    }
}

/// What one `--write` did to the target file.
enum WriteOutcome {
    Written,
    /// The target holds nothing this renderer can replace: the file is
    /// missing, or it has no `## [Unreleased]` heading. The reason completes
    /// a sentence whose subject is the target.
    Unwritable(&'static str),
    /// The block holds prose the ledger cannot account for, and replacing it
    /// would destroy the only copy. Each unaccounted paragraph is named by
    /// enough of itself to find it in the file.
    Unrecorded(Vec<String>),
}

/// Whether `tag` marks a release. Arc writes `checkpoint/*` itself; every other
/// name is the repository's own convention and stays a boundary.
fn is_release_tag(tag: &str) -> bool {
    !tag.starts_with("checkpoint/")
}

/// Resolve the latest release tag reachable from `HEAD`, ignoring
/// `checkpoint/*` so checkpoints never hide unreleased changes.
fn latest_release_tag(cwd: &Path) -> Result<Option<String>> {
    let Some(latest) = gitio::latest_tag(cwd)? else {
        return Ok(None);
    };
    if is_release_tag(&latest) {
        return Ok(Some(latest));
    }
    let output = gitio::git_command_for(cwd)
        .args([
            "describe",
            "--tags",
            "--abbrev=0",
            "--exclude",
            "checkpoint/*",
        ])
        .current_dir(cwd)
        .counted_output()
        .with_context(|| format!("failed to run git in {}", cwd.display()))?;
    if output.status.success() {
        let tag = String::from_utf8_lossy(&output.stdout).trim().to_string();
        Ok((!tag.is_empty()).then_some(tag))
    } else {
        Ok(None)
    }
}

fn projected_entry<'a>(
    cwd: &Path,
    state: &'a ChangeState,
    boundary: Option<&str>,
) -> Option<Result<(String, ProjectedEntry<'a>)>> {
    let closure = state.closure.as_ref()?;
    if closure.outcome != Closure::Integrated {
        return None;
    }
    let integrated_commit = closure.integrated_commit.as_deref()?;
    let entry = state.changelog_entry()?;
    if let Some(boundary) = boundary {
        match gitio::ancestry(cwd, integrated_commit, boundary) {
            Ok(gitio::Ancestry::Ancestor) => return None,
            Ok(gitio::Ancestry::NotAncestor) => {}
            Ok(gitio::Ancestry::Unanswered(reason)) => {
                eprintln!(
                    "warning: skipping changelog entry for {} ({}): {reason}",
                    state.slug, state.change_id
                );
                return None;
            }
            Err(error) => return Some(Err(error)),
        }
    }
    Some(Ok((
        closure.event_id.clone(),
        projected_state_entry(state, entry),
    )))
}

fn projected_state_entry<'a>(
    state: &'a ChangeState,
    entry: &'a ChangelogEntry,
) -> ProjectedEntry<'a> {
    let integrated = state
        .closure
        .as_ref()
        .filter(|closure| closure.outcome == Closure::Integrated);
    ProjectedEntry {
        change_id: &state.change_id,
        change: &state.slug,
        category: &entry.category,
        body: &entry.body,
        integrated_commit: integrated.and_then(|closure| closure.integrated_commit.as_deref()),
        integrated_at: integrated.map(|closure| &closure.created_at),
        recorded: RecordedProvenance {
            event_id: &entry.event_id,
            actor: &entry.actor,
            on_behalf_of: entry.on_behalf_of.as_deref(),
            effective_author: entry.effective_author(),
            harness: entry.harness.as_deref(),
            session: entry.session.as_deref(),
            created_at: &entry.created_at,
        },
    }
}

fn render_unreleased(entries: &[ProjectedEntry<'_>], provenance: bool) -> String {
    let mut rendered = String::from("## [Unreleased]\n");
    for (comparison, heading) in CANONICAL_CATEGORIES {
        let category_entries = entries
            .iter()
            .filter(|entry| entry.category.eq_ignore_ascii_case(comparison));
        render_category(&mut rendered, heading, category_entries, provenance);
    }

    let mut custom = BTreeMap::<&str, Vec<&ProjectedEntry<'_>>>::new();
    for entry in entries {
        if canonical_category(entry.category).is_none() {
            custom.entry(entry.category).or_default().push(entry);
        }
    }
    for (heading, category_entries) in custom {
        render_category(
            &mut rendered,
            heading,
            category_entries.into_iter(),
            provenance,
        );
    }
    rendered
}

const CANONICAL_CATEGORIES: [(&str, &str); 6] = [
    ("added", "Added"),
    ("changed", "Changed"),
    ("deprecated", "Deprecated"),
    ("removed", "Removed"),
    ("fixed", "Fixed"),
    ("security", "Security"),
];
const CHANGELOG_LINE_WIDTH: usize = 75;

fn canonical_category(category: &str) -> Option<&'static str> {
    CANONICAL_CATEGORIES
        .iter()
        .find_map(|(comparison, heading)| {
            category
                .eq_ignore_ascii_case(comparison)
                .then_some(*heading)
        })
}

/// Fill `line`'s words into lines of at most `width` columns; a word wider
/// than that sits alone. No line after the first begins with a word that
/// would open a block there: the words before it move down with it, and a
/// word with only one word above it stays on that word's line.
fn wrap_words(line: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    for word in line.split_whitespace() {
        let candidate_width = current
            .iter()
            .map(|placed| placed.chars().count() + 1)
            .sum::<usize>()
            + word.chars().count();
        if current.is_empty() || candidate_width <= width {
            current.push(word);
            continue;
        }
        // The next line starts at `start`: the words from there on move down.
        let leading = |start: usize| current.get(start).copied().unwrap_or(word);
        let mut start = current.len();
        while start > 1 && opens_block(leading(start)) {
            start -= 1;
        }
        if !opens_block(leading(start)) {
            let next = current.split_off(start);
            lines.push(std::mem::replace(&mut current, next).join(" "));
        }
        current.push(word);
    }
    if !current.is_empty() {
        lines.push(current.join(" "));
    }
    lines
}

/// Whether `word`, first on a line, could open a block Markdown reads in
/// place of the paragraph that line continues: a list marker, a heading, a
/// block quote, a code fence, an HTML block, or a rule or setext underline.
fn opens_block(word: &str) -> bool {
    line_marker(&format!("{word} ")).is_some()
        || (word.len() <= 6 && word.chars().all(|c| c == '#'))
        || word.starts_with(['>', '<'])
        || word.starts_with("```")
        || word.starts_with("~~~")
        || word.chars().all(|c| matches!(c, '-' | '=' | '*' | '_'))
}

/// The marker a line begins with: its indent, then a `-`, `*`, or `+`
/// bullet, or a number of one to nine digits closed by `.` or `)`, then a
/// space, a tab, or the end of the line. An author who wrote their own list
/// chose the markers, the numbers, and the nesting; they did not choose the
/// column the file wraps
/// at, so the prefix survives and the text after it is still wrapped.
fn line_marker(line: &str) -> Option<&str> {
    let indent = lead(line).len();
    let rest = &line[indent..];
    let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    let token = if rest.starts_with(['-', '*', '+']) {
        1
    } else if (1..=9).contains(&digits) && rest[digits..].starts_with(['.', ')']) {
        digits + 1
    } else {
        return None;
    };
    if rest.len() == token {
        return Some(line);
    }
    rest[token..]
        .starts_with([' ', '\t'])
        .then(|| &line[..indent + token + 1])
}

/// Whether a line beginning with `marker` opens an item instead of joining
/// the paragraph or item above it, whose own marker is `above`. A bullet
/// always opens one. A number opens one only when it is 1 or the unit above
/// is a numbered item; elsewhere, as CommonMark reads it, the line is a
/// wrapped sentence that happens to begin with a number.
fn interrupts(marker: &str, above: Option<&str>) -> bool {
    match ordinal(marker) {
        None => true,
        Some(number) => number.trim_start_matches('0') == "1" || above.and_then(ordinal).is_some(),
    }
}

/// The number of a numbered marker; a bullet has none.
fn ordinal(marker: &str) -> Option<&str> {
    let token = marker.trim();
    let number = &token[..token.len() - 1];
    (!number.is_empty()).then_some(number)
}

/// Recorded bodies are free text and predate any convention about list
/// markers, so a release block would otherwise mix bulleted and bare entries.
/// Normalise at render time rather than at write time: the event keeps exactly
/// what its author recorded, and the projection decides how a release reads.
/// A body that already leads with a marker keeps the markers and nesting its
/// author chose; only the bullet arc would otherwise have added is withheld.
///
/// Each paragraph and list item is refilled to the width as one unit, so an
/// entry renders the same whatever column its author wrapped it at. Every
/// line keeps its column within the block that holds it, so Markdown reads
/// the same items, paragraphs, and fences in the entry as in the body. A
/// fenced or indented code block keeps its lines, trailing whitespace
/// included. In a bare body, the item's indentation goes in front of each non-empty line,
/// and each tab in front of the line's text becomes the spaces it stood
/// for, since how far a tab reaches depends on the column it starts at.
fn as_list_item(body: &str) -> String {
    let blocks = body_blocks(body);
    let Some(first) = blocks.first() else {
        return String::new();
    };
    let authored = matches!(
        first,
        Block::Prose {
            marker: Some(_),
            ..
        } | Block::Fenced {
            markers: Some(_),
            ..
        }
    );
    // A bare body becomes one item: everything sits under the text of the
    // bullet that opens it.
    let base = if authored { "" } else { "  " };

    let mut lines = Vec::new();
    for block in &blocks {
        match block {
            Block::Blank => lines.push(String::new()),
            Block::Fenced { .. } | Block::Indented { .. } => {
                let (markers, fenced) = match block {
                    Block::Fenced { markers, lines } => (*markers, lines),
                    Block::Indented { lines } => (None, lines),
                    _ => unreachable!(),
                };
                lines.extend(fenced.iter().enumerate().map(|(index, line)| {
                    if base.is_empty() || line.is_empty() {
                        return (*line).to_string();
                    }
                    let held = match markers {
                        Some(markers) if index == 0 => markers.len(),
                        _ => lead(line).len(),
                    };
                    format!("{base}{}{}", untabbed(&line[..held]), &line[held..])
                }));
            }
            Block::Prose { opener, words, .. } => {
                let opener = format!("{base}{opener}");
                if words.is_empty() {
                    lines.push(opener.trim_end().to_string());
                    continue;
                }
                let continuation = " ".repeat(opener.chars().count());
                let width = CHANGELOG_LINE_WIDTH.saturating_sub(opener.chars().count());
                for (index, wrapped) in wrap_words(&words.join(" "), width).into_iter().enumerate()
                {
                    let prefix = if index == 0 { &opener } else { &continuation };
                    lines.push(format!("{prefix}{wrapped}"));
                }
            }
        }
    }
    if !authored {
        if matches!(first, Block::Indented { .. })
            || matches!(first, Block::Fenced { lines, .. } if !lead(lines[0]).is_empty())
        {
            lines.insert(0, "-".to_string());
        } else {
            lines[0].replace_range(..base.len(), "- ");
        }
    }
    lines.join("\n")
}

/// One unit of a recorded body as the changelog renders it.
enum Block<'a> {
    /// A paragraph break; runs of blank lines collapse to one.
    Blank,
    /// A fenced code block, fences included, kept line for line, and the
    /// list markers its opening line begins with, through the whitespace in
    /// front of the fence, when the fence is the first block of the item
    /// that line opens.
    Fenced {
        markers: Option<&'a str>,
        lines: Vec<&'a str>,
    },
    /// Indented code, including internal blank lines, kept line for line.
    Indented { lines: Vec<&'a str> },
    /// A paragraph or list item: the marker that opens it, if any, what goes
    /// in front of its words, and every word of its lines in order. An item
    /// opens with its markers, the whitespace among them written as spaces
    /// of the same width, out to the column its text starts at; a paragraph
    /// opens with spaces out to the text of the block holding it.
    Prose {
        marker: Option<&'a str>,
        opener: String,
        words: Vec<&'a str>,
    },
}

/// An open code fence, as CommonMark delimits one: the character its run is
/// drawn with, the run's length, and the column the text of the block holding
/// it starts at, the body's own left edge or a list item's text.
struct Fence {
    mark: char,
    run: usize,
    container: usize,
}

impl Fence {
    /// The fence the text of `line` from byte `from` opens in a block whose
    /// text starts at `container`: a run of three or more backticks or
    /// tildes indented at most three columns past it. A backtick run followed
    /// by another backtick on the line is inline code and opens nothing.
    fn opened_by(line: &str, from: usize, container: usize) -> Option<Self> {
        let (indent, mark, run, after) = fence_run(line, from)?;
        (run >= 3
            && (container..container + 4).contains(&indent)
            && !(mark == '`' && after.contains('`')))
        .then_some(Self {
            mark,
            run,
            container,
        })
    }

    /// Whether `line` closes this fence: a run of the same character at
    /// least as long, nothing after it but whitespace, and indented at most
    /// three columns past the container; deeper, the line is content.
    fn closed_by(&self, line: &str) -> bool {
        fence_run(line, 0).is_some_and(|(indent, mark, run, after)| {
            mark == self.mark
                && run >= self.run
                && after.trim().is_empty()
                && (self.container..self.container + 4).contains(&indent)
        })
    }

    /// Whether `line` stays in the block holding this fence: it is blank or
    /// indented to the container. A line left of it ends that block, and the
    /// fence with it.
    fn holds(&self, line: &str) -> bool {
        line.trim().is_empty() || indent_of(line) >= self.container
    }
}

/// The whitespace `line` begins with.
fn lead(line: &str) -> &str {
    &line[..line.len() - line.trim_start().len()]
}

/// The column `line`'s text starts at.
fn indent_of(line: &str) -> usize {
    column_after(lead(line), 0)
}

/// The column `text` ends at when it starts at column `start`. Markdown
/// reads indentation with a tab stop every four columns: a tab advances to
/// the next stop, any other character one column.
fn column_after(text: &str, start: usize) -> usize {
    text.chars().fold(start, |column, c| match c {
        '\t' => column + 4 - column % 4,
        _ => column + 1,
    })
}

/// `prefix`, read from column 0, with each tab written as the spaces that
/// reach the same tab stop.
fn untabbed(prefix: &str) -> String {
    prefix.chars().fold(String::new(), |mut spaced, c| {
        if c == '\t' {
            let column = spaced.chars().count();
            spaced.push_str(&" ".repeat(4 - column % 4));
        } else {
            spaced.push(c);
        }
        spaced
    })
}

/// The list items `line` opens, from the one `marker` opens inward: the
/// column each one's text starts at, outermost first, and the byte the
/// innermost one's text begins at. An item's text starts past its marker
/// and the one to four columns of whitespace after it, and a marker there
/// opens an item nested in it. An empty item, or one whose text sits five
/// or more columns out, starts one column past its marker and opens none.
fn opened_items(line: &str, marker: &str) -> (Vec<usize>, usize) {
    let mut columns = Vec::new();
    let mut end = marker.len();
    loop {
        let token_end = end - usize::from(line[..end].ends_with([' ', '\t']));
        let marker_end = column_after(&line[..token_end], 0);
        let text = line[token_end..].trim_start_matches([' ', '\t']);
        let start = line.len() - text.len();
        let gap = column_after(&line[token_end..start], marker_end) - marker_end;
        if text.is_empty() || gap > 4 {
            columns.push(marker_end + 1);
            return (columns, end);
        }
        columns.push(marker_end + gap);
        match line_marker(text) {
            Some(nested) => end = start + nested.len(),
            None => return (columns, start),
        }
    }
}

/// The column the text of `line` from byte `from` starts at, the backtick
/// or tilde that begins that text, the length of that character's run, and
/// the text after the run.
fn fence_run(line: &str, from: usize) -> Option<(usize, char, usize, &str)> {
    let text = line[from..].trim_start();
    let mark = text
        .chars()
        .next()
        .filter(|mark| matches!(mark, '`' | '~'))?;
    let after = text.trim_start_matches(mark);
    let column = column_after(&line[..line.len() - text.len()], 0);
    Some((column, mark, text.len() - after.len(), after))
}

/// Split a body into paragraphs, list items, fenced blocks, and indented
/// code. A line joins the paragraph or item above it unless a blank line,
/// a fence, or a list marker of its own separates them. Indented code opens
/// four columns past its container when the line continues no paragraph. A fence opens on a line of its own or
/// after the markers of the items its line opens, as the first block of the
/// innermost. A fence left open runs to the end of the block holding it,
/// every line its content; blank lines after the last block are dropped.
fn body_blocks(body: &str) -> Vec<Block<'_>> {
    let mut blocks: Vec<Block<'_>> = Vec::new();
    let mut fence: Option<Fence> = None;
    let mut indented: Option<usize> = None;
    // The text column of each list item still open, outermost first.
    let mut items: Vec<usize> = Vec::new();
    for line in body.lines() {
        let trimmed = line.trim();
        let indent = indent_of(line);
        if fence.as_ref().is_some_and(|open| !open.holds(line)) {
            fence = None;
        }
        if let Some(open) = &fence {
            if let Some(Block::Fenced { lines, .. }) = blocks.last_mut() {
                lines.push(line);
            }
            if open.closed_by(line) {
                fence = None;
            }
            continue;
        }
        if let Some(container) = indented {
            if trimmed.is_empty() || indent >= container + 4 {
                if let Some(Block::Indented { lines }) = blocks.last_mut() {
                    lines.push(line);
                }
                continue;
            }
            finish_indented(&mut blocks);
            indented = None;
        }
        if trimmed.is_empty() {
            if !matches!(blocks.last(), None | Some(Block::Blank)) {
                blocks.push(Block::Blank);
            }
            continue;
        }
        let container = items
            .iter()
            .rev()
            .find(|&&column| column <= indent)
            .copied()
            .unwrap_or(0);
        let paragraph =
            matches!(blocks.last(), Some(Block::Prose { words, .. }) if !words.is_empty());
        if !paragraph && indent >= container + 4 {
            items.retain(|&column| column <= container);
            indented = Some(container);
            blocks.push(Block::Indented { lines: vec![line] });
            continue;
        }
        let marker = line_marker(line).filter(|marker| match blocks.last() {
            Some(Block::Prose { marker: above, .. }) => interrupts(marker, *above),
            _ => true,
        });
        // The column the block holding the rest of the line starts at, and
        // the byte that rest begins at: past the markers of the items the
        // line opens, or the whole line within the items open above it.
        let (container, from) = match marker {
            Some(marker) => {
                let (opened, from) = opened_items(line, marker);
                items.retain(|&column| column <= indent);
                items.extend(opened);
                (items[items.len() - 1], from)
            }
            None => {
                let container = items.iter().rev().find(|&&column| column <= indent);
                (container.copied().unwrap_or(0), 0)
            }
        };
        if let Some(open) = Fence::opened_by(line, from, container) {
            items.retain(|&column| column <= container);
            fence = Some(open);
            blocks.push(Block::Fenced {
                markers: marker.map(|_| &line[..from]),
                lines: vec![line],
            });
            continue;
        }
        if marker.is_none() {
            if let Some(Block::Prose { words, .. }) = blocks.last_mut() {
                if !words.is_empty() {
                    words.extend(trimmed.split_whitespace());
                    continue;
                }
            }
            items.retain(|&column| column <= indent);
        }
        let opener = match marker {
            Some(_) => format!("{:<container$}", untabbed(&line[..from]).trim_end()),
            None => " ".repeat(container),
        };
        blocks.push(Block::Prose {
            marker,
            opener,
            words: line[from..].split_whitespace().collect(),
        });
    }
    if indented.is_some() {
        finish_indented(&mut blocks);
    }
    if matches!(blocks.last(), Some(Block::Blank)) {
        blocks.pop();
    }
    blocks
}

/// Blank lines after indented code separate blocks rather than belong to code.
fn finish_indented(blocks: &mut Vec<Block<'_>>) {
    if let Some(Block::Indented { lines }) = blocks.last_mut() {
        let mut trailing = false;
        while lines.last().is_some_and(|line| line.trim().is_empty()) {
            lines.pop();
            trailing = true;
        }
        if trailing {
            blocks.push(Block::Blank);
        }
    }
}

fn render_category<'a>(
    rendered: &mut String,
    heading: &str,
    entries: impl Iterator<Item = &'a ProjectedEntry<'a>>,
    provenance: bool,
) {
    let entries = entries.collect::<Vec<_>>();
    if entries.is_empty() {
        return;
    }
    rendered.push_str("\n### ");
    rendered.push_str(heading);
    rendered.push_str("\n\n");
    for (index, entry) in entries.iter().enumerate() {
        rendered.push_str(&as_list_item(entry.body));
        rendered.push('\n');
        if provenance {
            rendered.push_str(&provenance_line(entry));
            rendered.push('\n');
        }
        if index + 1 < entries.len() {
            rendered.push('\n');
        }
    }
}

fn print_entry(change: &str, entry: &ChangelogEntry, provenance: bool) {
    match &entry.no_entry_reason {
        Some(reason) => println!("no entry: {reason}"),
        None => {
            println!("### {}\n", entry.category);
            print!("{}", entry.body);
        }
    }
    if provenance {
        if !entry.body.ends_with('\n') && entry.is_entry() {
            println!();
        }
        println!(
            "{}",
            provenance_text(
                [
                    change,
                    &entry.event_id,
                    &entry.actor,
                    entry.on_behalf_of.as_deref().unwrap_or("-"),
                    entry.harness.as_deref().unwrap_or("-"),
                    &entry.created_at.to_string(),
                ],
                entry.session.as_deref(),
            )
        );
    }
}

fn validate_reason(reason: &str) -> Result<String> {
    let reason = reason.trim();
    if reason.is_empty() {
        bail!("--reason must say why the change needs no changelog entry");
    }
    Ok(reason.to_owned())
}

fn validate_category(category: &str) -> Result<String> {
    let category = category.trim();
    if category.is_empty() {
        bail!("changelog category must not be empty");
    }
    if category.contains(['\n', '\r']) {
        bail!("changelog category must be a single line");
    }
    Ok(category.to_owned())
}

fn provenance_line(entry: &ProjectedEntry<'_>) -> String {
    provenance_text(
        [
            entry.change,
            entry.recorded.event_id,
            entry.recorded.actor,
            entry.recorded.on_behalf_of.unwrap_or("-"),
            entry.recorded.harness.unwrap_or("-"),
            &entry.recorded.created_at.to_string(),
        ],
        entry.recorded.session,
    )
}

fn mask_session(value: &str, session: Option<&str>) -> String {
    match session.filter(|session| !session.is_empty()) {
        Some(session) => value.replace(session, "[session]"),
        None => value.to_owned(),
    }
}

/// The projection as a command renderer reads it: text output is bounded by
/// the same privacy as `--provenance`, so each entry's session field is null
/// and its id is masked as [session] in the metadata values that can embed it.
fn masked_projection(projection: &ChangelogProjection<'_>) -> Result<serde_json::Value> {
    let mut value = serde_json::to_value(projection)?;
    let entries = value["entries"].as_array_mut().into_iter().flatten();
    for (entry, projected) in entries.zip(&projection.entries) {
        let session = projected.recorded.session;
        if let Some(change) = entry.get_mut("change") {
            *change = mask_session(projected.change, session).into();
        }
        let Some(recorded) = entry.get_mut("recorded").and_then(|r| r.as_object_mut()) else {
            continue;
        };
        for field in [
            "event_id",
            "actor",
            "on_behalf_of",
            "effective_author",
            "harness",
        ] {
            if let Some(masked) = recorded
                .get(field)
                .and_then(serde_json::Value::as_str)
                .map(|text| mask_session(text, session))
            {
                recorded.insert(field.to_owned(), masked.into());
            }
        }
        recorded.insert("session".to_owned(), serde_json::Value::Null);
    }
    Ok(value)
}

fn provenance_text(values: [&str; 6], session: Option<&str>) -> String {
    let [change, event, actor, on_behalf_of, harness, created_at] =
        values.map(|value| mask_session(value, session));
    format!(
        "> arc provenance: change={change} event={event} actor={actor} on_behalf_of={on_behalf_of} harness={harness} created_at={created_at}"
    )
}

fn read_changelog_config(cwd: &Path) -> Result<ChangelogConfig> {
    let root = gitio::toplevel(cwd)?;
    let path = root.join(CHANGELOG_CONFIG);
    let mut config = match fs::read_to_string(&path) {
        Ok(contents) => toml::from_str::<ChangelogConfig>(&contents)
            .with_context(|| format!("parse {}", path.display()))?,
        Err(error) if error.kind() == ErrorKind::NotFound => ChangelogConfig::default(),
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
    };
    if let Some(reason) = config.none.as_mut() {
        let conflicts = [
            ("target", config.target.is_some()),
            ("renderer", config.renderer.is_some()),
            ("renderer_command", config.renderer_command.is_some()),
            ("renderer_timeout", config.renderer_timeout.is_some()),
        ]
        .into_iter()
        .filter_map(|(key, present)| present.then_some(key))
        .collect::<Vec<_>>();
        if !conflicts.is_empty() {
            bail!(
                "{CHANGELOG_CONFIG}: none conflicts with {}",
                conflicts.join(", ")
            );
        }
        let trimmed = reason.trim();
        if trimmed.is_empty()
            || crate::coordinate::is_placeholder(trimmed)
            || trimmed.eq_ignore_ascii_case("todo")
        {
            bail!("{CHANGELOG_CONFIG}: none must say why the repository keeps no changelog; an empty reason or placeholder is not a declaration");
        }
        *reason = trimmed.to_owned();
    }
    Ok(config)
}

/// The invoking checkout's declaration that the repository keeps no changelog.
fn repository_changelog_none(cwd: &Path) -> Result<Option<String>> {
    Ok(read_changelog_config(cwd)?.none)
}

/// The declaration as advice reads it: an unreadable `.arc/changelog.toml`
/// warns once per process and declares nothing, because advice never blocks.
pub(crate) fn advisory_changelog_none(cwd: &Path) -> Option<String> {
    static WARNED: std::sync::Once = std::sync::Once::new();
    match repository_changelog_none(cwd) {
        Ok(declared) => declared,
        Err(error) => {
            WARNED.call_once(|| {
                eprintln!("warning: could not read repository changelog declaration: {error:#}");
            });
            None
        }
    }
}

fn refuse_declared_none_write(cwd: &Path) -> Result<()> {
    if let Some(reason) = repository_changelog_none(cwd)? {
        bail!("{CHANGELOG_CONFIG} declares none = {reason:?}; changelog writes are disabled");
    }
    Ok(())
}

fn load_changelog_config(ctx: &Ctx) -> Result<Changelog> {
    let config = read_changelog_config(&ctx.cwd)?;
    let target = config
        .target
        .unwrap_or_else(|| DEFAULT_CHANGELOG_TARGET.into());
    let renderer = config.renderer.unwrap_or_else(|| CHANGELOG_RENDERER.into());
    let renderer_command = config.renderer_command.unwrap_or_default();
    let command = match renderer.as_str() {
        CHANGELOG_RENDERER => {
            if !renderer_command.is_empty() {
                bail!("{CHANGELOG_CONFIG}: renderer_command applies only to renderer `{COMMAND_RENDERER}`");
            }
            if config.renderer_timeout.is_some() {
                bail!("{CHANGELOG_CONFIG}: renderer_timeout applies only to renderer `{COMMAND_RENDERER}`");
            }
            None
        }
        COMMAND_RENDERER => {
            if renderer_command.first().is_none_or(String::is_empty) {
                bail!(
                    "{CHANGELOG_CONFIG}: renderer `{COMMAND_RENDERER}` requires a non-empty \
                     renderer_command, the argv of the program that renders the target"
                );
            }
            let timeout = config
                .renderer_timeout
                .as_deref()
                .unwrap_or(DEFAULT_RENDERER_TIMEOUT);
            let timeout = parse_duration(timeout)
                .with_context(|| format!("{CHANGELOG_CONFIG}: renderer_timeout"))?;
            Some(CommandRenderer {
                argv: renderer_command,
                timeout: Duration::from_secs(timeout),
            })
        }
        other => bail!(
            "{CHANGELOG_CONFIG}: unsupported changelog renderer `{other}`; expected \
             `{CHANGELOG_RENDERER}` or `{COMMAND_RENDERER}`"
        ),
    };
    normalize_target(&target)?;
    Ok(Changelog {
        target,
        renderer,
        command,
    })
}

/// Hand the projection to the project's renderer. A read prints its answer;
/// a write replaces the target with it. Anything short of an answer leaves
/// the target byte-identical, says why on stderr, and exits 1.
fn render_with_command(
    ctx: &Ctx,
    config: &Changelog,
    command: &CommandRenderer,
    projection: &ChangelogProjection<'_>,
    provenance: bool,
    write: bool,
) -> Result<i32> {
    let root = gitio::toplevel(&ctx.cwd)?;
    let path = target_path(&root, &config.target)?;
    let target_content = if write {
        match fs::read(&path) {
            Ok(bytes) => match String::from_utf8(bytes) {
                Ok(content) => Some(content),
                Err(_) => {
                    eprintln!(
                        "{} is not UTF-8, so the renderer cannot be given it; nothing was written",
                        config.target
                    );
                    return Ok(1);
                }
            },
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
        }
    } else {
        None
    };
    let request = RenderRequest {
        schema: RENDER_REQUEST_SCHEMA,
        operation: if write { "write" } else { "render" },
        target: &config.target,
        target_content: target_content.as_deref(),
        include_provenance: provenance,
        projection: masked_projection(projection)?,
    };
    let request = serde_json::to_vec(&request)?;
    let confinement = crate::confinement::for_checkout(&root)?;
    let _confinement = crate::confinement::Scope::new(&confinement);
    let outcome = changelog_render::run(
        "changelog renderer",
        &command.argv,
        &root,
        Some(&request),
        command.timeout,
    )?;
    let consequence = if write {
        format!("{} was not written", config.target)
    } else {
        "nothing was rendered".to_owned()
    };
    let rendered = match outcome {
        Ok(rendered) if write && rendered.is_empty() => {
            eprintln!(
                "changelog renderer `{}` printed nothing; {consequence}",
                command.argv.join(" ")
            );
            return Ok(1);
        }
        Ok(rendered) => rendered,
        Err(refusal) => {
            eprintln!(
                "changelog renderer `{}` {}; {consequence}",
                command.argv.join(" "),
                refusal.cause
            );
            if !refusal.stderr_tail.trim().is_empty() {
                eprintln!("renderer stderr:");
                eprint!("{}", refusal.stderr_tail);
                if !refusal.stderr_tail.ends_with('\n') {
                    eprintln!();
                }
            }
            return Ok(1);
        }
    };
    if write {
        replace_target(&path, rendered.as_bytes())?;
    } else {
        print!("{rendered}");
    }
    Ok(0)
}

/// Replace the target atomically, through a symlink to the file it names, and
/// keep the permission bits it had. A new file gets the umask's.
fn replace_target(path: &Path, contents: &[u8]) -> Result<()> {
    let (path, mode) = match fs::canonicalize(path) {
        Ok(resolved) => {
            let bits = fs::metadata(&resolved)
                .with_context(|| format!("read {}", resolved.display()))?
                .permissions()
                .mode();
            (resolved, FileMode::Keep(bits & 0o777))
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {
            (path.to_path_buf(), FileMode::Create(0o666))
        }
        Err(error) => return Err(error).with_context(|| format!("resolve {}", path.display())),
    };
    write_atomically(&path, contents, mode)
}

fn normalize_target(target: &str) -> Result<PathBuf> {
    let path = Path::new(target);
    if path.is_absolute() {
        bail!("changelog target must stay inside the repository");
    }
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => normalized.push(part),
            Component::CurDir => {}
            Component::ParentDir if normalized.pop() => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                bail!("changelog target must stay inside the repository");
            }
        }
    }
    if normalized.as_os_str().is_empty() {
        bail!("changelog target must name a repository-relative file");
    }
    Ok(normalized)
}

fn target_path(root: &Path, target: &str) -> Result<PathBuf> {
    let path = root.join(normalize_target(target)?);
    let canonical_root =
        fs::canonicalize(root).with_context(|| format!("resolve {}", root.display()))?;
    let containment_probe = if path.exists() {
        fs::canonicalize(&path).with_context(|| format!("resolve {}", path.display()))?
    } else {
        let parent = path
            .parent()
            .context("changelog target has no parent directory")?;
        fs::canonicalize(parent).with_context(|| format!("resolve {}", parent.display()))?
    };
    if !containment_probe.starts_with(&canonical_root) {
        bail!("changelog target must stay inside the repository");
    }
    Ok(path)
}

/// One prose unit of a release block: a heading, a bullet with the lines
/// wrapped under it, or one paragraph of a body that holds several. A column
/// is a rendering choice rather than prose, so a paragraph is judged by its
/// words alone.
struct Paragraph {
    /// The lines the file holds, without trailing whitespace.
    lines: Vec<String>,
    /// The words of those lines, without the bullet marker, indentation, or
    /// the columns they happen to be wrapped at.
    prose: String,
}

impl Paragraph {
    /// Enough of the paragraph to find it in the file.
    fn summary(&self) -> String {
        match self.lines.split_first() {
            Some((first, [])) => first.clone(),
            Some((first, _)) => format!("{first} ..."),
            None => String::new(),
        }
    }
}

/// Split prose into paragraphs. A blank line ends one; a heading, or a list
/// marker that opens an item where the renderer would open one, starts one,
/// so an author's own list stays as many units as it has items. The
/// unrecorded marker carries no prose and delimits rather than joins.
fn paragraphs(text: &str) -> Vec<Paragraph> {
    let mut paragraphs = Vec::new();
    let mut lines: Vec<String> = Vec::new();
    let mut flush = |lines: &mut Vec<String>| {
        if !lines.is_empty() {
            let taken = std::mem::take(lines);
            paragraphs.push(Paragraph {
                prose: prose_of(&taken),
                lines: taken,
            });
        }
    };
    for line in text.lines() {
        let line = line.trim_end();
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed == UNRECORDED_MARKER {
            flush(&mut lines);
            continue;
        }
        let opens_item = line_marker(line).is_some_and(|marker| {
            lines
                .first()
                .is_none_or(|first| interrupts(marker, line_marker(first)))
        });
        if trimmed.starts_with('#') || opens_item {
            flush(&mut lines);
        }
        lines.push(line.to_owned());
    }
    flush(&mut lines);
    paragraphs
}

/// The words of one paragraph, each run of whitespace collapsed to a single
/// space and the leading bullet marker dropped.
fn prose_of(lines: &[String]) -> String {
    let mut prose = String::new();
    for (index, line) in lines.iter().enumerate() {
        let text = match (index, line_marker(line)) {
            (0, Some(marker)) => &line[marker.len()..],
            _ => line.as_str(),
        };
        for word in text.split_whitespace() {
            if !prose.is_empty() {
                prose.push(' ');
            }
            prose.push_str(word);
        }
    }
    prose
}

/// The paragraphs of a release block whose prose the projection does not
/// produce, in the order the file holds them.
fn unrecorded_paragraphs(block: &str, projected: &str) -> Vec<Paragraph> {
    let recorded = paragraphs(projected)
        .into_iter()
        .map(|paragraph| paragraph.prose)
        .collect::<HashSet<_>>();
    paragraphs(block)
        .into_iter()
        .filter(|paragraph| !recorded.contains(&paragraph.prose))
        .collect()
}

fn write_changelog(
    ctx: &Ctx,
    config: &Changelog,
    rendered: &str,
    keep_unrecorded: bool,
) -> Result<WriteOutcome> {
    let root = gitio::toplevel(&ctx.cwd)?;
    let path = target_path(&root, &config.target)?;
    let original = match fs::read_to_string(&path) {
        Ok(original) => original,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Ok(WriteOutcome::Unwritable(
                "does not exist, and the keep-a-changelog renderer does not create it",
            ))
        }
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
    };
    let heading = "## [Unreleased]";
    let Some(heading_start) = original.match_indices(heading).find_map(|(offset, _)| {
        let line_start = offset == 0 || original.as_bytes()[offset - 1] == b'\n';
        let line_end = original
            .as_bytes()
            .get(offset + heading.len())
            .is_none_or(|byte| *byte == b'\n' || *byte == b'\r');
        (line_start && line_end).then_some(offset)
    }) else {
        return Ok(WriteOutcome::Unwritable(
            "holds no `## [Unreleased]` heading for the keep-a-changelog renderer to replace",
        ));
    };
    let after_heading = original[heading_start..]
        .find('\n')
        .map(|offset| heading_start + offset + 1)
        .unwrap_or(original.len());
    // The block runs to the next release heading, or to the end of a file
    // that has never been released.
    let next_release = original[after_heading..]
        .match_indices("## [")
        .find_map(|(offset, _)| {
            let absolute = after_heading + offset;
            (original.as_bytes()[absolute - 1] == b'\n').then_some(absolute)
        });
    let block_end = next_release.unwrap_or(original.len());
    let replacement = rendered
        .strip_prefix("## [Unreleased]\n")
        .expect("renderer always emits the unreleased heading");
    // The projection is authoritative only over the entries it can produce.
    // Prose the ledger never saw exists in the file and nowhere else, so the
    // write either keeps it under the marker or declines to run at all.
    let unrecorded = unrecorded_paragraphs(&original[after_heading..block_end], replacement);
    if !unrecorded.is_empty() && !keep_unrecorded {
        return Ok(WriteOutcome::Unrecorded(
            unrecorded.iter().map(Paragraph::summary).collect(),
        ));
    }
    let mut block = String::new();
    if !unrecorded.is_empty() {
        block.push('\n');
        block.push_str(UNRECORDED_MARKER);
        block.push_str("\n\n");
        for (index, paragraph) in unrecorded.iter().enumerate() {
            if index > 0 {
                block.push('\n');
            }
            for line in &paragraph.lines {
                block.push_str(line);
                block.push('\n');
            }
        }
    }
    block.push_str(replacement);
    let mut updated = String::with_capacity(original.len() + block.len());
    updated.push_str(&original[..after_heading]);
    if !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(&block);
    if let Some(next_release) = next_release {
        if !block.ends_with("\n\n") {
            updated.push('\n');
        }
        updated.push_str(&original[next_release..]);
    }
    replace_target(&path, updated.as_bytes())?;
    Ok(WriteOutcome::Written)
}

#[cfg(test)]
mod tests {
    use super::{as_list_item, paragraphs, render_category, ProjectedEntry, RecordedProvenance};

    fn assert_block_render(body: &str, expected: &str, authored: bool) {
        let rendered = as_list_item(body);
        assert_eq!(rendered, expected);
        if std::process::Command::new("cmark-gfm")
            .arg("--version")
            .output()
            .is_err()
        {
            return;
        }
        let source = if authored {
            body.to_string()
        } else {
            format!(
                "-\n{}",
                body.lines()
                    .map(|line| format!(
                        "  {}{}",
                        super::untabbed(super::lead(line)),
                        &line[super::lead(line).len()..]
                    ))
                    .collect::<Vec<_>>()
                    .join("\n")
            )
        };
        let parse = |markdown: &str| {
            use std::process::{Command, Stdio};
            let mut child = Command::new("cmark-gfm")
                .arg("--nobreaks")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            crate::process_group::write_input(
                &mut child.stdin.take().unwrap(),
                markdown.as_bytes(),
            )
            .unwrap();
            let output = child.wait_with_output().unwrap();
            assert!(output.status.success());
            output.stdout
        };
        assert_eq!(parse(&source), parse(&rendered));
    }

    #[test]
    fn block_edge_indented_first_fence_keeps_container() {
        assert_block_render(
            " ````\n\t```\ncode\n ````",
            "-\n   ````\n      ```\n  code\n   ````",
            false,
        );
    }

    #[test]
    fn block_edge_empty_item_keeps_marker() {
        for marker in ["- ", "-"] {
            assert_block_render(
                &format!("{marker}\n  ```\n  code\n  ```"),
                "-\n  ```\n  code\n  ```",
                true,
            );
            assert_block_render(
                &format!("Example:\n{marker}\n  ```\n  code\n  ```"),
                "- Example:\n  -\n    ```\n    code\n    ```",
                false,
            );
        }
    }

    #[test]
    fn block_edge_indented_code_keeps_lines() {
        assert_block_render(
            "Run:\n\n    cmd one\n    cmd two\n\nAfter.",
            "- Run:\n\n      cmd one\n      cmd two\n\n  After.",
            false,
        );
        assert_block_render(
            "    ```\n    cmd one\n\n    cmd two\n\n",
            "-\n      ```\n      cmd one\n\n      cmd two",
            false,
        );
        assert_block_render(
            "Run:\n    cmd one\n    cmd two",
            "- Run: cmd one cmd two",
            false,
        );
        assert_block_render(
            "-\n      cmd one\n      cmd two",
            "-\n      cmd one\n      cmd two",
            true,
        );
        assert_block_render(
            "\tcmd one\n\tcmd two",
            "-\n      cmd one\n      cmd two",
            false,
        );
        assert_block_render(
            "- Run:\n\n      cmd one\n      cmd two\n\n  After.",
            "- Run:\n\n      cmd one\n      cmd two\n\n  After.",
            true,
        );
    }

    #[test]
    fn bare_bodies_become_list_items_and_authored_markers_survive() {
        assert_eq!(as_list_item("Did a thing.\n"), "- Did a thing.");
        // An author who already formatted a list keeps their exact markers.
        assert_eq!(as_list_item("- Did a thing.\n"), "- Did a thing.");
        assert_eq!(as_list_item("* Did a thing."), "* Did a thing.");
        // A body its author wrapped is one item, refilled as one paragraph.
        assert_eq!(
            as_list_item("Did a thing,\nacross lines.\n"),
            "- Did a thing, across lines."
        );
        assert_eq!(as_list_item("   "), "");
    }

    #[test]
    fn a_body_renders_the_same_whatever_column_its_author_wrapped_it_at() {
        let words = concat!(
            "A change keeps its own branch from the integration target with the ",
            "fork's commits replayed onto it, and a recorded link naming the fork ",
            "and the source base, head, and tree. The link grants no review credit.",
        );
        let wrapped_at = |width: usize| {
            words
                .split_whitespace()
                .fold(vec![String::new()], |mut lines, word| {
                    let line = lines.last_mut().unwrap();
                    if !line.is_empty() && line.len() + 1 + word.len() > width {
                        lines.push(word.to_string());
                    } else {
                        if !line.is_empty() {
                            line.push(' ');
                        }
                        line.push_str(word);
                    }
                    lines
                })
                .join("\n")
        };
        let unwrapped = as_list_item(words);
        for width in [60, 78] {
            let body = format!("{}\n\nA second paragraph.\n", wrapped_at(width));
            assert_eq!(
                as_list_item(&body),
                format!("{unwrapped}\n\n  A second paragraph."),
                "wrapped at {width}"
            );
        }
        let lines = unwrapped.lines().collect::<Vec<_>>();
        for pair in lines.windows(2) {
            let next_word = pair[1].split_whitespace().next().unwrap();
            assert!(
                pair[0].chars().count() + 1 + next_word.chars().count() > 75,
                "{unwrapped}"
            );
        }
    }

    #[test]
    fn authored_items_refill_their_continuations_and_keep_their_nesting() {
        assert_eq!(
            as_list_item(concat!(
                "- a top-level item\n  continued on a second line\n",
                "  - a nested item\n    continued too\n- a second item",
            )),
            concat!(
                "- a top-level item continued on a second line\n",
                "  - a nested item continued too\n- a second item",
            )
        );
        assert_eq!(
            as_list_item("Did a thing:\n- first\n- second\n\n\n\nAfter the list."),
            "- Did a thing:\n  - first\n  - second\n\n  After the list."
        );
    }

    #[test]
    fn fenced_blocks_keep_their_lines() {
        assert_eq!(
            as_list_item("Run it:\n```\narc changelog --write\n  indented\n```\nthen look."),
            "- Run it:\n  ```\n  arc changelog --write\n    indented\n  ```\n  then look."
        );
    }

    #[test]
    fn a_fence_closes_only_on_its_own_character_and_length() {
        assert_eq!(
            as_list_item("Example:\n````md\n```\nline one\n  indented\n```\n````\nAfter."),
            "- Example:\n  ````md\n  ```\n  line one\n    indented\n  ```\n  ````\n  After."
        );
        assert_eq!(
            as_list_item("~~~\n```\n~~\n~~~~ \nthen prose"),
            "- ~~~\n  ```\n  ~~\n  ~~~~ \n  then prose"
        );
        // Text after the run, or an indent four columns into the body,
        // makes the line content rather than a closing fence.
        assert_eq!(
            as_list_item("```\n``` not a close\n    ```\n```\nthen prose"),
            "- ```\n  ``` not a close\n      ```\n  ```\n  then prose"
        );
        // A backtick run followed by another backtick is inline code.
        assert_eq!(
            as_list_item("``` x ``` opens nothing\nso this joins it"),
            "- ``` x ``` opens nothing so this joins it"
        );
    }

    #[test]
    fn fence_indents_count_from_the_block_that_holds_the_fence() {
        // The body is the container: a run four columns into it is content,
        // however far in the opener sits.
        assert_eq!(
            as_list_item("Example:\n ```\n    ```\nline one\nline two\n ```\nAfter."),
            "- Example:\n   ```\n      ```\n  line one\n  line two\n   ```\n  After."
        );
        // Inside a list item, columns count from the item's text.
        assert_eq!(
            as_list_item("- a\n  - b\n    ```\n    code\n       ```\n  after\n  this"),
            "- a\n  - b\n    ```\n    code\n       ```\n  after this"
        );
        // A line left of the item's text ends the item and its fence.
        assert_eq!(
            as_list_item("- a\n  ```\n  code\nafter\nthe item"),
            "- a\n  ```\n  code\nafter the item"
        );
        // Four columns into its container, a run opens nothing.
        assert_eq!(as_list_item("Text\n    ```\nmore"), "- Text ``` more");
    }

    #[test]
    fn indentation_counts_columns_with_a_tab_stop_every_four() {
        // Behind a tab, a run sits four columns or more into the body:
        // content, not a closing fence, so the lines after it keep their own.
        for (lead, column) in [("\t", 4), (" \t", 4), ("  \t", 4), ("\t ", 5)] {
            assert_eq!(
                as_list_item(&format!(
                    "Example:\n ```\n{lead}```\nline one\nline two\n ```\nAfter."
                )),
                format!(
                    "- Example:\n   ```\n  {}```\n  line one\n  line two\n   ```\n  After.",
                    " ".repeat(column)
                ),
                "{lead:?}"
            );
        }
        // Nor does a tab-indented run open a fence in the body.
        assert_eq!(as_list_item("Text\n\t```\nmore"), "- Text ``` more");
        // Inside an item, a tab reaches its text: the fence opens and closes
        // there, and a tab-indented line stays in it.
        assert_eq!(
            as_list_item("- a\n  - b\n\t```\n\tcode\n\t   ```\n  after\n  this"),
            "- a\n  - b\n\t```\n\tcode\n\t   ```\n  after this"
        );
        assert_eq!(
            as_list_item("- a\n  - b\n    ```\n\tcode\n\tmore\n    ```\n  after"),
            "- a\n  - b\n    ```\n\tcode\n\tmore\n    ```\n  after"
        );
        // A tab after the marker moves the item's text to column four.
        assert_eq!(
            as_list_item("- \tfoo\n      ```\n      code\n      ```\n    after"),
            "-   foo\n      ```\n      code\n      ```\n    after"
        );
    }

    #[test]
    fn a_tab_after_a_marker_separates_it_from_the_item_text() {
        // The tab reaches column four, where the item's text and its fence
        // start; the fence holds the tab-indented lines up to its closer.
        assert_eq!(
            as_list_item("-\t```\n\tcode\n\t```\nafter"),
            "-\t```\n\tcode\n\t```\nafter"
        );
        assert_eq!(
            as_list_item("1.\t~~~\n\tcode\n\t~~~"),
            "1.\t~~~\n\tcode\n\t~~~"
        );
        // Under the entry's own bullet, the tab is written as the spaces it
        // stood for, so the item's text and its fence keep their column.
        assert_eq!(
            as_list_item("Example:\n1.\t~~~\n\tcode\n\t~~~\nAfter."),
            "- Example:\n  1.  ~~~\n      code\n      ~~~\n  After."
        );
        // Prose after the tab is refilled under the column the tab reached.
        assert_eq!(
            as_list_item(concat!(
                "*\tAn item whose text is long enough that the renderer has to ",
                "wrap it at least once."
            )),
            concat!(
                "*   An item whose text is long enough that the renderer has to wrap it at\n",
                "    least once."
            )
        );
    }

    #[test]
    fn rendering_keeps_each_line_at_its_column_within_its_block() {
        // A tab-indented run four columns into the body stays four columns
        // into the item the body becomes: content, not a closing fence.
        assert_eq!(
            as_list_item("Example:\n```\n\t```\nline\n```\nAfter."),
            "- Example:\n  ```\n      ```\n  line\n  ```\n  After."
        );
        // A tab that reached a nested item's text still reaches it.
        assert_eq!(
            as_list_item("Example:\n- a\n  - b\n\t```\n\tcode\n\t```\nAfter."),
            "- Example:\n  - a\n    - b\n      ```\n      code\n      ```\n  After."
        );
        // A paragraph stays in the item that holds it, and so does a fence
        // after it.
        assert_eq!(
            as_list_item("Example:\n- a\n\n   para\n  ```\n  code\n  ```\nAfter."),
            "- Example:\n  - a\n\n    para\n    ```\n    code\n    ```\n  After."
        );
        // An item's text keeps its column, so a fence under it keeps its
        // place.
        assert_eq!(
            as_list_item("-   foo\n      ```\n      code\n      ```"),
            "-   foo\n      ```\n      code\n      ```"
        );
    }

    #[test]
    fn a_fence_opens_after_the_markers_of_its_line() {
        // The fence is the item's first block, its lines kept to the closer.
        assert_eq!(
            as_list_item("- ```\n  code\n    indented\n  ```\nafter"),
            "- ```\n  code\n    indented\n  ```\nafter"
        );
        assert_eq!(
            as_list_item("Example:\n1. ```\n   code\n   ```\nAfter."),
            "- Example:\n  1. ```\n     code\n     ```\n  After."
        );
        // Under nested markers it counts from the innermost item's text.
        assert_eq!(
            as_list_item("- - ~~~\n    code\n    ~~~\n  more\n  words"),
            "- - ~~~\n    code\n    ~~~\n  more words"
        );
        assert_eq!(
            as_list_item("- \t```\n\tcode\n\t```\nafter"),
            "- \t```\n\tcode\n\t```\nafter"
        );
        // Left open, it runs to the end of the body or of its item.
        assert_eq!(
            as_list_item("- ```\n  code\n  more"),
            "- ```\n  code\n  more"
        );
        assert_eq!(
            as_list_item("- ```\n  code\nafter\nthe item"),
            "- ```\n  code\nafter the item"
        );
        // A number that opens no item opens no fence after it either.
        assert_eq!(
            as_list_item("Shipped in\n2. ```\nmore"),
            "- Shipped in 2. ``` more"
        );
    }

    #[test]
    fn a_wrapped_line_never_begins_with_a_block_marker() {
        // 72 columns: a further word of any width passes the 73 a bare
        // body's item leaves for its text.
        let lead = format!("{}ab", "word ".repeat(14));
        for token in [
            "-", "*", "+", "1.", "2)", "#", ">", ">=", "```", "~~~", "---", "===",
        ] {
            let rendered = as_list_item(&format!("{lead} {token} after"));
            assert_eq!(
                rendered,
                format!("- {}\n  ab {token} after", "word ".repeat(14).trim_end()),
                "{token}"
            );
            assert!(rendered.lines().all(|line| line.chars().count() <= 75));
        }
        // With one word above it, the marker stays on that word's line.
        let token = "x".repeat(73);
        assert_eq!(
            as_list_item(&format!("{token} - after")),
            format!("- {token} -\n  after")
        );
    }

    #[test]
    fn fenced_lines_keep_their_trailing_whitespace() {
        assert_eq!(
            as_list_item("Diff:\n```\nkeep  \n\n   \nthis\t\n```"),
            "- Diff:\n  ```\n  keep  \n\n     \n  this\t\n  ```"
        );
    }

    #[test]
    fn an_unclosed_fence_keeps_its_lines_to_the_end_of_the_body() {
        assert_eq!(
            as_list_item("Diff:\n```\nkeep \n   \n"),
            "- Diff:\n  ```\n  keep \n     "
        );
        // Outside a fence, trailing whitespace and blank lines are dropped.
        assert_eq!(as_list_item("Did a thing.  \n\n   \n"), "- Did a thing.");
    }

    #[test]
    fn ordered_items_refill_one_per_number() {
        assert_eq!(
            as_list_item("Steps:\n1. First\n   continued\n2. Second"),
            "- Steps:\n  1. First continued\n  2. Second"
        );
        // An authored ordered list keeps its numbers and gains no bullet.
        assert_eq!(
            as_list_item("1. First\n2. Second\n\n3) Third\n10) Tenth"),
            "1. First\n2. Second\n\n3) Third\n10) Tenth"
        );
        let rendered = as_list_item(concat!(
            "10. An ordered item whose text is long enough that the renderer ",
            "has to wrap it somewhere."
        ));
        assert_eq!(
            rendered,
            concat!(
                "10. An ordered item whose text is long enough that the renderer has to wrap\n",
                "    it somewhere."
            )
        );
        assert!(rendered.lines().all(|line| line.chars().count() <= 75));
    }

    #[test]
    fn a_wrapped_line_that_begins_with_a_number_stays_in_its_paragraph() {
        assert_eq!(
            as_list_item("Shipped in\n2024. Then more.\nAnd 1.5 too."),
            "- Shipped in 2024. Then more. And 1.5 too."
        );
        assert_eq!(
            as_list_item("- an item\n  14. still the item"),
            "- an item 14. still the item"
        );
    }

    #[test]
    fn paragraphs_split_where_the_renderer_opens_items() {
        let prose = |text: &str| {
            paragraphs(text)
                .into_iter()
                .map(|paragraph| paragraph.prose)
                .collect::<Vec<_>>()
        };
        assert_eq!(prose("1. First\n2. Second"), ["First", "Second"]);
        assert_eq!(
            prose("- Steps:\n  1. First\n  2. Second"),
            ["Steps:", "First", "Second"]
        );
        assert_eq!(
            prose("- Shipped in\n  2024. Then more."),
            ["Shipped in 2024. Then more."]
        );
    }

    #[test]
    fn authored_markers_keep_their_nesting_and_still_wrap() {
        let rendered = as_list_item(
            "- A top-level item whose text is long enough that the renderer has to wrap it somewhere.\n  - A nested item, also long enough that it cannot fit on one line of the file.",
        );
        assert_eq!(
            rendered,
            "- A top-level item whose text is long enough that the renderer has to wrap\n  it somewhere.\n  - A nested item, also long enough that it cannot fit on one line of the\n    file."
        );
        assert!(rendered.lines().all(|line| line.chars().count() <= 75));
    }

    #[test]
    fn long_bare_bodies_wrap_with_two_space_continuations() {
        let rendered = as_list_item(
            "This release entry contains enough words to prove that the renderer wraps a long line at the configured width.",
        );
        assert_eq!(
            rendered,
            "- This release entry contains enough words to prove that the renderer wraps\n  a long line at the configured width."
        );
        assert_eq!(rendered.lines().next().unwrap().chars().count(), 75);
        assert!(rendered.lines().nth(1).unwrap().starts_with("  "));
    }

    #[test]
    fn overlong_tokens_are_not_split() {
        let token = format!("https://example.com/{}", "x".repeat(70));
        let rendered = as_list_item(&format!("See {token} now."));
        assert_eq!(rendered, format!("- See\n  {token}\n  now."));
        assert!(rendered.lines().any(|line| line.chars().count() > 75));
    }

    #[test]
    fn blank_lines_remain_paragraph_breaks_within_an_item() {
        assert_eq!(
            as_list_item("First paragraph.\n\nSecond paragraph."),
            "- First paragraph.\n\n  Second paragraph."
        );
    }

    #[test]
    fn category_entries_are_separated_by_blank_lines() {
        let created_at = chrono::Utc::now();
        let entries = [
            ProjectedEntry {
                change_id: "first",
                change: "first",
                category: "added",
                body: "first entry",
                integrated_commit: None,
                integrated_at: None,
                recorded: RecordedProvenance {
                    event_id: "event-first",
                    actor: "actor",
                    on_behalf_of: None,
                    effective_author: "actor",
                    harness: None,
                    session: None,
                    created_at: &created_at,
                },
            },
            ProjectedEntry {
                change_id: "second",
                change: "second",
                category: "added",
                body: "second entry",
                integrated_commit: None,
                integrated_at: None,
                recorded: RecordedProvenance {
                    event_id: "event-second",
                    actor: "actor",
                    on_behalf_of: None,
                    effective_author: "actor",
                    harness: None,
                    session: None,
                    created_at: &created_at,
                },
            },
        ];
        let mut rendered = String::new();
        render_category(&mut rendered, "Added", entries.iter(), false);
        assert_eq!(rendered, "\n### Added\n\n- first entry\n\n- second entry\n");
    }

    fn init_git_repo(tmp: &tempfile::TempDir) -> std::path::PathBuf {
        let root = tmp.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        for args in [
            &["init", "-q", "-b", "master"][..],
            &["config", "user.name", "Tester"],
            &["config", "user.email", "tester@example.invalid"],
            &["config", "commit.gpgsign", "false"],
            &["config", "tag.gpgsign", "false"],
        ] {
            crate::gitio::git(&root, args).unwrap();
        }
        root
    }

    fn empty_commit(root: &std::path::Path, message: &str) -> String {
        crate::gitio::git(root, &["commit", "-q", "--allow-empty", "-m", message]).unwrap();
        crate::gitio::head(root).unwrap()
    }

    fn integrated_state_with_entry(
        change_id: &str,
        slug: &str,
        integrated_commit: &str,
        body: &str,
    ) -> crate::state::ChangeState {
        let opened: crate::model::Event = serde_json::from_value(serde_json::json!({
            "schema_version": crate::model::SCHEMA_VERSION,
            "event_id": "01test00000000000000000001",
            "repository_id": "repo",
            "change_id": change_id,
            "actor": "tester",
            "created_at": "2026-10-01T00:00:00Z",
            "event_type": "change-opened",
            "slug": slug,
            "title": slug,
            "profile": "default",
            "branch": format!("arc/{slug}"),
            "target_branch": "master",
            "base": integrated_commit,
        }))
        .unwrap();
        let entry: crate::model::Event = serde_json::from_value(serde_json::json!({
            "schema_version": crate::model::SCHEMA_VERSION,
            "event_id": "01test00000000000000000002",
            "repository_id": "repo",
            "change_id": change_id,
            "actor": "tester",
            "created_at": "2026-10-01T00:01:00Z",
            "event_type": "changelog-recorded",
            "category": "fixed",
            "body": body,
        }))
        .unwrap();
        let integrated: crate::model::Event = serde_json::from_value(serde_json::json!({
            "schema_version": crate::model::SCHEMA_VERSION,
            "event_id": "01test00000000000000000003",
            "repository_id": "repo",
            "change_id": change_id,
            "actor": "tester",
            "created_at": "2026-10-01T00:02:00Z",
            "event_type": "change-integrated",
            "integrated_commit": integrated_commit,
            "source_patchset_id": "ps-01",
            "source_head": integrated_commit,
            "target_branch": "master",
            "target_before": integrated_commit,
        }))
        .unwrap();
        crate::state::reduce(&[opened, entry, integrated]).unwrap()
    }

    #[test]
    fn latest_release_tag_skips_checkpoints_and_keeps_every_release_spelling() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = init_git_repo(&tmp);
        empty_commit(&root, "first");

        // A checkpoint tag alone is never treated as a release boundary.
        crate::gitio::git(&root, &["tag", "-a", "-m", "cp", "checkpoint/only"]).unwrap();
        assert_eq!(super::latest_release_tag(&root).unwrap(), None);

        // Tag a release on the first commit, advance, and add a checkpoint on
        // the newer commit; the boundary stays at v0.1.0.
        crate::gitio::git(&root, &["tag", "v0.1.0"]).unwrap();
        empty_commit(&root, "second");
        crate::gitio::git(&root, &["tag", "-a", "-m", "rc", "checkpoint/rc1"]).unwrap();
        assert_eq!(
            super::latest_release_tag(&root).unwrap().as_deref(),
            Some("v0.1.0")
        );

        // CalVer tags without a `v` prefix are recognized, and a checkpoint
        // tag containing a version-like suffix is still excluded.
        crate::gitio::git(&root, &["tag", "2026.12.25"]).unwrap();
        empty_commit(&root, "third");
        crate::gitio::git(&root, &["tag", "-a", "-m", "cp", "checkpoint/v2"]).unwrap();
        assert_eq!(
            super::latest_release_tag(&root).unwrap().as_deref(),
            Some("2026.12.25")
        );

        // A repository's own spelling is a boundary, with a namespace or not,
        // and a later checkpoint does not hide it.
        for tag in ["release-1.0", "release/v1.1"] {
            crate::gitio::git(&root, &["tag", tag]).unwrap();
            empty_commit(&root, tag);
            let checkpoint = format!("checkpoint/after-{}", tag.replace('/', "-"));
            crate::gitio::git(&root, &["tag", "-a", "-m", "cp", &checkpoint]).unwrap();
            assert_eq!(
                super::latest_release_tag(&root).unwrap().as_deref(),
                Some(tag)
            );
        }
    }

    #[test]
    fn projected_entry_skips_missing_commits_without_aborting_or_misclassifying() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = init_git_repo(&tmp);
        let released_commit = empty_commit(&root, "released");
        let unreleased_commit = empty_commit(&root, "unreleased");
        let missing_commit = "1111111111111111111111111111111111111111";

        let released =
            integrated_state_with_entry("chg-rel", "released", &released_commit, "old fix");
        let unreleased =
            integrated_state_with_entry("chg-new", "unreleased", &unreleased_commit, "new fix");
        let missing =
            integrated_state_with_entry("chg-miss", "missing", missing_commit, "pruned fix");

        assert!(super::projected_entry(&root, &released, Some(&released_commit)).is_none());
        let (_, projected) = super::projected_entry(&root, &unreleased, Some(&released_commit))
            .expect("unreleased change projects")
            .expect("unreleased change does not error");
        assert_eq!(projected.change, "unreleased");
        assert_eq!(projected.body, "new fix");

        // A missing commit must neither abort projection nor be emitted as
        // unreleased.
        assert!(super::projected_entry(&root, &missing, Some(&released_commit)).is_none());
    }
}
