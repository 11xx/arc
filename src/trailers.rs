//! Commit message trailers: the `Key: value` lines a message ends with, and
//! editing them without touching anything else the message says.
//!
//! A message is bytes. It is not required to be UTF-8 — that is what a
//! commit's `encoding` header is for — so the structure is read from ASCII
//! alone and every byte outside an edited line travels through untouched.
//!
//! The block is the message's last paragraph when every line in it is a
//! trailer or a continuation of one, and never the first line, which is the
//! subject: a one-line message whose subject happens to be spelled
//! `feat: something` has no trailers, and treating it as a block would append
//! to the subject.
//!
//! [`check_contribution`] reads the same block against the portable
//! contribution-trailer convention without editing anything.

/// The role keys the convention defines: `Planned-by`, `Implemented-by`,
/// `Reviewed-by`, `Orchestrated-by`, in canonical order.
const CONTRIBUTION_ROLES: [&str; 4] = [
    "Planned-by",
    "Implemented-by",
    "Reviewed-by",
    "Orchestrated-by",
];

/// A disclosure key the convention retains as written rather than promoting
/// to a role, because older commits carry it and its role is not recorded.
const LEGACY_DISCLOSURE: &str = "Assisted-by";

/// One thing a contribution check found in a message. `kind` separates a
/// value a role key cannot read, a readable value that is no fresh
/// coordinate, and a key outside the convention; none changes the message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContributionIssue {
    pub kind: &'static str,
    pub key: String,
    pub value: String,
    pub detail: &'static str,
}

impl ContributionIssue {
    /// The report line a caller prints.
    pub fn line(&self) -> String {
        format!(
            "{}: {}: {} ({})",
            self.kind, self.key, self.value, self.detail
        )
    }
}

/// Whether a role key's value is one of the convention's forms: an agent
/// `harness:model[#effort]` coordinate, or a human `Name <email>` value. A
/// value is one line, and no coordinate is empty.
pub(crate) fn value_is_readable(value: &str) -> bool {
    let value = value.trim();
    if value.is_empty() || value.contains(['\n', '\r']) {
        return false;
    }
    if let Some((name, address)) = value.rsplit_once('<') {
        return !name.trim().is_empty()
            && address.ends_with('>')
            && !address.trim_end_matches('>').trim().is_empty();
    }
    let Some((harness, rest)) = value.split_once(':') else {
        return false;
    };
    let (model, effort) = match rest.split_once('#') {
        Some((model, effort)) => (model, Some(effort)),
        None => (rest, None),
    };
    !harness.trim().is_empty()
        && !model.trim().is_empty()
        && effort.is_none_or(|effort| !effort.trim().is_empty())
}

/// Every contribution-trailer issue in a message's trailer block, in the
/// order the lines appear. The message is read, never written: the answer is
/// a report, not an edit.
///
/// A role key with a value the convention cannot read is `malformed`, and one
/// whose readable value carries a placeholder or a session id, or is a
/// `Name <address>` without an email, is `placeholder`: a coordinate nobody
/// established is omitted, never written. A valid `Planned-by` whose
/// participant is the sole `Implemented-by`, or a valid `Orchestrated-by` with
/// no `Implemented-by` from a different participant, is `single-participant`:
/// both roles credit work done for another participant. A key outside the
/// convention is `unsupported` and travels through untouched;
/// [`LEGACY_DISCLOSURE`] is defined, so an older `Assisted-by` is reported as
/// none of these.
pub fn check_contribution(message: &[u8]) -> Vec<ContributionIssue> {
    let ends_with_newline = message.ends_with(b"\n");
    let body = match ends_with_newline {
        true => &message[..message.len() - 1],
        false => message,
    };
    let lines: Vec<&[u8]> = match body.is_empty() {
        true => Vec::new(),
        false => body.split(|byte| *byte == b'\n').collect(),
    };
    let Some(block) = block_of(&lines) else {
        return Vec::new();
    };
    let block_lines = &lines[block];
    let implementers: Vec<String> = block_lines
        .iter()
        .filter_map(|line| {
            let key = trailer_key(line)?;
            if !same_key(&key, "Implemented-by") {
                return None;
            }
            let value = String::from_utf8_lossy(&line[key.len() + 1..])
                .trim()
                .to_string();
            crate::coordinate::coordinate_defect(&value, None)
                .is_none()
                .then_some(value)
        })
        .collect();
    let mut issues = Vec::new();
    for line in block_lines {
        if let Some(issue) = line_issue(line, None) {
            issues.push(issue);
            continue;
        }
        if let Some(issue) = single_participant_line_issue(line, &implementers) {
            issues.push(issue);
        }
    }
    issues
}

/// Whether one valid role line violates the single-participant rule against
/// the valid `Implemented-by` coordinates in its trailer block.
fn single_participant_line_issue(
    line: &[u8],
    implementers: &[String],
) -> Option<ContributionIssue> {
    let key = trailer_key(line)?;
    let key_str = String::from_utf8_lossy(&key).into_owned();
    let value = String::from_utf8_lossy(&line[key.len() + 1..])
        .trim()
        .to_string();
    if same_key(&key, "Planned-by")
        && !implementers.is_empty()
        && implementers
            .iter()
            .all(|implementer| same_participant(implementer, &value))
    {
        return Some(ContributionIssue {
            kind: "single-participant",
            key: key_str,
            value,
            detail: "Planned-by credits a plan another participant implemented; omit when sole implementer",
        });
    }
    if same_key(&key, "Orchestrated-by")
        && !implementers
            .iter()
            .any(|implementer| !same_participant(implementer, &value))
    {
        return Some(ContributionIssue {
            kind: "single-participant",
            key: key_str,
            value,
            detail: "Orchestrated-by requires an Implemented-by from a different participant",
        });
    }
    None
}

/// Whether two valid coordinates name the same participant in a trailer block.
///
/// Agent coordinates match by exact trimmed coordinate, so two harness
/// coordinates running the same model remain distinct participants. Human
/// coordinates match by trimmed name and case-insensitive email address.
pub(crate) fn same_participant(left: &str, right: &str) -> bool {
    let (left, right) = (left.trim(), right.trim());
    if crate::coordinate::is_person(left) && crate::coordinate::is_person(right) {
        if let (Some((left_name, left_addr)), Some((right_name, right_addr))) =
            (left.rsplit_once('<'), right.rsplit_once('<'))
        {
            return left_name.trim() == right_name.trim()
                && left_addr.trim().eq_ignore_ascii_case(right_addr.trim());
        }
    }
    left == right
}

/// The first of `lines` whose value is no fresh coordinate: a role key's
/// value, or an `Assisted-by` value read without its trailing `(role)`, so a
/// line no write records.
pub(crate) fn first_unrecordable_role(
    lines: &[String],
    session: Option<&str>,
) -> Option<ContributionIssue> {
    lines
        .iter()
        .find_map(|line| unrecordable_line(line, session))
}

/// What the convention says about one trailer line, if anything.
fn line_issue(line: &[u8], session: Option<&str>) -> Option<ContributionIssue> {
    let key = trailer_key(line)?;
    let key = String::from_utf8_lossy(&key).into_owned();
    let value = String::from_utf8_lossy(&line[key.len() + 1..])
        .trim()
        .to_string();
    if CONTRIBUTION_ROLES
        .iter()
        .any(|role| role.eq_ignore_ascii_case(&key))
    {
        let defect = crate::coordinate::coordinate_defect(&value, session)?;
        let kind = match defect {
            crate::coordinate::Defect::Unreadable => "malformed",
            _ => "placeholder",
        };
        Some(ContributionIssue {
            kind,
            key,
            value,
            detail: defect.reason(),
        })
    } else if !key.eq_ignore_ascii_case(LEGACY_DISCLOSURE) {
        Some(ContributionIssue {
            kind: "unsupported",
            key,
            value,
            detail: "outside arc-contribution-trailers/2; retained untouched",
        })
    } else {
        None
    }
}

/// A message cut into lines, with where its trailer block sits.
struct Parts<'a> {
    lines: Vec<&'a [u8]>,
    block: Option<std::ops::Range<usize>>,
    ends_with_newline: bool,
}

impl<'a> Parts<'a> {
    fn of(message: &'a [u8]) -> Self {
        let ends_with_newline = message.ends_with(b"\n");
        let body = match ends_with_newline {
            true => &message[..message.len() - 1],
            false => message,
        };
        let lines: Vec<&[u8]> = match body.is_empty() {
            true => Vec::new(),
            false => body.split(|byte| *byte == b'\n').collect(),
        };
        let block = block_of(&lines);
        Parts {
            lines,
            block,
            ends_with_newline,
        }
    }

    /// The message holding `kept` as its trailer block, and every other line
    /// as it was. It equals `original` exactly when the block is unchanged.
    fn assemble(&self, original: &[u8], kept: Vec<Vec<u8>>) -> Vec<u8> {
        let (before, after) = match &self.block {
            Some(block) => (&self.lines[..block.start], &self.lines[block.end..]),
            // A message with no block grows one after everything it says, with
            // the blank line that separates a paragraph.
            None => (&self.lines[..], &self.lines[self.lines.len()..]),
        };
        if self.block.is_none() && kept.is_empty() {
            return original.to_vec();
        }

        let mut out: Vec<Vec<u8>> = before.iter().map(|line| line.to_vec()).collect();
        if kept.is_empty() {
            // Dropping every trailer leaves an empty paragraph, and the blank
            // line that opened it separates nothing.
            while out.last().is_some_and(|line| is_blank(line)) {
                out.pop();
            }
        } else {
            if self.block.is_none() && out.last().is_some_and(|line| !is_blank(line)) {
                out.push(Vec::new());
            }
            out.extend(kept);
        }
        out.extend(after.iter().map(|line| line.to_vec()));

        let mut edited = out.join(&b'\n');
        if self.ends_with_newline && !edited.is_empty() {
            edited.push(b'\n');
        }
        edited
    }
}

/// Edit a message's trailers: drop every trailer whose key is one of `drop`,
/// then add each line of `append` the block does not already carry verbatim.
///
/// The answer is the message the commit is to hold. It equals the original
/// exactly when the edit had nothing to do, which is how a caller tells a
/// commit it must recreate from one it must leave alone.
pub fn edit(message: &[u8], drop: &[String], append: &[String]) -> Vec<u8> {
    let parts = Parts::of(message);

    let mut kept: Vec<Vec<u8>> = Vec::new();
    if let Some(block) = &parts.block {
        // A continuation line says nothing on its own, so it goes wherever
        // the trailer above it went.
        let mut dropping = false;
        for line in &parts.lines[block.clone()] {
            if let Some(key) = trailer_key(line) {
                dropping = drop.iter().any(|wanted| same_key(&key, wanted));
            }
            if !dropping {
                kept.push(line.to_vec());
            }
        }
    }
    for line in append {
        let line = line.as_bytes();
        if !kept.iter().any(|have| have == line) {
            kept.push(line.to_vec());
        }
    }
    parts.assemble(message, kept)
}

/// Whether `new` is `old` with one or more complete role entries appended to
/// its final trailer block, and nothing else changed.
///
/// An entry is a `Planned-by`, `Implemented-by`, `Reviewed-by` or
/// `Orchestrated-by` line with a value, and the continuation lines under it.
/// Every line of `old`'s block stays where it was and as it was, so a
/// replaced, removed or reordered entry, a continuation added to an existing
/// one, or any other key answers `false`. A message with no block gains one
/// after the blank line [`edit`] separates it with, and that separator is the
/// only other byte allowed to differ.
pub(crate) fn adds_only_role_entries(old: &[u8], new: &[u8]) -> bool {
    let (before, after) = (Parts::of(old), Parts::of(new));
    let Some(block) = after.block.clone() else {
        return false;
    };
    let kept: &[&[u8]] = match &before.block {
        Some(block) => &before.lines[block.clone()],
        None => &[],
    };
    let Some(added) = after.lines[block.clone()].strip_prefix(kept) else {
        return false;
    };
    let lines = after.lines[block]
        .iter()
        .map(|line| line.to_vec())
        .collect();
    complete_role_entries(added) && before.assemble(old, lines) == new
}

/// Whether `lines` is one or more whole role entries, each a role key line
/// with the continuations under it, carrying a value.
fn complete_role_entries(lines: &[&[u8]]) -> bool {
    let mut entries = 0;
    let mut valued = true;
    for line in lines {
        if is_continuation(line) {
            if entries == 0 {
                return false;
            }
            valued |= !is_blank(line);
            continue;
        }
        let Some(key) = trailer_key(line) else {
            return false;
        };
        if !valued || !CONTRIBUTION_ROLES.iter().any(|role| same_key(&key, role)) {
            return false;
        }
        entries += 1;
        valued = !is_blank(&line[key.len() + 1..]);
    }
    entries > 0 && valued
}

/// The version of the per-line edit file format [`parse_edits`] reads.
pub const EDITS_SCHEMA: &str = "arc-trailer-edits/1";

/// What an edit does to the line it names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditAction {
    Replace,
    Drop,
}

impl EditAction {
    pub fn as_str(self) -> &'static str {
        match self {
            EditAction::Replace => "replace",
            EditAction::Drop => "drop",
        }
    }
}

/// One edit of one trailer line of one commit.
#[derive(Debug, Clone)]
pub struct LineEdit {
    /// Where the edit was written, as `file:line`, for the refusals that
    /// concern it.
    pub origin: String,
    /// The full commit id the edit applies to, in lower case.
    pub commit: String,
    pub action: EditAction,
    /// The trailer line to find, as a commit carries it.
    pub old: String,
    /// The line that takes its place; empty for a drop.
    pub new: String,
}

/// Read an `arc-trailer-edits/1` file: one tab-separated edit per line, as
/// `<commit>`, `replace` or `drop`, the old trailer line and the new one.
///
/// Blank lines and `#` comments are skipped, and a comment naming another
/// `arc-trailer-edits` version is refused. A drop may leave out its empty last
/// field, which editors strip. A field beginning with a double quote is a
/// JSON string: escapes encode tabs, quotes and backslashes. Unquoted fields
/// keep literal backslashes. Quoted fields contain no carriage return or
/// newline. Every refusal names `source` and the line. Replacement models
/// must not equal `session` when the caller establishes it.
pub fn parse_edits(
    text: &str,
    source: &str,
    session: Option<&str>,
) -> anyhow::Result<Vec<LineEdit>> {
    let mut edits = Vec::new();
    for (index, raw) in text.lines().enumerate() {
        let origin = format!("{source}:{}", index + 1);
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(comment) = line.strip_prefix('#') {
            let comment = comment.trim();
            if comment.starts_with("arc-trailer-edits/") && comment != EDITS_SCHEMA {
                anyhow::bail!("{origin}: this file is {comment}; this arc reads {EDITS_SCHEMA}");
            }
            continue;
        }
        let fields: Vec<String> = raw
            .split('\t')
            .map(|field| {
                let field = field.trim();
                if field.starts_with('"') {
                    let decoded = serde_json::from_str::<String>(field).map_err(|error| {
                        anyhow::anyhow!("{origin}: invalid JSON-quoted field: {error}")
                    })?;
                    if decoded.contains(['\n', '\r']) {
                        anyhow::bail!("{origin}: quoted fields contain one line, without carriage returns or newlines");
                    }
                    Ok(decoded)
                } else {
                    Ok(field.to_string())
                }
            })
            .collect::<anyhow::Result<_>>()?;
        let fields: Vec<&str> = fields.iter().map(String::as_str).collect();
        let (commit, action, old, new) = match fields[..] {
            [commit, action, old] => (commit, action, old, ""),
            [commit, action, old, new] => (commit, action, old, new),
            _ => anyhow::bail!(
                "{origin}: expected <commit>, replace|drop, the old line and the new line \
                 separated by tabs, found {} fields",
                fields.len()
            ),
        };
        if !matches!(commit.len(), 40 | 64) || !commit.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            anyhow::bail!("{origin}: {commit:?} is not a full commit sha");
        }
        let action = match action {
            "replace" => EditAction::Replace,
            "drop" => EditAction::Drop,
            other => anyhow::bail!("{origin}: the action is replace or drop, not {other:?}"),
        };
        if trailer_key(old.as_bytes()).is_none() {
            anyhow::bail!("{origin}: the old line {old:?} is not a `Key: value` trailer line");
        }
        match action {
            EditAction::Drop if !new.is_empty() => {
                anyhow::bail!("{origin}: a drop names no new line, found {new:?}")
            }
            EditAction::Replace if new.is_empty() => {
                anyhow::bail!("{origin}: a replace needs the new line; use drop to remove one")
            }
            EditAction::Replace => {
                if trailer_key(new.as_bytes()).is_none() {
                    anyhow::bail!(
                        "{origin}: the new line {new:?} is not a `Key: value` trailer line"
                    );
                }
                if let Some(issue) = unrecordable_line(new, session) {
                    anyhow::bail!(
                        "{origin}: the new line {new:?} is no fresh coordinate: {}; write a \
                         fresh coordinate or drop the line",
                        issue.detail
                    );
                }
            }
            EditAction::Drop => {}
        }
        edits.push(LineEdit {
            origin,
            commit: commit.to_ascii_lowercase(),
            action,
            old: old.to_string(),
            new: new.to_string(),
        });
    }
    Ok(edits)
}

/// Why a trailer line a write would record is no fresh coordinate, when its
/// key says it holds one: a role key's value, or an `Assisted-by` value read
/// without its trailing `(role)`. The issue carries the whole value as
/// written.
fn unrecordable_line(line: &str, session: Option<&str>) -> Option<ContributionIssue> {
    let key = String::from_utf8_lossy(&trailer_key(line.as_bytes())?).into_owned();
    let value = line[key.len() + 1..].trim();
    let coordinate = if key.eq_ignore_ascii_case(LEGACY_DISCLOSURE) {
        match value.rsplit_once(" (") {
            Some((coordinate, role)) if role.ends_with(')') => coordinate.trim(),
            _ => value,
        }
    } else if CONTRIBUTION_ROLES
        .iter()
        .any(|role| role.eq_ignore_ascii_case(&key))
    {
        value
    } else {
        return None;
    };
    let defect = crate::coordinate::coordinate_defect(coordinate, session)?;
    Some(ContributionIssue {
        kind: match defect {
            crate::coordinate::Defect::Unreadable => "malformed",
            _ => "placeholder",
        },
        key,
        value: value.to_owned(),
        detail: defect.reason(),
    })
}

/// Apply the edits that name one commit to its message, or say which edit
/// cannot be applied.
///
/// Every edit reads the block as the commit carries it, so the order of the
/// edits does not matter. An old line has to be one trailer line of the block,
/// once, and not the head of a value continuing below it; two edits cannot name
/// one line.
pub fn edit_lines(message: &[u8], edits: &[&LineEdit]) -> anyhow::Result<Vec<u8>> {
    let parts = Parts::of(message);
    let Some(block) = parts.block.clone() else {
        if let Some(edit) = edits.first() {
            anyhow::bail!(
                "{}: {} has no trailer block to edit",
                edit.origin,
                short(&edit.commit)
            );
        }
        return Ok(message.to_vec());
    };
    let lines = &parts.lines[block.clone()];
    let mut named: std::collections::BTreeMap<usize, &LineEdit> = Default::default();
    for edit in edits {
        let found: Vec<usize> = lines
            .iter()
            .enumerate()
            .filter(|(_, line)| trailer_key(line).is_some() && trimmed(line) == edit.old.as_bytes())
            .map(|(index, _)| index)
            .collect();
        let index = match found[..] {
            [index] => index,
            [] => anyhow::bail!(
                "{}: {:?} is not a trailer line in the trailer block of {}",
                edit.origin,
                edit.old,
                short(&edit.commit)
            ),
            _ => anyhow::bail!(
                "{}: {:?} occurs {} times in the trailer block of {}; an edit names one line",
                edit.origin,
                edit.old,
                found.len(),
                short(&edit.commit)
            ),
        };
        if lines
            .get(index + 1)
            .is_some_and(|next| is_continuation(next))
        {
            anyhow::bail!(
                "{}: {:?} continues on the next line; an edit replaces or drops one whole line",
                edit.origin,
                edit.old
            );
        }
        if let Some(earlier) = named.insert(index, edit) {
            anyhow::bail!(
                "{}: {:?} is also edited at {}; one line takes one edit",
                edit.origin,
                edit.old,
                earlier.origin
            );
        }
    }
    let mut kept: Vec<Vec<u8>> = Vec::new();
    for (index, line) in lines.iter().enumerate() {
        match named.get(&index) {
            Some(edit) if edit.action == EditAction::Replace => {
                kept.push(edit.new.as_bytes().to_vec())
            }
            Some(_) => {}
            None => kept.push(line.to_vec()),
        }
    }
    Ok(parts.assemble(message, kept))
}

fn short(commit: &str) -> &str {
    &commit[..commit.len().min(8)]
}

/// A line without the whitespace around it.
fn trimmed(line: &[u8]) -> &[u8] {
    let start = line
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .unwrap_or(line.len());
    let end = line
        .iter()
        .rposition(|byte| !byte.is_ascii_whitespace())
        .map_or(start, |end| end + 1);
    &line[start..end]
}

/// Which lines hold the trailer block, if the message has one.
///
/// The block is the last paragraph, taken to be trailers only when every one
/// of its lines is a trailer or a continuation. A paragraph holding one line
/// of prose is prose, whatever else it holds. The first line of the message
/// is the subject and never a trailer, so a message of a single paragraph has
/// no block.
fn block_of(lines: &[&[u8]]) -> Option<std::ops::Range<usize>> {
    let end = lines.iter().rposition(|line| !is_blank(line))? + 1;
    let start = lines[..end].iter().rposition(|line| is_blank(line))? + 1;
    let paragraph = &lines[start..end];
    let opens = trailer_key(paragraph[0]).is_some();
    let closes = paragraph[1..]
        .iter()
        .all(|line| trailer_key(line).is_some() || is_continuation(line));
    (opens && closes).then_some(start..end)
}

/// The key of a trailer line: `[A-Za-z0-9-]+` before a colon, at the start of
/// the line.
fn trailer_key(line: &[u8]) -> Option<Vec<u8>> {
    let key = line.split(|byte| *byte == b':').next()?;
    let spelled = !key.is_empty()
        && key
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-');
    (spelled && key.len() < line.len()).then(|| key.to_vec())
}

/// Whether a line continues the trailer above it, which is how a trailer
/// carries a value spanning lines.
fn is_continuation(line: &[u8]) -> bool {
    line.first().is_some_and(u8::is_ascii_whitespace)
}

fn is_blank(line: &[u8]) -> bool {
    line.iter().all(u8::is_ascii_whitespace)
}

/// Whether a key names the same trailer as one the caller asked to drop.
/// Trailer keys are matched without case, the way `git interpret-trailers`
/// matches them, so `Foo-Session` and `foo-session` are one key.
fn same_key(key: &[u8], wanted: &str) -> bool {
    key.eq_ignore_ascii_case(wanted.as_bytes())
}

/// Validate explicit roles with the same value grammar as the convention checker.
pub(crate) fn validate_roles(
    roles: &std::collections::BTreeMap<String, Vec<String>>,
) -> anyhow::Result<()> {
    for (role, values) in roles {
        if !matches!(role.as_str(), "Planned-by" | "Orchestrated-by") {
            anyhow::bail!("role {role:?} must be Planned-by or Orchestrated-by");
        }
        for value in values {
            if !value_is_readable(value) {
                anyhow::bail!("invalid {role} value: expected harness:model[#effort] or Name <email> on one line");
            }
        }
    }
    Ok(())
}

/// Whether the final trailer block carries the requested line verbatim.
pub(crate) fn contains(message: &[u8], wanted: &str) -> bool {
    let lines: Vec<&[u8]> = message.split(|byte| *byte == b'\n').collect();
    block_of(&lines).is_some_and(|block| lines[block].contains(&wanted.as_bytes()))
}

/// Every trailer entry in the message's final trailer block, in message order,
/// as `(key, value, has_continuation)`.
///
/// The key is the ASCII token before `:`, the value is the trimmed text after
/// `:` on that line, and `has_continuation` is true when one or more indented
/// continuation lines immediately follow it in the trailer block.
pub(crate) fn block_entries(message: &[u8]) -> Vec<(String, String, bool)> {
    let ends_with_newline = message.ends_with(b"\n");
    let body = if ends_with_newline {
        &message[..message.len() - 1]
    } else {
        message
    };
    if body.is_empty() {
        return Vec::new();
    }
    let lines: Vec<&[u8]> = body.split(|byte| *byte == b'\n').collect();
    let Some(block) = block_of(&lines) else {
        return Vec::new();
    };
    let slice = &lines[block];
    let mut entries = Vec::new();
    for (index, line) in slice.iter().enumerate() {
        let Some(key) = trailer_key(line) else {
            continue;
        };
        let value = &line[key.len() + 1..];
        let has_continuation = slice
            .get(index + 1)
            .is_some_and(|next| is_continuation(next));
        entries.push((
            String::from_utf8_lossy(&key).into_owned(),
            String::from_utf8_lossy(trimmed(value)).into_owned(),
            has_continuation,
        ));
    }
    entries
}

/// The values of the final trailer block's lines keyed `key`, in the order
/// they appear, each without the whitespace around it.
fn block_values(message: &[u8], key: &str) -> Vec<String> {
    let lines: Vec<&[u8]> = message.split(|byte| *byte == b'\n').collect();
    let Some(block) = block_of(&lines) else {
        return Vec::new();
    };
    lines[block]
        .iter()
        .filter(|line| trailer_key(line).is_some_and(|found| same_key(&found, key)))
        .map(|line| {
            let value = &line[line.iter().position(|byte| *byte == b':').unwrap_or(0) + 1..];
            String::from_utf8_lossy(trimmed(value)).into_owned()
        })
        .collect()
}

/// The values of the final trailer block's `Implemented-by` lines, in the
/// order they appear, each without the whitespace around it.
pub(crate) fn implemented_by(message: &[u8]) -> Vec<String> {
    block_values(message, "Implemented-by")
}

/// The role trailers of the final trailer block, as `(key, value)` in the
/// convention's canonical key order and each key's lines in message order.
pub(crate) fn contribution_trailers(message: &[u8]) -> Vec<(&'static str, String)> {
    CONTRIBUTION_ROLES
        .iter()
        .flat_map(|role| {
            block_values(message, role)
                .into_iter()
                .map(move |value| (*role, value))
        })
        .collect()
}

/// The model a role value names, without its effort: the `model` of
/// `harness:model[#effort]`. A person, an unreadable value and a placeholder
/// name none.
pub(crate) fn coordinate_model(value: &str) -> Option<&str> {
    if crate::coordinate::coordinate_defect(value, None).is_some() || value.contains('<') {
        return None;
    }
    let (_, rest) = value.trim().split_once(':')?;
    Some(rest.split_once('#').map_or(rest, |(model, _)| model).trim())
}

/// The first of `values` that names the model `model` declares, ignoring
/// effort: the model of a `harness:model[#effort]` line against the
/// `model[#effort]` a recorded identity carries.
pub(crate) fn naming_model<'a>(values: &'a [String], model: &str) -> Option<&'a str> {
    let model = model.split('#').next().unwrap_or(model).trim();
    values
        .iter()
        .find(|value| !model.is_empty() && coordinate_model(value) == Some(model))
        .map(String::as_str)
}

/// The `Implemented-by` values of every commit in `base..head`, verbatim, in
/// the order first met and without repeats.
pub(crate) fn range_implementers(
    cwd: &std::path::Path,
    base: &str,
    head: &str,
) -> anyhow::Result<Vec<String>> {
    let mut seen = Vec::<String>::new();
    for (_, message) in crate::gitio::range_messages(cwd, base, head)? {
        for value in implemented_by(&message) {
            if !seen.contains(&value) {
                seen.push(value);
            }
        }
    }
    Ok(seen)
}

/// One unresolved conflict between active post-integration role corrections
/// covering the same role and scope (for example after importing concurrent
/// corrections from separate replicas).
#[derive(Debug, Clone, serde::Serialize, PartialEq, Eq)]
pub(crate) struct RoleCorrectionConflict {
    pub role: String,
    pub scope: &'static str,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commits: Vec<String>,
    pub correction_event_ids: Vec<String>,
    pub detail: String,
}

/// Active commit- or range-scoped post-integration role exception.
#[derive(Debug, Clone, serde::Serialize, PartialEq, Eq)]
pub(crate) struct ScopedRoleException {
    pub correction_event_id: String,
    pub scope: crate::model::RoleCorrectionScope,
    pub roles: std::collections::BTreeMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Derived contribution-role view separating immutable pre-integration
/// assertions from effective post-integration corrected roles, commit-scoped
/// exceptions, and unresolved conflicts.
#[derive(Debug, Clone, serde::Serialize, PartialEq, Eq)]
pub(crate) struct EffectiveContributionRoles {
    pub original: std::collections::BTreeMap<String, Vec<String>>,
    pub effective: std::collections::BTreeMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commit_exceptions: Vec<ScopedRoleException>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<RoleCorrectionConflict>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_corrections: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub withdrawn_corrections: Vec<String>,
}

/// Portable contribution lines and unresolved attribution notes for a change.
#[derive(serde::Serialize)]
pub(crate) struct ChangeTrailers {
    pub schema: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    pub trailers: Vec<String>,
    pub notes: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_roles: Option<std::collections::BTreeMap<String, Vec<String>>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commit_exceptions: Vec<ScopedRoleException>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub applied_corrections: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<RoleCorrectionConflict>,
}

/// Policy and head context used to decide which pre-integration approvals
/// project `Reviewed-by`.
pub(crate) struct ReviewProjection<'a> {
    pub current_head: Option<&'a str>,
    pub policy: &'a crate::policy::PolicyFile,
    pub danger: &'a crate::status::DangerScope,
}

/// The multiset of `(key_lower, value)` single-participant issues in `message`,
/// using [`check_contribution`] as the single source of truth.
fn single_participant_issues(
    message: &[u8],
) -> std::collections::BTreeMap<(String, String), usize> {
    let mut counts = std::collections::BTreeMap::new();
    for issue in check_contribution(message) {
        if issue.kind == "single-participant" {
            *counts
                .entry((issue.key.to_ascii_lowercase(), issue.value))
                .or_insert(0) += 1;
        }
    }
    counts
}

/// Whether rewriting `before` into `after` introduces any `single-participant`
/// issue (on an existing or newly appended line) that `before` did not already
/// carry.
pub(crate) fn introduces_single_participant_issue(before: &[u8], after: &[u8]) -> bool {
    let before_issues = single_participant_issues(before);
    let after_issues = single_participant_issues(after);
    after_issues
        .into_iter()
        .any(|(key, count)| count > before_issues.get(&key).copied().unwrap_or(0))
}

/// Projected trailer lines applicable to one commit's resulting trailer block.
///
/// Evaluates candidate additions against the commit's existing trailer block
/// so neither projected `Implemented-by` lines nor projected
/// `Planned-by`/`Orchestrated-by` lines introduce a new `single-participant`
/// violation on any existing or newly appended line. Explicit `extra` lines
/// are preserved after applicable projected lines, deduplicated verbatim.
pub(crate) fn applicable_for_commit(
    message: &[u8],
    projected: &[String],
    extra: &[String],
) -> Vec<String> {
    let is_implemented_by = |line: &str| {
        trailer_key(line.as_bytes()).is_some_and(|key| same_key(&key, "Implemented-by"))
    };
    let mut impl_group: Vec<String> = Vec::new();
    for line in projected.iter().chain(extra.iter()) {
        if is_implemented_by(line) && !impl_group.contains(line) {
            impl_group.push(line.clone());
        }
    }
    let include_projected_impls = if impl_group.is_empty() {
        true
    } else {
        let with_impls = edit(message, &[], &impl_group);
        !introduces_single_participant_issue(message, &with_impls)
    };
    let mut base_appends: Vec<String> = Vec::new();
    if include_projected_impls {
        for line in projected {
            if is_implemented_by(line) && !base_appends.contains(line) {
                base_appends.push(line.clone());
            }
        }
    }
    for line in extra {
        if is_implemented_by(line) && !base_appends.contains(line) {
            base_appends.push(line.clone());
        }
    }
    let baseline = edit(message, &[], &base_appends);
    let mut seen_impl = std::collections::BTreeSet::new();
    let implementers: Vec<String> = block_values(&baseline, "Implemented-by")
        .into_iter()
        .filter(|value| crate::coordinate::coordinate_defect(value, None).is_none())
        .filter(|value| seen_impl.insert(value.clone()))
        .collect();
    let mut kept = Vec::new();
    for line in projected {
        if is_implemented_by(line) {
            if !include_projected_impls {
                continue;
            }
        } else if single_participant_line_issue(line.as_bytes(), &implementers).is_some() {
            continue;
        }
        if !kept.contains(line) {
            kept.push(line.clone());
        }
    }
    for line in extra {
        if !kept.contains(line) {
            kept.push(line.clone());
        }
    }
    kept
}

/// One commit in a change's `target..head` range, with its message and
/// optional parent list for DAG phase scoping.
pub(crate) struct RangeCommit<'a> {
    pub sha: &'a str,
    pub message: &'a [u8],
    /// Parent commit SHAs. `None` is valid only when every live patchset head
    /// equals the range tip and every role assertion predates all patchsets,
    /// in which case all commits in the range belong to the tip's phase.
    pub parents: Option<&'a [String]>,
}

/// Change-level projection paired with per-commit applicable trailer lines
/// scoped to each commit's patchset and orchestration phase.
pub(crate) struct ScopedCommitTrailers {
    pub projected: ChangeTrailers,
    pub per_commit: Vec<Vec<String>>,
}

/// Whether per-commit scoping over `messages` needs commit parent links to
/// separate patchset phases or post-patchset role assertions.
pub(crate) fn needs_commit_graph(
    state: &crate::state::ChangeState,
    messages: &[(String, Vec<u8>)],
    head: &str,
) -> bool {
    if state
        .contribution_role_meta
        .values()
        .any(|meta| meta.after_patchset.is_some())
    {
        return true;
    }
    let shas: std::collections::BTreeSet<&str> =
        messages.iter().map(|(sha, _)| sha.as_str()).collect();
    state
        .patchsets
        .iter()
        .any(|patchset| patchset.head != head && shas.contains(patchset.head.as_str()))
}

/// Valid `Implemented-by` coordinates projected from one patchset, in
/// declaration order and without duplicates.
pub(crate) fn patchset_implementers(
    state: &crate::state::ChangeState,
    patchset: &crate::state::Patchset,
) -> Vec<String> {
    let subjects = if patchset.contributors.is_empty() {
        vec![patchset.effective_author()]
    } else {
        patchset.contributors.iter().map(String::as_str).collect()
    };
    let mut coords = Vec::new();
    for subject in subjects {
        if let Ok(value) = implementation_identity(state, patchset, subject) {
            if !coords.contains(&value) {
                coords.push(value);
            }
        }
    }
    coords
}

/// Valid (non-placeholder, readable) values under `key` in `message`'s final
/// trailer block.
fn valid_block_values(message: &[u8], key: &str) -> Vec<String> {
    block_values(message, key)
        .into_iter()
        .filter(|value| crate::coordinate::coordinate_defect(value, None).is_none())
        .collect()
}

/// Commits in `commits` reachable backwards from `start_sha` along parent
/// links inside `commits`.
fn ancestors_in_range(
    commits: &[RangeCommit<'_>],
    sha_to_idx: &std::collections::HashMap<&str, usize>,
    start_sha: &str,
    range_head: Option<&str>,
) -> Vec<bool> {
    let mut visited = vec![false; commits.len()];
    let Some(&start_idx) = sha_to_idx.get(start_sha) else {
        return visited;
    };
    if commits.iter().all(|commit| commit.parents.is_none()) && range_head == Some(start_sha) {
        visited.fill(true);
        return visited;
    }
    let mut stack = vec![start_idx];
    visited[start_idx] = true;
    while let Some(idx) = stack.pop() {
        let Some(parents) = commits[idx].parents else {
            continue;
        };
        for parent in parents {
            if let Some(&parent_idx) = sha_to_idx.get(parent.as_str()) {
                if !visited[parent_idx] {
                    visited[parent_idx] = true;
                    stack.push(parent_idx);
                }
            }
        }
    }
    visited
}

/// Compute commit-scoped applicable trailer lines for every commit in
/// `commits`, sharing one rule across advice, `--sync`, and auto-stamping.
///
/// Scoping rules:
/// - `Implemented-by` comes only from the earliest live patchset covering a
///   commit, and is never appended onto a commit that already carries valid
///   `Implemented-by` trailer(s) or onto an un-snapshotted commit above the
///   latest live patchset.
/// - `Planned-by` and `Orchestrated-by` assertions recorded after an earlier
///   patchset never apply retroactively to commits already in that patchset
///   (nor to mechanical identical replays of it).
/// - When a later orchestration phase enters force, its `Orchestrated-by`
///   assertions supersede earlier orchestrators on subsequent commits, and a
///   commit that already declares a valid `Orchestrated-by` keeps its own.
/// - `Reviewed-by` from qualifying pre-integration approvals applies across
///   the reviewed change range.
/// - Every commit's resulting trailer block passes the `single-participant`
///   guard via [`applicable_for_commit`].
pub(crate) fn scoped_for_commits(
    state: &crate::state::ChangeState,
    review: &ReviewProjection<'_>,
    commits: &[RangeCommit<'_>],
    extra: &[String],
) -> ScopedCommitTrailers {
    let projected = for_change(state, review);
    if commits.is_empty() {
        return ScopedCommitTrailers {
            projected,
            per_commit: Vec::new(),
        };
    }

    let sha_to_idx: std::collections::HashMap<&str, usize> = commits
        .iter()
        .enumerate()
        .map(|(idx, commit)| (commit.sha, idx))
        .collect();

    // Latest patchset at each distinct live head in `commits`, ordered
    // chronologically by patchset index.
    let mut latest_by_head: std::collections::BTreeMap<&str, usize> =
        std::collections::BTreeMap::new();
    for (idx, patchset) in state.patchsets.iter().enumerate() {
        if sha_to_idx.contains_key(patchset.head.as_str()) {
            latest_by_head.insert(patchset.head.as_str(), idx);
        }
    }
    let mut live_patchset_indices: Vec<usize> = latest_by_head.into_values().collect();
    live_patchset_indices.sort_unstable();

    let mut ancestor_cache: std::collections::BTreeMap<usize, Vec<bool>> =
        std::collections::BTreeMap::new();
    let live_patchsets: Vec<(usize, Vec<String>)> = live_patchset_indices
        .into_iter()
        .map(|ps_idx| {
            let patchset = &state.patchsets[ps_idx];
            let covered =
                ancestors_in_range(commits, &sha_to_idx, &patchset.head, review.current_head);
            ancestor_cache.insert(ps_idx, covered);
            (ps_idx, patchset_implementers(state, patchset))
        })
        .collect();

    // Ensure ancestor masks exist for any `after_patchset` whose head is live.
    for meta in state.contribution_role_meta.values() {
        if let Some(after_idx) = meta.after_patchset {
            if let std::collections::btree_map::Entry::Vacant(entry) =
                ancestor_cache.entry(after_idx)
            {
                if let Some(patchset) = state.patchsets.get(after_idx) {
                    if sha_to_idx.contains_key(patchset.head.as_str()) {
                        let covered = ancestors_in_range(
                            commits,
                            &sha_to_idx,
                            &patchset.head,
                            review.current_head,
                        );
                        entry.insert(covered);
                    }
                }
            }
        }
    }

    let valid_role_assertions = |role: &str| -> Vec<(String, Option<usize>)> {
        let mut out = Vec::new();
        if let Some(values) = state.contribution_roles.get(role) {
            for value in values {
                if crate::coordinate::coordinate_defect(value, None).is_none() {
                    let after_patchset = state
                        .contribution_role_meta
                        .get(&(role.to_string(), value.clone()))
                        .and_then(|meta| meta.after_patchset);
                    if !out.iter().any(|(existing, _)| existing == value) {
                        out.push((value.clone(), after_patchset));
                    }
                }
            }
        }
        out
    };
    let planned_assertions = valid_role_assertions("Planned-by");
    let orchestrated_assertions = valid_role_assertions("Orchestrated-by");
    let reviewed_by_lines: Vec<String> = projected
        .trailers
        .iter()
        .filter(|line| line.starts_with("Reviewed-by:"))
        .cloned()
        .collect();

    let mut per_commit = Vec::with_capacity(commits.len());
    for (ci, commit) in commits.iter().enumerate() {
        let owner_ps = live_patchsets
            .iter()
            .find(|(ps_idx, _)| ancestor_cache[ps_idx][ci]);
        let owner_ps_idx = owner_ps.map(|(ps_idx, _)| *ps_idx);

        let is_after = |after_ps: Option<usize>| -> bool {
            let Some(after_idx) = after_ps else {
                return true;
            };
            if let Some(mask) = ancestor_cache.get(&after_idx) {
                !mask[ci]
            } else {
                owner_ps_idx.is_some_and(|m| state.patchset_origin_index(m) > after_idx)
            }
        };

        let existing_valid_plans = valid_block_values(commit.message, "Planned-by");
        let has_valid_impl = !valid_block_values(commit.message, "Implemented-by").is_empty();
        let has_valid_orch = !valid_block_values(commit.message, "Orchestrated-by").is_empty();

        let mut candidates = Vec::new();

        // 1. Planned-by (canonical order first)
        let eligible_plans: Vec<&str> = planned_assertions
            .iter()
            .filter(|(_, after_ps)| is_after(*after_ps))
            .map(|(value, _)| value.as_str())
            .collect();
        let preserves_other_plan = !existing_valid_plans.is_empty()
            && existing_valid_plans.iter().any(|existing| {
                !eligible_plans
                    .iter()
                    .any(|eligible| same_participant(existing, eligible))
            });
        if !preserves_other_plan {
            for value in eligible_plans {
                let line = format!("Planned-by: {value}");
                if !candidates.contains(&line) {
                    candidates.push(line);
                }
            }
        }

        // 2. Implemented-by (owning patchset only, unless commit already declares valid Implemented-by)
        if !has_valid_impl {
            if let Some((_, impls)) = owner_ps {
                for value in impls {
                    let line = format!("Implemented-by: {value}");
                    if !candidates.contains(&line) {
                        candidates.push(line);
                    }
                }
            }
        }

        // 3. Reviewed-by (pre-integration qualifying approval covering the change)
        for line in &reviewed_by_lines {
            if !candidates.contains(line) {
                candidates.push(line.clone());
            }
        }

        // 4. Orchestrated-by (latest eligible phase only, unless commit already declares valid Orchestrated-by)
        if !has_valid_orch {
            let eligible_orchs: Vec<(&str, Option<usize>)> = orchestrated_assertions
                .iter()
                .filter(|(_, after_ps)| is_after(*after_ps))
                .map(|(value, after_ps)| (value.as_str(), *after_ps))
                .collect();
            if let Some(latest_phase) = eligible_orchs.iter().map(|(_, after_ps)| *after_ps).max() {
                for (value, after_ps) in eligible_orchs {
                    if after_ps == latest_phase {
                        let line = format!("Orchestrated-by: {value}");
                        if !candidates.contains(&line) {
                            candidates.push(line);
                        }
                    }
                }
            }
        }

        per_commit.push(applicable_for_commit(commit.message, &candidates, extra));
    }

    ScopedCommitTrailers {
        projected,
        per_commit,
    }
}

/// Projected trailer lines applicable to and absent from one or more commits
/// in `commits`, in the canonical order `scoped.projected.trailers` supplies
/// them, each paired with the commits missing it.
pub(crate) fn missing_scoped_in_range(
    scoped: &ScopedCommitTrailers,
    commits: &[RangeCommit<'_>],
) -> Vec<(String, Vec<String>)> {
    let mut missing = Vec::new();
    for line in &scoped.projected.trailers {
        let missing_commits: Vec<String> = commits
            .iter()
            .zip(&scoped.per_commit)
            .filter(|(commit, applicable)| {
                applicable.contains(line) && !contains(commit.message, line)
            })
            .map(|(commit, _)| commit.sha.to_string())
            .collect();
        if !missing_commits.is_empty() {
            missing.push((line.clone(), missing_commits));
        }
    }
    missing
}

/// Filter change-level projected trailers for a `--shape no-ff` merge commit:
/// omits any `Planned-by` or `Orchestrated-by` assertion recorded after the
/// final effective patchset (supported by no subsequent work in the change).
pub(crate) fn supported_for_merge_commit(
    state: &crate::state::ChangeState,
    projected: &[String],
) -> Vec<String> {
    let latest_origin = state
        .patchsets
        .len()
        .checked_sub(1)
        .map(|idx| state.patchset_origin_index(idx));
    projected
        .iter()
        .filter(|line| {
            let Some((role, value)) = line.split_once(':') else {
                return true;
            };
            let role = role.trim();
            let value = value.trim();
            if !matches!(role, "Planned-by" | "Orchestrated-by") {
                return true;
            }
            let Some(after_idx) = state
                .contribution_role_meta
                .get(&(role.to_string(), value.to_string()))
                .and_then(|meta| meta.after_patchset)
            else {
                return true;
            };
            latest_origin.is_some_and(|origin| origin > after_idx)
        })
        .cloned()
        .collect()
}

const ASSERTABLE_ROLES: [&str; 2] = ["Planned-by", "Orchestrated-by"];

fn apply_single_role_correction(
    baseline: &[String],
    role: &str,
    correction: &crate::state::RoleCorrectionEntry,
) -> Vec<String> {
    let asserted = correction.asserted.get(role);
    let withdrawn = correction.withdrawn.get(role);
    let mut result = Vec::new();
    match (asserted, withdrawn) {
        (Some(added), None) => {
            for value in added {
                if !result.contains(value) {
                    result.push(value.clone());
                }
            }
        }
        (None, Some(removed)) => {
            for value in baseline {
                if !removed.contains(value) && !result.contains(value) {
                    result.push(value.clone());
                }
            }
        }
        (Some(added), Some(removed)) => {
            for value in baseline {
                if !removed.contains(value) && !result.contains(value) {
                    result.push(value.clone());
                }
            }
            for value in added {
                if !result.contains(value) {
                    result.push(value.clone());
                }
            }
        }
        (None, None) => {
            for value in baseline {
                if !result.contains(value) {
                    result.push(value.clone());
                }
            }
        }
    }
    result
}

fn apply_correction_layer(
    baseline: &[String],
    role: &str,
    corrections: &[&crate::state::RoleCorrectionEntry],
) -> Result<(Vec<String>, Vec<String>), Vec<String>> {
    let touching: Vec<&crate::state::RoleCorrectionEntry> = corrections
        .iter()
        .copied()
        .filter(|entry| entry.touches_role(role))
        .collect();
    let Some(first) = touching.first() else {
        return Ok((baseline.to_vec(), Vec::new()));
    };
    let expected = apply_single_role_correction(baseline, role, first);
    let mut ids = vec![first.event_id.clone()];
    let mut conflicted = false;
    for entry in &touching[1..] {
        ids.push(entry.event_id.clone());
        if apply_single_role_correction(baseline, role, entry) != expected {
            conflicted = true;
        }
    }
    if conflicted {
        Err(ids)
    } else {
        Ok((expected, ids))
    }
}

/// Effective contribution roles for one exact commit, combining its
/// pre-integration `baseline_roles` with active change-level and
/// commit/range-scoped post-integration corrections.
pub(crate) fn effective_roles_for_commit(
    state: &crate::state::ChangeState,
    commit_sha: &str,
    baseline_roles: &std::collections::BTreeMap<String, Vec<String>>,
) -> (
    std::collections::BTreeMap<String, Vec<String>>,
    Vec<String>,
    Vec<RoleCorrectionConflict>,
) {
    let change_layer: Vec<&crate::state::RoleCorrectionEntry> = state
        .role_corrections
        .iter()
        .filter(|entry| {
            entry.is_active() && matches!(entry.scope, crate::model::RoleCorrectionScope::Change)
        })
        .collect();
    let commit_layer: Vec<&crate::state::RoleCorrectionEntry> = state
        .role_corrections
        .iter()
        .filter(|entry| {
            entry.is_active()
                && !matches!(entry.scope, crate::model::RoleCorrectionScope::Change)
                && entry.scope.covers_commit(commit_sha)
        })
        .collect();

    let mut effective = std::collections::BTreeMap::new();
    let mut applied = Vec::new();
    let mut conflicts = Vec::new();

    for role in ASSERTABLE_ROLES {
        let base = baseline_roles.get(role).map(Vec::as_slice).unwrap_or(&[]);
        let commit_touching: Vec<&crate::state::RoleCorrectionEntry> = commit_layer
            .iter()
            .copied()
            .filter(|entry| entry.touches_role(role))
            .collect();

        match apply_correction_layer(base, role, &change_layer) {
            Ok((after_change, change_ids)) => {
                if commit_touching.is_empty() {
                    if !after_change.is_empty() {
                        effective.insert(role.to_string(), after_change);
                    }
                    for id in change_ids {
                        if !applied.contains(&id) {
                            applied.push(id);
                        }
                    }
                } else {
                    match apply_correction_layer(&after_change, role, &commit_touching) {
                        Ok((after_commit, commit_ids)) => {
                            if !after_commit.is_empty() {
                                effective.insert(role.to_string(), after_commit);
                            }
                            let depends_on_change = commit_touching
                                .iter()
                                .any(|entry| entry.withdrawn.contains_key(role));
                            if depends_on_change {
                                for id in change_ids {
                                    if !applied.contains(&id) {
                                        applied.push(id);
                                    }
                                }
                            }
                            for id in commit_ids {
                                if !applied.contains(&id) {
                                    applied.push(id);
                                }
                            }
                        }
                        Err(ids) => {
                            let short = &commit_sha[..commit_sha.len().min(8)];
                            conflicts.push(RoleCorrectionConflict {
                                role: role.to_string(),
                                scope: "commits",
                                commits: vec![commit_sha.to_string()],
                                detail: format!(
                                    "conflicting post-integration {role} corrections on commit {short} ({}); withdraw all but one with `arc roles {} --after-integration --withdraw-correction <event-id>`",
                                    ids.join(", "),
                                    state.change_id
                                ),
                                correction_event_ids: ids,
                            });
                        }
                    }
                }
            }
            Err(change_ids) => {
                let all_override = !commit_touching.is_empty()
                    && commit_touching
                        .iter()
                        .all(|entry| !entry.withdrawn.contains_key(role));
                if all_override {
                    match apply_correction_layer(base, role, &commit_touching) {
                        Ok((after_commit, commit_ids)) => {
                            if !after_commit.is_empty() {
                                effective.insert(role.to_string(), after_commit);
                            }
                            for id in commit_ids {
                                if !applied.contains(&id) {
                                    applied.push(id);
                                }
                            }
                        }
                        Err(ids) => {
                            let short = &commit_sha[..commit_sha.len().min(8)];
                            conflicts.push(RoleCorrectionConflict {
                                role: role.to_string(),
                                scope: "commits",
                                commits: vec![commit_sha.to_string()],
                                detail: format!(
                                    "conflicting post-integration {role} corrections on commit {short} ({}); withdraw all but one with `arc roles {} --after-integration --withdraw-correction <event-id>`",
                                    ids.join(", "),
                                    state.change_id
                                ),
                                correction_event_ids: ids,
                            });
                        }
                    }
                } else {
                    conflicts.push(RoleCorrectionConflict {
                        role: role.to_string(),
                        scope: "change",
                        commits: Vec::new(),
                        detail: format!(
                            "conflicting change-wide post-integration {role} corrections ({}); withdraw all but one with `arc roles {} --after-integration --withdraw-correction <event-id>`",
                            change_ids.join(", "),
                            state.change_id
                        ),
                        correction_event_ids: change_ids,
                    });
                }
            }
        }
    }

    (effective, applied, conflicts)
}

/// Derive effective change-level contribution roles, commit-scoped exceptions,
/// and unresolved conflicts without mutating `state.contribution_roles`.
pub(crate) fn effective_roles_for_change(
    state: &crate::state::ChangeState,
    shipped_commits: Option<&[String]>,
) -> EffectiveContributionRoles {
    let original = state.contribution_roles.clone();
    let mut active_corrections = Vec::new();
    let mut withdrawn_corrections = Vec::new();
    let mut change_layer = Vec::new();
    let mut scoped_layer = Vec::new();

    for entry in &state.role_corrections {
        if entry.is_active() {
            active_corrections.push(entry.event_id.clone());
            match entry.scope {
                crate::model::RoleCorrectionScope::Change => change_layer.push(entry),
                _ => scoped_layer.push(entry),
            }
        } else {
            withdrawn_corrections.push(entry.event_id.clone());
        }
    }

    let mut change_level = std::collections::BTreeMap::new();
    let mut change_conflicted_roles = std::collections::BTreeSet::new();
    let mut conflicts = Vec::new();

    for role in ASSERTABLE_ROLES {
        let base = original.get(role).map(Vec::as_slice).unwrap_or(&[]);
        match apply_correction_layer(base, role, &change_layer) {
            Ok((values, _)) => {
                if !values.is_empty() {
                    change_level.insert(role.to_string(), values);
                }
            }
            Err(ids) => {
                change_conflicted_roles.insert(role.to_string());
                conflicts.push(RoleCorrectionConflict {
                    role: role.to_string(),
                    scope: "change",
                    commits: Vec::new(),
                    detail: format!(
                        "conflicting change-wide post-integration {role} corrections ({}); withdraw all but one with `arc roles {} --after-integration --withdraw-correction <event-id>`",
                        ids.join(", "),
                        state.change_id
                    ),
                    correction_event_ids: ids,
                });
            }
        }
    }

    // Detect commit-level conflicts across all active commit/range corrections.
    let mut scoped_conflicted_commits: std::collections::BTreeSet<(String, String)> =
        std::collections::BTreeSet::new();
    for role in ASSERTABLE_ROLES {
        let mut by_commit: std::collections::BTreeMap<
            &str,
            Vec<&crate::state::RoleCorrectionEntry>,
        > = std::collections::BTreeMap::new();
        for entry in &scoped_layer {
            if !entry.touches_role(role) {
                continue;
            }
            if let Some(commits) = entry.scope.commits() {
                for sha in commits {
                    by_commit.entry(sha.as_str()).or_default().push(entry);
                }
            }
        }
        let base = change_level
            .get(role)
            .or_else(|| original.get(role))
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let mut grouped: std::collections::BTreeMap<Vec<String>, Vec<String>> =
            std::collections::BTreeMap::new();
        for (sha, entries) in by_commit {
            if entries.len() < 2 {
                continue;
            }
            if let Err(ids) = apply_correction_layer(base, role, &entries) {
                scoped_conflicted_commits.insert((role.to_string(), sha.to_string()));
                grouped.entry(ids).or_default().push(sha.to_string());
            }
        }
        for (ids, commits) in grouped {
            let short_list: Vec<&str> =
                commits.iter().map(|sha| &sha[..sha.len().min(8)]).collect();
            conflicts.push(RoleCorrectionConflict {
                role: role.to_string(),
                scope: "commits",
                detail: format!(
                    "conflicting post-integration {role} corrections on {} ({}); withdraw all but one with `arc roles {} --after-integration --withdraw-correction <event-id>`",
                    short_list.join(", "),
                    ids.join(", "),
                    state.change_id
                ),
                commits,
                correction_event_ids: ids,
            });
        }
    }

    // Build commit-scoped exception summaries for each active scoped correction.
    let mut commit_exceptions = Vec::new();
    for entry in &scoped_layer {
        let mut roles = std::collections::BTreeMap::new();
        for role in ASSERTABLE_ROLES {
            if !entry.touches_role(role) {
                continue;
            }
            let base = change_level
                .get(role)
                .or_else(|| original.get(role))
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let values = apply_single_role_correction(base, role, entry);
            roles.insert(role.to_string(), values);
        }
        commit_exceptions.push(ScopedRoleException {
            correction_event_id: entry.event_id.clone(),
            scope: entry.scope.clone(),
            roles,
            reason: entry.reason.clone(),
        });
    }

    // Aggregate effective roles across the change.
    let mut effective = std::collections::BTreeMap::new();
    for role in ASSERTABLE_ROLES {
        let has_scoped = scoped_layer.iter().any(|entry| entry.touches_role(role));
        if !has_scoped {
            if !change_conflicted_roles.contains(role) {
                if let Some(values) = change_level.get(role) {
                    if !values.is_empty() {
                        effective.insert(role.to_string(), values.clone());
                    }
                }
            }
            continue;
        }
        let mut union = Vec::new();
        if let Some(commits) = shipped_commits.filter(|commits| !commits.is_empty()) {
            for sha in commits {
                let (per_commit, _, _) = effective_roles_for_commit(state, sha, &original);
                if let Some(values) = per_commit.get(role) {
                    for value in values {
                        if !union.contains(value) {
                            union.push(value.clone());
                        }
                    }
                }
            }
        } else {
            if !change_conflicted_roles.contains(role) {
                if let Some(values) = change_level.get(role) {
                    for value in values {
                        if !union.contains(value) {
                            union.push(value.clone());
                        }
                    }
                }
            }
            for entry in &scoped_layer {
                if !entry.touches_role(role) {
                    continue;
                }
                let all_conflicted = entry.scope.commits().is_some_and(|commits| {
                    commits.iter().all(|sha| {
                        scoped_conflicted_commits.contains(&(role.to_string(), sha.clone()))
                    })
                });
                if all_conflicted {
                    continue;
                }
                let base = change_level
                    .get(role)
                    .or_else(|| original.get(role))
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                for value in apply_single_role_correction(base, role, entry) {
                    if !union.contains(&value) {
                        union.push(value);
                    }
                }
            }
        }
        if !union.is_empty() {
            effective.insert(role.to_string(), union);
        }
    }

    EffectiveContributionRoles {
        original,
        effective,
        commit_exceptions,
        conflicts,
        active_corrections,
        withdrawn_corrections,
    }
}

/// The trailer block a change projects, and a note for every contribution it
/// cannot attribute.
///
/// A line carries a fresh coordinate or nothing: a placeholder, a session id
/// or an unresolved identity is named in a note, with the value and why, and
/// never written as a coordinate. Pre-integration qualifying `Approved`
/// verdicts covering the current or shipped patchset project `Reviewed-by`;
/// post-integration audits, non-approvals, findings-only verdicts, rejected
/// self-approvals, and debt waivers never project `Reviewed-by`.
pub(crate) fn for_change(
    state: &crate::state::ChangeState,
    review: &ReviewProjection<'_>,
) -> ChangeTrailers {
    for_change_with_shipped(state, review, None)
}

/// Like [`for_change`], using `shipped_commits` when available so
/// post-integration commit-scoped role corrections determine exact change-wide
/// effective coordinates.
pub(crate) fn for_change_with_shipped(
    state: &crate::state::ChangeState,
    review: &ReviewProjection<'_>,
    shipped_commits: Option<&[String]>,
) -> ChangeTrailers {
    let effective_view = (!state.role_corrections.is_empty())
        .then(|| effective_roles_for_change(state, shipped_commits));
    let has_active_corrections = effective_view
        .as_ref()
        .is_some_and(|view| !view.active_corrections.is_empty());
    let role_source = effective_view
        .as_ref()
        .map(|view| &view.effective)
        .unwrap_or(&state.contribution_roles);

    let mut trailers = Vec::new();
    let mut notes = Vec::new();
    for role in CONTRIBUTION_ROLES {
        if role == "Reviewed-by" {
            if let Some(patchset) = review_subject_patchset(state, review.current_head) {
                for verdict in qualifying_approvals(state, patchset, review.policy, review.danger) {
                    match review_identity(state, verdict) {
                        Ok(value) => {
                            let line = format!("{role}: {value}");
                            if !trailers.contains(&line) {
                                trailers.push(line);
                            }
                        }
                        Err(reason) => notes.push(format!(
                            "{}: Reviewed-by omitted for {}; {reason}",
                            verdict.event_id,
                            verdict.effective_author()
                        )),
                    }
                }
            } else if !state.is_closed()
                && review.current_head.is_none()
                && state.latest_patchset().is_some_and(|patchset| {
                    !qualifying_approvals(state, patchset, review.policy, review.danger).is_empty()
                })
            {
                notes.push(format!(
                    "Reviewed-by omitted: change branch {} head is unreadable",
                    state.branch
                ));
            }
            continue;
        }
        if role == "Implemented-by" {
            for patchset in &state.patchsets {
                let subjects = if patchset.contributors.is_empty() {
                    vec![patchset.effective_author()]
                } else {
                    patchset.contributors.iter().map(String::as_str).collect()
                };
                for subject in subjects {
                    match implementation_identity(state, patchset, subject) {
                        Ok(value) => {
                            let line = format!("{role}: {value}");
                            if !trailers.contains(&line) {
                                trailers.push(line);
                            }
                        }
                        Err(reason) => notes.push(format!(
                            "{}: Implemented-by omitted for {subject}; {reason}",
                            patchset.id
                        )),
                    }
                }
            }
        } else if let Some(values) = role_source.get(role) {
            for value in values {
                match crate::coordinate::coordinate_defect(value, None) {
                    None => {
                        let line = format!("{role}: {value}");
                        if !trailers.contains(&line) {
                            trailers.push(line);
                        }
                    }
                    Some(defect) => notes.push(format!(
                        "{role} omitted for {value}; {}: withdraw it with `arc roles {} \
                         --withdraw {}`, and assert the coordinate that did the work where \
                         one is known",
                        defect.reason(),
                        state.change_id,
                        crate::context::shell_quote(&format!("{role}={value}")),
                    )),
                }
            }
        }
    }
    if !state.audit_verdicts.is_empty() {
        notes.push(
            "post-integration audit verdicts stay in the ledger; Reviewed-by is never backfilled into integrated commits"
                .to_string(),
        );
    }

    let (original_roles, commit_exceptions, applied_corrections, conflicts) = if let Some(view) =
        effective_view.filter(|_| has_active_corrections)
    {
        notes.push(format!(
                "post-integration ledger-only role correction(s) active ({}); original pre-integration assertions and integrated commits remain unchanged",
                view.active_corrections.join(", ")
            ));
        for exception in &view.commit_exceptions {
            let summary: Vec<String> = exception
                .roles
                .iter()
                .map(|(role, values)| {
                    if values.is_empty() {
                        format!("{role}: (none)")
                    } else {
                        format!("{role}: {}", values.join(", "))
                    }
                })
                .collect();
            notes.push(format!(
                "commit-scoped role exception {} on {}: {}",
                exception.correction_event_id,
                exception.scope.describe(),
                summary.join("; ")
            ));
        }
        for conflict in &view.conflicts {
            notes.push(conflict.detail.clone());
        }
        (
            Some(view.original),
            view.commit_exceptions,
            view.active_corrections,
            view.conflicts,
        )
    } else {
        (None, Vec::new(), Vec::new(), Vec::new())
    };

    ChangeTrailers {
        schema: "arc-trailers/1",
        commit: None,
        trailers,
        notes,
        original_roles,
        commit_exceptions,
        applied_corrections,
        conflicts,
    }
}

/// Project effective contribution trailers for one exact commit in a change,
/// applying B008 per-commit phase baselines and any post-integration role
/// corrections scoped to that commit or the whole change.
pub(crate) fn for_commit(
    state: &crate::state::ChangeState,
    review: &ReviewProjection<'_>,
    commit_sha: &str,
    baseline_roles: &std::collections::BTreeMap<String, Vec<String>>,
    commit_implementers: Option<&[String]>,
) -> ChangeTrailers {
    let (effective_roles, applied_corrections, conflicts) =
        effective_roles_for_commit(state, commit_sha, baseline_roles);
    let mut trailers = Vec::new();
    let mut notes = Vec::new();

    for role in CONTRIBUTION_ROLES {
        if role == "Reviewed-by" {
            if let Some(patchset) = review_subject_patchset(state, review.current_head) {
                for verdict in qualifying_approvals(state, patchset, review.policy, review.danger) {
                    match review_identity(state, verdict) {
                        Ok(value) => {
                            let line = format!("{role}: {value}");
                            if !trailers.contains(&line) {
                                trailers.push(line);
                            }
                        }
                        Err(reason) => notes.push(format!(
                            "{}: Reviewed-by omitted for {}; {reason}",
                            verdict.event_id,
                            verdict.effective_author()
                        )),
                    }
                }
            }
            continue;
        }
        if role == "Implemented-by" {
            if let Some(impls) = commit_implementers {
                for value in impls {
                    if crate::coordinate::coordinate_defect(value, None).is_none() {
                        let line = format!("{role}: {value}");
                        if !trailers.contains(&line) {
                            trailers.push(line);
                        }
                    }
                }
            } else {
                for patchset in &state.patchsets {
                    let subjects = if patchset.contributors.is_empty() {
                        vec![patchset.effective_author()]
                    } else {
                        patchset.contributors.iter().map(String::as_str).collect()
                    };
                    for subject in subjects {
                        match implementation_identity(state, patchset, subject) {
                            Ok(value) => {
                                let line = format!("{role}: {value}");
                                if !trailers.contains(&line) {
                                    trailers.push(line);
                                }
                            }
                            Err(reason) => notes.push(format!(
                                "{}: Implemented-by omitted for {subject}; {reason}",
                                patchset.id
                            )),
                        }
                    }
                }
            }
        } else if let Some(values) = effective_roles.get(role) {
            for value in values {
                if crate::coordinate::coordinate_defect(value, None).is_none() {
                    let line = format!("{role}: {value}");
                    if !trailers.contains(&line) {
                        trailers.push(line);
                    }
                }
            }
        }
    }

    if !state.audit_verdicts.is_empty() {
        notes.push(
            "post-integration audit verdicts stay in the ledger; Reviewed-by is never backfilled into integrated commits"
                .to_string(),
        );
    }
    let short = &commit_sha[..commit_sha.len().min(8)];
    if !applied_corrections.is_empty() {
        notes.push(format!(
            "post-integration ledger-only role correction(s) applied to commit {short} ({}); original pre-integration assertions and integrated commits remain unchanged",
            applied_corrections.join(", ")
        ));
    }
    for conflict in &conflicts {
        notes.push(conflict.detail.clone());
    }
    let original_roles =
        (!applied_corrections.is_empty() || !conflicts.is_empty()).then(|| baseline_roles.clone());

    ChangeTrailers {
        schema: "arc-trailers/1",
        commit: Some(commit_sha.to_string()),
        trailers,
        notes,
        original_roles,
        commit_exceptions: Vec::new(),
        applied_corrections,
        conflicts,
    }
}

/// The patchset whose pre-integration approvals still cover the current or
/// shipped head, or `None` when the head cannot be resolved or moved past the
/// patchset's `approved_head`.
fn review_subject_patchset<'a>(
    state: &'a crate::state::ChangeState,
    current_head: Option<&str>,
) -> Option<&'a crate::state::Patchset> {
    let patchset = state
        .debt_subject_patchset()
        .or_else(|| state.latest_patchset())?;
    let expected_head = if state.is_closed() {
        current_head.or_else(|| state.closed_head())?
    } else {
        current_head?
    };
    (patchset.approved_head == expected_head).then_some(patchset)
}

/// Pre-integration qualifying `Verdict::Approved` verdicts covering `patchset`
/// in chronological order.
///
/// Only the sole authoritative verdict tip (when it approves `patchset`) and
/// eligible approving verdicts corroborating it qualify. Non-approvals,
/// superseded or contested verdicts, rejected self-approvals, findings-only
/// verdicts under assessed clearance, and post-integration audits never
/// qualify, even when a debt waiver let the change integrate.
fn qualifying_approvals<'a>(
    state: &'a crate::state::ChangeState,
    patchset: &crate::state::Patchset,
    policy: &crate::policy::PolicyFile,
    danger: &crate::status::DangerScope,
) -> Vec<&'a crate::state::VerdictEntry> {
    let tips = state.eligible_verdict_tips();
    let [tip] = tips.as_slice() else {
        return Vec::new();
    };
    if tip.patchset_id != patchset.id || tip.verdict != crate::model::Verdict::Approved {
        return Vec::new();
    }
    if state
        .closure
        .as_ref()
        .is_some_and(|closure| tip.event_id >= closure.event_id)
    {
        return Vec::new();
    }
    let mut included: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
    included.insert(tip.event_id.as_str());
    loop {
        let mut added = false;
        for verdict in &state.verdicts {
            if included.contains(verdict.event_id.as_str())
                || verdict.patchset_id != patchset.id
                || verdict.verdict != crate::model::Verdict::Approved
                || !state.review_eligible(&verdict.event_id, &verdict.origin_replica_id)
                || state
                    .closure
                    .as_ref()
                    .is_some_and(|closure| verdict.event_id >= closure.event_id)
            {
                continue;
            }
            let corroborates = matches!(
                verdict.relation.as_ref(),
                Some(crate::model::VerdictRelation::Corroborates { observed })
                    if observed.iter().any(|id| included.contains(id.as_str()))
            );
            if corroborates {
                included.insert(verdict.event_id.as_str());
                added = true;
            }
        }
        if !added {
            break;
        }
    }
    let production = state
        .debt
        .as_ref()
        .and_then(|debt| debt.production.as_ref());
    let implementers = if policy.policy.forbid_self_approval && danger.dangerous {
        state.authoring_model_values(patchset, production)
    } else {
        Vec::new()
    };
    state
        .verdicts
        .iter()
        .filter(|verdict| included.contains(verdict.event_id.as_str()))
        .filter(|verdict| {
            if policy.policy.forbid_self_approval
                && danger.dangerous
                && crate::approval::self_approval_rejection(
                    patchset,
                    verdict.effective_author(),
                    verdict.author_assumed(),
                    &verdict.judged_models(),
                    &implementers,
                    state.verdict_tiebreak(verdict).is_some(),
                )
                .is_some()
            {
                return false;
            }
            if state.verdict_uses_assessed(verdict, policy.policy.review_clearance)
                && state.verdict_clearance_gap(verdict).is_some()
            {
                return false;
            }
            true
        })
        .collect()
}

/// The coordinate a qualifying approval verdict is credited with, or why none
/// is projected.
fn review_identity(
    state: &crate::state::ChangeState,
    verdict: &crate::state::VerdictEntry,
) -> Result<String, String> {
    use crate::coordinate::Defect;
    let subject = verdict.effective_author();
    if verdict.on_behalf_of.is_none()
        && verdict.actor_source == Some(crate::model::ActorSource::GitFallback)
    {
        return Err(
            "assumed from git config; declare the reviewer with --actor or --on-behalf-of"
                .to_string(),
        );
    }
    let defect = match crate::coordinate::coordinate_defect(subject, verdict.session.as_deref()) {
        None => return Ok(subject.trim().to_string()),
        Some(defect) => defect,
    };
    if let Some((harness, id, Some(model))) = crate::coordinate::session_subject(subject) {
        let coordinate = format!("{harness}:{model}");
        if crate::coordinate::coordinate_defect(&coordinate, Some(id)).is_none()
            && crate::coordinate::coordinate_defect(&coordinate, verdict.session.as_deref())
                .is_none()
        {
            return Ok(coordinate);
        }
    }
    if subject != verdict.actor || defect == Defect::NotAnAddress {
        let reason = match defect {
            Defect::Unreadable => "unresolved reviewer harness and model",
            defect => defect.reason(),
        };
        return Err(match recorded_coordinate(state, subject) {
            Some(suggestion) => format!(
                "{reason}; this change's records by that actor name {suggestion}, a \
                 suggestion to confirm and never projected"
            ),
            None => reason.to_string(),
        });
    }
    coordinate_from_fields(
        verdict.harness.as_deref(),
        verdict.model.as_deref(),
        verdict.session.as_deref(),
    )
    .map_err(|recorder| match defect {
        Defect::Unreadable => recorder,
        defect => format!("{}, and {recorder}", defect.reason()),
    })
}

/// How many recorded contributors of `state` render as the coordinate `value`.
/// Above one, a commit line carrying it cannot say which of them it credits.
pub(crate) fn contributors_at(state: &crate::state::ChangeState, value: &str) -> usize {
    let mut actors = std::collections::BTreeSet::new();
    for patchset in &state.patchsets {
        let subjects = if patchset.contributors.is_empty() {
            vec![patchset.effective_author()]
        } else {
            patchset.contributors.iter().map(String::as_str).collect()
        };
        for subject in subjects {
            if implementation_identity(state, patchset, subject)
                .is_ok_and(|coordinate| same_participant(&coordinate, value))
            {
                actors.insert(subject);
            }
        }
    }
    actors.len()
}

/// The coordinate `subject` is credited with on `patchset`, or why none is.
///
/// A subject that is a fresh coordinate supplies itself. The recorder's
/// harness and model belong only to the recorder's own contribution, and only
/// when the recorder declared who wrote the work: who ran `snapshot` is not
/// proof of who wrote the diff.
fn implementation_identity(
    state: &crate::state::ChangeState,
    patchset: &crate::state::Patchset,
    subject: &str,
) -> Result<String, String> {
    use crate::coordinate::Defect;
    let declared = !patchset.contributors.is_empty()
        || patchset.on_behalf_of.is_some()
        || patchset
            .actor_source
            .is_some_and(crate::model::ActorSource::declared);
    if !declared {
        return Err(undeclared_recorder(patchset));
    }
    if let Some(identity) = patchset
        .inherited_authors
        .iter()
        .find(|identity| identity.actor == subject || identity.effective_actor() == subject)
    {
        if crate::coordinate::is_person(subject)
            && crate::coordinate::coordinate_defect(subject, None).is_none()
        {
            return Ok(subject.trim().to_string());
        }
        if let Some((harness, model)) = identity.harness.as_ref().zip(identity.model.as_ref()) {
            let coordinate = format!("{harness}:{model}");
            if crate::coordinate::coordinate_defect(&coordinate, identity.session.as_deref())
                .is_none()
            {
                return Ok(coordinate);
            }
        }
        return Err("retained author has no established harness and model".to_string());
    }
    let defect = match crate::coordinate::coordinate_defect(subject, patchset.session.as_deref()) {
        None => return Ok(subject.trim().to_string()),
        Some(defect) => defect,
    };
    // A person's own form names a person, whose work no recorder's model
    // describes.
    if subject != patchset.actor || defect == Defect::NotAnAddress {
        let reason = match defect {
            Defect::Unreadable => "unresolved subject harness and model",
            defect => defect.reason(),
        };
        return Err(match recorded_coordinate(state, subject) {
            Some(suggestion) => format!(
                "{reason}; this change's records by that actor name {suggestion}, a \
                 suggestion to confirm and never projected"
            ),
            None => reason.to_string(),
        });
    }
    recorder_coordinate(patchset).map_err(|recorder| match defect {
        Defect::Unreadable => recorder,
        defect => format!("{}, and {recorder}", defect.reason()),
    })
}

/// Why a recorder that declared nobody is credited with nothing, what it
/// recorded, and how to declare the author.
fn undeclared_recorder(patchset: &crate::state::Patchset) -> String {
    use crate::model::ActorSource;
    let source = match patchset.actor_source {
        Some(ActorSource::Derived) => "derived from the harness session",
        Some(ActorSource::GitFallback) => "assumed from git config",
        _ => "recorded without its provenance",
    };
    let recorded = match recorder_coordinate(patchset) {
        Ok(coordinate) => format!("the recorder's model is {coordinate}"),
        Err(reason) => reason,
    };
    format!(
        "undeclared identity ({source}): who ran snapshot is not proof of who wrote the \
         diff; {recorded}; declare the author with `arc snapshot --solo` or `--contributors \
         <actor>`, and before any verdict `arc snapshot --amend {} --contributors <actor>` \
         repairs this patchset",
        patchset.id
    )
}

/// The recorder's `harness:model` when it is a fresh coordinate, or why not.
fn recorder_coordinate(patchset: &crate::state::Patchset) -> Result<String, String> {
    coordinate_from_fields(
        patchset.harness.as_deref(),
        patchset.model.as_deref(),
        patchset.session.as_deref(),
    )
}

/// A `harness:model` coordinate built from recorded event fields when valid,
/// or why not.
fn coordinate_from_fields(
    harness: Option<&str>,
    model: Option<&str>,
    session: Option<&str>,
) -> Result<String, String> {
    use crate::coordinate::{coordinate_defect, is_placeholder, model_defect};
    let harness = harness.unwrap_or_default().trim();
    let model = model.unwrap_or_default().trim();
    let unresolved: Vec<&str> = [("harness", harness), ("model", model)]
        .into_iter()
        .filter(|(_, value)| value.is_empty())
        .map(|(name, _)| name)
        .collect();
    if !unresolved.is_empty() {
        return Err(format!("unresolved {}", unresolved.join(", ")));
    }
    if is_placeholder(harness) {
        return Err(format!(
            "the recorded harness {harness:?} is no fallback: a placeholder is not a coordinate"
        ));
    }
    if let Some(defect) = model_defect(model, session) {
        return Err(format!(
            "the recorded model {model:?} is no fallback: {}",
            defect.reason()
        ));
    }
    let coordinate = format!("{harness}:{model}");
    match coordinate_defect(&coordinate, session) {
        None => Ok(coordinate),
        Some(defect) => Err(format!(
            "the recorded coordinate {coordinate:?} is no fallback: {}",
            defect.reason()
        )),
    }
}

/// The one fresh `harness:model` this change's own records by `actor` name,
/// when they name exactly one.
fn recorded_coordinate(state: &crate::state::ChangeState, actor: &str) -> Option<String> {
    let opening = (
        state.opened_by.as_str(),
        state.opened_harness.as_deref(),
        state.opened_model.as_deref(),
        state.opened_session.as_deref(),
    );
    let patchsets = state.patchsets.iter().map(|patchset| {
        (
            patchset.actor.as_str(),
            patchset.harness.as_deref(),
            patchset.model.as_deref(),
            patchset.session.as_deref(),
        )
    });
    let briefs = state.briefs.iter().map(|brief| {
        (
            brief.actor.as_str(),
            brief.harness.as_deref(),
            brief.model.as_deref(),
            brief.session.as_deref(),
        )
    });
    let coordinates: std::collections::BTreeSet<String> = std::iter::once(opening)
        .chain(patchsets)
        .chain(briefs)
        .filter(|(recorder, ..)| *recorder == actor)
        .filter_map(|(_, harness, model, session)| {
            let coordinate = format!("{}:{}", harness?.trim(), model?.trim());
            crate::coordinate::coordinate_defect(&coordinate, session)
                .is_none()
                .then_some(coordinate)
        })
        .collect();
    match coordinates.len() {
        1 => coordinates.into_iter().next(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REVIEWED: &[u8] = b"feat: x\n\nbody\n\nImplemented-by: a:b#c\nReviewed-by: d:e#f\n";

    /// Appending complete role entries to the final block is the one message
    /// change an approval follows. Rejects an addition read as anything else.
    #[test]
    fn appended_role_entries_are_an_addition() {
        let old: &[u8] = b"feat: x\n\nbody\n\nImplemented-by: a:b#c\n";
        assert!(adds_only_role_entries(old, REVIEWED));
        let both = b"feat: x\n\nbody\n\nImplemented-by: a:b#c\nReviewed-by: d:e#f\nOrchestrated-by: Person <p@example.invalid>\n";
        assert!(adds_only_role_entries(old, both));
        let spelled = b"feat: x\n\nbody\n\nImplemented-by: a:b#c\nreviewed-BY: d:e#f\n";
        assert!(
            adds_only_role_entries(old, spelled),
            "keys match without case"
        );
        let unterminated = b"feat: x\n\nbody\n\nImplemented-by: a:b#c";
        assert!(adds_only_role_entries(
            unterminated,
            b"feat: x\n\nbody\n\nImplemented-by: a:b#c\nReviewed-by: d:e#f"
        ));
    }

    /// A message without a block gains one after a blank line, which is the
    /// only byte besides the entries allowed to differ. Rejects a block
    /// opened without its separator, or with a different one.
    #[test]
    fn a_message_without_a_block_gains_one_after_its_separator() {
        assert!(adds_only_role_entries(
            b"feat: x\n\nbody\n",
            b"feat: x\n\nbody\n\nReviewed-by: d:e#f\n"
        ));
        assert!(adds_only_role_entries(
            b"feat: x\n",
            b"feat: x\n\nReviewed-by: d:e#f\n"
        ));
        assert!(adds_only_role_entries(
            b"feat: x\n\nbody\n\n",
            b"feat: x\n\nbody\n\nReviewed-by: d:e#f\n"
        ));
        assert!(!adds_only_role_entries(
            b"feat: x\n\nbody\n",
            b"feat: x\n\nbody\n\n\nReviewed-by: d:e#f\n"
        ));
        assert!(!adds_only_role_entries(
            b"feat: x\n\nbody\n",
            b"feat: x\n\nbody\n \nReviewed-by: d:e#f\n"
        ));
    }

    /// Every other edit keeps the reset. Rejects a predicate that compares
    /// role values, the block, or the message loosely.
    #[test]
    fn any_other_message_change_is_not_an_addition() {
        let old: &[u8] = b"feat: x\n\nbody\n\nImplemented-by: a:b#c\n";
        let refused: [(&str, &[u8]); 12] = [
            ("unchanged", old),
            (
                "a changed body line",
                b"feat: x\n\nbody!\n\nImplemented-by: a:b#c\nReviewed-by: d:e#f\n",
            ),
            (
                "a non-role trailer",
                b"feat: x\n\nbody\n\nImplemented-by: a:b#c\nSigned-off-by: P <p@example.invalid>\n",
            ),
            (
                "Assisted-by",
                b"feat: x\n\nbody\n\nImplemented-by: a:b#c\nAssisted-by: d:e#f (review)\n",
            ),
            (
                "a replaced role entry",
                b"feat: x\n\nbody\n\nImplemented-by: g:h#i\nReviewed-by: d:e#f\n",
            ),
            (
                "a removed role entry",
                b"feat: x\n\nbody\n\nReviewed-by: d:e#f\n",
            ),
            (
                "a role entry inserted before an existing one",
                b"feat: x\n\nbody\n\nReviewed-by: d:e#f\nImplemented-by: a:b#c\n",
            ),
            (
                "a malformed block",
                b"feat: x\n\nbody\n\nImplemented-by: a:b#c\nReviewed-by: d:e#f\nprose\n",
            ),
            (
                "an entry without a value",
                b"feat: x\n\nbody\n\nImplemented-by: a:b#c\nReviewed-by: \n",
            ),
            (
                "a role entry and a non-role trailer",
                b"feat: x\n\nbody\n\nImplemented-by: a:b#c\nReviewed-by: d:e#f\nX-y: z\n",
            ),
            (
                "a lost final newline",
                b"feat: x\n\nbody\n\nImplemented-by: a:b#c\nReviewed-by: d:e#f",
            ),
            (
                "a role entry as its own paragraph",
                b"feat: x\n\nbody\n\nImplemented-by: a:b#c\n\nReviewed-by: d:e#f\n",
            ),
        ];
        for (case, new) in refused {
            assert!(!adds_only_role_entries(old, new), "{case}");
        }
        assert!(
            !adds_only_role_entries(REVIEWED, old),
            "removing the last entry"
        );
    }

    /// An appended entry may continue on following lines; a continuation
    /// added under an existing entry changes that entry. Rejects reading the
    /// block line by line rather than entry by entry.
    #[test]
    fn continuations_belong_to_the_entry_above_them() {
        let old: &[u8] = b"feat: x\n\nImplemented-by: a:b#c\n";
        assert!(adds_only_role_entries(
            old,
            b"feat: x\n\nImplemented-by: a:b#c\nReviewed-by: Person\n <p@example.invalid>\n"
        ));
        assert!(!adds_only_role_entries(
            old,
            b"feat: x\n\nImplemented-by: a:b#c\n  more\n"
        ));
        assert!(!adds_only_role_entries(
            old,
            b"feat: x\n\nImplemented-by: a:b#c\n  more\nReviewed-by: d:e#f\n"
        ));
        let continued: &[u8] = b"feat: x\n\nImplemented-by: a:b\n #c\n";
        assert!(adds_only_role_entries(
            continued,
            b"feat: x\n\nImplemented-by: a:b\n #c\nReviewed-by: d:e#f\n"
        ));
    }

    /// The comparison is over bytes, so a message in another encoding is
    /// compared exactly. Rejects a UTF-8 round trip, which would equate two
    /// different invalid sequences.
    #[test]
    fn a_message_outside_utf8_is_compared_as_bytes() {
        let old: &[u8] = b"feat: caf\xe9\n\nImplemented-by: Jos\xe9 <j@example.invalid>\n";
        let mut new = old.to_vec();
        new.extend_from_slice(b"Reviewed-by: d:e#f\n");
        assert!(adds_only_role_entries(old, &new));
        let mut other = new.clone();
        other[9] = 0xe8;
        assert!(!adds_only_role_entries(old, &other));
        assert_eq!(
            String::from_utf8_lossy(&new),
            String::from_utf8_lossy(&other),
            "a lossy read could not tell these apart"
        );
    }

    #[test]
    fn implemented_by_reads_every_line_of_the_final_block() {
        let message = b"feat: x\n\nbody\n\nPlanned-by: a:b#c\nimplemented-by:  codex:gpt-6.1-sol#medium \nImplemented-by: Person <p@example.invalid>\n";
        assert_eq!(
            implemented_by(message),
            ["codex:gpt-6.1-sol#medium", "Person <p@example.invalid>"]
        );
        assert!(implemented_by(b"feat: x\n\nImplemented-by: a:b\n\nprose\n").is_empty());
        assert!(implemented_by(b"Implemented-by: a:b").is_empty());
    }

    #[test]
    fn an_effort_never_separates_a_model_from_its_implementer_line() {
        let values = vec![
            "Person <p@example.invalid>".to_string(),
            "codex:gpt-6.1-sol#medium".to_string(),
        ];
        assert_eq!(
            naming_model(&values, "gpt-6.1-sol#xhigh"),
            Some("codex:gpt-6.1-sol#medium")
        );
        assert_eq!(
            naming_model(&values, "gpt-6.1-sol"),
            Some("codex:gpt-6.1-sol#medium")
        );
        assert_eq!(naming_model(&values, "gpt-6.1-terra#medium"), None);
        assert_eq!(naming_model(&values, "#high"), None);
    }

    #[test]
    fn a_role_value_names_a_model_only_as_a_coordinate() {
        assert_eq!(
            coordinate_model("codex:gpt-6.1-sol#medium"),
            Some("gpt-6.1-sol")
        );
        assert_eq!(
            coordinate_model("claude:claude-opus-5-5"),
            Some("claude-opus-5-5")
        );
        assert_eq!(coordinate_model("Person <p@example.invalid>"), None);
        assert_eq!(coordinate_model("not a coordinate"), None);
    }

    fn edited(message: &str, drop: &[&str], append: &[&str]) -> String {
        let drop: Vec<String> = drop.iter().map(|key| key.to_string()).collect();
        let append: Vec<String> = append.iter().map(|line| line.to_string()).collect();
        String::from_utf8(edit(message.as_bytes(), &drop, &append)).unwrap()
    }

    #[test]
    fn one_key_is_dropped_and_the_rest_of_the_block_stays() {
        assert_eq!(
            edited(
                "feat: one\n\nbody\n\nFoo-Session: x\nReviewed-by: Someone <s@example.invalid>\n\
                 Assisted-by: a:b#c\n",
                &["foo-session"],
                &[],
            ),
            "feat: one\n\nbody\n\nReviewed-by: Someone <s@example.invalid>\nAssisted-by: a:b#c\n"
        );
    }

    /// A trailer's value may span lines, and the lines below it say nothing
    /// on their own — they go where the trailer they belong to goes.
    #[test]
    fn a_dropped_trailer_takes_its_continuation_lines_with_it() {
        assert_eq!(
            edited(
                "feat: one\n\nFoo: first\n  and more of it\nBar: second\n",
                &["Foo"],
                &[],
            ),
            "feat: one\n\nBar: second\n"
        );
    }

    #[test]
    fn dropping_a_key_no_trailer_carries_changes_nothing() {
        let message = "feat: one\n\nbody\n\nReviewed-by: Someone\n";
        assert_eq!(edited(message, &["absent"], &[]), message);
    }

    /// Dropping every trailer leaves no empty paragraph behind: the blank
    /// line that opened the block separated it from the body, and there is no
    /// block left to separate.
    #[test]
    fn dropping_the_whole_block_takes_its_blank_line_with_it() {
        assert_eq!(
            edited("feat: one\n\nbody\n\nFoo: x\nFoo: y\n", &["foo"], &[]),
            "feat: one\n\nbody\n"
        );
    }

    #[test]
    fn appending_to_a_message_with_no_block_opens_one() {
        assert_eq!(
            edited("feat: one\n", &[], &["Assisted-by: a:b#c"]),
            "feat: one\n\nAssisted-by: a:b#c\n"
        );
        assert_eq!(
            edited("feat: one\n\nbody\n", &[], &["Assisted-by: a:b#c"]),
            "feat: one\n\nbody\n\nAssisted-by: a:b#c\n"
        );
    }

    /// A subject spelled like a trailer is still the subject. Appending to it
    /// as though it were a block would put the line inside the summary Git
    /// shows in a log.
    #[test]
    fn a_lone_subject_is_never_a_trailer_block() {
        assert_eq!(
            edited("feat: one\n", &["feat"], &[]),
            "feat: one\n",
            "the subject is not a trailer to drop"
        );
    }

    #[test]
    fn appending_a_line_the_block_already_carries_changes_nothing() {
        let message = "feat: one\n\nReviewed-by: Someone\nAssisted-by: a:b#c\n";
        assert_eq!(edited(message, &[], &["Assisted-by: a:b#c"]), message);
    }

    /// A last paragraph holding one line of prose is prose. Appending to it
    /// would put a trailer inside a sentence, and dropping from it would take
    /// a line the writer meant as text.
    #[test]
    fn a_paragraph_that_only_partly_looks_like_a_block_is_not_one() {
        let message = "feat: one\n\nthis paragraph explains why\nFoo: x\n";
        assert_eq!(edited(message, &["foo"], &[]), message);
        assert_eq!(
            edited(message, &[], &["Assisted-by: a:b#c"]),
            "feat: one\n\nthis paragraph explains why\nFoo: x\n\nAssisted-by: a:b#c\n"
        );
    }

    /// A message is not required to be UTF-8, and an edit that decoded one
    /// would change the commit it claims to have only edited the trailers of.
    #[test]
    fn a_message_that_is_not_utf8_travels_through_byte_for_byte() {
        let message = b"f\xe9at: caf\xe9\n\nb\xf8dy\n\nFoo: \xff\xfe\nBar: keep\n";
        assert_eq!(
            edit(message, &["foo".to_string()], &[]),
            b"f\xe9at: caf\xe9\n\nb\xf8dy\n\nBar: keep\n".to_vec()
        );
        assert_eq!(
            edit(message, &[], &["Bar: keep".to_string()]),
            message.to_vec(),
            "a message the edit leaves alone is the message it was given"
        );
    }

    /// Whatever the message says outside the block says it afterwards, blank
    /// lines and trailing whitespace included.
    #[test]
    fn everything_outside_the_block_is_left_as_it_was() {
        assert_eq!(
            edited("feat: one   \n\n\nbody \n\nFoo: x\n\n\n", &["foo"], &[]),
            "feat: one   \n\n\nbody \n\n\n"
        );
        assert_eq!(
            edited("feat: one\n\nFoo: x", &[], &["Bar: y"]),
            "feat: one\n\nFoo: x\nBar: y",
            "a message that ended without a newline still does"
        );
    }

    #[test]
    fn an_empty_message_grows_only_what_is_appended() {
        assert_eq!(edited("", &["foo"], &[]), "");
        assert_eq!(edited("", &[], &["Foo: x"]), "Foo: x");
    }

    const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

    fn parsed(text: &str) -> anyhow::Result<Vec<LineEdit>> {
        parse_edits(text, "edits", None)
    }

    fn edit_of(action: &str, old: &str, new: &str) -> LineEdit {
        parsed(&format!("{SHA}\t{action}\t{old}\t{new}\n"))
            .unwrap()
            .remove(0)
    }

    fn applied(message: &str, edits: &[LineEdit]) -> anyhow::Result<String> {
        let edits: Vec<&LineEdit> = edits.iter().collect();
        Ok(String::from_utf8(edit_lines(message.as_bytes(), &edits)?).unwrap())
    }

    #[test]
    fn quoted_edit_fields_represent_tabs_and_preserve_literal_escapes() {
        let old = "Planned-by:\tcodex:unknown";
        let valid = "Planned-by:\tcodex:gpt-6.1-sol#high";
        let message = format!("feat: one\n\n{old}\n{valid}\n");
        for action in ["drop", "replace"] {
            let new = if action == "drop" {
                ""
            } else {
                "Planned-by:\tR <r@example.invalid>"
            };
            let text = format!(
                "{SHA}\t{action}\t{}\t{}\n",
                serde_json::to_string(old).unwrap(),
                serde_json::to_string(new).unwrap()
            );
            let edits = parsed(&text).unwrap();
            assert_eq!(edits[0].old, old);
            assert_eq!(edits[0].new, new);
            let result = applied(&message, &edits).unwrap();
            assert!(!result.contains(old));
            assert!(result.contains(valid));
            if action == "replace" {
                assert!(result.contains(new));
            }
        }
        for line in [r"Example: literal\t", r#"Example: a "quote" and \slash"#] {
            let quoted = serde_json::to_string(line).unwrap();
            assert_eq!(
                parsed(&format!("{SHA}\tdrop\t{quoted}\n")).unwrap()[0].old,
                line
            );
            assert_eq!(
                parsed(&format!("{SHA}\tdrop\t{line}\n")).unwrap()[0].old,
                line
            );
        }
    }

    #[test]
    fn quoted_fields_refuse_invalid_json_and_multiline_trailer_text() {
        for field in [
            r#""Planned-by: bad\q""#,
            r#""A: x\nB: y""#,
            r#""A: x\rB: y""#,
        ] {
            for row in [
                format!("{SHA}\tdrop\t{field}\n"),
                format!("{SHA}\treplace\tA: x\t{field}\n"),
            ] {
                let error = parsed(&row).unwrap_err();
                assert!(error.to_string().contains("edits:1"), "{error}");
            }
        }
    }

    #[test]
    fn an_edit_names_one_line_of_one_commit_and_keeps_its_place() {
        let message = "feat: one\n\nbody\n\nPlanned-by: codex:unknown\nReviewed-by: R <r@example.invalid>\nPlanned-by: codex:gpt-6\n";
        assert_eq!(
            applied(
                message,
                &[edit_of(
                    "replace",
                    "Planned-by: codex:unknown",
                    "Planned-by: codex:gpt-6.1#high"
                )]
            )
            .unwrap(),
            "feat: one\n\nbody\n\nPlanned-by: codex:gpt-6.1#high\nReviewed-by: R <r@example.invalid>\nPlanned-by: codex:gpt-6\n"
        );
        assert_eq!(
            applied(message, &[edit_of("drop", "Planned-by: codex:unknown", "")]).unwrap(),
            "feat: one\n\nbody\n\nReviewed-by: R <r@example.invalid>\nPlanned-by: codex:gpt-6\n"
        );
    }

    #[test]
    fn dropping_the_only_trailer_leaves_no_empty_paragraph() {
        assert_eq!(
            applied(
                "feat: one\n\nPlanned-by: codex:unknown\n",
                &[edit_of("drop", "Planned-by: codex:unknown", "")]
            )
            .unwrap(),
            "feat: one\n"
        );
    }

    #[test]
    fn a_line_must_match_after_trimming_and_occur_once_as_a_whole_line() {
        let message = "feat: one\n\nPlanned-by: codex:unknown  \nPlanned-by: codex:unknown-too\n";
        assert!(applied(message, &[edit_of("drop", "Planned-by: codex:unknown", "")]).is_ok());
        let error = applied(message, &[edit_of("drop", "Planned-by: codex:unk", "")]).unwrap_err();
        assert!(error.to_string().contains("edits:1"), "{error}");
        let twice = "feat: one\n\nA: x\nA: x\n";
        let error = applied(twice, &[edit_of("drop", "A: x", "")]).unwrap_err();
        assert!(error.to_string().contains("2 times"), "{error}");
    }

    #[test]
    fn a_value_continuing_below_its_line_is_refused() {
        let error = applied(
            "feat: one\n\nFoo: first\n  and more of it\nBar: second\n",
            &[edit_of("drop", "Foo: first", "")],
        )
        .unwrap_err();
        assert!(error.to_string().contains("continues"), "{error}");
    }

    #[test]
    fn a_message_with_no_trailer_block_has_nothing_to_edit() {
        let error = applied(
            "feat: one\n\njust a body\n",
            &[edit_of("drop", "Planned-by: codex:unknown", "")],
        )
        .unwrap_err();
        assert!(error.to_string().contains("no trailer block"), "{error}");
    }

    #[test]
    fn two_edits_cannot_name_one_line() {
        let edits = [
            edit_of("drop", "A: x", ""),
            edit_of("replace", "A: x", "A: y"),
        ];
        assert!(applied("feat: one\n\nA: x\nB: z\n", &edits).is_err());
    }

    #[test]
    fn the_file_is_read_by_the_fields_and_never_by_position_alone() {
        assert!(parsed("").unwrap().is_empty());
        assert!(parsed("# arc-trailer-edits/1\n\n  \n# a note\n")
            .unwrap()
            .is_empty());
        let upper = SHA.to_ascii_uppercase();
        let edits = parsed(&format!("{upper}\tdrop\tA: x\r\n")).unwrap();
        assert_eq!(edits[0].commit, SHA, "a sha is kept in lower case");
        assert_eq!(edits[0].origin, "edits:1");
        let wide = "a".repeat(64);
        assert!(parsed(&format!("{wide}\tdrop\tA: x\t\n")).is_ok());
        for bad in [
            format!("{SHA}\tdrop\n"),
            format!("{SHA}\tdrop\tA: x\t\textra\n"),
            format!("{}\tdrop\tA: x\t\n", &SHA[..39]),
            format!("{SHA}\tkeep\tA: x\t\n"),
            format!("{SHA}\tdrop\tnot a trailer\t\n"),
            format!("{SHA}\tdrop\tA: x\tB: y\n"),
            format!("{SHA}\treplace\tA: x\t\n"),
            format!("{SHA}\treplace\tA: x\tprose\n"),
            "# arc-trailer-edits/2\n".to_string(),
        ] {
            assert!(parsed(&bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_replacement_on_a_role_key_is_a_fresh_coordinate() {
        for key in [
            "Planned-by",
            "implemented-by",
            "Reviewed-by",
            "Orchestrated-by",
        ] {
            for bad in ["codex:unknown", "codex", "Name <name>", "?:model"] {
                let line = format!("{SHA}\treplace\t{key}: codex:x\t{key}: {bad}\n");
                assert!(parsed(&line).is_err(), "{line:?}");
            }
            let line = format!("{SHA}\treplace\t{key}: codex:x\t{key}: codex:gpt-6.1#high\n");
            assert!(parsed(&line).is_ok(), "{line:?}");
        }
        // Other keys are not judged, and an Assisted-by value is judged
        // without the role in brackets.
        assert!(parsed(&format!("{SHA}\treplace\tA: x\tSigned-off-by: nobody\n")).is_ok());
        assert!(parsed(&format!(
            "{SHA}\treplace\tAssisted-by: a:b\tAssisted-by: codex:gpt-6 (review)\n"
        ))
        .is_ok());
        assert!(parsed(&format!(
            "{SHA}\treplace\tAssisted-by: a:b\tAssisted-by: codex:unknown (review)\n"
        ))
        .is_err());
        assert!(parsed(&format!(
            "{SHA}\treplace\tAssisted-by: a:b\tAssisted-by: codex:unknown\n"
        ))
        .is_err());
    }

    #[test]
    fn single_participant_check_reports_solo_planner_and_unaccompanied_orchestrator() {
        let solo_plan =
            b"feat: solo\n\nPlanned-by: claude:opus#high\nImplemented-by: claude:opus#high\n";
        let issues = check_contribution(solo_plan);
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert_eq!(issues[0].kind, "single-participant");
        assert_eq!(issues[0].key, "Planned-by");
        assert_eq!(issues[0].value, "claude:opus#high");

        let solo_orch =
            b"feat: solo\n\nImplemented-by: claude:opus#high\nOrchestrated-by: claude:opus#high\n";
        let issues = check_contribution(solo_orch);
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert_eq!(issues[0].kind, "single-participant");
        assert_eq!(issues[0].key, "Orchestrated-by");

        let bare_orch = b"feat: bare\n\nOrchestrated-by: claude:opus#high\n";
        let issues = check_contribution(bare_orch);
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert_eq!(issues[0].kind, "single-participant");
        assert_eq!(issues[0].key, "Orchestrated-by");

        let bare_plan = b"feat: bare\n\nPlanned-by: claude:opus#high\n";
        assert!(check_contribution(bare_plan).is_empty());

        // Two harness coordinates running the same model are two participants.
        let two_harnesses = b"feat: pair\n\nPlanned-by: claude:opus#high\nImplemented-by: codex:opus#high\nOrchestrated-by: claude:opus#high\n";
        assert!(check_contribution(two_harnesses).is_empty());

        // A lead who also implemented alongside another implementer is valid.
        let co_implemented = b"feat: pair\n\nPlanned-by: claude:opus#high\nImplemented-by: claude:opus#high\nImplemented-by: codex:gpt-6.1-sol#high\nOrchestrated-by: claude:opus#high\n";
        assert!(check_contribution(co_implemented).is_empty());

        // Human email matching is case-insensitive.
        let solo_human = b"feat: human\n\nPlanned-by: Ada <Ada@example.invalid>\nImplemented-by: Ada <ada@example.invalid>\n";
        let issues = check_contribution(solo_human);
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert_eq!(issues[0].kind, "single-participant");

        // Invalid values keep their malformed/placeholder kind without double-reporting.
        let bad = b"feat: bad\n\nPlanned-by: codex:unknown\nImplemented-by: codex:unknown\n";
        let issues = check_contribution(bad);
        assert!(issues.iter().all(|issue| issue.kind == "placeholder"));
    }

    #[test]
    fn applicable_for_commit_withholds_implementer_that_would_invalidate_existing_planner() {
        let planned_only = b"feat: planned\n\nPlanned-by: codex:worker#medium\n";
        assert!(check_contribution(planned_only).is_empty());

        // Appending Implemented-by for the sole existing Planned-by participant
        // would introduce a single-participant violation on Planned-by, so it is
        // withheld while unrelated safe lines (like Reviewed-by) still apply.
        let solo_projected = vec![
            "Implemented-by: codex:worker#medium".to_string(),
            "Reviewed-by: claude:reviewer#high".to_string(),
        ];
        let kept = applicable_for_commit(planned_only, &solo_projected, &[]);
        assert_eq!(kept, vec!["Reviewed-by: claude:reviewer#high".to_string()]);
        let rewritten = edit(planned_only, &[], &kept);
        assert!(!introduces_single_participant_issue(
            planned_only,
            &rewritten
        ));
        assert!(check_contribution(&rewritten).is_empty());

        // When a second distinct Implemented-by is also projected, the combined
        // block has two implementers, so existing Planned-by stays clean and both
        // Implemented-by lines apply.
        let multi_projected = vec![
            "Implemented-by: codex:worker#medium".to_string(),
            "Implemented-by: claude:other#high".to_string(),
        ];
        let kept_multi = applicable_for_commit(planned_only, &multi_projected, &[]);
        assert_eq!(kept_multi, multi_projected);
        let rewritten_multi = edit(planned_only, &[], &kept_multi);
        assert!(!introduces_single_participant_issue(
            planned_only,
            &rewritten_multi
        ));
        assert!(check_contribution(&rewritten_multi).is_empty());
    }

    #[test]
    fn post_integration_effective_roles_mixed_effort_narrowing_and_conflicts() {
        let c1 = "1".repeat(40);
        let c2 = "2".repeat(40);
        let c3 = "3".repeat(40);
        let c4 = "4".repeat(40);
        let original = std::collections::BTreeMap::from([
            (
                "Planned-by".to_string(),
                vec!["claude:claude-opus-5-5#xhigh".to_string()],
            ),
            (
                "Orchestrated-by".to_string(),
                vec!["claude:claude-opus-5-5#xhigh".to_string()],
            ),
        ]);
        let make_entry =
            |id: &str,
             scope: crate::model::RoleCorrectionScope,
             asserted: std::collections::BTreeMap<String, Vec<String>>,
             withdrawn: std::collections::BTreeMap<String, Vec<String>>| {
                crate::state::RoleCorrectionEntry {
                    event_id: id.into(),
                    created_at: chrono::Utc::now(),
                    actor: "lead".into(),
                    on_behalf_of: None,
                    harness: Some("claude".into()),
                    model: Some("claude-opus-5-5".into()),
                    session: None,
                    origin_replica_id: "repo-1".into(),
                    scope,
                    asserted,
                    withdrawn,
                    reason: Some("effort exception".into()),
                    withdrawal: None,
                }
            };

        let events: Vec<crate::model::Event> = vec![
            serde_json::from_value(serde_json::json!({
                "schema_version": crate::model::SCHEMA_VERSION,
                "event_id": "01",
                "change_id": "chg-1",
                "repository_id": "repo-1",
                "actor": "lead",
                "created_at": chrono::Utc::now(),
                "event_type": "change-opened",
                "slug": "chg",
                "title": "chg",
                "profile": "local",
                "target_branch": "master",
                "branch": "arc/chg",
                "base": "0".repeat(40),
                "blocked_by": [],
                "tags": []
            }))
            .unwrap(),
            serde_json::from_value(serde_json::json!({
                "schema_version": crate::model::SCHEMA_VERSION,
                "event_id": "02",
                "change_id": "chg-1",
                "repository_id": "repo-1",
                "actor": "lead",
                "created_at": chrono::Utc::now(),
                "event_type": "change-roles-asserted",
                "asserted": original,
                "withdrawn": {}
            }))
            .unwrap(),
        ];
        let mut state = crate::state::reduce(&events).unwrap();

        // Range exception on c2..c4 (c3, c4) drops #xhigh while c1, c2 keep #xhigh.
        state.role_corrections.push(make_entry(
            "corr-1",
            crate::model::RoleCorrectionScope::Range {
                base: c2.clone(),
                head: c4.clone(),
                commits: vec![c3.clone(), c4.clone()],
            },
            std::collections::BTreeMap::from([
                (
                    "Planned-by".to_string(),
                    vec!["claude:claude-opus-5-5".to_string()],
                ),
                (
                    "Orchestrated-by".to_string(),
                    vec!["claude:claude-opus-5-5".to_string()],
                ),
            ]),
            std::collections::BTreeMap::new(),
        ));

        let (eff_c1, applied_c1, conf_c1) = effective_roles_for_commit(&state, &c1, &original);
        assert_eq!(eff_c1, original);
        assert!(applied_c1.is_empty());
        assert!(conf_c1.is_empty());

        let (eff_c3, applied_c3, conf_c3) = effective_roles_for_commit(&state, &c3, &original);
        assert_eq!(
            eff_c3.get("Planned-by"),
            Some(&vec!["claude:claude-opus-5-5".to_string()])
        );
        assert_eq!(
            eff_c3.get("Orchestrated-by"),
            Some(&vec!["claude:claude-opus-5-5".to_string()])
        );
        assert_eq!(applied_c3, vec!["corr-1".to_string()]);
        assert!(conf_c3.is_empty());

        let shipped = vec![c1.clone(), c2.clone(), c3.clone(), c4.clone()];
        let change_eff = effective_roles_for_change(&state, Some(&shipped));
        assert_eq!(change_eff.original, original);
        assert_eq!(
            change_eff.effective.get("Planned-by"),
            Some(&vec![
                "claude:claude-opus-5-5#xhigh".to_string(),
                "claude:claude-opus-5-5".to_string(),
            ])
        );
        assert_eq!(change_eff.commit_exceptions.len(), 1);
        assert!(change_eff.conflicts.is_empty());

        // Concurrent conflicting correction on c3 surfaces an explicit conflict
        // and withholds guessing a winner on c3.
        state.role_corrections.push(make_entry(
            "corr-2",
            crate::model::RoleCorrectionScope::Commits {
                commits: vec![c3.clone()],
            },
            std::collections::BTreeMap::from([(
                "Planned-by".to_string(),
                vec!["codex:other#high".to_string()],
            )]),
            std::collections::BTreeMap::new(),
        ));
        let (eff_c3_conf, _, conf_c3_conf) = effective_roles_for_commit(&state, &c3, &original);
        assert!(!eff_c3_conf.contains_key("Planned-by"));
        assert_eq!(conf_c3_conf.len(), 1);
        assert_eq!(conf_c3_conf[0].role, "Planned-by");
        assert_eq!(
            conf_c3_conf[0].correction_event_ids,
            vec!["corr-1".to_string(), "corr-2".to_string()]
        );
        let change_conf = effective_roles_for_change(&state, Some(&shipped));
        assert_eq!(change_conf.conflicts.len(), 1);
    }
}
