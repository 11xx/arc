//! Scaffold templates for briefs and journal artifacts. A repo-local
//! `.arc/templates/<name>.md` always wins over the compiled-in defaults, so
//! projects can teach their own conventions without forking the binary.

use super::Ctx;
use crate::gitio;
use crate::model::SiblingsMode;
use anyhow::{bail, Context, Result};
use serde::Deserialize;

/// Built-in brief scaffolds. They encode the delegation-canon fences and the
/// sandbox facts an arc-driving executor must respect.
const SCAFFOLD_SOL_LOW: &str = include_str!("scaffolds/sol-low.md");
const SCAFFOLD_SOL_HIGH: &str = include_str!("scaffolds/sol-high.md");
const SCAFFOLD_REVIEWER: &str = include_str!("scaffolds/reviewer.md");
const SCAFFOLD_BOUNDED: &str = include_str!("scaffolds/bounded.md");
/// Built-in journal scaffolds. They seed the discussion conventions (position
/// headings, stance lines, resolution vocabulary) and feedback report shape at
/// artifact birth.
const SCAFFOLD_DISCUSSION: &str = include_str!("scaffolds/discussion.md");
const SCAFFOLD_FEEDBACK: &str = include_str!("scaffolds/feedback.md");

/// Metadata declared in optional leading `+++`-delimited TOML front-matter.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ScaffoldMeta {
    #[serde(default)]
    pub required: Vec<String>,
    #[serde(default)]
    pub siblings: Option<SiblingsMode>,
}

/// A resolved scaffold template split into its parsed front-matter metadata
/// and its rendered template body (with front-matter removed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedScaffold {
    pub meta: ScaffoldMeta,
    pub body: String,
}

/// Resolve a scaffold template: a repo-local `.arc/templates/<name>.md` wins,
/// otherwise a compiled-in default (`sol-low`, `sol-high`, `reviewer`,
/// `bounded`, `discussion`, `feedback`).
pub(crate) fn resolve(ctx: &Ctx, name: &str) -> Result<String> {
    resolve_in(Some(&ctx.cwd), name)
}

/// [`resolve`] with an optional target directory for repo-local template
/// lookup, so a cross-project write honors the target project's
/// `.arc/templates/<name>.md` when its checkout is reachable and otherwise uses
/// only compiled-in defaults — never falling back to the caller's checkout.
pub(crate) fn resolve_in(dir: Option<&std::path::Path>, name: &str) -> Result<String> {
    if let Some(dir) = dir.filter(|path| path.is_dir()) {
        let repo_template = gitio::toplevel(dir).ok().map(|top| {
            top.join(".arc")
                .join("templates")
                .join(format!("{name}.md"))
        });
        if let Some(path) = repo_template {
            if path.is_file() {
                return std::fs::read_to_string(&path)
                    .with_context(|| format!("cannot read scaffold {}", path.display()));
            }
        }
    }
    match name {
        "sol-low" => Ok(SCAFFOLD_SOL_LOW.to_string()),
        "sol-high" => Ok(SCAFFOLD_SOL_HIGH.to_string()),
        "reviewer" => Ok(SCAFFOLD_REVIEWER.to_string()),
        "bounded" => Ok(SCAFFOLD_BOUNDED.to_string()),
        "discussion" => Ok(SCAFFOLD_DISCUSSION.to_string()),
        "feedback" => Ok(SCAFFOLD_FEEDBACK.to_string()),
        other => bail!(
            "unknown scaffold {other:?}; provide .arc/templates/{other}.md or use \
             a built-in (sol-low, sol-high, reviewer, bounded, discussion, feedback)"
        ),
    }
}

/// Every compiled-in scaffold, with the one line each exists to serve.
pub(crate) const BUILT_IN: [(&str, &str); 6] = [
    ("sol-low", "brief: a fully specified executor task"),
    (
        "sol-high",
        "brief: a task needing judgment inside stated bounds",
    ),
    (
        "reviewer",
        "brief: an adversarial review with named pressure points",
    ),
    (
        "bounded",
        "brief: bounded-plan slice with required sections and checked siblings",
    ),
    (
        "discussion",
        "journal: position headings, stance lines, resolution",
    ),
    (
        "feedback",
        "journal: tool friction report shape (tool, commands, expected/actual, cost)",
    ),
];

/// The scaffold a kind prepends when the caller names none.
pub(crate) fn default_for_kind(kind: &str) -> Option<&'static str> {
    match kind {
        "discussion" => Some("discussion"),
        "feedback" => Some("feedback"),
        _ => None,
    }
}

/// Names resolvable here: the built-ins, plus any `.arc/templates/<name>.md`,
/// with a repo template shadowing a built-in of the same name.
pub(crate) fn available(ctx: &Ctx) -> Vec<(String, bool)> {
    let mut names: Vec<(String, bool)> = BUILT_IN
        .iter()
        .map(|(name, _)| ((*name).to_string(), false))
        .collect();
    let dir = gitio::toplevel(&ctx.cwd)
        .ok()
        .map(|top| top.join(".arc").join("templates"));
    let Some(dir) = dir else {
        return names;
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return names;
    };
    let mut local: Vec<String> = entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .strip_suffix(".md")
                .map(str::to_string)
        })
        .collect();
    local.sort();
    for name in local {
        match names.iter_mut().find(|(known, _)| *known == name) {
            // A repo template of a built-in's name wins, and saying so is the
            // point: the body under that name is not the one documented here.
            Some(entry) => entry.1 = true,
            None => names.push((name, true)),
        }
    }
    names
}

/// The line a scaffold template marks its body's place with.
const BODY_SLOT: &str = "{{body}}";

/// The delimiter line opening and closing optional TOML front-matter.
const FRONTMATTER_DELIM: &str = "+++";

fn strip_eol(line: &str) -> &str {
    let line = line.strip_suffix('\n').unwrap_or(line);
    line.strip_suffix('\r').unwrap_or(line)
}

/// Split optional leading `+++`-delimited TOML front-matter from the template
/// body. Returns `Ok(None)` when the template does not begin with a `+++` line;
/// returns `Err` when a leading `+++` is unclosed. When present, the closing
/// `+++` line and at most one immediately following blank line are removed from
/// the body slice.
fn split_frontmatter(raw: &str) -> Result<Option<(&str, &str)>> {
    let mut lines = raw.split_inclusive('\n');
    let Some(first) = lines.next() else {
        return Ok(None);
    };
    if strip_eol(first) != FRONTMATTER_DELIM {
        return Ok(None);
    }
    let toml_start = first.len();
    let mut offset = toml_start;
    for line in lines {
        if strip_eol(line) == FRONTMATTER_DELIM {
            let toml_end = offset;
            let rest = &raw[offset + line.len()..];
            let body = rest
                .strip_prefix("\r\n")
                .or_else(|| rest.strip_prefix('\n'))
                .unwrap_or(rest);
            return Ok(Some((&raw[toml_start..toml_end], body)));
        }
        offset += line.len();
    }
    bail!("unclosed scaffold front-matter: missing closing `+++` line")
}

/// Parse optional leading `+++`-delimited TOML front-matter from a scaffold
/// template. Templates without a leading `+++` line return default metadata and
/// the full text unchanged.
pub(crate) fn parse(raw: &str) -> Result<ParsedScaffold> {
    let Some((toml_block, body)) = split_frontmatter(raw)? else {
        return Ok(ParsedScaffold {
            meta: ScaffoldMeta::default(),
            body: raw.to_string(),
        });
    };
    let meta: ScaffoldMeta =
        toml::from_str(toml_block).context("invalid scaffold TOML front-matter")?;
    for entry in &meta.required {
        if entry.trim().is_empty() {
            bail!("scaffold front-matter `required` entries cannot be empty or whitespace-only");
        }
    }
    Ok(ParsedScaffold {
        meta,
        body: body.to_string(),
    })
}

#[derive(Clone, Copy)]
struct Fence {
    ch: u8,
    len: usize,
}

fn parse_fence_open(line: &str) -> Option<Fence> {
    let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
    if leading_spaces > 3 {
        return None;
    }
    let rest = &line.as_bytes()[leading_spaces..];
    let first = *rest.first()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let len = rest.iter().take_while(|&&b| b == first).count();
    if len < 3 {
        return None;
    }
    // Backtick fences cannot carry backticks in their info string.
    if first == b'`' && rest[len..].contains(&b'`') {
        return None;
    }
    Some(Fence { ch: first, len })
}

fn is_fence_close(line: &str, fence: Fence) -> bool {
    let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
    if leading_spaces > 3 {
        return false;
    }
    let rest = &line.as_bytes()[leading_spaces..];
    let len = rest.iter().take_while(|&&b| b == fence.ch).count();
    if len < fence.len {
        return false;
    }
    rest[len..].iter().all(|b| b.is_ascii_whitespace())
}

/// Recognize a Markdown ATX heading (`#`..`######` followed by ASCII whitespace
/// and non-empty text), stripping optional trailing whitespace and closing `#`
/// sequences preceded by whitespace.
fn parse_atx_heading(line: &str) -> Option<&str> {
    let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
    if leading_spaces > 3 {
        return None;
    }
    let rest = &line[leading_spaces..];
    let hashes = rest.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let after_hashes = &rest[hashes..];
    if !after_hashes
        .as_bytes()
        .first()
        .is_some_and(|b| b.is_ascii_whitespace())
    {
        return None;
    }
    let mut text = after_hashes.trim();
    let without_hashes = text.trim_end_matches('#');
    if without_hashes.is_empty() {
        return None;
    }
    if without_hashes.len() < text.len()
        && without_hashes
            .as_bytes()
            .last()
            .is_some_and(|b| b.is_ascii_whitespace())
    {
        text = without_hashes.trim_end();
    }
    if text.is_empty() {
        return None;
    }
    Some(text)
}

/// Report whether `line` has non-whitespace text outside HTML comments,
/// updating `in_comment` across single-line and multi-line `<!-- ... -->`
/// regions.
fn line_has_substantive_content(mut rest: &str, in_comment: &mut bool) -> bool {
    let mut has_content = false;
    while !rest.is_empty() {
        if *in_comment {
            match rest.find("-->") {
                Some(end) => {
                    *in_comment = false;
                    rest = &rest[end + 3..];
                }
                None => break,
            }
        } else {
            match rest.find("<!--") {
                Some(start) => {
                    if !rest[..start].trim().is_empty() {
                        has_content = true;
                    }
                    *in_comment = true;
                    rest = &rest[start + 4..];
                }
                None => {
                    if !rest.trim().is_empty() {
                        has_content = true;
                    }
                    break;
                }
            }
        }
    }
    has_content
}

/// Verify that `body` supplies every heading named in `required` (matched
/// case-insensitively against ATX headings outside fenced code blocks) and that
/// each matched heading has at least one substantive non-whitespace line
/// outside HTML comments before the next ATX heading at any level or EOF.
pub(crate) fn validate_required_sections(body: &str, required: &[String]) -> Result<()> {
    if required.is_empty() {
        return Ok(());
    }
    let required_lower: Vec<String> = required.iter().map(|s| s.trim().to_lowercase()).collect();
    let mut seen = vec![false; required.len()];
    let mut substantive = vec![false; required.len()];
    let mut active_indices: Vec<usize> = Vec::new();
    let mut active_fence: Option<Fence> = None;
    let mut in_html_comment = false;

    for line in body.lines() {
        if let Some(fence) = active_fence {
            if is_fence_close(line, fence) {
                active_fence = None;
            } else if !line.trim().is_empty() {
                for &idx in &active_indices {
                    substantive[idx] = true;
                }
            }
            continue;
        }
        if in_html_comment {
            if line_has_substantive_content(line, &mut in_html_comment) {
                for &idx in &active_indices {
                    substantive[idx] = true;
                }
            }
            continue;
        }
        if let Some(fence) = parse_fence_open(line) {
            active_fence = Some(fence);
            continue;
        }
        if let Some(heading) = parse_atx_heading(line) {
            let lower = heading.to_lowercase();
            active_indices.clear();
            for (idx, req) in required_lower.iter().enumerate() {
                if *req == lower {
                    seen[idx] = true;
                    active_indices.push(idx);
                }
            }
            continue;
        }
        if line_has_substantive_content(line, &mut in_html_comment) {
            for &idx in &active_indices {
                substantive[idx] = true;
            }
        }
    }

    let mut problems = Vec::new();
    for (idx, name) in required.iter().enumerate() {
        if !seen[idx] {
            problems.push(name.clone());
        } else if !substantive[idx] {
            problems.push(format!("{name} (empty)"));
        }
    }
    if !problems.is_empty() {
        bail!("missing required section(s): {}", problems.join(", "));
    }
    Ok(())
}

/// A body recorded through a scaffold template. Any leading `+++` TOML
/// front-matter is stripped before rendering. The body takes the place of
/// the template's first `{{body}}` line, so a template can keep sections below
/// it; a template without one is [`prepended`]. A scaffold with no body
/// records the template alone, its slot line and the blank line after it
/// dropped.
pub(crate) fn filled(template: &str, body: &str) -> String {
    let template = match split_frontmatter(template) {
        Ok(Some((_, body_part))) => body_part,
        _ => template,
    };
    let Some((before, after)) = split_at_slot(template) else {
        return prepended(template, body);
    };
    let mut out = before.to_string();
    if body.is_empty() {
        let after = match after.strip_prefix('\n') {
            Some(rest) if before.ends_with("\n\n") => rest,
            _ => after,
        };
        out.push_str(after);
    } else {
        out.push_str(body);
        if !body.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(after);
    }
    out
}

/// The template on either side of its first slot line, that line excluded.
fn split_at_slot(template: &str) -> Option<(&str, &str)> {
    let mut start = 0;
    for line in template.split_inclusive('\n') {
        if line.trim() == BODY_SLOT {
            return Some((&template[..start], &template[start + line.len()..]));
        }
        start += line.len();
    }
    None
}

/// Prepend a template to a body, mirroring the brief semantics: the template
/// comes first (newline-terminated), a blank line separates it from the body,
/// and an empty body records the template alone. An empty template yields the
/// body verbatim.
pub(crate) fn prepended(template: &str, body: &str) -> String {
    if template.is_empty() {
        return body.to_string();
    }
    let mut out = template.to_string();
    if !out.ends_with('\n') {
        out.push('\n');
    }
    if !body.is_empty() {
        out.push('\n');
        out.push_str(body);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{
        filled, parse, parse_atx_heading, validate_required_sections, ScaffoldMeta,
        SCAFFOLD_BOUNDED, SCAFFOLD_DISCUSSION, SCAFFOLD_FEEDBACK, SCAFFOLD_REVIEWER,
        SCAFFOLD_SOL_HIGH, SCAFFOLD_SOL_LOW,
    };
    use crate::model::SiblingsMode;

    const TEMPLATE: &str = "> rules\n\n## The question\n\n{{body}}\n\n## Positions\n";

    #[test]
    fn the_body_takes_the_place_of_the_slot_line() {
        assert_eq!(
            filled(TEMPLATE, "why?\n"),
            "> rules\n\n## The question\n\nwhy?\n\n## Positions\n"
        );
        assert_eq!(
            filled(TEMPLATE, "why?"),
            "> rules\n\n## The question\n\nwhy?\n\n## Positions\n"
        );
    }

    #[test]
    fn an_empty_body_drops_the_slot_line_and_its_blank_line() {
        assert_eq!(
            filled(TEMPLATE, ""),
            "> rules\n\n## The question\n\n## Positions\n"
        );
    }

    #[test]
    fn a_template_without_a_slot_comes_ahead_of_the_body() {
        assert_eq!(filled("> rules", "why?\n"), "> rules\n\nwhy?\n");
        assert_eq!(filled("> rules\n", ""), "> rules\n");
        assert_eq!(filled("", "why?\n"), "why?\n");
    }

    #[test]
    fn parse_extracts_toml_frontmatter_and_strips_optional_blank_line() {
        let raw = "+++\nrequired = [\"Ledger\", \"Scope\"]\nsiblings = \"enforce\"\n+++\n\n> guidance\n\n{{body}}\n";
        let parsed = parse(raw).unwrap();
        assert_eq!(
            parsed.meta,
            ScaffoldMeta {
                required: vec!["Ledger".to_string(), "Scope".to_string()],
                siblings: Some(SiblingsMode::Enforce),
            }
        );
        assert_eq!(parsed.body, "> guidance\n\n{{body}}\n");

        let crlf =
            "+++\r\nrequired = [\"Scope\"]\r\nsiblings = \"advisory\"\r\n+++\r\n\r\n> guidance\r\n";
        let parsed_crlf = parse(crlf).unwrap();
        assert_eq!(
            parsed_crlf.meta,
            ScaffoldMeta {
                required: vec!["Scope".to_string()],
                siblings: Some(SiblingsMode::Advisory),
            }
        );
        assert_eq!(parsed_crlf.body, "> guidance\r\n");

        let no_blank = "+++\nrequired = [\"Scope\"]\n+++\n> immediate\n";
        let parsed_no_blank = parse(no_blank).unwrap();
        assert_eq!(parsed_no_blank.body, "> immediate\n");

        let two_blanks = "+++\nrequired = [\"Scope\"]\n+++\n\n\n> second blank kept\n";
        let parsed_two_blanks = parse(two_blanks).unwrap();
        assert_eq!(parsed_two_blanks.body, "\n> second blank kept\n");
    }

    #[test]
    fn parse_leaves_templates_without_frontmatter_unchanged() {
        for raw in [
            "",
            "# Plain template\n\n{{body}}\n",
            "+++ not a delimiter\nbody\n",
            SCAFFOLD_SOL_LOW,
            SCAFFOLD_SOL_HIGH,
            SCAFFOLD_REVIEWER,
            SCAFFOLD_DISCUSSION,
            SCAFFOLD_FEEDBACK,
        ] {
            let parsed = parse(raw).unwrap();
            assert_eq!(parsed.meta, ScaffoldMeta::default());
            assert_eq!(parsed.body, raw);
        }
    }

    #[test]
    fn parse_rejects_malformed_frontmatter() {
        // Unclosed delimiter.
        assert!(parse("+++\nrequired = [\"Scope\"]\nbody\n")
            .unwrap_err()
            .to_string()
            .contains("unclosed"));
        assert!(parse("+++").unwrap_err().to_string().contains("unclosed"));
        // Invalid TOML syntax.
        assert!(parse("+++\nrequired = [\n+++\n").is_err());
        // Unknown key denied by deny_unknown_fields.
        assert!(parse("+++\nrequired = [\"Scope\"]\nextra = true\n+++\n").is_err());
        // Invalid siblings mode.
        assert!(parse("+++\nsiblings = \"strict\"\n+++\n").is_err());
        // Empty or whitespace-only entries in required.
        assert!(parse("+++\nrequired = [\"\"]\n+++\n")
            .unwrap_err()
            .to_string()
            .contains("empty or whitespace-only"));
        assert!(parse("+++\nrequired = [\"Scope\", \"   \"]\n+++\n")
            .unwrap_err()
            .to_string()
            .contains("empty or whitespace-only"));
    }

    #[test]
    fn filled_strips_leading_frontmatter_before_rendering() {
        let raw =
            "+++\nrequired = [\"Scope\"]\nsiblings = \"enforce\"\n+++\n\n> rules\n\n{{body}}\n";
        assert_eq!(
            filled(raw, "## Scope\nDo the work.\n"),
            "> rules\n\n## Scope\nDo the work.\n"
        );
        let no_slot = "+++\nrequired = [\"Scope\"]\n+++\n\n> rules\n";
        assert_eq!(
            filled(no_slot, "## Scope\nDo the work.\n"),
            "> rules\n\n## Scope\nDo the work.\n"
        );
        let frontmatter_only = "+++\nrequired = [\"Scope\"]\n+++\n";
        assert_eq!(
            filled(frontmatter_only, "## Scope\nDo the work.\n"),
            "## Scope\nDo the work.\n"
        );
    }

    #[test]
    fn built_in_bounded_scaffold_declares_five_sections_without_headings_in_preamble() {
        let parsed = parse(SCAFFOLD_BOUNDED).unwrap();
        assert_eq!(
            parsed.meta.required,
            vec!["Ledger", "Siblings", "Scope", "Out of scope", "Acceptance"]
        );
        assert_eq!(parsed.meta.siblings, Some(SiblingsMode::Enforce));
        assert!(!parsed.body.contains("+++"));
        for line in parsed.body.lines() {
            assert!(
                parse_atx_heading(line).is_none(),
                "bounded preamble must not contain ATX headings: {line:?}"
            );
        }
    }

    #[test]
    fn validate_required_sections_accepts_complete_and_case_folded_headings() {
        let required: Vec<String> = ["Ledger", "Siblings", "Scope", "Out of scope", "Acceptance"]
            .into_iter()
            .map(str::to_string)
            .collect();
        let body = "\
# LEDGER #
Plan slice 2.

## siblings ##
Checked all callers: changed.

### Scope ###   
Deliver front-matter parsing.

#### out of scope
No unrelated refactors.

###### Acceptance
```sh
cargo test
```
";
        validate_required_sections(body, &required).unwrap();
        validate_required_sections("", &[]).unwrap();
    }

    #[test]
    fn validate_required_sections_reports_every_missing_and_empty_section_in_order() {
        let required: Vec<String> = ["Ledger", "Siblings", "Scope", "Out of scope", "Acceptance"]
            .into_iter()
            .map(str::to_string)
            .collect();
        let body = "\
## Ledger
Plan slice 2.

## Scope

## Out of scope
   \t  
<!-- placeholder comment -->

## Acceptance
<!--
multi-line
comment only
-->
";
        let err = validate_required_sections(body, &required)
            .unwrap_err()
            .to_string();
        assert_eq!(
            err,
            "missing required section(s): Siblings, Scope (empty), Out of scope (empty), Acceptance (empty)"
        );
    }

    #[test]
    fn validate_required_sections_ignores_headings_inside_fenced_blocks_and_comments() {
        let required: Vec<String> = ["Ledger", "Siblings", "Scope"]
            .into_iter()
            .map(str::to_string)
            .collect();
        let body = "\
## Ledger
Real ledger note.

````markdown
```
## Siblings
fake inside longer backtick fence
````

~~~text
## Scope
fake inside tilde fence
~~~

<!--
## Siblings
commented out
-->
";
        let err = validate_required_sections(body, &required)
            .unwrap_err()
            .to_string();
        assert_eq!(err, "missing required section(s): Siblings, Scope");
    }

    #[test]
    fn validate_required_sections_handles_inline_comments_trailing_hashes_and_subheadings() {
        let required = vec!["C#".to_string(), "Notes".to_string(), "Parent".to_string()];
        let body = "\
## C#
<!-- lead comment --> Actual content.

## Notes ##
Real note <!-- trailing comment -->

## Parent
### Child
Content sits only under child heading.
";
        let err = validate_required_sections(body, &required)
            .unwrap_err()
            .to_string();
        assert_eq!(err, "missing required section(s): Parent (empty)");
    }
}
