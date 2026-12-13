//! Pages: one journal artifact rendered as a standalone HTML page, for
//! reading away from the terminal, and the record of where a published copy
//! of it lives.
//!
//! The page is static by construction. Raw HTML in the Markdown is shown as
//! code, links keep only web and mail schemes or in-page anchors, images load
//! over https or from verified journal raster attachments embedded as `data:`
//! URIs, and nothing the renderer writes runs. Private text and embedded image
//! metadata are refused before anything is written, or replaced/stripped when
//! the caller asks.

use super::attachments::{self, AttachmentId, ReadOutcome};
use super::private_text::{Finding, Scanner};
use super::{
    append_event, archive_dir, artifact_body_path, artifact_decision_basis_view, canonical_dir,
    check_artifact_name, derive_convergence, ensure_storage_settled, entry_id_kind,
    heading_from_topic, is_global_dir, locate_artifact, lock_journal_transition,
    markdown_syntax_line, missing_write_target, newest_live_under, parse_artifact_name, pins,
    position_blocks, position_events, quoted_entry_line, read_events, read_located_body_in,
    recorded_anchor, recorded_entry, registered_project_in, resolve, resolve_dir,
    short_artifact_topic, valid_topic, AddressJournal, Amendments, ArtifactLocation,
    DecisionBasisView, EntryScan, JournalAddress, JournalEvent, QuestionView,
};
use crate::commands::Ctx;
use anyhow::{bail, Context, Result};
use chrono::Utc;
use pulldown_cmark::{
    CodeBlockKind, CowStr, Event, HeadingLevel, LinkType, Options, Parser, Tag, TagEnd,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::rc::Rc;

const STYLE: &str = include_str!("page.css");

/// Appended section headings, each with the label a page shows for it.
const BLOCK_LABELS: [(&str, &str); 7] = [
    ("### Position", "Position"),
    ("### Evidence", "Evidence"),
    ("### Question", "Question"),
    ("### Answer", "Answer"),
    ("### Correction", "Correction"),
    ("### Retraction", "Retraction"),
    ("### Work checkpoint", "Work checkpoint"),
];

/// An http(s) URL with a host and no whitespace: what a `published` event
/// may record.
pub(super) fn valid_url(url: &str) -> bool {
    let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    else {
        return false;
    };
    !url.chars().any(|c| c.is_whitespace() || c.is_control())
        && rest
            .split(['/', '?', '#'])
            .next()
            .is_some_and(|host| !host.is_empty())
}

/// The URL the latest `published` event records for `file`.
pub(super) fn published_url<'a>(events: &'a [JournalEvent], file: &str) -> Option<&'a str> {
    events
        .iter()
        .rev()
        .find(|event| event.event == "published" && event.file.as_deref() == Some(file))
        .and_then(|event| event.url.as_deref())
}

/// `arc journal published`: record where a rendered copy of an artifact
/// lives. The body may be hot or archived; recording the URL already in
/// force writes nothing.
pub(super) fn record_published(ctx: &Ctx, filename: &str, url: &str) -> Result<i32> {
    let (topic, _) = check_artifact_name(ctx, filename)?;
    let url = url.trim();
    if !valid_url(url) {
        bail!("--url must be an http(s) URL with a host and no whitespace, not {url:?}");
    }
    let dir = resolve_dir(&ctx.cwd)?;
    let _transition = lock_journal_transition(&dir)?;
    let events = read_events(&dir)?;
    ensure_storage_settled(&dir, &events, filename)?;
    if artifact_body_path(&dir, filename).is_none() {
        return Err(missing_write_target(&dir, filename));
    }
    if published_url(&events, filename) == Some(url) {
        println!("already recorded: {filename} at {url}");
        return Ok(0);
    }
    let mut event = JournalEvent::base(ctx, Utc::now(), &topic, "published");
    event.file = Some(filename.to_string());
    event.url = Some(url.to_string());
    append_event(ctx, &dir, &event)?;
    println!("published: {filename} at {url}");
    Ok(0)
}

/// What a render does with private text.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PrivateText {
    /// Refuse the page, naming each stretch.
    Refuse,
    /// Replace each stretch with a placeholder naming its kind.
    Strip,
    /// Render it as written, for a page that stays on its owner's network.
    Keep,
}

/// Where and in what form `render` writes.
pub(super) struct RenderOutput<'a> {
    pub(super) out: Option<&'a Path>,
    pub(super) fragment: bool,
    pub(super) json: bool,
}

/// `arc journal render`: artifacts as HTML pages. One address prints its
/// page; `--json` carries one entry per address, and an address that fails
/// leaves the others rendered.
pub(super) fn render(
    ctx: &Ctx,
    addresses: &[String],
    private: PrivateText,
    output: RenderOutput<'_>,
) -> Result<i32> {
    let mut run = Run::new(ctx);
    if !output.json {
        let [address] = addresses else {
            bail!("several addresses render only with --json, which carries one page each");
        };
        let page = run.page(address, private, output.fragment)?;
        write_output(output.out, &page.html)?;
        for warning in &page.warnings {
            eprintln!("warning: {}: {warning}", page.file);
        }
        let stretches = match (private, page.findings.len()) {
            (_, 0) | (PrivateText::Refuse, _) => String::new(),
            (PrivateText::Strip, count) => format!(", {count} private stretches replaced"),
            (PrivateText::Keep, count) => format!(", {count} private stretches kept"),
        };
        eprintln!(
            "rendered: {} ({} block{}{stretches}){}",
            page.file,
            page.blocks,
            if page.blocks == 1 { "" } else { "s" },
            output
                .out
                .map(|path| format!(" to {}", path.display()))
                .unwrap_or_default()
        );
        if let Some(url) = &page.published {
            eprintln!("published copy: {url}");
        }
        return Ok(0);
    }

    let pages: Vec<PageRecord> = addresses
        .iter()
        .map(
            |address| match run.page(address, private, output.fragment) {
                Ok(page) => {
                    for warning in &page.warnings {
                        eprintln!("warning: {}: {warning}", page.file);
                    }
                    PageRecord::Rendered {
                        address: address.clone(),
                        journal_dir: page.hot.display().to_string(),
                        file: page.file,
                        title: page.title,
                        kind: page.kind,
                        blocks: page.blocks,
                        sha256: page.sha256,
                        bytes: page.bytes,
                        private_stretches: page.findings.len(),
                        published: page.published,
                        html: page.html,
                    }
                }
                Err(error) => PageRecord::Failed {
                    address: address.clone(),
                    error: format!("{error:#}"),
                },
            },
        )
        .collect();
    let failed = pages
        .iter()
        .filter(|page| matches!(page, PageRecord::Failed { .. }))
        .count();
    let document = RenderDocument {
        schema: "arc-journal-render/1",
        style: STYLE,
        pages,
    };
    write_output(output.out, &(serde_json::to_string(&document)? + "\n"))?;
    eprintln!(
        "rendered: {} of {} page{}",
        addresses.len() - failed,
        addresses.len(),
        if addresses.len() == 1 { "" } else { "s" }
    );
    Ok(if failed == 0 { 0 } else { 16 })
}

/// `arc-journal-render/1`: the stylesheet a fragment needs, and one entry
/// per address in the order given.
#[derive(Serialize)]
struct RenderDocument {
    schema: &'static str,
    style: &'static str,
    pages: Vec<PageRecord>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum PageRecord {
    Rendered {
        address: String,
        journal_dir: String,
        file: String,
        title: String,
        kind: String,
        blocks: usize,
        /// Digest and length of the body as read, before any stripping.
        sha256: String,
        bytes: usize,
        private_stretches: usize,
        published: Option<String>,
        html: String,
    },
    Failed {
        address: String,
        error: String,
    },
}

fn write_output(out: Option<&Path>, text: &str) -> Result<()> {
    match out {
        Some(path) => {
            std::fs::write(path, text).with_context(|| format!("cannot write {}", path.display()))
        }
        None => {
            print!("{text}");
            Ok(())
        }
    }
}

/// One page as rendered.
struct Rendered {
    hot: PathBuf,
    file: String,
    title: String,
    kind: String,
    blocks: usize,
    sha256: String,
    bytes: usize,
    findings: Vec<(String, Finding)>,
    warnings: Vec<String>,
    published: Option<String>,
    html: String,
}

/// Each journal's event log, by canonical hot directory.
type Journals = HashMap<PathBuf, Rc<Vec<JournalEvent>>>;

/// What a run reads once and every page and link shares: the journal the
/// command runs in, each journal's event log, and the project registry.
struct Reads {
    own: Option<PathBuf>,
    journals: Journals,
    projects: Option<Result<Vec<crate::registry::Project>, String>>,
}

impl Reads {
    fn events(&mut self, hot: &Path) -> Result<Rc<Vec<JournalEvent>>> {
        let key = canonical_dir(hot);
        if let Some(events) = self.journals.get(&key) {
            return Ok(Rc::clone(events));
        }
        let events = Rc::new(read_events(hot)?);
        self.journals.insert(key, Rc::clone(&events));
        Ok(events)
    }

    /// The hot directory an address names, and whether it is another
    /// project's.
    fn journal(&mut self, address: &JournalAddress) -> Result<(PathBuf, bool)> {
        if let AddressJournal::Project(name) = &address.journal {
            let hot = registered_project_in(self.projects()?, name)?
                .journal_dir
                .clone();
            let foreign = self.own.as_deref().map(canonical_dir) != Some(canonical_dir(&hot));
            return Ok((hot, foreign));
        }
        address.locate_from(
            self.own
                .clone()
                .ok_or_else(|| anyhow::anyhow!("this directory resolves no journal")),
        )
    }

    fn projects(&mut self) -> Result<&[crate::registry::Project]> {
        self.projects
            .get_or_insert_with(|| {
                crate::config::load()
                    .and_then(|cfg| crate::registry::journal_projects(&cfg))
                    .map_err(|error| format!("{error:#}"))
            })
            .as_deref()
            .map_err(|error| anyhow::anyhow!("{error}"))
    }
}

/// One render run: what it reads once however many pages it draws.
struct Run<'c> {
    ctx: &'c Ctx,
    /// Directories local to this machine whichever journal a page comes from.
    roots: Vec<PathBuf>,
    reads: Reads,
    /// Each journal's label and private-text scanner.
    readers: HashMap<PathBuf, (Option<String>, Rc<Scanner>)>,
}

impl<'c> Run<'c> {
    fn new(ctx: &'c Ctx) -> Self {
        let resolution = resolve(&ctx.cwd).ok();
        let mut roots = vec![ctx.cwd.clone()];
        roots.extend(crate::config::real_home().ok());
        roots.extend(crate::config::ai_home().ok());
        roots.extend(resolution.as_ref().and_then(|found| found.anchor.clone()));
        Self {
            ctx,
            roots,
            reads: Reads {
                own: resolution.map(|found| found.directory),
                journals: HashMap::new(),
                projects: None,
            },
            readers: HashMap::new(),
        }
    }

    /// The journal's label and its scanner: this machine's directories plus
    /// the journal, its archive and the checkout it records.
    fn reader(&mut self, hot: &Path) -> (Option<String>, Rc<Scanner>) {
        let roots = &self.roots;
        self.readers
            .entry(canonical_dir(hot))
            .or_insert_with(|| {
                let mut local = roots.clone();
                local.extend([hot.to_path_buf(), archive_dir(hot)]);
                local.extend(recorded_anchor(hot).ok().flatten().map(PathBuf::from));
                (journal_label(hot), Rc::new(Scanner::new(local)))
            })
            .clone()
    }

    /// The artifact an argument names: a filename or qualified file address,
    /// or a topic, which is its newest live artifact, as `show` reads them.
    fn locate(&mut self, argument: &str) -> Result<ArtifactLocation> {
        let Some(address) = JournalAddress::parse(argument)? else {
            if valid_topic(argument) {
                if let Some(newest) = newest_live_under(self.ctx, argument)? {
                    return self.locate(&newest);
                }
                bail!("no live artifact under topic {argument:?}");
            }
            bail!("{argument:?} is not a journal artifact name (<timestamp>-<topic>-<kind>.md)");
        };
        let Some(file) = address.file.as_deref().filter(|_| address.entry.is_none()) else {
            bail!("render takes an artifact, not an entry; name the file that records it");
        };
        Ok(match address.journal {
            AddressJournal::Own => locate_artifact(self.ctx, file)?,
            _ => {
                let (hot, foreign) = self.reads.journal(&address)?;
                ArtifactLocation {
                    hot,
                    file: file.to_string(),
                    foreign,
                }
            }
        })
    }

    fn page(&mut self, argument: &str, private: PrivateText, fragment: bool) -> Result<Rendered> {
        let location = self.locate(argument)?;
        let file = location.file.clone();
        let events = self.reads.events(&location.hot)?;
        let body = read_located_body_in(&location, &events)?;
        let (label, scanner) = self.reader(&location.hot);
        let amendments = Amendments::collect(&events, &file);
        let pin = pins::current_pin(&events, &file);
        let mut privacy = PagePrivacy {
            mode: private,
            scanner,
            findings: Vec::new(),
            unreadable_metadata: Vec::new(),
        };
        let sha256 = render_digest(&location.hot, &body);
        let bytes = body.len();
        let body = privacy.text(None, &body);
        let published = published_url(&events, &file).map(str::to_string);
        let page = Page {
            hot: &location.hot,
            file: &file,
            title: amendments
                .title()
                .map(|title| privacy.text(Some("title"), title)),
            reason: pin
                .and_then(|pin| pin.note.as_deref())
                .map(|reason| privacy.text(Some("pin reason"), reason)),
            block_titles: block_titles(&events, &file, &amendments)
                .into_iter()
                .map(|(id, title)| {
                    let title = privacy.text(Some(&format!("title of {id}")), &title);
                    (id, title)
                })
                .collect(),
            label: label.map(|label| privacy.text(Some("project"), &label)),
            events: &events,
            amendments: &amendments,
            links: Links::new(&location, &events, &mut self.reads),
            privacy: &mut privacy,
            warnings: Vec::new(),
        };
        let drawn = page.html(&body, fragment)?;
        let findings = privacy.finish(&file)?;
        Ok(Rendered {
            hot: location.hot,
            file,
            title: drawn.title,
            kind: drawn.kind,
            blocks: drawn.blocks,
            sha256,
            bytes,
            findings,
            warnings: drawn.warnings,
            published,
            html: drawn.html,
        })
    }
}

/// Digest of the rendered inputs: plain SHA-256 of `body` when the body
/// references no journal attachments, and otherwise includes the verified
/// availability state of every referenced attachment so a missing or restored
/// image changes the digest.
fn render_digest(hot: &Path, body: &str) -> String {
    let referenced = attachments::referenced_in_body(body);
    let mut hasher = Sha256::new();
    hasher.update(body.as_bytes());
    if !referenced.is_empty() {
        for id in referenced {
            hasher.update(b"\0attachment\0");
            hasher.update(id.rel_path().as_bytes());
            hasher.update(b"\0");
            match attachments::read_verified(hot, &id) {
                ReadOutcome::Available { .. } => hasher.update(b"available"),
                ReadOutcome::Missing => hasher.update(b"missing"),
                ReadOutcome::Corrupt(_) => hasher.update(b"corrupt"),
            }
        }
    }
    hex::encode(hasher.finalize())
}

/// The name a page shows for the journal it came from: the project
/// checkout's directory name, or the operator journal.
fn journal_label(hot: &Path) -> Option<String> {
    if is_global_dir(hot).unwrap_or(false) {
        return Some("operator journal".to_string());
    }
    let anchor = recorded_anchor(hot).ok().flatten()?;
    Path::new(&anchor)
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
}

/// Each evidence block's title as corrected, by ID.
fn block_titles(
    events: &[JournalEvent],
    file: &str,
    amendments: &Amendments,
) -> Vec<(String, String)> {
    events
        .iter()
        .filter(|event| event.event == "evidence" && event.file.as_deref() == Some(file))
        .filter_map(|event| {
            let id = event.evidence_id.as_deref()?;
            let title = amendments.field(id, "title", event.title.as_deref())?;
            Some((id.to_string(), title.to_string()))
        })
        .collect()
}

/// One appended section of a body: its label, the ID token after it, the
/// rest of its heading line, and the text up to the next section.
struct Section<'a> {
    label: &'static str,
    token: &'a str,
    rest: &'a str,
    body: &'a str,
}

/// The body before the first appended section, and the sections in body
/// order. Quoted and fenced headings are prose, as every reader takes them.
fn sections<'a>(body: &'a str, events: &[JournalEvent], file: &str) -> (&'a str, Vec<Section<'a>>) {
    let mut preamble_end = body.len();
    let mut sections = Vec::new();
    let mut open: Option<(&'static str, &'a str, &'a str, usize)> = None;
    let mut scan = EntryScan::default();
    let mut offset = 0;
    for line in body.split_inclusive('\n') {
        let start = offset;
        offset += line.len();
        if quoted_entry_line(line, &mut scan, events, file) {
            continue;
        }
        let Some((label, token, rest)) = block_heading(line) else {
            continue;
        };
        if matches!(label, "Correction" | "Retraction")
            && !events.iter().any(|event| {
                event.known()
                    && event.file.as_deref() == Some(file)
                    && event.entry_identity() == Some((label, token))
            })
        {
            continue;
        }
        match open.take() {
            Some((label, token, rest, from)) => sections.push(Section {
                label,
                token,
                rest,
                body: &body[from..start],
            }),
            None => preamble_end = start,
        }
        open = Some((label, token, rest, offset));
    }
    if let Some((label, token, rest, from)) = open {
        sections.push(Section {
            label,
            token,
            rest,
            body: &body[from..],
        });
    }
    (&body[..preamble_end], sections)
}

fn block_heading(line: &str) -> Option<(&'static str, &str, &str)> {
    let line = markdown_syntax_line(line)?.trim_end();
    BLOCK_LABELS.iter().find_map(|(prefix, label)| {
        let rest = line.strip_prefix(prefix)?;
        if !(rest.is_empty() || rest.starts_with(char::is_whitespace)) {
            return None;
        }
        let rest = rest.trim_start();
        let (token, after) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        Some((*label, token, after.trim()))
    })
}

/// Strip one balanced outer pair of parentheses from `text`, preserving inner
/// parenthesized clauses (for example `(filed by ...)` or `(PermissionDenied)`).
fn strip_outer_parens(text: &str) -> Option<&str> {
    let inner = text.strip_prefix('(')?.strip_suffix(')')?;
    let mut depth = 0usize;
    for ch in inner.chars() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.checked_sub(1)?,
            _ => {}
        }
    }
    (depth == 0).then_some(inner)
}

/// The text a page shows beside a block's title: its writer and time, from
/// the heading, without the title or trailing structural qualifiers the
/// heading repeats.
fn block_stamp(rest: &str, title: Option<&str>) -> String {
    let rest = title
        .and_then(|title| rest.strip_suffix(&format!(": {title}")))
        .unwrap_or(rest);
    let rest = rest.strip_suffix(" [archived]").unwrap_or(rest);
    let rest = match rest.rsplit_once(" accepts ") {
        Some((before, id)) if super::valid_position_id(id) => before,
        _ => rest,
    };
    strip_outer_parens(rest).unwrap_or(rest).to_string()
}

/// Whether `text` begins with an RFC 3339 timestamp (as bare timestamp-only
/// headings or the tail of `who, <ts>` do).
fn starts_with_rfc3339(text: &str) -> bool {
    let first = text.split_whitespace().next().unwrap_or("");
    chrono::DateTime::parse_from_rfc3339(first).is_ok()
}

/// Enrich a position block's rendered stamp from its recorded `position` event
/// so a missing model or a bare timestamp heading never collapses a proven
/// author, represented subject, or bounded unavailable cause into blank text.
fn position_block_stamp(
    heading_stamp: &str,
    event: &JournalEvent,
    amendments: &Amendments,
    privacy: &mut PagePrivacy,
) -> String {
    let raw_author = amendments.identity_label(event);
    let author = privacy.text(Some("position author"), &raw_author);
    let trimmed = heading_stamp.trim();
    if trimmed.is_empty() {
        return format!("{author}, {}", event.ts);
    }
    if starts_with_rfc3339(trimmed) {
        return format!("{author}, {trimmed}");
    }
    if let Some((_, tail)) = trimmed.rsplit_once(", ") {
        if starts_with_rfc3339(tail.trim()) {
            return format!("{author}, {}", tail.trim());
        }
    }
    format!("{author} · {trimmed}")
}

/// The writer and the date of a stamp, for a contents entry: `who, time`
/// becomes `who` and the time's date.
fn stamp_parts(stamp: &str) -> Vec<String> {
    let (who, time) = match stamp.rsplit_once(", ") {
        Some((who, time)) => (Some(who), time),
        None => (None, stamp),
    };
    let date = chrono::DateTime::parse_from_rfc3339(time.trim())
        .ok()
        .map(|time| time.format("%Y-%m-%d").to_string());
    match date {
        Some(date) => who.map(str::to_string).into_iter().chain([date]).collect(),
        None => Vec::new(),
    }
}

/// A position's text without its opening `Position: <stance>` line, which
/// the block's title already carries.
fn without_stance_line(body: &str) -> &str {
    let leading = body.len() - body.trim_start().len();
    let rest = &body[leading..];
    match rest.split_once('\n') {
        Some((first, after)) if first.trim().starts_with("Position:") => after,
        None if rest.trim().starts_with("Position:") => "",
        _ => body,
    }
}

/// A body's leading `# Title` line, which the page shows as its heading.
fn split_title(preamble: &str) -> (Option<&str>, &str) {
    let leading = preamble.len() - preamble.trim_start().len();
    let rest = &preamble[leading..];
    let (first, after) = rest.split_once('\n').unwrap_or((rest, ""));
    match first.strip_prefix("# ") {
        Some(title) if !title.trim().is_empty() => (Some(title.trim()), after),
        _ => (None, preamble),
    }
}

/// If the first non-blank line of `body` is an ATX Markdown heading
/// (`#`..`######`) with non-empty text, returns `(heading_text, rest)` where
/// `rest` is the body after that heading line.
fn split_opening_heading(body: &str) -> Option<(&str, &str)> {
    let mut rest = body;
    while let Some((line, after)) = rest.split_once('\n') {
        if !line.trim().is_empty() {
            return parse_atx_heading(line).map(|title| (title, after));
        }
        rest = after;
    }
    if rest.trim().is_empty() {
        return None;
    }
    parse_atx_heading(rest).map(|title| (title, ""))
}

fn parse_atx_heading(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let after_hashes = &trimmed[hashes..];
    if !after_hashes.starts_with([' ', '\t']) {
        return None;
    }
    let mut text = after_hashes.trim();
    let without_trailing_hashes = text.trim_end_matches('#');
    if without_trailing_hashes.len() < text.len() && without_trailing_hashes.ends_with([' ', '\t'])
    {
        text = without_trailing_hashes.trim_end();
    }
    (!text.is_empty()).then_some(text)
}

/// The opening Markdown heading of an appended block, if its body opens with
/// one. Used as a fallback title for untitled blocks in rendered pages and pin
/// summaries.
pub(crate) fn block_opening_heading(
    body: &str,
    events: &[JournalEvent],
    file: &str,
    block_id: &str,
) -> Option<String> {
    let (_, sections) = sections(body, events, file);
    let section = sections.into_iter().find(|s| s.token == block_id)?;
    split_opening_heading(section.body).map(|(heading, _)| heading.to_string())
}

struct PagePrivacy {
    mode: PrivateText,
    scanner: Rc<Scanner>,
    findings: Vec<(String, Finding)>,
    unreadable_metadata: Vec<(String, String)>,
}

impl PagePrivacy {
    /// Record every private stretch used by the page and say whether it needs stripping.
    fn must_strip(&mut self, source: Option<&str>, value: &str) -> bool {
        let findings = self.scanner.findings(value);
        let strip = !findings.is_empty() && self.mode == PrivateText::Strip;
        self.findings.extend(findings.into_iter().map(|finding| {
            let place = source
                .map(str::to_owned)
                .unwrap_or_else(|| format!("line {}", finding.line));
            (place, finding)
        }));
        strip
    }

    fn text(&mut self, source: Option<&str>, value: &str) -> String {
        if self.must_strip(source, value) {
            self.scanner.strip(value)
        } else {
            value.to_string()
        }
    }

    fn finish(self, file: &str) -> Result<Vec<(String, Finding)>> {
        if (!self.findings.is_empty() || !self.unreadable_metadata.is_empty())
            && self.mode == PrivateText::Refuse
        {
            let mut listed: Vec<String> = self
                .findings
                .iter()
                .map(|(place, finding)| {
                    format!("  {place}: {} {}", finding.kind.label(), finding.text)
                })
                .collect();
            for (place, detail) in &self.unreadable_metadata {
                listed.push(format!("  {place}: {detail}"));
            }
            let listed = listed.join("\n");
            bail!(
                "{file} holds text or unverifiable image metadata a published page must not carry:\n{listed}\n\
                 pass --strip-private to replace private text and strip image metadata, or remove it from the \
                 artifact with `arc journal redact {file}`"
            );
        }
        Ok(self.findings)
    }

    fn finish_questions(self, subject: &str) -> Result<Vec<(String, Finding)>> {
        if !self.findings.is_empty() && self.mode == PrivateText::Refuse {
            let listed = self
                .findings
                .iter()
                .map(|(place, finding)| {
                    format!("  {place}: {} {}", finding.kind.label(), finding.text)
                })
                .collect::<Vec<_>>()
                .join("\n");
            bail!(
                "{subject} holds private text:\n{listed}\n\
                 pass --strip-private to replace private text with placeholders, or \
                 --keep-private to render it verbatim for local operator display"
            );
        }
        Ok(self.findings)
    }
}

struct Page<'a> {
    hot: &'a Path,
    file: &'a str,
    title: Option<String>,
    reason: Option<String>,
    block_titles: HashMap<String, String>,
    label: Option<String>,
    events: &'a [JournalEvent],
    amendments: &'a Amendments,
    links: Links<'a>,
    privacy: &'a mut PagePrivacy,
    warnings: Vec<String>,
}

struct TocEntry {
    level: u8,
    anchor: String,
    text: String,
    /// A block's writer and date, set smaller beside its title.
    stamp: Option<String>,
}

/// A page as drawn: its markup, how many content blocks it carries, and
/// the title and kind its header shows.
struct Drawn {
    html: String,
    blocks: usize,
    title: String,
    kind: String,
    warnings: Vec<String>,
}

impl Page<'_> {
    /// The standalone document, or with `fragment` only the markup a host
    /// page places in its own body: header, contents and text, without the
    /// stylesheet or the footer that dates the render.
    fn html(mut self, body: &str, fragment: bool) -> Result<Drawn> {
        let (preamble, sections) = sections(body, self.events, self.file);
        let (heading, preamble) = split_title(preamble);
        let (_, topic, kind) =
            parse_artifact_name(self.file).context("artifact names parse at this point")?;
        let title = self
            .title
            .clone()
            .or_else(|| heading.map(str::to_string))
            .unwrap_or_else(|| heading_from_topic(&topic));
        self.links.block_ids = sections
            .iter()
            .filter(|section| entry_id_kind(section.token).is_some())
            .map(|section| section.token.to_string())
            .collect();

        let pos_events = position_events(self.events, self.file);
        let pos_blocks = position_blocks(body, self.events, self.file);
        let recorded_ids: BTreeSet<&str> = pos_events
            .iter()
            .filter_map(|event| event.position_id.as_deref())
            .collect();
        let unplaced = pos_blocks
            .iter()
            .filter(|block| {
                block
                    .id
                    .as_deref()
                    .is_none_or(|id| !recorded_ids.contains(id))
            })
            .count();
        let convergence = derive_convergence(
            self.events,
            self.file,
            body,
            self.amendments,
            &pos_events,
            unplaced,
        );
        let inactive_by_pos: HashMap<&str, &str> = convergence
            .inactive_acceptances
            .iter()
            .map(|entry| (entry.position_id.as_str(), entry.reason))
            .collect();

        let decision_basis = artifact_decision_basis_view(self.hot, self.events, self.file);

        let mut used: BTreeSet<String> = ["top", "contents"].map(str::to_string).into();
        let mut toc = Vec::new();
        let mut main = String::new();
        if let Some(basis) = &decision_basis {
            main.push_str(&self.decision_basis_html(basis));
        }
        let preamble_html = self.markdown(preamble, Shift::Body, &mut used, &mut toc);
        if !preamble_html.trim().is_empty() {
            main.push_str("<article class=\"body\">\n");
            main.push_str(&preamble_html);
            main.push_str("</article>\n");
        }
        let mut blocks = 0;
        for (index, section) in sections.iter().enumerate() {
            // An amendment shows where it applies: a corrected title, a
            // withdrawn block. Its own section is the audit trail `show` keeps.
            if matches!(section.label, "Correction" | "Retraction") {
                continue;
            }
            let id = entry_id_kind(section.token).map(|_| section.token);
            blocks += 1;
            let anchor = unique(
                &mut used,
                id.map(str::to_string)
                    .unwrap_or_else(|| format!("block-{}", index + 1)),
            );
            let recorded_title = id.and_then(|id| {
                self.events
                    .iter()
                    .find(|event| event.evidence_id.as_deref() == Some(id))
                    .and_then(|event| event.title.as_deref())
            });
            let pos_event = (section.label == "Position")
                .then(|| {
                    id.and_then(|id| {
                        self.events.iter().find(|event| {
                            event.event == "position" && event.position_id.as_deref() == Some(id)
                        })
                    })
                })
                .flatten();
            let raw_stamp = block_stamp(section.rest, recorded_title);
            let stamp = match pos_event {
                Some(event) => {
                    position_block_stamp(&raw_stamp, event, self.amendments, self.privacy)
                }
                None => raw_stamp,
            };
            let (block_title, text) = match id.and_then(|id| self.block_titles.get(id)).cloned() {
                Some(title) => (title, section.body),
                None => self.untitled(section, id),
            };
            let retraction = id.and_then(|id| self.amendments.retraction(id));
            let parts = stamp_parts(&stamp);
            toc.push(TocEntry {
                level: 2,
                anchor: anchor.clone(),
                text: block_title.clone(),
                stamp: (!parts.is_empty()).then(|| parts.join(" · ")),
            });
            let class = section.label.to_ascii_lowercase().replace(' ', "-");
            main.push_str(&format!(
                "<section class=\"block block-{class}{}\" id=\"{}\">\n<header class=\"block-header\">\n<h2>{}</h2>\n<p class=\"block-meta\"><span class=\"block-kind\">{}</span>{} <span class=\"block-stamp\">{}</span></p>\n",
                if retraction.is_some() { " retracted" } else { "" },
                escape(&anchor),
                escape(&block_title),
                escape(section.label),
                id.map(|id| format!(" <code class=\"block-id\">{}</code>", escape(id)))
                    .unwrap_or_default(),
                escape(&stamp),
            ));
            if let Some(reason) = retraction {
                main.push_str(&format!(
                    "<p class=\"block-retraction\">Withdrawn: {}</p>\n",
                    escape(&self.privacy.text(Some("retraction reason"), reason))
                ));
            }
            if section.label == "Position" {
                if let Some(pos_event) = id.and_then(|id| {
                    self.events
                        .iter()
                        .find(|event| event.position_id.as_deref() == Some(id))
                }) {
                    if let Some(target_id) = pos_event.accepts.as_deref() {
                        let rev = pos_event
                            .accepts_revision
                            .as_deref()
                            .map(|r| r.get(..19).unwrap_or(r))
                            .unwrap_or("");
                        let target_html = if self.links.block_ids.contains(target_id) {
                            format!(
                                "<a href=\"#{}\"><code>{}</code></a>",
                                escape(target_id),
                                escape(target_id)
                            )
                        } else {
                            format!("<code>{}</code>", escape(target_id))
                        };
                        let inactive = id.and_then(|id| inactive_by_pos.get(id).copied());
                        let status_suffix = match inactive {
                            Some(reason) => format!(" (inactive: {})", escape(reason)),
                            None => String::new(),
                        };
                        let class = if inactive.is_some() {
                            "block-acceptance block-acceptance-inactive"
                        } else {
                            "block-acceptance"
                        };
                        main.push_str(&format!(
                            "<p class=\"{class}\">Accepts {target_html} (<code>{}</code>){status_suffix}</p>\n",
                            escape(rev)
                        ));
                    }
                }
            }
            main.push_str("</header>\n");
            main.push_str(&self.markdown(text, Shift::Block, &mut used, &mut toc));
            main.push_str("</section>\n");
        }

        let mut kicker: Vec<String> = self.label.iter().cloned().collect();
        kicker.push(kind.clone());
        let mut meta = Vec::new();
        if let Some(filed) = filed_date(self.file) {
            meta.push(format!("Filed {filed}"));
        }
        meta.push(format!(
            "{blocks} appended block{}",
            if blocks == 1 { "" } else { "s" }
        ));
        if let Some(accepted) = &convergence.accepted_position {
            if kind == "discussion" {
                meta.push(format!("Agreed on {}", accepted.id));
            }
        }
        if let Some(basis) = &decision_basis {
            meta.push(format!("Basis: {}", basis.basis.as_str()));
            if let Some(scope) = &basis.scope {
                let clean = self.privacy.text(Some("decision scope"), scope);
                meta.push(format!("Scope: {clean}"));
            }
        }
        if let Some(updated) = self.last_update() {
            meta.push(format!("Updated {updated}"));
        }

        let mut html = String::new();
        if !fragment {
            html.push_str("<!doctype html>\n<html lang=\"en\">\n<head>\n");
            html.push_str(COMMON_META);
            html.push_str(PAGE_META);
            html.push_str(&format!("<title>{}</title>\n", escape(&title)));
            html.push_str(&format!("<style>\n{STYLE}</style>\n</head>\n<body>\n"));
        }
        html.push_str("<header class=\"page-header\" id=\"top\">\n");
        html.push_str(&format!(
            "<p class=\"kicker\">{}</p>\n",
            escape(&kicker.join(" · "))
        ));
        html.push_str(&format!("<h1>{}</h1>\n", escape(&title)));
        html.push_str(&format!(
            "<p class=\"meta\">{}</p>\n",
            escape(&meta.join(" · "))
        ));
        if let Some(reason) = &self.reason {
            html.push_str(&format!("<p class=\"pin\">{}</p>\n", escape(reason)));
        }
        html.push_str("</header>\n");
        html.push_str(&contents(&toc));
        html.push_str("<main>\n");
        html.push_str(&main);
        html.push_str("</main>\n");
        if !fragment {
            html.push_str(&format!(
                "<footer class=\"page-footer\">\n<p>Rendered by arc from <code>{}</code> on {}.</p>\n</footer>\n</body>\n</html>\n",
                escape(self.file),
                Utc::now().format("%Y-%m-%d")
            ));
        }
        refuse_active_content(&html)?;
        Ok(Drawn {
            html,
            blocks,
            title,
            kind,
            warnings: self.warnings,
        })
    }

    /// Render a structured decision basis summary block for decision artifacts
    /// and discussions resolved by one.
    fn decision_basis_html(&mut self, basis: &DecisionBasisView) -> String {
        let mut out = String::from("<section class=\"decision-basis\">\n<dl>\n");
        out.push_str(&format!(
            "<dt>Basis</dt><dd><code>{}</code></dd>\n",
            escape(basis.basis.as_str())
        ));
        if let Some(resolves) = &basis.resolves {
            out.push_str(&format!(
                "<dt>Resolves</dt><dd><code>{}</code></dd>\n",
                escape(resolves)
            ));
        }
        if let Some(accepted) = &basis.accepted_position {
            let short_rev = accepted.revision.get(..19).unwrap_or(&accepted.revision);
            let pos_html = if self.links.block_ids.contains(&accepted.id) {
                format!(
                    "<a href=\"#{}\"><code>{}</code></a>",
                    escape(&accepted.id),
                    escape(&accepted.id)
                )
            } else {
                format!("<code>{}</code>", escape(&accepted.id))
            };
            let status = basis
                .accepted_position_status
                .filter(|status| *status != "matched")
                .map(|status| format!(" ({})", escape(status)))
                .unwrap_or_default();
            out.push_str(&format!(
                "<dt>Accepted</dt><dd>{pos_html} (<code>{}</code>){status}</dd>\n",
                escape(short_rev)
            ));
        }
        if let Some(rounds) = basis.rounds {
            out.push_str(&format!("<dt>Rounds</dt><dd>{rounds}</dd>\n"));
        }
        if let Some(scope) = &basis.scope {
            let clean = self.privacy.text(Some("decision scope"), scope);
            let recorded_note = basis
                .recorded_scope
                .as_deref()
                .filter(|recorded| *recorded != scope.as_str())
                .map(|recorded| {
                    let clean_recorded = self.privacy.text(Some("recorded scope"), recorded);
                    format!(" (originally {})", escape(&clean_recorded))
                })
                .unwrap_or_default();
            out.push_str(&format!(
                "<dt>Scope</dt><dd>{}{recorded_note}</dd>\n",
                escape(&clean)
            ));
        }
        let mut auth_items = Vec::new();
        if let Some(actor) = &basis.authority.effective_actor {
            let clean_actor = self.privacy.text(Some("decision actor"), actor);
            if basis.authority.recorded_actor.as_deref() != Some(actor.as_str()) {
                let original = basis
                    .authority
                    .recorded_actor
                    .as_deref()
                    .unwrap_or("unattributed");
                let clean_original = self.privacy.text(Some("recorded decision actor"), original);
                auth_items.push(format!(
                    "{} (corrected from {})",
                    escape(&clean_actor),
                    escape(&clean_original)
                ));
            } else {
                auth_items.push(escape(&clean_actor));
            }
        }
        if let Some(obo) = &basis.authority.on_behalf_of {
            let clean_obo = self.privacy.text(Some("decision on-behalf-of"), obo);
            auth_items.push(format!("on behalf of {}", escape(&clean_obo)));
        }
        if !auth_items.is_empty() {
            out.push_str(&format!(
                "<dt>Authority</dt><dd>{}</dd>\n",
                auth_items.join(" · ")
            ));
        }
        if let Some(proposer) = &basis.proposer {
            if let Some(label) = proposer
                .participant
                .as_deref()
                .or(proposer.actor.as_deref())
                .or(proposer.on_behalf_of.as_deref())
            {
                let clean_proposer = self.privacy.text(Some("decision proposer"), label);
                out.push_str(&format!(
                    "<dt>Proposer</dt><dd>{}</dd>\n",
                    escape(&clean_proposer)
                ));
            }
        }
        if !basis.corrections.is_empty() {
            let mut items = Vec::new();
            for correction in &basis.corrections {
                let clean_val = self
                    .privacy
                    .text(Some("correction value"), &correction.value);
                let note = correction
                    .note
                    .as_deref()
                    .map(|n| {
                        let clean_note = self.privacy.text(Some("correction note"), n);
                        format!(" ({})", escape(&clean_note))
                    })
                    .unwrap_or_default();
                items.push(format!(
                    "<code>{}</code> = {}{note}",
                    escape(&correction.field),
                    escape(&clean_val)
                ));
            }
            out.push_str(&format!(
                "<dt>Corrections</dt><dd>{}</dd>\n",
                items.join("; ")
            ));
        }
        if !basis.remaining_open_questions.is_empty() {
            let qs: Vec<String> = basis
                .remaining_open_questions
                .iter()
                .map(|q| format!("<code>{}</code>", escape(q)))
                .collect();
            out.push_str(&format!(
                "<dt>Open questions</dt><dd>{}</dd>\n",
                qs.join(", ")
            ));
        }
        if !basis.caveats.is_empty() {
            let cavs: Vec<String> = basis
                .caveats
                .iter()
                .map(|c| format!("<code>{}</code>", escape(c)))
                .collect();
            out.push_str(&format!("<dt>Caveats</dt><dd>{}</dd>\n", cavs.join(", ")));
        }
        out.push_str("</dl>\n</section>\n");
        out
    }

    /// The title and body of a block its writer did not name: for a position,
    /// its stance (stripping the opening `Position:` line); otherwise an
    /// opening Markdown heading in the body (stripping that line so it is not
    /// rendered twice); else its kind label.
    fn untitled<'b>(&mut self, section: &Section<'b>, id: Option<&str>) -> (String, &'b str) {
        if section.label == "Position" {
            let recorded = id.and_then(|id| {
                self.events
                    .iter()
                    .find(|event| event.position_id.as_deref() == Some(id))
                    .and_then(|event| event.stance.as_deref())
            });
            let written = section
                .body
                .lines()
                .find(|line| !line.trim().is_empty())
                .and_then(|line| line.trim().strip_prefix("Position:"))
                .map(str::trim);
            let stance = id
                .and_then(|id| self.amendments.field(id, "stance", recorded))
                .or(recorded)
                .or(written)
                .filter(|stance| !stance.is_empty());
            if let Some(stance) = stance {
                return (
                    format!("Position: {}", self.privacy.text(Some("stance"), stance)),
                    without_stance_line(section.body),
                );
            }
            if let Some(target_id) = id.and_then(|id| {
                self.events
                    .iter()
                    .find(|event| event.position_id.as_deref() == Some(id))
                    .and_then(|event| event.accepts.as_deref())
            }) {
                return (format!("Accepts {target_id}"), section.body);
            }
        }
        if let Some((heading, rest)) = split_opening_heading(section.body) {
            let place = id.map(|id| format!("title of {id}"));
            let title = self
                .privacy
                .text(place.as_deref().or(Some("block title")), heading);
            return (title, rest);
        }
        (section.label.to_string(), section.body)
    }

    /// The date of the newest content block, when one was appended.
    fn last_update(&self) -> Option<String> {
        self.events
            .iter()
            .filter(|event| {
                event.file.as_deref() == Some(self.file)
                    && event.entry_identity().is_some()
                    && !matches!(event.event.as_str(), "correction" | "retraction")
            })
            .filter_map(JournalEvent::timestamp)
            .max()
            .map(|at| at.format("%Y-%m-%d").to_string())
    }

    /// Markdown as page HTML: raw HTML shown as code, unsafe links reduced
    /// to their text, headings shifted under the page's own and given
    /// anchors, and artifact addresses linked to their published copies.
    fn markdown(
        &mut self,
        text: &str,
        shift: Shift,
        used: &mut BTreeSet<String>,
        toc: &mut Vec<TocEntry>,
    ) -> String {
        enum ImageState {
            Kept,
            Dropped,
            Fallback { label: String, alt: String },
        }
        let options = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH;
        let mut events: Vec<Event<'_>> = Vec::new();
        let mut kept_links: Vec<bool> = Vec::new();
        let mut kept_images: Vec<ImageState> = Vec::new();
        let mut heading: Option<(usize, u8, String)> = None;
        for event in Parser::new_ext(text, options) {
            let inside_link = kept_links.iter().any(|kept| *kept) || !kept_images.is_empty();
            let in_fallback = matches!(kept_images.last(), Some(ImageState::Fallback { .. }));
            match event {
                Event::Html(raw) => {
                    if !in_fallback {
                        events.push(Event::Text(raw));
                    }
                }
                Event::InlineHtml(raw) => {
                    if !in_fallback {
                        events.push(Event::Code(raw));
                    }
                }
                Event::Start(Tag::Table(alignments)) => {
                    events.push(Event::Html(CowStr::from("<div class=\"table-scroll\">\n")));
                    events.push(Event::Start(Tag::Table(alignments)));
                }
                Event::End(TagEnd::Table) => {
                    events.push(Event::End(TagEnd::Table));
                    events.push(Event::Html(CowStr::from("</div>\n")));
                }
                Event::Start(Tag::HtmlBlock) => {
                    events.push(Event::Start(Tag::CodeBlock(CodeBlockKind::Indented)));
                }
                Event::End(TagEnd::HtmlBlock) => events.push(Event::End(TagEnd::CodeBlock)),
                Event::Start(Tag::Link {
                    link_type,
                    dest_url,
                    title,
                    id,
                }) => {
                    let kept = safe_href(&dest_url) && !inside_link;
                    kept_links.push(kept);
                    if kept {
                        events.push(Event::Start(Tag::Link {
                            link_type,
                            dest_url,
                            title,
                            id,
                        }));
                    }
                }
                Event::End(TagEnd::Link) => {
                    if kept_links.pop().unwrap_or(false) {
                        events.push(Event::End(TagEnd::Link));
                    }
                }
                Event::Start(Tag::Image {
                    link_type,
                    dest_url,
                    title,
                    id,
                }) => {
                    if let Some(att_id) = AttachmentId::parse_rel_path(&dest_url) {
                        match attachments::read_verified(self.hot, &att_id) {
                            ReadOutcome::Available { bytes, .. } => {
                                let meta_scan = attachments::scan_metadata(
                                    att_id.format,
                                    &bytes,
                                    &self.privacy.scanner,
                                );
                                let place = att_id.rel_path();
                                for finding in meta_scan.findings {
                                    self.privacy.findings.push((place.clone(), finding));
                                }
                                for issue in meta_scan.unreadable {
                                    self.privacy
                                        .unreadable_metadata
                                        .push((place.clone(), issue));
                                }
                                let payload = if self.privacy.mode == PrivateText::Strip {
                                    match attachments::strip_metadata(att_id.format, &bytes) {
                                        Ok(stripped) => Ok(stripped),
                                        Err(error) => {
                                            Err(format!("metadata strip failed: {error}"))
                                        }
                                    }
                                } else {
                                    Ok(bytes)
                                };
                                match payload {
                                    Ok(payload) => {
                                        let data_uri = format!(
                                            "data:{};base64,{}",
                                            att_id.format.media_type(),
                                            attachments::encode_base64(&payload)
                                        );
                                        kept_images.push(ImageState::Kept);
                                        events.push(Event::Start(Tag::Image {
                                            link_type,
                                            dest_url: CowStr::from(data_uri),
                                            title,
                                            id,
                                        }));
                                    }
                                    Err(reason) => {
                                        let label = format!(
                                            "corrupt attachment: {} ({reason})",
                                            att_id.rel_path()
                                        );
                                        self.warnings.push(label.clone());
                                        kept_images.push(ImageState::Fallback {
                                            label,
                                            alt: String::new(),
                                        });
                                    }
                                }
                            }
                            ReadOutcome::Missing => {
                                let label = format!("missing attachment: {}", att_id.rel_path());
                                self.warnings.push(label.clone());
                                kept_images.push(ImageState::Fallback {
                                    label,
                                    alt: String::new(),
                                });
                            }
                            ReadOutcome::Corrupt(reason) => {
                                let label =
                                    format!("corrupt attachment: {} ({reason})", att_id.rel_path());
                                self.warnings.push(label.clone());
                                kept_images.push(ImageState::Fallback {
                                    label,
                                    alt: String::new(),
                                });
                            }
                        }
                    } else if dest_url.to_ascii_lowercase().starts_with("https://") {
                        kept_images.push(ImageState::Kept);
                        events.push(Event::Start(Tag::Image {
                            link_type,
                            dest_url,
                            title,
                            id,
                        }));
                    } else {
                        kept_images.push(ImageState::Dropped);
                    }
                }
                Event::End(TagEnd::Image) => match kept_images.pop() {
                    Some(ImageState::Kept) => events.push(Event::End(TagEnd::Image)),
                    Some(ImageState::Fallback { label, alt }) => {
                        let note = if alt.trim().is_empty() {
                            format!("[{label}]")
                        } else {
                            format!("[{label} — {}]", alt.trim())
                        };
                        events.push(Event::Html(CowStr::from(format!(
                            "<span class=\"attachment-missing\" role=\"note\">{}</span>",
                            escape(&note)
                        ))));
                    }
                    Some(ImageState::Dropped) | None => {}
                },
                Event::Start(Tag::Heading { level, .. }) => {
                    let level = shift.level(level);
                    heading = Some((events.len(), level, String::new()));
                    events.push(Event::Start(Tag::Heading {
                        level: heading_level(level),
                        id: None,
                        classes: Vec::new(),
                        attrs: Vec::new(),
                    }));
                }
                Event::End(TagEnd::Heading(_)) => {
                    if let Some((index, level, text)) = heading.take() {
                        let anchor = unique(used, slug(&text));
                        events[index] = Event::Start(Tag::Heading {
                            level: heading_level(level),
                            id: Some(CowStr::from(anchor.clone())),
                            classes: Vec::new(),
                            attrs: Vec::new(),
                        });
                        if level <= 3 {
                            toc.push(TocEntry {
                                level,
                                anchor,
                                text: text.trim().to_string(),
                                stamp: None,
                            });
                        }
                        events.push(Event::End(TagEnd::Heading(heading_level(level))));
                    }
                }
                Event::Text(text) => {
                    if let Some(ImageState::Fallback { alt, .. }) = kept_images.last_mut() {
                        alt.push_str(&text);
                        continue;
                    }
                    if let Some((_, _, heading)) = heading.as_mut() {
                        heading.push_str(&text);
                    }
                    if inside_link {
                        events.push(Event::Text(text));
                    } else {
                        self.link_addresses(&text, &mut events);
                    }
                }
                Event::Code(code) => {
                    if let Some(ImageState::Fallback { alt, .. }) = kept_images.last_mut() {
                        alt.push_str(&code);
                        continue;
                    }
                    if let Some((_, _, heading)) = heading.as_mut() {
                        heading.push_str(&code);
                    }
                    match (!inside_link).then(|| self.href(code.trim())).flatten() {
                        Some(href) => {
                            events.push(link_start(href));
                            events.push(Event::Code(code));
                            events.push(Event::End(TagEnd::Link));
                        }
                        None => events.push(Event::Code(code)),
                    }
                }
                Event::TaskListMarker(done) => {
                    events.push(Event::Text(CowStr::from(if done {
                        "[x] "
                    } else {
                        "[ ] "
                    })));
                }
                Event::InlineMath(math) | Event::DisplayMath(math) => {
                    events.push(Event::Code(math));
                }
                other => {
                    if !in_fallback {
                        events.push(other);
                    }
                }
            }
        }
        let mut html = String::new();
        pulldown_cmark::html::push_html(&mut html, events.into_iter());
        html
    }

    fn href(&mut self, token: &str) -> Option<String> {
        let href = self.links.href(token)?;
        (!self.privacy.must_strip(Some("published link"), &href)).then_some(href)
    }

    /// Text with each artifact address that resolves to a published copy
    /// wrapped in a link to it.
    fn link_addresses<'t>(&mut self, text: &CowStr<'t>, events: &mut Vec<Event<'t>>) {
        let mut cursor = 0;
        for (start, token) in address_tokens(text) {
            let Some(href) = self.href(token) else {
                continue;
            };
            if start > cursor {
                events.push(Event::Text(CowStr::from(text[cursor..start].to_string())));
            }
            events.push(link_start(href));
            events.push(Event::Text(CowStr::from(token.to_string())));
            events.push(Event::End(TagEnd::Link));
            cursor = start + token.len();
        }
        if cursor == 0 {
            events.push(Event::Text(text.clone()));
        } else if cursor < text.len() {
            events.push(Event::Text(CowStr::from(text[cursor..].to_string())));
        }
    }
}

#[derive(Clone, Copy)]
enum Shift {
    /// The artifact's own text: an `h1` drops to `h2` under the page title.
    Body,
    /// An appended block's text, under the block's `h2`.
    Block,
}

impl Shift {
    fn level(self, level: HeadingLevel) -> u8 {
        let level = level as u8;
        match self {
            Shift::Body => level.max(2),
            Shift::Block => (level + 1).clamp(3, 6),
        }
    }
}

fn heading_level(level: u8) -> HeadingLevel {
    match level {
        0..=1 => HeadingLevel::H1,
        2 => HeadingLevel::H2,
        3 => HeadingLevel::H3,
        4 => HeadingLevel::H4,
        5 => HeadingLevel::H5,
        _ => HeadingLevel::H6,
    }
}

fn link_start<'t>(href: String) -> Event<'t> {
    Event::Start(Tag::Link {
        link_type: LinkType::Inline,
        dest_url: CowStr::from(href),
        title: CowStr::from(""),
        id: CowStr::from(""),
    })
}

/// A link a published page may carry: the web, mail, or an in-page anchor.
fn safe_href(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    ["https://", "http://", "mailto:", "#"]
        .iter()
        .any(|scheme| lower.starts_with(scheme))
}

/// Stretches of text that may spell an artifact address, with their byte
/// offsets: a qualified address, an artifact filename, or an entry ID.
fn address_tokens(text: &str) -> Vec<(usize, &str)> {
    let member =
        |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ':' | '#' | '/');
    let mut tokens = Vec::new();
    let mut start = None;
    for (at, c) in text
        .char_indices()
        .chain(std::iter::once((text.len(), ' ')))
    {
        match (member(c), start) {
            (true, None) => start = Some(at),
            (false, Some(from)) => {
                let token = text[from..at].trim_end_matches(['.', ':', '-']);
                if token.contains("::")
                    || token.ends_with(".md")
                    || token.contains(".md#")
                    || entry_id_kind(token).is_some()
                {
                    tokens.push((from, token));
                }
                start = None;
            }
            _ => {}
        }
    }
    tokens
}

/// Where artifact addresses written in a page point: an entry of the page
/// itself to its anchor, and any other artifact or entry to the copy its
/// own journal records as published. Unresolved addresses stay text.
struct Links<'a> {
    hot: PathBuf,
    file: String,
    events: &'a [JournalEvent],
    block_ids: BTreeSet<String>,
    reads: &'a mut Reads,
}

impl<'a> Links<'a> {
    fn new(location: &ArtifactLocation, events: &'a [JournalEvent], reads: &'a mut Reads) -> Self {
        Self {
            hot: canonical_dir(&location.hot),
            file: location.file.clone(),
            events,
            block_ids: BTreeSet::new(),
            reads,
        }
    }

    fn href(&mut self, token: &str) -> Option<String> {
        let address = JournalAddress::parse(token).ok().flatten()?;
        let hot = match &address.journal {
            AddressJournal::Own => self.hot.clone(),
            _ => canonical_dir(&self.reads.journal(&address).ok()?.0),
        };
        let own = hot == self.hot;
        if own {
            if let Some(id) = address.entry.as_deref() {
                let here = address.file.as_deref().is_none_or(|file| file == self.file);
                if here && self.block_ids.contains(id) {
                    return Some(format!("#{id}"));
                }
            }
        }
        let other = if own {
            None
        } else {
            Some(self.reads.events(&hot).ok()?)
        };
        let events: &[JournalEvent] = other.as_deref().map_or(self.events, Vec::as_slice);
        let file = match (address.file.as_deref(), address.entry.as_deref()) {
            (Some(file), _) => file.to_string(),
            (None, Some(id)) => recorded_entry(events, id)?.file.clone()?,
            (None, None) => return None,
        };
        if own && file == self.file {
            return None;
        }
        let url = published_url(events, &file)?;
        Some(match address.entry.as_deref() {
            Some(id) => format!("{}#{id}", url.trim_end_matches('#')),
            None => url.to_string(),
        })
    }
}

/// A contents list of at most this many entries starts open on a narrow
/// screen. A longer one starts folded under its summary, so the text comes
/// first; on a wide screen the rail shows it either way.
const CONTENTS_OPEN_UP_TO: usize = 8;

fn contents(toc: &[TocEntry]) -> String {
    if toc.len() < 2 {
        return String::new();
    }
    let mut html = format!(
        "<details class=\"contents\" id=\"contents\"{}>\n<summary><h2>Contents</h2> \
         <span class=\"toc-count\">{} entries</span></summary>\n\
         <nav aria-label=\"Contents\">\n<ol>\n",
        if toc.len() <= CONTENTS_OPEN_UP_TO {
            " open"
        } else {
            ""
        },
        toc.len()
    );
    let mut item_open = false;
    let mut nested = false;
    for entry in toc {
        let link = format!(
            "<a href=\"#{}\">{}{}</a>",
            escape(&entry.anchor),
            escape(&entry.text),
            entry
                .stamp
                .as_deref()
                .map(|stamp| format!(" <span class=\"toc-stamp\">{}</span>", escape(stamp)))
                .unwrap_or_default()
        );
        if entry.level > 2 && item_open {
            if !nested {
                html.push_str("\n<ol>\n");
                nested = true;
            }
            html.push_str(&format!("<li>{link}</li>\n"));
            continue;
        }
        if nested {
            html.push_str("</ol>\n");
            nested = false;
        }
        if item_open {
            html.push_str("</li>\n");
        }
        html.push_str(&format!("<li>{link}"));
        item_open = true;
    }
    if nested {
        html.push_str("</ol>\n");
    }
    if item_open {
        html.push_str("</li>\n");
    }
    html.push_str("</ol>\n</nav>\n</details>\n");
    html
}

fn filed_date(file: &str) -> Option<String> {
    let (stamp, _, _) = parse_artifact_name(file)?;
    let date = stamp.get(..8)?;
    Some(format!("{}-{}-{}", &date[..4], &date[4..6], &date[6..8]))
}

fn slug(text: &str) -> String {
    let mut slug = String::new();
    for c in text.trim().chars().flat_map(char::to_lowercase) {
        if c.is_alphanumeric() {
            slug.push(c);
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
    }
    let slug = slug.trim_end_matches('-').to_string();
    if slug.is_empty() {
        "section".to_string()
    } else {
        slug
    }
}

fn unique(used: &mut BTreeSet<String>, wanted: String) -> String {
    let mut candidate = wanted.clone();
    let mut n = 2;
    while used.contains(&candidate) {
        candidate = format!("{wanted}-{n}");
        n += 1;
    }
    used.insert(candidate.clone());
    candidate
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

const COMMON_META: &str = concat!(
    "<meta charset=\"utf-8\">\n",
    "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n",
);
const PAGE_META: &str = concat!(
    "<meta name=\"color-scheme\" content=\"light dark\">\n",
    "<meta name=\"referrer\" content=\"no-referrer\">\n",
    "<meta name=\"generator\" content=\"arc\">\n",
);

/// The last guard on a page: an element that runs, embeds, submits or
/// redirects. Nothing the renderer emits is one, so finding one is a defect
/// in the renderer, never a page to write.
fn refuse_active_content(html: &str) -> Result<()> {
    let lower = html.to_ascii_lowercase();
    for element in ["<script", "<iframe", "<form", "<object", "<embed", "<input"] {
        if lower.contains(element) {
            bail!("the rendered page carries `{element}`; refusing to write it");
        }
    }
    // Only fixed metadata is emitted. Check whole tags so prose can discuss
    // http-equiv and attribute order or quoting cannot hide a redirect.
    for (start, _) in lower.match_indices("<meta") {
        if !COMMON_META
            .lines()
            .chain(PAGE_META.lines())
            .any(|tag| lower[start..].starts_with(tag))
        {
            bail!("the rendered page carries an unexpected `<meta` tag; refusing to write it");
        }
    }
    Ok(())
}

/// Static, script-free styles scoped strictly to `.arc-ballot` and its
/// descendants. Targets no root document elements, uses no viewport-height
/// units or full-height rules, leaves `.arc-ballot` transparent and borderless
/// for seamless embedding, and reads T3 theme variables with standalone
/// fallbacks.
const BALLOT_STYLE: &str = "\
.arc-ballot {
  width: 100%;
  max-width: 728px;
  box-sizing: border-box;
  font-family: var(--font-sans, system-ui, -apple-system, BlinkMacSystemFont, \"Segoe UI\", sans-serif);
  font-size: 14px;
  line-height: 1.5;
  color: var(--foreground, #1f2328);
  display: flex;
  flex-direction: column;
  gap: 12px;
  overflow-wrap: anywhere;
}
.arc-ballot *,
.arc-ballot *::before,
.arc-ballot *::after {
  box-sizing: border-box;
}
.arc-ballot code {
  font-family: var(--font-mono, ui-monospace, SFMono-Regular, Menlo, Consolas, monospace);
  font-size: 0.9em;
  background: var(--code-background, #eff1f3);
  border-radius: 4px;
  padding: 1px 5px;
}
.arc-ballot-header {
  display: flex;
  flex-direction: column;
  gap: 4px;
}
.arc-ballot-title-row {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  justify-content: space-between;
  gap: 6px 12px;
}
.arc-ballot-title {
  margin: 0;
  font-size: 16px;
  font-weight: 600;
  color: var(--foreground, #1f2328);
}
.arc-ballot-progress {
  font-size: 12px;
  font-weight: 500;
  color: var(--muted-foreground, #59636e);
}
.arc-ballot-empty {
  background: var(--card, #f6f8fa);
  border: 1px solid var(--border, #d0d7de);
  border-radius: var(--radius, 8px);
  padding: 16px;
  color: var(--muted-foreground, #59636e);
}
.arc-ballot-item {
  background: var(--card, #f6f8fa);
  border: 1px solid var(--border, #d0d7de);
  border-radius: var(--radius, 8px);
  padding: 16px;
  display: flex;
  flex-direction: column;
  gap: 10px;
}
.arc-ballot-item.is-answered {
  border-left: 3px solid var(--success, #1a7f37);
}
.arc-ballot-item-head {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 6px 10px;
}
.arc-ballot-item-lead {
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  gap: 6px;
  min-width: 0;
}
.arc-ballot-slot {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  min-width: 24px;
  padding: 1px 7px;
  border-radius: 999px;
  font-family: var(--font-mono, ui-monospace, SFMono-Regular, Menlo, Consolas, monospace);
  font-size: 12px;
  font-weight: 700;
  background: var(--accent, #0969da);
  color: var(--accent-foreground, #ffffff);
}
.arc-ballot-badge {
  display: inline-flex;
  align-items: center;
  padding: 1px 8px;
  border-radius: 999px;
  font-size: 12px;
  font-weight: 600;
  border: 1px solid var(--border, #d0d7de);
  background: var(--muted, #eaeef2);
  color: var(--foreground, #1f2328);
}
.arc-ballot-status-answered {
  color: var(--success, #1a7f37);
  border-color: var(--success, #1a7f37);
  background: transparent;
}
.arc-ballot-status-open {
  color: var(--warning, #9a6700);
  border-color: var(--warning, #9a6700);
  background: var(--warning-surface, #fff8c5);
}
.arc-ballot-topic {
  font-weight: 600;
  color: var(--foreground, #1f2328);
}
.arc-ballot-placement,
.arc-ballot-settle,
.arc-ballot-meta {
  font-size: 12px;
  color: var(--muted-foreground, #59636e);
}
.arc-ballot-prompt {
  margin: 0;
  font-size: 15px;
  font-weight: 600;
  color: var(--foreground, #1f2328);
}
.arc-ballot-options {
  list-style: none;
  margin: 0;
  padding: 0;
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.arc-ballot-option {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  gap: 6px 8px;
  padding: 6px 10px;
  border: 1px solid var(--border, #d0d7de);
  border-radius: calc(var(--radius, 8px) - 2px);
}
.arc-ballot-option.is-selected {
  background: var(--accent-surface, #ddf4ff);
  border-color: var(--accent, #0969da);
}
.arc-ballot-option-key {
  font-family: var(--font-mono, ui-monospace, SFMono-Regular, Menlo, Consolas, monospace);
  font-weight: 600;
  color: var(--accent, #0969da);
  flex-shrink: 0;
}
.arc-ballot-option-text {
  white-space: break-spaces;
  color: var(--foreground, #1f2328);
  min-width: 0;
  flex: 1 1 auto;
}
.arc-ballot-option-count {
  font-size: 12px;
  color: var(--muted-foreground, #59636e);
  background: var(--muted, #eaeef2);
  border-radius: 999px;
  padding: 1px 7px;
  flex-shrink: 0;
}
.arc-ballot-answer {
  padding: 8px 10px;
  border-radius: calc(var(--radius, 8px) - 2px);
  border: 1px solid var(--success, #1a7f37);
  background: var(--accent-surface, #ddf4ff);
  font-size: 13px;
}
.arc-ballot-answer.is-off-menu {
  border-color: var(--warning, #9a6700);
  background: var(--warning-surface, #fff8c5);
}
.arc-ballot-answer-label {
  font-weight: 600;
  color: var(--success, #1a7f37);
}
.arc-ballot-answer.is-off-menu .arc-ballot-answer-label {
  color: var(--warning, #9a6700);
}
.arc-ballot-answer-time {
  font-size: 12px;
  color: var(--muted-foreground, #59636e);
}
.arc-ballot-suggestions {
  display: flex;
  flex-direction: column;
  gap: 4px;
  padding-top: 6px;
  border-top: 1px solid var(--border, #d0d7de);
  font-size: 13px;
}
.arc-ballot-suggestion-summary {
  font-weight: 600;
  color: var(--foreground, #1f2328);
}
.arc-ballot-suggestion-summary.is-split {
  color: var(--warning, #9a6700);
}
.arc-ballot-suggestion-list {
  list-style: none;
  margin: 0;
  padding: 0;
  display: flex;
  flex-direction: column;
  gap: 3px;
}
.arc-ballot-suggestion-opt {
  font-weight: 600;
}
.arc-ballot-suggestion-by,
.arc-ballot-suggestion-note {
  color: var(--muted-foreground, #59636e);
}
.arc-ballot-waited {
  display: flex;
  flex-wrap: wrap;
  align-items: baseline;
  gap: 4px 8px;
  padding: 6px 10px;
  border-radius: calc(var(--radius, 8px) - 2px);
  background: var(--warning-surface, #fff8c5);
  border: 1px solid var(--border, #d0d7de);
  font-size: 12px;
  color: var(--foreground, #1f2328);
}
.arc-ballot-waited-label {
  font-weight: 600;
  color: var(--warning, #9a6700);
}
.arc-ballot-hint {
  font-size: 12px;
  color: var(--muted-foreground, #59636e);
  padding: 4px 0;
}
";

/// Output controls for `arc journal questions --html`.
pub(super) struct QuestionsHtmlOutput<'a> {
    pub(super) out: Option<&'a Path>,
    pub(super) fragment: bool,
    pub(super) private: PrivateText,
}

/// Render a handle-grouped ballot or open question queue as static embeddable
/// HTML, failing closed on detected private text unless `--strip-private` or
/// `--keep-private` is passed.
pub(super) fn render_questions(
    ctx: &Ctx,
    dir: &Path,
    handle: Option<&str>,
    views: &[QuestionView],
    output: QuestionsHtmlOutput<'_>,
) -> Result<i32> {
    let mut run = Run::new(ctx);
    let (_, scanner) = run.reader(dir);
    let (html, findings) =
        draw_questions_html(scanner, handle, views, output.fragment, output.private)?;
    write_output(output.out, &html)?;
    match (output.private, findings.len()) {
        (PrivateText::Strip, count) if count > 0 => {
            eprintln!(
                "replaced {count} private stretch{}",
                if count == 1 { "" } else { "es" }
            );
        }
        (PrivateText::Keep, count) if count > 0 => {
            eprintln!(
                "kept {count} private stretch{}",
                if count == 1 { "" } else { "es" }
            );
        }
        _ => {}
    }
    Ok(0)
}

fn draw_questions_html(
    scanner: Rc<Scanner>,
    handle: Option<&str>,
    views: &[QuestionView],
    fragment: bool,
    private: PrivateText,
) -> Result<(String, Vec<(String, Finding)>)> {
    let mut privacy = PagePrivacy {
        mode: private,
        scanner,
        findings: Vec::new(),
        unreadable_metadata: Vec::new(),
    };
    let rendered_handle = handle.map(|raw| privacy.text(Some("handle"), raw));
    let answered_count = views
        .iter()
        .filter(|view| view.status == Some("answered"))
        .count();

    let mut body = String::from("<div class=\"arc-ballot\">\n");
    body.push_str("<div class=\"arc-ballot-header\">\n<div class=\"arc-ballot-title-row\">\n");
    if let Some(h) = rendered_handle.as_deref() {
        body.push_str(&format!(
            "<h2 class=\"arc-ballot-title\">Ballot <code>{}</code></h2>\n",
            escape(h)
        ));
        body.push_str(&format!(
            "<span class=\"arc-ballot-progress\">{answered_count} of {} answered</span>\n",
            views.len()
        ));
    } else {
        body.push_str("<h2 class=\"arc-ballot-title\">Open Questions</h2>\n");
        body.push_str(&format!(
            "<span class=\"arc-ballot-progress\">{} awaiting settlement</span>\n",
            views.len()
        ));
    }
    body.push_str("</div>\n</div>\n");

    if views.is_empty() {
        if let Some(h) = rendered_handle.as_deref() {
            body.push_str(&format!(
                "<div class=\"arc-ballot-empty\">No questions recorded under handle <code>{}</code>.</div>\n",
                escape(h)
            ));
        } else {
            body.push_str(
                "<div class=\"arc-ballot-empty\">No questions awaiting settlement.</div>\n",
            );
        }
    }

    let mut has_letters = false;
    for view in views {
        let question = &view.question;
        let q_label = match view.slot {
            Some(slot) if handle.is_some() => format!("slot {slot} ({})", question.question),
            _ => question.question.clone(),
        };
        let is_answered = view.status == Some("answered");
        let topic = privacy.text(Some(&format!("{q_label} topic")), &question.topic);
        let file = privacy.text(Some(&format!("{q_label} file")), &question.file);
        let qid = privacy.text(Some(&format!("{q_label} id")), &question.question);
        let placement = privacy.text(Some(&format!("{q_label} placement")), &question.placement);
        let settle_by_raw = question.settle_by.as_deref().unwrap_or("person");
        let settle_by = privacy.text(Some(&format!("{q_label} settle_by")), settle_by_raw);
        let heading = question
            .heading
            .as_deref()
            .filter(|text| !text.trim().is_empty())
            .map(|text| privacy.text(Some(&format!("{q_label} heading")), text));

        body.push_str(&format!(
            "<section class=\"arc-ballot-item {}\">\n",
            if is_answered {
                "is-answered"
            } else {
                "is-open"
            }
        ));
        body.push_str(
            "<div class=\"arc-ballot-item-head\">\n<div class=\"arc-ballot-item-lead\">\n",
        );
        if handle.is_some() {
            if let Some(slot) = view.slot {
                body.push_str(&format!("<span class=\"arc-ballot-slot\">{slot}</span>\n"));
            }
            let status = view.status.unwrap_or("open");
            let status_class = if status == "answered" {
                "arc-ballot-status-answered"
            } else {
                "arc-ballot-status-open"
            };
            body.push_str(&format!(
                "<span class=\"arc-ballot-badge {status_class}\">{}</span>\n",
                escape(status)
            ));
        } else {
            body.push_str(&format!(
                "<span class=\"arc-ballot-badge arc-ballot-delivery\">{}</span>\n",
                escape(question.delivery.label())
            ));
        }
        body.push_str(&format!(
            "<span class=\"arc-ballot-topic\">{}</span>\n",
            escape(&topic)
        ));
        if !placement.is_empty() {
            body.push_str(&format!(
                "<span class=\"arc-ballot-placement\">{}</span>\n",
                escape(&placement)
            ));
        }
        body.push_str("</div>\n");
        if !is_answered {
            body.push_str(&format!(
                "<span class=\"arc-ballot-settle\">settle by: {}</span>\n",
                escape(&settle_by)
            ));
        }
        body.push_str("</div>\n");

        if let Some(prompt) = heading {
            body.push_str(&format!(
                "<p class=\"arc-ballot-prompt\">{}</p>\n",
                escape(&prompt)
            ));
        }
        body.push_str(&format!(
            "<div class=\"arc-ballot-meta\"><code>{}</code> in <code>{}</code></div>\n",
            escape(&qid),
            escape(&file)
        ));

        if !question.options.is_empty() {
            body.push_str("<ul class=\"arc-ballot-options\">\n");
            for (idx, option) in question.options.iter().enumerate() {
                let key = if let Some(letter) = view.reply_letter(idx) {
                    has_letters = true;
                    format!("{letter})")
                } else {
                    "-".to_string()
                };
                let selected = view
                    .answer
                    .as_ref()
                    .is_some_and(|ans| !ans.off_menu && ans.option == option.option);
                let opt_text = privacy.text(Some(&format!("{q_label} option")), &option.option);
                body.push_str(&format!(
                    "<li class=\"arc-ballot-option{}\">\
                     <span class=\"arc-ballot-option-key\">{}</span>\
                     <span class=\"arc-ballot-option-text\">{}</span>\
                     <span class=\"arc-ballot-option-count\">{} argued</span>\
                     </li>\n",
                    if selected { " is-selected" } else { "" },
                    escape(&key),
                    escape(&opt_text),
                    option.positions
                ));
            }
            body.push_str("</ul>\n");
        }

        if let Some(ans) = &view.answer {
            let ans_text = privacy.text(Some(&format!("{q_label} answer")), &ans.option);
            let settled_at = privacy.text(Some(&format!("{q_label} settled_at")), &ans.settled_at);
            if ans.off_menu {
                body.push_str(&format!(
                    "<div class=\"arc-ballot-answer is-off-menu\">\
                     <span class=\"arc-ballot-answer-label\">Answered (other):</span> \
                     <span class=\"arc-ballot-answer-value\">{}</span> \
                     <span class=\"arc-ballot-answer-time\">({})</span>\
                     </div>\n",
                    escape(&ans_text),
                    escape(&settled_at)
                ));
            } else {
                body.push_str(&format!(
                    "<div class=\"arc-ballot-answer\">\
                     <span class=\"arc-ballot-answer-label\">Answered:</span> \
                     <span class=\"arc-ballot-answer-value\">{}</span> \
                     <span class=\"arc-ballot-answer-time\">({})</span>\
                     </div>\n",
                    escape(&ans_text),
                    escape(&settled_at)
                ));
            }
        }

        if view.suggestion_summary.is_some() || !view.suggestions.is_empty() {
            body.push_str("<div class=\"arc-ballot-suggestions\">\n");
            if let Some(summary) = &view.suggestion_summary {
                if summary.kind == "consensus" {
                    let opt = privacy.text(
                        Some(&format!("{q_label} suggestion summary")),
                        summary.option.as_deref().unwrap_or(""),
                    );
                    body.push_str(&format!(
                        "<div class=\"arc-ballot-suggestion-summary is-consensus\">\
                         Suggestions: consensus on <strong>{}</strong> ({})\
                         </div>\n",
                        escape(&opt),
                        summary.total
                    ));
                } else {
                    let breakdown: Vec<String> = summary
                        .counts
                        .iter()
                        .map(|count| {
                            let opt = privacy.text(
                                Some(&format!("{q_label} suggestion summary")),
                                &count.option,
                            );
                            format!("{} {}", escape(&opt), count.count)
                        })
                        .collect();
                    body.push_str(&format!(
                        "<div class=\"arc-ballot-suggestion-summary is-split\">\
                         Suggestions: split ({})\
                         </div>\n",
                        breakdown.join(", ")
                    ));
                }
            }
            if !view.suggestions.is_empty() {
                body.push_str("<ul class=\"arc-ballot-suggestion-list\">\n");
                for suggestion in &view.suggestions {
                    let opt = privacy.text(
                        Some(&format!("{q_label} suggestion option")),
                        &suggestion.option,
                    );
                    let by = privacy.text(
                        Some(&format!("{q_label} suggestion author")),
                        &suggestion.by,
                    );
                    let note = suggestion
                        .note
                        .as_deref()
                        .map(str::trim)
                        .filter(|text| !text.is_empty())
                        .map(|text| {
                            privacy.text(Some(&format!("{q_label} suggestion note")), text)
                        });
                    body.push_str(&format!(
                        "<li><span class=\"arc-ballot-suggestion-opt\">{}</span> \
                         <span class=\"arc-ballot-suggestion-by\">by {}</span>",
                        escape(&opt),
                        escape(&by)
                    ));
                    if let Some(note) = note {
                        body.push_str(&format!(
                            " <span class=\"arc-ballot-suggestion-note\">— {}</span>",
                            escape(&note)
                        ));
                    }
                    body.push_str("</li>\n");
                }
                body.push_str("</ul>\n");
            }
            body.push_str("</div>\n");
        }

        if let Some(waited_by) = &view.waited_by {
            let mut parts =
                Vec::with_capacity(waited_by.series_items.len() + waited_by.milestone_waves.len());
            for waiter in &waited_by.series_items {
                let series_topic = privacy.text(
                    Some(&format!("{q_label} waiter series")),
                    &short_artifact_topic(&waiter.series),
                );
                let item_id = privacy.text(Some(&format!("{q_label} waiter item")), &waiter.item);
                let item_title =
                    privacy.text(Some(&format!("{q_label} waiter title")), &waiter.title);
                if item_title.is_empty() {
                    parts.push(format!(
                        "<span class=\"arc-ballot-waiter\"><code>{}:{}</code></span>",
                        escape(&series_topic),
                        escape(&item_id)
                    ));
                } else {
                    parts.push(format!(
                        "<span class=\"arc-ballot-waiter\"><code>{}:{}</code> ({})</span>",
                        escape(&series_topic),
                        escape(&item_id),
                        escape(&item_title)
                    ));
                }
            }
            for waiter in &waited_by.milestone_waves {
                let ms_topic = privacy.text(
                    Some(&format!("{q_label} waiter milestone")),
                    &short_artifact_topic(&waiter.milestone),
                );
                let wave_id = privacy.text(Some(&format!("{q_label} waiter wave")), &waiter.wave);
                let wave_title = waiter
                    .title
                    .as_deref()
                    .filter(|t| !t.is_empty())
                    .map(|t| privacy.text(Some(&format!("{q_label} waiter title")), t));
                match wave_title {
                    Some(title) => parts.push(format!(
                        "<span class=\"arc-ballot-waiter\">milestone <code>{}</code> wave <code>{}</code> ({})</span>",
                        escape(&ms_topic),
                        escape(&wave_id),
                        escape(&title)
                    )),
                    None => parts.push(format!(
                        "<span class=\"arc-ballot-waiter\">milestone <code>{}</code> wave <code>{}</code></span>",
                        escape(&ms_topic),
                        escape(&wave_id)
                    )),
                }
            }
            if !parts.is_empty() {
                body.push_str(&format!(
                    "<div class=\"arc-ballot-waited\"><span class=\"arc-ballot-waited-label\">Waited on by:</span> {}</div>\n",
                    parts.join(", ")
                ));
            }
        }

        body.push_str("</section>\n");
    }

    if let Some(h) = rendered_handle.as_deref() {
        if answered_count < views.len() {
            let shortcut = if has_letters {
                "<code>&lt;slot&gt;&lt;letter&gt;</code> where labeled, "
            } else {
                ""
            };
            body.push_str(&format!(
                "<div class=\"arc-ballot-hint\">Reply with {shortcut}\
                 <code>&lt;slot&gt;=&lt;option&gt;</code> or <code>&lt;slot&gt; other &lt;text&gt;</code> \
                 — <code>arc journal answer --handle {} --batch -</code>.</div>\n",
                escape(h)
            ));
        }
    }
    body.push_str("</div>\n");

    let subject = match handle {
        Some(h) => format!("ballot {h}"),
        None => "open questions".to_string(),
    };
    let findings = privacy.finish_questions(&subject)?;

    let html = if fragment {
        format!("<style>\n{BALLOT_STYLE}</style>\n{body}")
    } else {
        let title = match rendered_handle.as_deref() {
            Some(h) => format!("Ballot {h}"),
            None => "Open Questions".to_string(),
        };
        format!(
            "<!DOCTYPE html>\n<html lang=\"en\">\n<head>\n{COMMON_META}\
             <title>{}</title>\n<style>\n{BALLOT_STYLE}</style>\n</head>\n<body>\n{body}</body>\n</html>\n",
            escape(&title)
        )
    };
    refuse_active_content(&html)?;
    Ok((html, findings))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_need_a_web_scheme_and_a_host() {
        assert!(valid_url("https://notes.example.dev/"));
        assert!(valid_url("http://example.com/a?b#c"));
        for bad in [
            "ftp://x",
            "https://",
            "https:///x",
            "https://a b",
            "javascript:alert(1)",
        ] {
            assert!(!valid_url(bad), "{bad}");
        }
    }

    #[test]
    fn stamps_drop_the_parentheses_and_the_repeated_title() {
        assert_eq!(
            block_stamp(
                "(model via harness, 2026-11-09T01:00:00Z): Findings",
                Some("Findings")
            ),
            "model via harness, 2026-11-09T01:00:00Z"
        );
        assert_eq!(
            block_stamp("(2026-11-09T01:00:00Z)", None),
            "2026-11-09T01:00:00Z"
        );
        assert_eq!(block_stamp("= yes (a, t)", None), "= yes (a, t)");
    }

    #[test]
    fn address_tokens_find_qualified_files_names_and_ids() {
        let text = "See tray::20261020T000000Z-levels-note.md, then evd-01m6z103q4jkfw3q8kwe7fvqh2. Also x.md#q-1.";
        let tokens: Vec<_> = address_tokens(text).into_iter().map(|(_, t)| t).collect();
        assert_eq!(
            tokens,
            vec![
                "tray::20261020T000000Z-levels-note.md",
                "evd-01m6z103q4jkfw3q8kwe7fvqh2",
                "x.md#q-1"
            ]
        );
    }

    #[test]
    fn contents_nest_subheadings_under_their_section() {
        let entry = |level, anchor: &str| TocEntry {
            level,
            anchor: anchor.to_string(),
            text: anchor.to_string(),
            stamp: None,
        };
        let html = contents(&[entry(2, "a"), entry(3, "a1"), entry(3, "a2"), entry(2, "b")]);
        assert_eq!(
            html,
            "<details class=\"contents\" id=\"contents\" open>\n<summary><h2>Contents</h2> \
             <span class=\"toc-count\">4 entries</span></summary>\n<nav aria-label=\"Contents\">\n<ol>\n\
             <li><a href=\"#a\">a</a>\n<ol>\n<li><a href=\"#a1\">a1</a></li>\n<li><a href=\"#a2\">a2</a></li>\n</ol>\n</li>\n\
             <li><a href=\"#b\">b</a></li>\n</ol>\n</nav>\n</details>\n"
        );
    }

    #[test]
    fn ballot_style_meets_t3_embed_constraints() {
        let lower = BALLOT_STYLE.to_ascii_lowercase();
        assert!(!lower.contains("html"), "CSS must not mention html");
        assert!(!lower.contains("body"), "CSS must not mention body");
        assert!(!lower.contains("vh"), "CSS must not use vh units");
        assert!(
            !lower.contains("height: 100%") && !lower.contains("height:100%"),
            "CSS must not use height: 100%"
        );
        refuse_active_content(BALLOT_STYLE).unwrap();

        let root_block = BALLOT_STYLE
            .split(".arc-ballot {")
            .nth(1)
            .and_then(|rest| rest.split('}').next())
            .expect(".arc-ballot rule");
        assert!(root_block.contains("width: 100%;"));
        assert!(root_block.contains("max-width: 728px;"));
        assert!(root_block.contains("box-sizing: border-box;"));
        for prop in ["background", "border", "padding"] {
            assert!(
                !root_block
                    .lines()
                    .any(|line| line.trim_start().starts_with(prop)),
                ".arc-ballot must not set {prop}:\n{root_block}"
            );
        }

        let item_block = BALLOT_STYLE
            .split(".arc-ballot-item {")
            .nth(1)
            .and_then(|rest| rest.split('}').next())
            .expect(".arc-ballot-item rule");
        assert!(item_block.contains("background: var(--card, #f6f8fa);"));
        assert!(item_block.contains("border: 1px solid var(--border, #d0d7de);"));
        assert!(item_block.contains("border-radius: var(--radius, 8px);"));
        assert!(item_block.contains("padding: 16px;"));

        for var in [
            "--card",
            "--foreground",
            "--muted",
            "--muted-foreground",
            "--border",
            "--accent",
            "--accent-foreground",
            "--accent-surface",
            "--success",
            "--warning",
            "--warning-surface",
            "--code-background",
            "--radius",
            "--font-sans",
            "--font-mono",
        ] {
            assert!(
                BALLOT_STYLE.contains(var),
                "BALLOT_STYLE missing T3 variable {var}"
            );
        }
    }

    #[test]
    fn ballot_guard_distinguishes_escaped_prose_from_active_elements() {
        for markup in [
            "<META HTTP-EQUIV=refresh content='0'>",
            "<meta content=\"0; url=example\"\nhttp-equiv = 'Refresh'>",
            "<meta data-label='>' http-equiv=refresh>",
            "<script>",
            "<iframe>",
            "<form>",
            "<object>",
            "<embed>",
            "<input>",
        ] {
            assert!(refuse_active_content(markup).is_err(), "{markup}");
            refuse_active_content(&escape(markup)).unwrap();
        }
    }

    #[test]
    fn ballot_html_handles_empty_states_and_past_26_options() {
        let scanner = Rc::new(Scanner::new(Vec::<PathBuf>::new()));
        let (empty_ballot, findings) = draw_questions_html(
            Rc::clone(&scanner),
            Some("b0"),
            &[],
            true,
            PrivateText::Refuse,
        )
        .unwrap();
        assert!(findings.is_empty());
        assert!(empty_ballot.starts_with("<style>\n"));
        assert!(empty_ballot.contains("No questions recorded under handle <code>b0</code>."));
        assert!(!empty_ballot.contains("class=\"arc-ballot-hint\""));

        let (empty_open, _) =
            draw_questions_html(Rc::clone(&scanner), None, &[], false, PrivateText::Refuse)
                .unwrap();
        assert!(empty_open.starts_with("<!DOCTYPE html>\n"));
        assert!(empty_open.contains("No questions awaiting settlement."));

        let options: Vec<super::super::QuestionOption> = (0..28)
            .map(|i| super::super::QuestionOption {
                option: format!("opt-{i}"),
                positions: i % 3,
            })
            .collect();
        let view = QuestionView {
            slot: Some(1),
            status: Some("open"),
            question: super::super::OpenQuestion {
                file: "20261207T000000Z-demo-discussion.md".to_string(),
                topic: "demo".to_string(),
                question: "q-1".to_string(),
                placement: "closing".to_string(),
                settle_by: None,
                heading: Some("Pick <script>alert(1)</script> & \"safe\"".to_string()),
                actor: None,
                on_behalf_of: None,
                asked_at: "2026-12-07T00:00:00Z".to_string(),
                delivery: super::super::DeliveryState::Delivered,
                deliveries: Vec::new(),
                options,
            },
            answer: None,
            suggestions: Vec::new(),
            suggestion_summary: None,
            waited_by: None,
        };
        let (html, _) =
            draw_questions_html(scanner, Some("b1"), &[view], true, PrivateText::Refuse).unwrap();
        assert_eq!(
            html.matches("class=\"arc-ballot-option-key\">-</span>")
                .count(),
            28
        );
        assert!(!html.contains("&lt;letter&gt;"));
        assert!(html.contains(
            "<span class=\"arc-ballot-option-key\">-</span><span class=\"arc-ballot-option-text\">opt-26</span>"
        ));
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt; &amp; &quot;safe&quot;"));
        assert!(!html.to_ascii_lowercase().contains("<script"));
    }
}
