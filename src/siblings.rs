//! Checked `siblings` fenced blocks on briefs and diff-based readiness evaluation.
//!
//! A brief may carry at most one fenced code block whose trimmed info string is
//! `siblings` (backtick `` ``` `` or tilde `~~~`, following CommonMark closing-fence
//! rules). Scaffolds declaring `siblings = "enforce"` require that block; all other
//! briefs allow omitting it, and when present validate and evaluate it identically.

use crate::commands::Ctx;
use crate::model::{SiblingEntry, SiblingsMode};
use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

const EXPECTED_SYNTAX: &str =
    "`changed <PATH>`, `unaffected <PATH> -- <REASON>`, or `deferred <PATH> -> <[PROJECT::]SERIES:ITEM>`";

/// A touched path matched by a declared `unaffected` or `deferred` entry in
/// the brief's `siblings` block.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum ExcludedTouched {
    Unaffected { path: String, reason: String },
    Deferred { path: String, target: String },
}

impl ExcludedTouched {
    pub fn path(&self) -> &str {
        match self {
            Self::Unaffected { path, .. } | Self::Deferred { path, .. } => path,
        }
    }

    pub fn format_detail(&self) -> String {
        match self {
            Self::Unaffected { path, reason } => format!("{path} (unaffected: {reason})"),
            Self::Deferred { path, target } => format!("{path} (deferred -> {target})"),
        }
    }

    pub fn format_markdown(&self) -> String {
        match self {
            Self::Unaffected { path, reason } => format!("`{path}` (unaffected: {reason})"),
            Self::Deferred { path, target } => format!("`{path}` (deferred -> {target})"),
        }
    }
}

/// Diff-derived status of a brief's `siblings` block against the current
/// patchset's own diff (`merge_base(patchset.base, patchset.head)..patchset.head`).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct SiblingsStatus {
    /// True when the bound brief's scaffold declared `siblings = "enforce"`, or
    /// when an earlier unwaived enforced exclusion remains active on this change.
    pub enforced: bool,
    /// Whether `missing_changed` / evaluation errors on the bound brief block
    /// readiness under `Blocker::SiblingsUnchanged` (exit 22).
    #[serde(skip)]
    pub missing_changed_enforced: bool,
    /// Whether `excluded_touched` (or an evaluation error on a carried-over
    /// enforced exclusion) blocks readiness under `Blocker::SiblingsExcluded`
    /// (exit 24).
    #[serde(skip)]
    pub excluded_enforced: bool,
    /// Declared `changed` paths not matched by any touched path classified as
    /// `changed` in the patchset's own diff, in declaration order and deduplicated.
    pub missing_changed: Vec<String>,
    /// Touched paths in the patchset's own diff matched by a declared
    /// `unaffected` or `deferred` entry (by longest matching prefix), sorted by
    /// path and deduplicated.
    pub excluded_touched: Vec<ExcludedTouched>,
    /// Touched paths in the patchset's own diff not matched by any declared
    /// `changed`, `unaffected`, or `deferred` entry, sorted and deduplicated.
    /// Always advisory.
    pub undeclared_scope: Vec<String>,
    /// Exact-path contradictions present on a legacy recorded brief (resolved
    /// as `changed` to avoid retroactive blocking). Always advisory.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<String>,
    /// Present when an enforced `siblings` contract could not be evaluated
    /// (for example, a git merge-base or diff failure, or a pre-BP3 enforcing
    /// brief lacking a valid `siblings` block). Blocks readiness under
    /// `Blocker::SiblingsUnchanged` (or `Blocker::SiblingsExcluded` when only
    /// carried-over enforced exclusions apply).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl SiblingsStatus {
    /// Whether declared `changed` siblings are enforced on the bound brief.
    pub fn enforces_missing_changed(&self) -> bool {
        self.missing_changed_enforced
    }

    /// Whether touched excluded (`unaffected` or `deferred`) paths are enforced.
    pub fn enforces_excluded(&self) -> bool {
        self.excluded_enforced
    }

    /// Whether this status blocks readiness under `Blocker::SiblingsUnchanged`.
    pub fn blocks(&self) -> bool {
        self.missing_changed_enforced && (!self.missing_changed.is_empty() || self.error.is_some())
    }

    /// Whether this status blocks readiness under `Blocker::SiblingsExcluded`.
    pub fn blocks_excluded(&self) -> bool {
        self.excluded_enforced
            && (!self.excluded_touched.is_empty()
                || (!self.missing_changed_enforced && self.error.is_some()))
    }
}

/// One parsed entry before journal validation of `deferred` targets, carrying
/// its 1-based line numbers for diagnostic messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedSibling {
    pub(crate) body_line: usize,
    pub(crate) block_line: usize,
    pub(crate) entry: SiblingEntry,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SiblingsBlock {
    open_line: usize,
    lines: Vec<(usize, String)>,
}

#[derive(Clone, Copy)]
struct OpenFence {
    ch: u8,
    len: usize,
    is_siblings: bool,
    open_line: usize,
}

fn parse_fence_open(line: &str) -> Option<(u8, usize, &str)> {
    let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
    if leading_spaces > 3 {
        return None;
    }
    let rest = &line[leading_spaces..];
    let bytes = rest.as_bytes();
    let first = *bytes.first()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let len = bytes.iter().take_while(|&&b| b == first).count();
    if len < 3 {
        return None;
    }
    let info = &rest[len..];
    // Backtick fences cannot carry backticks in their info string (CommonMark 4.5).
    if first == b'`' && info.as_bytes().contains(&b'`') {
        return None;
    }
    Some((first, len, info))
}

fn is_fence_close(line: &str, ch: u8, min_len: usize) -> bool {
    let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
    if leading_spaces > 3 {
        return false;
    }
    let rest = &line.as_bytes()[leading_spaces..];
    let len = rest.iter().take_while(|&&b| b == ch).count();
    if len < min_len {
        return false;
    }
    rest[len..].iter().all(|&b| b == b' ' || b == b'\t')
}

/// Find the end byte offset (just after the matching closing backtick run) of
/// a CommonMark inline code span opened with `run_len` backticks. Backslashes
/// are literal inside code spans and never escape closing backticks.
fn find_closing_backticks(s: &str, run_len: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let start = i;
            while i < bytes.len() && bytes[i] == b'`' {
                i += 1;
            }
            if i - start == run_len {
                return Some(i);
            }
        } else {
            i += 1;
        }
    }
    None
}

/// Advance HTML comment state across a paragraph or heading chunk, updating
/// `in_comment` across `<!-- ... -->` regions while skipping CommonMark inline
/// code spans (including multiline spans within one paragraph) and ASCII
/// backslash escapes so literal `<!--` tokens inside code spans never start a
/// comment.
fn advance_html_comment(mut rest: &str, in_comment: &mut bool) {
    if !*in_comment && !rest.contains("<!--") {
        return;
    }
    while !rest.is_empty() {
        if *in_comment {
            match rest.find("-->") {
                Some(end) => {
                    *in_comment = false;
                    rest = &rest[end + 3..];
                }
                None => break,
            }
        } else if rest.starts_with("<!--") {
            *in_comment = true;
            rest = &rest[4..];
        } else if let Some(after_slash) = rest.strip_prefix('\\') {
            if let Some(first) = after_slash.as_bytes().first().copied() {
                if first.is_ascii_punctuation() {
                    rest = &after_slash[1..];
                    continue;
                }
            }
            rest = after_slash;
        } else if rest.starts_with('`') {
            let run_len = rest.bytes().take_while(|&b| b == b'`').count();
            let after_open = &rest[run_len..];
            if let Some(close_end) = find_closing_backticks(after_open, run_len) {
                rest = &after_open[close_end..];
            } else {
                rest = after_open;
            }
        } else {
            let ch = rest.chars().next().expect("non-empty");
            rest = &rest[ch.len_utf8()..];
        }
    }
}

fn is_atx_heading_line(line: &str) -> bool {
    let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
    if leading_spaces > 3 {
        return false;
    }
    let rest = &line[leading_spaces..];
    let hashes = rest.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return false;
    }
    rest.as_bytes()
        .get(hashes)
        .is_none_or(|b| b.is_ascii_whitespace())
}

fn is_indented_code_line(line: &str) -> bool {
    let mut cols = 0;
    for b in line.bytes() {
        match b {
            b' ' => cols += 1,
            b'\t' => cols += 4 - (cols % 4),
            _ => break,
        }
        if cols >= 4 {
            return true;
        }
    }
    false
}

fn is_html_comment_block_start(line: &str) -> bool {
    let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
    leading_spaces <= 3 && line[leading_spaces..].starts_with("<!--")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CommentState {
    None,
    /// CommonMark Type 2 HTML comment block (`^ {0,3}<!--`), which interrupts a
    /// paragraph and ends at the end of the first line containing `-->`.
    Block,
    /// Inline HTML comment opened mid-line inside prose.
    Inline,
}

fn extract_blocks(body: &str) -> Result<Vec<SiblingsBlock>> {
    let lines: Vec<&str> = body
        .lines()
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    let mut blocks = Vec::new();
    let mut active: Option<(OpenFence, Vec<(usize, String)>)> = None;
    let mut comment_state = CommentState::None;
    let mut i = 0;

    while i < lines.len() {
        let line = lines[i];
        let line_no = i + 1;
        if let Some((fence, mut collected)) = active.take() {
            if is_fence_close(line, fence.ch, fence.len) {
                if fence.is_siblings {
                    blocks.push(SiblingsBlock {
                        open_line: fence.open_line,
                        lines: collected,
                    });
                }
            } else {
                if fence.is_siblings {
                    collected.push((line_no, line.to_string()));
                }
                active = Some((fence, collected));
            }
            i += 1;
            continue;
        }
        match comment_state {
            CommentState::Block => {
                if line.contains("-->") {
                    comment_state = CommentState::None;
                }
                i += 1;
                continue;
            }
            CommentState::Inline => {
                if let Some(end) = line.find("-->") {
                    comment_state = CommentState::None;
                    let tail = &line[end + 3..];
                    if !tail.trim().is_empty() {
                        let mut paragraph = String::from(tail);
                        let mut j = i + 1;
                        while j < lines.len()
                            && !lines[j].trim().is_empty()
                            && !is_html_comment_block_start(lines[j])
                            && parse_fence_open(lines[j]).is_none()
                            && !is_atx_heading_line(lines[j])
                        {
                            paragraph.push('\n');
                            paragraph.push_str(lines[j]);
                            j += 1;
                        }
                        let mut in_inline = false;
                        advance_html_comment(&paragraph, &mut in_inline);
                        if in_inline {
                            comment_state = CommentState::Inline;
                        }
                        i = j;
                        continue;
                    }
                }
                i += 1;
                continue;
            }
            CommentState::None => {}
        }
        if line.trim().is_empty() || is_indented_code_line(line) {
            i += 1;
            continue;
        }
        if is_html_comment_block_start(line) {
            if !line.contains("-->") {
                comment_state = CommentState::Block;
            }
            i += 1;
            continue;
        }
        if let Some((ch, len, info)) = parse_fence_open(line) {
            let is_siblings = info.trim() == "siblings";
            active = Some((
                OpenFence {
                    ch,
                    len,
                    is_siblings,
                    open_line: line_no,
                },
                Vec::new(),
            ));
            i += 1;
            continue;
        }
        if is_atx_heading_line(line) {
            let mut in_inline = false;
            advance_html_comment(line, &mut in_inline);
            if in_inline {
                comment_state = CommentState::Inline;
            }
            i += 1;
            continue;
        }
        // Paragraph: inline code spans may cross line breaks within one
        // paragraph (terminated by a blank line, HTML comment block start,
        // fenced block, ATX heading, or EOF).
        let mut paragraph = String::from(line);
        let mut j = i + 1;
        while j < lines.len()
            && !lines[j].trim().is_empty()
            && !is_html_comment_block_start(lines[j])
            && parse_fence_open(lines[j]).is_none()
            && !is_atx_heading_line(lines[j])
        {
            paragraph.push('\n');
            paragraph.push_str(lines[j]);
            j += 1;
        }
        let mut in_inline = false;
        advance_html_comment(&paragraph, &mut in_inline);
        if in_inline {
            comment_state = CommentState::Inline;
        }
        i = j;
    }

    if let Some((fence, _)) = active {
        if fence.is_siblings {
            bail!(
                "unclosed `siblings` fenced block opened at line {}",
                fence.open_line
            );
        }
    }

    Ok(blocks)
}

/// Normalize and validate a sibling path under DA5:
/// repo-relative file or directory prefix, no leading `/`, no `.` or `..`
/// segments, no empty segments, no glob metacharacters (`*`, `?`, `[`, `]`),
/// no backslashes (`\`), no NUL, and no whitespace. A single trailing `/` is
/// stripped so directory prefixes match consistently.
pub(crate) fn normalize_path(raw: &str) -> Result<String> {
    if raw.is_empty() {
        bail!("sibling path cannot be empty");
    }
    if raw.chars().any(char::is_whitespace) {
        bail!("sibling path {raw:?} cannot contain whitespace");
    }
    if raw.contains('\0') {
        bail!("sibling path {raw:?} cannot contain NUL bytes");
    }
    if raw.contains('\\') {
        bail!("sibling path {raw:?} cannot contain backslashes; use `/` separators");
    }
    if raw.chars().any(|c| matches!(c, '*' | '?' | '[' | ']')) {
        bail!(
            "sibling path {raw:?} cannot contain glob metacharacters (`*`, `?`, `[`, `]`); \
             declare exact repo-relative files or directory prefixes"
        );
    }
    if raw.starts_with('/') {
        bail!("sibling path {raw:?} must be repo-relative (leading `/` is not allowed)");
    }
    let normalized = raw.strip_suffix('/').unwrap_or(raw);
    if normalized.is_empty() {
        bail!("sibling path {raw:?} must be a repo-relative file or directory prefix");
    }
    for segment in normalized.split('/') {
        if segment.is_empty() {
            bail!("sibling path {raw:?} cannot contain empty path segments (`//`)");
        }
        if segment == "." || segment == ".." {
            bail!("sibling path {raw:?} cannot contain `.` or `..` segments");
        }
    }
    Ok(normalized.to_string())
}

/// Split `rest` on the first occurrence of `token` bounded by ASCII whitespace
/// on the left and either ASCII whitespace or end-of-string on the right.
fn split_token_separator<'a>(rest: &'a str, token: &str) -> Option<(&'a str, &'a str)> {
    let bytes = rest.as_bytes();
    let tok = token.as_bytes();
    if bytes.len() < tok.len() + 1 {
        return None;
    }
    for i in 1..=bytes.len() - tok.len() {
        if &bytes[i..i + tok.len()] == tok
            && bytes[i - 1].is_ascii_whitespace()
            && (i + tok.len() == bytes.len() || bytes[i + tok.len()].is_ascii_whitespace())
        {
            return Some((rest[..i].trim(), rest[i + tok.len()..].trim()));
        }
    }
    None
}

fn parse_line(body_line: usize, block_line: usize, raw: &str) -> Result<SiblingEntry> {
    let trimmed = raw.trim();
    let loc = format!("siblings block line {block_line} (line {body_line})");
    let Some((keyword, rest)) = trimmed.split_once(|c: char| c.is_whitespace()) else {
        bail!("malformed entry at {loc}: {trimmed:?}; expected {EXPECTED_SYNTAX}");
    };
    let rest = rest.trim();
    match keyword {
        "changed" => {
            if rest.is_empty() {
                bail!(
                    "malformed `changed` entry at {loc}: missing path; expected `changed <PATH>`"
                );
            }
            let path = normalize_path(rest).with_context(|| {
                format!("invalid `changed` entry at {loc}; expected `changed <PATH>`")
            })?;
            Ok(SiblingEntry::Changed { path })
        }
        "unaffected" => {
            let Some((raw_path, reason)) = split_token_separator(rest, "--") else {
                bail!(
                    "malformed `unaffected` entry at {loc}: missing ` -- <REASON>`; \
                     expected `unaffected <PATH> -- <REASON>`"
                );
            };
            let path = normalize_path(raw_path).with_context(|| {
                format!(
                    "invalid `unaffected` entry at {loc}; expected `unaffected <PATH> -- <REASON>`"
                )
            })?;
            if reason.is_empty() {
                bail!(
                    "malformed `unaffected` entry at {loc}: reason after `--` cannot be empty; \
                     expected `unaffected <PATH> -- <REASON>`"
                );
            }
            Ok(SiblingEntry::Unaffected {
                path,
                reason: reason.to_string(),
            })
        }
        "deferred" => {
            let Some((raw_path, raw_target)) = split_token_separator(rest, "->") else {
                bail!(
                    "malformed `deferred` entry at {loc}: missing ` -> <[PROJECT::]SERIES:ITEM>`; \
                     expected `deferred <PATH> -> <[PROJECT::]SERIES:ITEM>`"
                );
            };
            let path = normalize_path(raw_path).with_context(|| {
                format!(
                    "invalid `deferred` entry at {loc}; \
                     expected `deferred <PATH> -> <[PROJECT::]SERIES:ITEM>`"
                )
            })?;
            if raw_target.is_empty() || raw_target.chars().any(char::is_whitespace) {
                bail!(
                    "malformed `deferred` entry at {loc}: target {raw_target:?} must be a single \
                     `<[PROJECT::]SERIES:ITEM>` token; \
                     expected `deferred <PATH> -> <[PROJECT::]SERIES:ITEM>`"
                );
            }
            Ok(SiblingEntry::Deferred {
                path,
                target: raw_target.to_string(),
            })
        }
        other => bail!("unknown siblings directive {other:?} at {loc}; expected {EXPECTED_SYNTAX}"),
    }
}

/// Pure parser for a brief body's `siblings` fenced block (without journal IO).
pub(crate) fn parse_entries(
    body: &str,
    mode: Option<SiblingsMode>,
    scaffold: Option<&str>,
) -> Result<Vec<ParsedSibling>> {
    let blocks = extract_blocks(body)?;
    if blocks.len() > 1 {
        let lines = blocks
            .iter()
            .map(|b| b.open_line.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        bail!(
            "brief contains multiple `siblings` fenced blocks (lines {lines}); declare at most one"
        );
    }
    let Some(block) = blocks.into_iter().next() else {
        if mode == Some(SiblingsMode::Enforce) {
            match scaffold {
                Some(name) => bail!(
                    "brief is missing a required `siblings` fenced block for scaffold {name:?} \
                     (`siblings = \"enforce\"`)"
                ),
                None => bail!(
                    "brief is missing a required `siblings` fenced block (`siblings = \"enforce\"`)"
                ),
            }
        }
        return Ok(Vec::new());
    };

    let mut entries = Vec::new();
    for (idx, (body_line, line)) in block.lines.into_iter().enumerate() {
        let block_line = idx + 1;
        if line.trim().is_empty() {
            continue;
        }
        let entry = parse_line(body_line, block_line, &line)?;
        entries.push(ParsedSibling {
            body_line,
            block_line,
            entry,
        });
    }
    if entries.is_empty() {
        bail!(
            "`siblings` fenced block at line {} is empty; declare at least one entry ({EXPECTED_SYNTAX})",
            block.open_line
        );
    }
    Ok(entries)
}

fn same_dir(left: &Path, right: &Path) -> bool {
    let canonical = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    canonical(left) == canonical(right)
}

/// Lazily loads local and registered foreign project journals to validate
/// `deferred <PATH> -> <[PROJECT::]SERIES:ITEM>` targets at brief write time.
struct DeferredTargetResolver<'a> {
    ctx: &'a Ctx,
    local: Option<(PathBuf, Vec<crate::journal::JournalEvent>)>,
    foreign: BTreeMap<String, (PathBuf, String, Vec<crate::journal::JournalEvent>)>,
}

impl<'a> DeferredTargetResolver<'a> {
    fn new(ctx: &'a Ctx) -> Self {
        Self {
            ctx,
            local: None,
            foreign: BTreeMap::new(),
        }
    }

    fn local_journal(&mut self) -> Result<&(PathBuf, Vec<crate::journal::JournalEvent>)> {
        if self.local.is_none() {
            let dir = crate::journal::resolve_dir(&self.ctx.cwd)?;
            let events = crate::journal::read_events(&dir)?;
            self.local = Some((dir, events));
        }
        Ok(self.local.as_ref().expect("just loaded"))
    }

    fn resolve(&mut self, raw: &str) -> Result<String> {
        let (project_prefix, rest) = match raw.split_once(crate::journal::REFERENCE_SEPARATOR) {
            Some((prefix, rest)) => {
                if prefix.trim().is_empty() || rest.contains(crate::journal::REFERENCE_SEPARATOR) {
                    bail!(
                        "deferred target takes <[PROJECT::]SERIES:ITEM>, such as my-series:i1 or \
                         other::my-series:i1; got {raw:?}"
                    );
                }
                (Some(prefix), rest)
            }
            None => (None, raw),
        };
        let Some((series_name, item_id)) = rest.rsplit_once(':') else {
            bail!(
                "deferred target takes <[PROJECT::]SERIES:ITEM>, such as my-series:i1 or \
                 other::my-series:i1; got {raw:?}"
            );
        };
        if series_name.trim().is_empty() || !crate::journal::series::valid_item_id(item_id) {
            bail!(
                "deferred target takes <[PROJECT::]SERIES:ITEM>, such as my-series:i1 or \
                 other::my-series:i1; got {raw:?}"
            );
        }

        if let Some(prefix) = project_prefix {
            let project = crate::journal::registered_project(prefix)?;
            let local_dir = crate::journal::resolve_dir(&self.ctx.cwd).ok();
            let is_local = local_dir
                .as_deref()
                .is_some_and(|dir| same_dir(&project.journal_dir, dir));
            if is_local {
                return self.resolve_local(series_name, item_id);
            }
            if !self.foreign.contains_key(&project.slug) {
                let events =
                    crate::journal::read_events(&project.journal_dir).with_context(|| {
                        format!("cannot read journal of project {}", project.label())
                    })?;
                self.foreign.insert(
                    project.slug.clone(),
                    (project.journal_dir.clone(), project.label(), events),
                );
            }
            let (dir, label, events) = self.foreign.get(&project.slug).expect("just inserted");
            let series = crate::journal::series::named_in(events, dir, series_name)
                .with_context(|| format!("cannot read series {series_name:?} in {label}"))?;
            if series.retired.is_some() {
                bail!(
                    "series {} in {label} was retired; cannot defer a sibling to a retired series",
                    series.file
                );
            }
            let item = series
                .item(item_id)
                .with_context(|| format!("{} in {label} has no item {item_id}", series.file))?;
            if !item.stands() {
                bail!(
                    "item {item_id} of {} in {label} no longer stands in the list; \
                     cannot defer a sibling to it",
                    series.file
                );
            }
            return Ok(format!("{}::{}:{}", project.slug, series.file, item.id));
        }

        self.resolve_local(series_name, item_id)
    }

    fn resolve_local(&mut self, series_name: &str, item_id: &str) -> Result<String> {
        let (dir, events) = self.local_journal()?;
        let series = crate::journal::series::named_in(events, dir, series_name)?;
        if series.retired.is_some() {
            bail!(
                "series {} was retired; cannot defer a sibling to a retired series",
                series.file
            );
        }
        let item = series
            .item(item_id)
            .with_context(|| format!("{} has no item {item_id}", series.file))?;
        if !item.stands() {
            bail!(
                "item {item_id} of {} no longer stands in the list; cannot defer a sibling to it",
                series.file
            );
        }
        Ok(format!("{}:{}", series.file, item.id))
    }
}

pub(crate) fn resolve_finding_home(
    ctx: &Ctx,
    store: &crate::store::Store,
    source: &str,
    reference: &str,
) -> Result<String> {
    let mut resolver = DeferredTargetResolver::new(ctx);
    let canonical = resolver.resolve(reference)?;
    let (owner, rest) = match canonical.split_once(crate::journal::REFERENCE_SEPARATOR) {
        Some((project, rest)) => (Some(project), rest),
        None => (None, canonical.as_str()),
    };
    let (file, item_id) = rest.rsplit_once(':').expect("resolved series item");
    let (dir, events) = match owner {
        Some(project) => {
            let (dir, _, events) = &resolver.foreign[project];
            (dir, events)
        }
        None => {
            let (dir, events) = resolver.local_journal()?;
            (dir, events)
        }
    };
    let series = crate::journal::series::named_in(events, dir, file)?;
    let item = series.item(item_id).context("deferral item disappeared")?;
    anyhow::ensure!(
        item.state == crate::journal::series::ItemState::Open,
        "deferral home {canonical} is not open"
    );
    if let Some(link) = item.link() {
        if let Some(project) = link.project.as_deref().or(owner) {
            let project = crate::journal::registered_project(project)?;
            let anchor = project
                .anchor
                .as_deref()
                .filter(|_| project.retired.is_none())
                .context("the deferral item's linked journal has no active repository")?;
            let root = crate::registry::ledger_at(&crate::config::load()?, anchor)?
                .context("the deferral item's linked ledger is unavailable")?;
            let linked_store = crate::store::Store::open_at(&root)?
                .context("the deferral item's linked ledger is unavailable")?;
            let local_source = if linked_store.repository_id == store.repository_id {
                source
            } else {
                ""
            };
            crate::commands::review::require_open_finding_home(
                &linked_store,
                local_source,
                &link.change,
            )?;
        } else {
            crate::commands::review::require_open_finding_home(store, source, &link.change)?;
        }
    }
    Ok(canonical)
}

fn directive_kind(entry: &SiblingEntry) -> &'static str {
    match entry {
        SiblingEntry::Changed { .. } => "changed",
        SiblingEntry::Unaffected { .. } => "unaffected",
        SiblingEntry::Deferred { .. } => "deferred",
    }
}

/// Refuse exact-path contradictions (the same normalized path declared with two
/// different directives) on newly written briefs, naming both conflicting lines.
pub(crate) fn validate_no_contradictions(parsed: &[ParsedSibling]) -> Result<()> {
    let mut seen: BTreeMap<&str, &ParsedSibling> = BTreeMap::new();
    for item in parsed {
        let path = item.entry.path();
        if let Some(first) = seen.get(path) {
            let first_kind = directive_kind(&first.entry);
            let kind = directive_kind(&item.entry);
            if first_kind != kind {
                bail!(
                    "conflicting `siblings` entries for path `{path}`: `{first_kind}` at siblings \
                     block line {} (line {}) contradicts `{kind}` at siblings block line {} (line {})",
                    first.block_line,
                    first.body_line,
                    item.block_line,
                    item.body_line
                );
            }
        } else {
            seen.insert(path, item);
        }
    }
    Ok(())
}

/// Parse a brief body's `siblings` fenced block, refuse exact-path directive
/// contradictions, and validate any `deferred` progress-item targets against
/// this project's or registered foreign projects' journals.
pub(crate) fn parse_and_validate(
    ctx: &Ctx,
    body: &str,
    mode: Option<SiblingsMode>,
    scaffold: Option<&str>,
) -> Result<Vec<SiblingEntry>> {
    let parsed = parse_entries(body, mode, scaffold)?;
    if parsed.is_empty() {
        return Ok(Vec::new());
    }
    validate_no_contradictions(&parsed)?;
    let mut resolver = DeferredTargetResolver::new(ctx);
    let mut validated = Vec::with_capacity(parsed.len());
    for item in parsed {
        let entry = match item.entry {
            SiblingEntry::Deferred { path, target } => {
                let canonical = resolver.resolve(&target).with_context(|| {
                    format!(
                        "invalid `deferred` target at siblings block line {} (line {})",
                        item.block_line, item.body_line
                    )
                })?;
                SiblingEntry::Deferred {
                    path,
                    target: canonical,
                }
            }
            other => other,
        };
        validated.push(entry);
    }
    Ok(validated)
}

/// Report whether a raw repo-relative Git `touched` path matches a normalized
/// UTF-8 `declared` file or directory-prefix path by exact bytes (never via
/// lossy UTF-8 conversion).
pub(crate) fn path_matches_bytes(declared: &str, touched: &[u8]) -> bool {
    let decl = declared.as_bytes();
    touched == decl
        || (touched.len() > decl.len() && touched.starts_with(decl) && touched[decl.len()] == b'/')
}

#[derive(Clone, Copy)]
enum ResolvedRule<'a> {
    Changed,
    Unaffected { reason: &'a str },
    Deferred { target: &'a str },
}

fn resolve_rules(entries: &[SiblingEntry]) -> (BTreeMap<&str, ResolvedRule<'_>>, Vec<String>) {
    let mut by_path: BTreeMap<&str, Vec<&SiblingEntry>> = BTreeMap::new();
    for entry in entries {
        by_path.entry(entry.path()).or_default().push(entry);
    }

    let mut rules: BTreeMap<&str, ResolvedRule<'_>> = BTreeMap::new();
    let mut conflicts: Vec<String> = Vec::new();
    for (path, group) in by_path {
        let mut kinds: Vec<&'static str> = Vec::new();
        for entry in &group {
            let kind = directive_kind(entry);
            if !kinds.contains(&kind) {
                kinds.push(kind);
            }
        }
        let rule = if kinds.len() > 1 {
            conflicts.push(format!("{path} ({})", kinds.join(" vs ")));
            ResolvedRule::Changed
        } else {
            match group[0] {
                SiblingEntry::Changed { .. } => ResolvedRule::Changed,
                SiblingEntry::Unaffected { reason, .. } => ResolvedRule::Unaffected { reason },
                SiblingEntry::Deferred { target, .. } => ResolvedRule::Deferred { target },
            }
        };
        rules.insert(path, rule);
    }
    (rules, conflicts)
}

/// Report whether `entries` yields at least one effective `unaffected` or
/// `deferred` rule after resolving legacy exact-path contradictions.
pub(crate) fn has_exclusions(entries: &[SiblingEntry]) -> bool {
    let (rules, _) = resolve_rules(entries);
    rules.values().any(|rule| {
        matches!(
            rule,
            ResolvedRule::Unaffected { .. } | ResolvedRule::Deferred { .. }
        )
    })
}

/// Classify `touched_paths` against `entries` by longest matching prefix and
/// return every path whose winning rule is `unaffected` or `deferred`.
pub(crate) fn classify_excluded(
    entries: &[SiblingEntry],
    touched_paths: &[Vec<u8>],
) -> BTreeMap<String, ExcludedTouched> {
    let (rules, _) = resolve_rules(entries);
    let mut excluded_by_path: BTreeMap<String, ExcludedTouched> = BTreeMap::new();
    for touched in touched_paths {
        let best = rules
            .iter()
            .filter(|(declared, _)| path_matches_bytes(declared, touched))
            .max_by_key(|(declared, _)| declared.len());
        match best {
            Some((_, ResolvedRule::Unaffected { reason })) => {
                let path = String::from_utf8_lossy(touched).into_owned();
                excluded_by_path.entry(path.clone()).or_insert_with(|| {
                    ExcludedTouched::Unaffected {
                        path,
                        reason: (*reason).to_string(),
                    }
                });
            }
            Some((_, ResolvedRule::Deferred { target })) => {
                let path = String::from_utf8_lossy(touched).into_owned();
                excluded_by_path
                    .entry(path.clone())
                    .or_insert_with(|| ExcludedTouched::Deferred {
                        path,
                        target: (*target).to_string(),
                    });
            }
            Some((_, ResolvedRule::Changed)) | None => {}
        }
    }
    excluded_by_path
}

/// Evaluate declared `siblings` entries against the raw touched Git paths of
/// the current patchset's own diff (`merge_base(base, head)..head`).
///
/// Each touched path is classified by its longest matching declared prefix.
/// Exact-path contradictions on legacy recorded briefs resolve as `changed`
/// (avoiding retroactive blocking) and are reported in `conflicts`.
pub(crate) fn evaluate(
    entries: &[SiblingEntry],
    enforced: bool,
    touched_paths: &[Vec<u8>],
) -> SiblingsStatus {
    let mut declared_changed: Vec<&str> = Vec::new();
    for entry in entries {
        if let SiblingEntry::Changed { path } = entry {
            if !declared_changed.contains(&path.as_str()) {
                declared_changed.push(path.as_str());
            }
        }
    }

    let (rules, conflicts) = resolve_rules(entries);

    let mut changed_touched: Vec<&[u8]> = Vec::new();
    let mut excluded_by_path: BTreeMap<String, ExcludedTouched> = BTreeMap::new();
    let mut undeclared_set: BTreeSet<String> = BTreeSet::new();

    for touched in touched_paths {
        let best = rules
            .iter()
            .filter(|(declared, _)| path_matches_bytes(declared, touched))
            .max_by_key(|(declared, _)| declared.len());
        match best {
            Some((_, ResolvedRule::Changed)) => {
                changed_touched.push(touched.as_slice());
            }
            Some((_, ResolvedRule::Unaffected { reason })) => {
                let path = String::from_utf8_lossy(touched).into_owned();
                excluded_by_path.entry(path.clone()).or_insert_with(|| {
                    ExcludedTouched::Unaffected {
                        path,
                        reason: (*reason).to_string(),
                    }
                });
            }
            Some((_, ResolvedRule::Deferred { target })) => {
                let path = String::from_utf8_lossy(touched).into_owned();
                excluded_by_path
                    .entry(path.clone())
                    .or_insert_with(|| ExcludedTouched::Deferred {
                        path,
                        target: (*target).to_string(),
                    });
            }
            None => {
                undeclared_set.insert(String::from_utf8_lossy(touched).into_owned());
            }
        }
    }

    let missing_changed = declared_changed
        .iter()
        .filter(|declared| {
            !changed_touched
                .iter()
                .any(|touched| path_matches_bytes(declared, touched))
        })
        .map(|path| (*path).to_string())
        .collect();

    SiblingsStatus {
        enforced,
        missing_changed_enforced: enforced,
        excluded_enforced: enforced,
        missing_changed,
        excluded_touched: excluded_by_path.into_values().collect(),
        undeclared_scope: undeclared_set.into_iter().collect(),
        conflicts,
        error: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_backtick_and_tilde_siblings_blocks_respecting_nesting_and_fences() {
        let backtick = "\
## Siblings
```siblings
changed src/main.rs
unaffected src/guide.rs -- no contract change
deferred src/other.rs -> work:i2
```
";
        let parsed = parse_entries(backtick, Some(SiblingsMode::Enforce), Some("bounded")).unwrap();
        assert_eq!(parsed.len(), 3);
        assert_eq!(
            parsed[0].entry,
            SiblingEntry::Changed {
                path: "src/main.rs".into()
            }
        );
        assert_eq!(
            parsed[1].entry,
            SiblingEntry::Unaffected {
                path: "src/guide.rs".into(),
                reason: "no contract change".into()
            }
        );
        assert_eq!(
            parsed[2].entry,
            SiblingEntry::Deferred {
                path: "src/other.rs".into(),
                target: "work:i2".into()
            }
        );

        // Tilde fence with outer 4-backtick example that must not count as a second block.
        let tilde_with_example = "\
````markdown
```siblings
changed ignored.rs
```
````

~~~ siblings
changed src/commands/
~~~
";
        let parsed = parse_entries(tilde_with_example, None, None).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(
            parsed[0].entry,
            SiblingEntry::Changed {
                path: "src/commands".into()
            }
        );
    }

    #[test]
    fn enforces_multiplicity_and_opt_in_rules() {
        // Missing block allowed when undeclared or advisory.
        assert!(parse_entries("plain body\n", None, None)
            .unwrap()
            .is_empty());
        assert!(
            parse_entries("plain body\n", Some(SiblingsMode::Advisory), Some("adv"))
                .unwrap()
                .is_empty()
        );

        // Missing block refused under enforce.
        let err = parse_entries("plain body\n", Some(SiblingsMode::Enforce), Some("bounded"))
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("missing a required `siblings` fenced block"),
            "{err}"
        );
        assert!(err.contains("\"bounded\""), "{err}");

        // Multiple blocks refused even when mode is None.
        let two = "```siblings\nchanged a.rs\n```\n\n~~~siblings\nchanged b.rs\n~~~\n";
        let err = parse_entries(two, None, None).unwrap_err().to_string();
        assert!(err.contains("multiple `siblings` fenced blocks"), "{err}");

        // Empty block refused.
        let empty = "```siblings\n\n   \n```\n";
        let err = parse_entries(empty, Some(SiblingsMode::Enforce), Some("bounded"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("is empty"), "{err}");

        // Unclosed siblings block refused.
        let unclosed = "```siblings\nchanged a.rs\n";
        let err = parse_entries(unclosed, None, None).unwrap_err().to_string();
        assert!(err.contains("unclosed `siblings` fenced block"), "{err}");
    }

    #[test]
    fn rejects_malformed_lines_and_da5_path_violations() {
        for (line, expected_fragment) in [
            ("unknown src/a.rs", "unknown siblings directive"),
            ("changed", "malformed entry"),
            ("changed /abs/path.rs", "leading `/`"),
            ("changed /", "leading `/`"),
            ("changed ./a.rs", "`.` or `..`"),
            ("changed ../a.rs", "`.` or `..`"),
            ("changed src/../a.rs", "`.` or `..`"),
            ("changed src//a.rs", "empty path segments"),
            ("changed src/a.rs//", "empty path segments"),
            ("changed src/*.rs", "glob metacharacters"),
            ("changed src/?.rs", "glob metacharacters"),
            ("changed src/[ab].rs", "glob metacharacters"),
            ("changed src\\a.rs", "backslashes"),
            ("changed src/a b.rs", "whitespace"),
            ("unaffected src/a.rs", "missing ` -- <REASON>`"),
            ("unaffected src/a.rs --", "cannot be empty"),
            ("unaffected src/a.rs --   ", "cannot be empty"),
            (
                "deferred src/a.rs",
                "missing ` -> <[PROJECT::]SERIES:ITEM>`",
            ),
            ("deferred src/a.rs ->", "single `<[PROJECT::]SERIES:ITEM>`"),
            (
                "deferred src/a.rs -> a:i1 extra",
                "single `<[PROJECT::]SERIES:ITEM>`",
            ),
        ] {
            let body = format!("```siblings\n\n{line}\n```\n");
            let err =
                parse_entries(&body, None, None).expect_err(&format!("expected {line:?} to fail"));
            let full = format!("{err:#}");
            assert!(
                full.contains("line 2") && full.contains(expected_fragment),
                "line {line:?} gave unexpected error: {full}"
            );
        }

        // Valid paths with dotfiles, double-dash filenames, and trailing slash normalization.
        let body = "\
```siblings
changed .arc/gates.toml
changed src/commands/
unaffected src/foo--bar.rs -- keeps -- verbatim in reason
deferred src/baz.rs -> other::series:i1
```
";
        let parsed = parse_entries(body, None, None).unwrap();
        assert_eq!(parsed.len(), 4);
        assert_eq!(parsed[0].entry.path(), ".arc/gates.toml");
        assert_eq!(parsed[1].entry.path(), "src/commands");
        assert_eq!(
            parsed[2].entry,
            SiblingEntry::Unaffected {
                path: "src/foo--bar.rs".into(),
                reason: "keeps -- verbatim in reason".into(),
            }
        );
        assert_eq!(
            parsed[3].entry,
            SiblingEntry::Deferred {
                path: "src/baz.rs".into(),
                target: "other::series:i1".into(),
            }
        );
    }

    #[test]
    fn evaluates_prefix_matching_deduplication_and_undeclared_scope() {
        let entries = vec![
            SiblingEntry::Changed {
                path: "src/commands".into(),
            },
            SiblingEntry::Changed {
                path: "src/missing.rs".into(),
            },
            SiblingEntry::Changed {
                path: "src/missing.rs".into(),
            },
            SiblingEntry::Unaffected {
                path: "src/unaffected.rs".into(),
                reason: "unchanged by design".into(),
            },
            SiblingEntry::Deferred {
                path: "src/deferred.rs".into(),
                target: "s:i1".into(),
            },
        ];
        let touched: Vec<Vec<u8>> = vec![
            b"src/commands/lifecycle.rs".to_vec(),
            b"src/commands_extra/other.rs".to_vec(),
            b"src/unaffected.rs".to_vec(),
            b"src/deferred.rs".to_vec(),
            b"src/commands/lifecycle.rs".to_vec(),
        ];
        let status = evaluate(&entries, true, &touched);
        assert!(status.enforced);
        assert!(status.error.is_none());
        assert!(status.conflicts.is_empty());
        assert_eq!(status.missing_changed, vec!["src/missing.rs"]);
        assert_eq!(
            status.excluded_touched,
            vec![
                ExcludedTouched::Deferred {
                    path: "src/deferred.rs".into(),
                    target: "s:i1".into(),
                },
                ExcludedTouched::Unaffected {
                    path: "src/unaffected.rs".into(),
                    reason: "unchanged by design".into(),
                },
            ]
        );
        assert_eq!(status.undeclared_scope, vec!["src/commands_extra/other.rs"]);
    }

    #[test]
    fn longest_prefix_precedence_classifies_files_and_nested_directories() {
        let entries = vec![
            SiblingEntry::Changed { path: "src".into() },
            SiblingEntry::Unaffected {
                path: "src/foo.rs".into(),
                reason: "stable file".into(),
            },
            SiblingEntry::Deferred {
                path: "src/sub".into(),
                target: "plan:i2".into(),
            },
            SiblingEntry::Changed {
                path: "src/sub/keep.rs".into(),
            },
        ];

        // Exact file beats parent dir; deeper dir beats shallower dir; exact file under deferred dir beats deferred dir.
        let touched = vec![
            b"src/bar.rs".to_vec(),
            b"src/foo.rs".to_vec(),
            b"src/sub/skip.rs".to_vec(),
            b"src/sub/keep.rs".to_vec(),
            b"other.rs".to_vec(),
        ];
        let status = evaluate(&entries, true, &touched);
        assert!(status.missing_changed.is_empty());
        assert!(status.conflicts.is_empty());
        assert_eq!(
            status.excluded_touched,
            vec![
                ExcludedTouched::Unaffected {
                    path: "src/foo.rs".into(),
                    reason: "stable file".into(),
                },
                ExcludedTouched::Deferred {
                    path: "src/sub/skip.rs".into(),
                    target: "plan:i2".into(),
                },
            ]
        );
        assert_eq!(status.undeclared_scope, vec!["other.rs"]);

        // Touching ONLY an excluded child under `changed src/` does NOT satisfy `changed src/`.
        let only_excluded = vec![b"src/foo.rs".to_vec()];
        let status = evaluate(&entries[..2], true, &only_excluded);
        assert_eq!(status.missing_changed, vec!["src"]);
        assert_eq!(
            status.excluded_touched,
            vec![ExcludedTouched::Unaffected {
                path: "src/foo.rs".into(),
                reason: "stable file".into(),
            }]
        );
        assert!(status.undeclared_scope.is_empty());
    }

    #[test]
    fn validate_no_contradictions_refuses_exact_path_conflicts_and_allows_nesting() {
        for (body, kind_a, kind_b) in [
            (
                "```siblings\nchanged src/foo.rs\nunaffected src/foo.rs -- stable\n```\n",
                "changed",
                "unaffected",
            ),
            (
                "```siblings\nchanged src/dir/\nunaffected src/dir -- stable\n```\n",
                "changed",
                "unaffected",
            ),
            (
                "```siblings\nchanged src/foo.rs\ndeferred src/foo.rs -> plan:i1\n```\n",
                "changed",
                "deferred",
            ),
            (
                "```siblings\nunaffected src/foo.rs -- stable\ndeferred src/foo.rs -> plan:i1\n```\n",
                "unaffected",
                "deferred",
            ),
        ] {
            let parsed = parse_entries(body, None, None).unwrap();
            let err = validate_no_contradictions(&parsed)
                .expect_err("expected contradiction to fail")
                .to_string();
            assert!(
                err.contains(kind_a)
                    && err.contains(kind_b)
                    && err.contains("siblings block line 1 (line 2)")
                    && err.contains("siblings block line 2 (line 3)"),
                "unexpected contradiction error: {err}"
            );
        }

        // Duplicate identical directives and nested prefixes are allowed.
        let allowed = "\
```siblings
changed src/
changed src/
unaffected src/foo.rs -- stable
```
";
        let parsed = parse_entries(allowed, None, None).unwrap();
        validate_no_contradictions(&parsed).unwrap();
    }

    #[test]
    fn legacy_exact_path_contradictions_resolve_as_changed_with_conflicts() {
        // Legacy brief with changed vs unaffected AND unaffected vs deferred.
        let entries = vec![
            SiblingEntry::Changed {
                path: "src/a.rs".into(),
            },
            SiblingEntry::Unaffected {
                path: "src/a.rs".into(),
                reason: "stale".into(),
            },
            SiblingEntry::Unaffected {
                path: "src/b.rs".into(),
                reason: "stale".into(),
            },
            SiblingEntry::Deferred {
                path: "src/b.rs".into(),
                target: "plan:i1".into(),
            },
        ];

        // When both conflicting paths are touched, both resolve as `changed` (never excluded or undeclared).
        let status = evaluate(
            &entries,
            true,
            &[b"src/a.rs".to_vec(), b"src/b.rs".to_vec()],
        );
        assert!(status.error.is_none());
        assert!(!status.blocks());
        assert!(status.missing_changed.is_empty());
        assert!(status.excluded_touched.is_empty());
        assert!(status.undeclared_scope.is_empty());
        assert_eq!(
            status.conflicts,
            vec![
                "src/a.rs (changed vs unaffected)",
                "src/b.rs (unaffected vs deferred)",
            ]
        );

        // When `src/b.rs` (unaffected vs deferred, no explicit changed) is untouched, it must NOT
        // retroactively enter `missing_changed` and block under enforce.
        let status_untouched_b = evaluate(&entries, true, &[b"src/a.rs".to_vec()]);
        assert!(status_untouched_b.error.is_none());
        assert!(!status_untouched_b.blocks());
        assert!(status_untouched_b.missing_changed.is_empty());
        assert_eq!(status_untouched_b.conflicts.len(), 2);
    }

    #[test]
    fn inline_code_comment_opener_does_not_hide_following_siblings_block() {
        let body = "\
Document the `<!--` opener (and `` `<!--` `` and \\<!--).

```siblings
changed src/main.rs
```
";
        let parsed = parse_entries(body, Some(SiblingsMode::Enforce), Some("bounded")).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(
            parsed[0].entry,
            SiblingEntry::Changed {
                path: "src/main.rs".into()
            }
        );

        let bad_after_inline_code = "Mention `<!--` inline.\n\n```siblings\nbogus file\n```\n";
        assert!(parse_entries(bad_after_inline_code, None, None).is_err());

        // Genuine multiline inline code spans (with prose before literal `<!--`, not a
        // line-start HTML comment block) must not hide later fences.
        let multiline_bad = "Open `foo\nprose <!--\nbar` close.\n\n```siblings\nbogus file\n```\n";
        assert!(parse_entries(multiline_bad, None, None).is_err());

        let multiline_two_blocks = "\
```siblings
changed src/a.rs
```

Note `multiline
prose <!--
code` span.

```siblings
changed src/b.rs
```
";
        let err = parse_entries(
            multiline_two_blocks,
            Some(SiblingsMode::Enforce),
            Some("bounded"),
        )
        .unwrap_err();
        assert!(
            err.to_string()
                .contains("multiple `siblings` fenced blocks"),
            "{err}"
        );

        // An unmatched backtick in prose MUST NOT pair across a line-start `<!--`
        // HTML comment block boundary to unhide a commented-out siblings fence.
        let commented_only = "\
Prose ending in unmatched `
<!-- comment with ` backtick
```siblings
unaffected base -- stable
```
-->
";
        let err = parse_entries(commented_only, Some(SiblingsMode::Enforce), Some("bounded"))
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("missing a required `siblings` fenced block"),
            "{err}"
        );

        // Indented code block containing `<!--` does not open an HTML comment.
        let indented_code = "Example:\n\n    <!-- indented code\n\n```siblings\nbogus file\n```\n";
        assert!(parse_entries(indented_code, None, None).is_err());

        // An actual unclosed HTML comment (or escaped backtick before `<!--`) still hides later blocks.
        let real_comment = "Escaped \\`<!-- starts real comment\n\n```siblings\nbogus file\n```\n";
        assert!(parse_entries(real_comment, None, None).unwrap().is_empty());
    }

    #[test]
    fn raw_non_utf8_git_path_does_not_satisfy_utf8_replacement_char_declaration() {
        let entries = vec![SiblingEntry::Changed {
            path: "file\u{FFFD}".into(),
        }];
        let touched = vec![b"file\xff".to_vec()];
        let status = evaluate(&entries, true, &touched);
        assert!(status.blocks());
        assert_eq!(status.missing_changed, vec!["file\u{FFFD}"]);
        assert_eq!(status.undeclared_scope, vec!["file\u{FFFD}"]);
    }
}
