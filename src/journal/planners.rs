use super::*;

/// Whether a line is a leading supersession header (`> supersedes <file>: ...`).
pub(super) fn is_supersedes_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    trimmed
        .get(.."> supersedes ".len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("> supersedes "))
}

/// The first non-blank line of `body`, skipping any leading `> supersedes `
/// lines so an authored heading immediately after a supersession header is
/// recognized as the artifact's title.
pub(super) fn first_non_blank_after_supersedes(body: &str) -> Option<&str> {
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || is_supersedes_line(trimmed) {
            continue;
        }
        return Some(trimmed);
    }
    None
}

/// Whether an authored body opens on a Markdown heading (optionally preceded
/// by `> supersedes ` lines).
///
/// Queue rows read an artifact's description from its first heading, so a body
/// that opens on prose is what leaves a row naming nothing.
pub(super) fn opens_with_heading(body: &str) -> bool {
    first_non_blank_after_supersedes(body).is_some_and(|line| line.starts_with('#'))
}

/// Parse only the metadata immediately following the first Markdown title.
/// Examples later in a plan are ordinary prose and are never interpreted.
pub(super) fn planner_headers(body: &str) -> (Vec<PlannerIdentity>, bool, bool) {
    let mut lines = body.lines();
    let mut title_seen = false;
    for line in lines.by_ref() {
        let trimmed = line.trim();
        if trimmed.starts_with("# ") {
            title_seen = true;
            break;
        }
        if !trimmed.is_empty() && !trimmed.starts_with("supersedes:") {
            return (Vec::new(), false, false);
        }
    }
    if !title_seen {
        return (Vec::new(), false, false);
    }
    let mut planners = Vec::new();
    let mut found = false;
    let mut malformed = false;
    for line in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Some(raw) = trimmed.strip_prefix("planned-by:") else {
            break;
        };
        found = true;
        match serde_json::from_str::<serde_json::Value>(raw.trim()) {
            Ok(value) => match planner_from_value(&value) {
                Ok(planner) => planners.push(planner),
                Err(_) => malformed = true,
            },
            Err(_) => malformed = true,
        }
    }
    planners.sort_by(|a, b| a.key().cmp(&b.key()));
    planners.dedup_by(|a, b| a == b);
    (planners, malformed, found)
}

/// Parse planner fields; credit and write boundaries validate their coordinates.
pub(super) fn planner_from_value(value: &serde_json::Value) -> Result<PlannerIdentity> {
    let object = value
        .as_object()
        .context("planner metadata must be a JSON object")?;
    for key in object.keys() {
        if !matches!(key.as_str(), "actor" | "harness" | "session" | "model") {
            bail!(
                concat!(
                    "unknown planner field {}; the fields are actor, harness, session, ",
                    "and model, and effort rides in model as <model>#<effort>"
                ),
                key
            );
        }
    }
    let field = |name: &str| -> Result<Option<String>> {
        let Some(value) = object.get(name) else {
            return Ok(None);
        };
        if value.is_null() {
            return Ok(None);
        }
        let value = value
            .as_str()
            .filter(|text| !text.trim().is_empty())
            .context(format!("planner {name} must be a nonempty string"))?;
        Ok(Some(value.to_string()))
    };
    let planner = PlannerIdentity {
        actor: field("actor")?,
        harness: field("harness")?,
        session: field("session")?,
        model: field("model")?,
    };
    if planner.actor.is_none()
        && planner.harness.is_none()
        && planner.session.is_none()
        && planner.model.is_none()
    {
        bail!("planner metadata must name at least one coordinate");
    }
    Ok(planner)
}

/// The planners a `planners` correction names: a JSON array of planner
/// objects, held to the rule a planner header is.
pub(super) fn planners_from_correction(value: &str) -> Result<Vec<PlannerIdentity>> {
    let values: Vec<serde_json::Value> = serde_json::from_str(value)
        .context("--field planners takes a JSON array of planner objects")?;
    let planners = values
        .iter()
        .map(planner_from_value)
        .collect::<Result<Vec<_>>>()?;
    ensure_fresh_planners(&planners, None, "omit the field")?;
    Ok(planners)
}

pub(super) struct PlannerMetadata {
    pub(super) planners: Vec<PlannerIdentity>,
    pub(super) headers: Vec<PlannerIdentity>,
    pub(super) recorded: Option<Vec<PlannerIdentity>>,
    pub(super) status: &'static str,
    pub(super) basis: &'static str,
    /// The amendment ID of the planner correction in force, whether it was
    /// applied (`corrected`) or refused as unreadable (`malformed`). Absent
    /// when no correction was recorded, or when the one in force recorded no
    /// ID.
    pub(super) correction_event: Option<String>,
}

impl PlannerMetadata {
    /// The ID of the planner correction refused as unreadable.
    pub(super) fn refused_correction(&self) -> Option<&str> {
        (self.status == "malformed" && self.basis == "correction")
            .then_some(self.correction_event.as_deref())
            .flatten()
    }
}

pub(super) fn planner_metadata(
    body: &str,
    events: &[JournalEvent],
    filename: &str,
) -> PlannerMetadata {
    let (headers, malformed, found) = planner_headers(body);
    let recorded = events.iter().rev().find_map(|e| {
        (e.file.as_deref() == Some(filename) && matches!(e.event.as_str(), "note" | "transition"))
            .then(|| e.planners.clone())
            .flatten()
    });
    let amendments = Amendments::collect(events, filename);
    let correction = amendments.latest("artifact", "planners");
    // The latest correction is the word on the planners. One that cannot be
    // read grants no credit, and neither an earlier correction nor the headers
    // speak in its place.
    let (mut planners, status, basis) = if let Some(correction) = correction {
        match planners_from_correction(&correction.value) {
            Ok(corrected) => (corrected, "corrected", "correction"),
            Err(_) => (Vec::new(), "malformed", "correction"),
        }
    } else if malformed
        || headers
            .iter()
            .any(|planner| planner.validate_coordinates(None).is_err())
    {
        (Vec::new(), "malformed", "body-header")
    } else if recorded.as_ref().is_some_and(|planners| {
        planners
            .iter()
            .any(|planner| planner.validate_coordinates(None).is_err())
    }) {
        (Vec::new(), "malformed", "journal-event")
    } else if recorded.as_ref().is_some_and(|r| found && r != &headers) {
        (Vec::new(), "conflict", "header-and-event")
    } else if let Some(recorded) = &recorded {
        (recorded.clone(), "ok", "journal-event")
    } else if found {
        (headers.clone(), "ok", "body-header")
    } else {
        (Vec::new(), "unknown", "unattributed")
    };
    planners.sort_by(|a, b| a.key().cmp(&b.key()));
    planners.dedup();
    PlannerMetadata {
        planners,
        headers,
        recorded,
        status,
        basis,
        correction_event: correction.and_then(|correction| correction.id.clone()),
    }
}

pub(super) fn planner_header(planner: &PlannerIdentity) -> String {
    let mut object = serde_json::Map::new();
    for (name, value) in [
        ("actor", &planner.actor),
        ("harness", &planner.harness),
        ("session", &planner.session),
        ("model", &planner.model),
    ] {
        if let Some(value) = value {
            object.insert(name.to_string(), serde_json::Value::String(value.clone()));
        }
    }
    serde_json::Value::Object(object).to_string()
}

pub(super) fn planner_identity(ctx: &Ctx) -> Option<PlannerIdentity> {
    if let Some(subject) = ctx.on_behalf_of.as_ref() {
        if declared_actor(ctx).as_ref() != Some(subject) {
            return Some(PlannerIdentity {
                actor: Some(subject.clone()),
                harness: None,
                session: None,
                model: None,
            });
        }
    }
    let planner = PlannerIdentity {
        actor: declared_actor(ctx),
        harness: ctx.harness.clone().filter(|v| !v.trim().is_empty()),
        session: ctx.session.clone().filter(|v| !v.trim().is_empty()),
        model: ctx.resolve_model().model,
    };
    (planner.actor.is_some()
        || planner.harness.is_some()
        || planner.session.is_some()
        || planner.model.is_some())
    .then_some(planner)
}

/// Insert explicit planner headers immediately after the first title. Existing
/// leading planner headers are replaced so repeated transitions do not stack
/// duplicate declarations.
pub(super) fn apply_planner_headers(body: &str, planners: &[PlannerIdentity]) -> String {
    let lines: Vec<&str> = body.lines().collect();
    let Some(title) = lines
        .iter()
        .position(|line| line.trim_start().starts_with("# "))
    else {
        return body.to_string();
    };
    let mut end = title + 1;
    while end < lines.len() {
        let trimmed = lines[end].trim();
        if trimmed.is_empty() || trimmed.starts_with("planned-by:") {
            end += 1;
        } else {
            break;
        }
    }
    let mut out = lines[..=title].join("\n");
    out.push_str("\n\n");
    for planner in planners {
        out.push_str("planned-by: ");
        out.push_str(&planner_header(planner));
        out.push('\n');
    }
    if !planners.is_empty() {
        out.push('\n');
    }
    let rest = lines[end..].join("\n");
    out.push_str(&rest);
    if body.ends_with('\n') && !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// A fresh declaration also rejects a model equal to the acting session.
pub(super) fn ensure_fresh_planners(
    planners: &[PlannerIdentity],
    acting_session: Option<&str>,
    remedy: &str,
) -> Result<()> {
    for planner in planners {
        planner
            .validate_coordinates(acting_session)
            .with_context(|| format!("planner {}; {remedy}", planner_header(planner)))?;
    }
    Ok(())
}

pub(super) fn planners_for_write(
    ctx: &Ctx,
    kind: JournalKind,
    write: &KindWrite,
    body: &str,
) -> Result<Option<Vec<PlannerIdentity>>> {
    let planners = planners_named(ctx, kind, write, body)?;
    if let Some(planners) = &planners {
        ensure_fresh_planners(planners, ctx.session.as_deref(), "omit the field")?;
    }
    Ok(planners)
}

pub(super) fn planners_named(
    ctx: &Ctx,
    kind: JournalKind,
    write: &KindWrite,
    body: &str,
) -> Result<Option<Vec<PlannerIdentity>>> {
    let explicit = !write.planned_by.is_empty() || write.no_planner;
    if explicit && kind != JournalKind::Plan {
        bail!("--planned-by and --no-planner are valid only for plan artifacts");
    }
    if write.no_planner {
        return Ok(Some(Vec::new()));
    }
    if !write.planned_by.is_empty() {
        let mut planners = write
            .planned_by
            .iter()
            .map(|raw| {
                planner_from_value(
                    &serde_json::from_str(raw)
                        .with_context(|| format!("invalid --planned-by JSON: {raw}"))?,
                )
            })
            .collect::<Result<Vec<_>>>()?;
        let (headers, malformed, _) = planner_headers(body);
        if !malformed {
            planners.extend(headers);
        }
        planners.sort_by(|a, b| a.key().cmp(&b.key()));
        planners.dedup();
        return Ok(Some(planners));
    }
    let (headers, malformed, found) = planner_headers(body);
    if malformed {
        bail!("malformed planned-by metadata in plan body");
    }
    if found {
        return Ok(Some(headers));
    }
    Ok((kind == JournalKind::Plan)
        .then(|| planner_identity(ctx))
        .flatten()
        .map(|planner| vec![planner]))
}

/// The heading a kebab-case topic reads as: `queue-row-blank` becomes
/// `Queue row blank`.
pub(super) fn heading_from_topic(topic: &str) -> String {
    let words = topic.replace('-', " ");
    let mut chars = words.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => words,
    }
}

/// The opening H1 heading line (`# ...`) if the first non-blank line of `body`
/// (after any leading `> supersedes ` lines) starts with `# `.
pub(super) fn opening_h1(body: &str) -> Option<&str> {
    let trimmed = first_non_blank_after_supersedes(body)?;
    trimmed.starts_with("# ").then_some(trimmed)
}

/// The artifact's contents: the authored body under a heading, with any
/// derived prelude between them.
///
/// An explicit title refuses a body that already opens with an H1 (`# `),
/// naming both headings rather than emitting duplicate H1s. A body that opens
/// on prose is given a heading derived from its topic, because an artifact
/// whose queue row names nothing is one nobody finds again; the derivation is
/// announced so the author can correct it while the artifact is still in front
/// of them. The heading is decided from the authored body alone, so a prelude
/// the tool derived never stands in for one the author wrote.
pub(super) fn headed(
    topic: &str,
    title: Option<&str>,
    prelude: Option<&str>,
    body: &str,
) -> Result<String> {
    if let (Some(title), Some(existing)) = (title, opening_h1(body)) {
        bail!(
            "cannot apply --title ({title:?}, rendered as `# {title}`): body already opens with \
             H1 {existing:?}; drop --title to keep the body's heading, or remove the leading `# ` \
             line from the body"
        );
    }
    let heading = match title {
        Some(title) => Some(title.to_string()),
        None if opens_with_heading(body) => None,
        None => {
            let derived = heading_from_topic(topic);
            // The notice goes beside the result rather than into it: stdout is
            // the artifact's path, which callers capture.
            eprintln!("heading derived from slug: # {derived}");
            Some(derived)
        }
    };
    let body = match prelude {
        Some(prelude) => crate::commands::scaffold::prepended(prelude, body),
        None => body.to_string(),
    };
    Ok(match heading {
        Some(heading) => format!("# {heading}\n\n{body}"),
        None => body,
    })
}

/// A body filled into its scaffold template. Any leading heading and any
/// leading `> supersedes <file>: ...` lines stay above the template so a
/// template that opens on prose never buries them under `## The question` or
/// hides an authored heading from [`headed`].
pub(super) fn scaffolded(template: &str, content: &str) -> String {
    if template.is_empty() {
        return crate::commands::scaffold::filled(template, content);
    }
    let mut rest = content;
    let mut hoisted: Vec<&str> = Vec::new();
    let mut saw_heading = false;
    loop {
        let trimmed_start = rest.trim_start_matches(['\n', '\r']);
        let (line, after) = match trimmed_start.split_once('\n') {
            Some((line, after)) => (line.trim_end_matches('\r'), after),
            None => (trimmed_start.trim_end_matches('\r'), ""),
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if after.is_empty() {
                break;
            }
            rest = after;
            continue;
        }
        if !saw_heading && trimmed.starts_with('#') {
            saw_heading = true;
            hoisted.push(trimmed);
            rest = after;
        } else if is_supersedes_line(trimmed) {
            hoisted.push(trimmed);
            rest = after;
        } else {
            break;
        }
    }
    if hoisted.is_empty() {
        return crate::commands::scaffold::filled(template, content);
    }
    let body_rest = rest.trim_start_matches(['\n', '\r']);
    format!(
        "{}\n\n{}",
        hoisted.join("\n\n"),
        crate::commands::scaffold::filled(template, body_rest)
    )
}
