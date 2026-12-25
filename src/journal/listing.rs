use super::*;

/// What the four tiers mean, printed above the queue so a reader who has
/// never seen the kind vocabulary can act on it. `open` carries work a future
/// session is expected to pick up; `later`, `feature-request`, and `feedback`
/// sit apart until someone chooses to triage or spend on them.
pub(super) const OPEN_TIER_LEGEND: &str =
    "tiers: open = todo|handoff|plan|discussion, plus artifacts of the retired \
inbox kind (work awaiting a session); later = parked; \
feature-request = unbuilt proposals; feedback = tool/workflow observations. \
A discussion argues a proposal to a decision and collects positions; \
a feature-request is the unbuilt proposal itself; \
a feedback report is an observation to triage (`journal transition` or `consume --outcome discarded`). \
Take one up with `arc begin <slug> --from-journal <file>`.";

/// One `journal open` line: the artifact's filename and age, then its heading
/// and any change/lane/verification annotations. The filename is the one the
/// journal holds, so `arc journal show` reads the row as printed.
pub(crate) fn render_open_entry(f: &ArtifactEntry) {
    render_open_entry_at(f, "");
}

pub(super) fn render_plan_closure_hint(f: &ArtifactEntry) -> String {
    if f.kind.as_deref() != Some(JournalKind::Plan.as_str()) {
        return String::new();
    }
    if let Some(conclusion) = f.concluded_by.as_deref() {
        format!(
            " [concluded: {conclusion}; arc journal consume {} --outcome done --decision {conclusion}]",
            f.file
        )
    } else if f.promotion_state == Some(PromotionState::Closed) {
        format!(
            " [all linked changes closed; arc journal conclusion {} / consume]",
            f.topic
        )
    } else {
        String::new()
    }
}

/// A `journal open` line whose artifact `prefix` addresses: empty in the
/// project's own journal, `<project>::` or `<journal-dir>::` in a view across
/// projects, so a queue reads the same whichever command printed it.
pub(crate) fn render_open_entry_at(f: &ArtifactEntry, prefix: &str) {
    let age = f.age_seconds.map_or_else(String::new, |seconds| {
        format!(" ({} old)", format_age(seconds))
    });
    println!(
        "  {prefix}{}{}  {}{}{}{}{}{}{}{}",
        f.file,
        age,
        f.heading.as_deref().unwrap_or(""),
        render_feedback_route(f.route.as_deref()),
        render_change(f.change.as_ref()),
        render_artifact_lane(f.lane.as_ref()),
        render_artifact_claims(&f.claims, f.facts.observed_at.unwrap_or_else(Utc::now)),
        render_verification(f.verification.as_ref()),
        render_amendments(f.amendments),
        render_plan_closure_hint(f)
    );
    if let Some(tier) = f.facts.tier {
        println!(
            "    {tier} · {} · {} · resolution: {}",
            f.storage,
            f.availability.map(|a| a.label()).unwrap_or("unknown"),
            f.resolution.as_deref().unwrap_or("unknown")
        );
        match &f.promotions {
            Some(promotions) => {
                for promotion in promotions {
                    println!(
                        "    promotion: {} ({}, {}){}",
                        promotion.change_id,
                        promotion.basis,
                        promotion.stage,
                        promotion
                            .repository_id
                            .as_deref()
                            .map(|repository| format!(
                                " in repository {repository}{}",
                                promotion
                                    .anchor
                                    .as_deref()
                                    .map(|anchor| format!(" at {anchor}"))
                                    .unwrap_or_default()
                            ))
                            .unwrap_or_default()
                    );
                }
            }
            None => println!("    promotion coverage: unknown"),
        }
        if let Some(state) = f.promotion_state {
            println!("    promotions: {}", state.label());
        }
        if let Some(reason) = f.parked.as_ref().and_then(|p| p.reason.as_deref()) {
            println!("    parked: {reason}");
        }
        if !f.facts.blockers.is_empty() || !f.facts.checkpoint_tips.is_empty() {
            println!(
                "    recorded blockers: {} · checkpoint tips: {}",
                f.facts.blockers.len(),
                f.facts.checkpoint_tips.len()
            );
        }
    }
}

/// How many positions still stand on a filed claim.
///
/// A claim collects positions as amendments to what it says, so a row that
/// carries the count distinguishes one amended three times from one filed
/// once. A discussion is argued by positions rather than amended by them, and
/// its count is the whole `discussion` view, so it has none here.
pub(super) fn render_amendments(amendments: Option<usize>) -> String {
    amendments.map_or_else(String::new, |count| format!(" [amended ×{count}]"))
}

pub(super) fn render_feedback_route(route: Option<&str>) -> String {
    route.map_or_else(String::new, |route| format!(" [route: {route}]"))
}

pub(super) fn lane_for_topic(
    lanes: &[LaneEntry],
    topic: &str,
    caller: Option<&LaneOwner>,
) -> Option<ArtifactLane> {
    lanes
        .iter()
        .find(|lane| {
            lane.state == "live"
                && (lane.topic == topic || lane.scope.iter().any(|item| item == topic))
        })
        .map(|lane| ArtifactLane {
            topic: lane.topic.clone(),
            owner: lane.owner.clone(),
            this_session: caller == Some(&lane.owner),
        })
}

pub(super) fn render_change(change: Option<&ChangeRef>) -> String {
    match change {
        Some(change) => format!(" [change {}: {}]", change.id, change.status),
        None => String::new(),
    }
}

pub(super) fn render_artifact_lane(lane: Option<&ArtifactLane>) -> String {
    let Some(lane) = lane else {
        return String::new();
    };
    if lane.this_session {
        format!(" [lane: {} — this session]", lane.topic)
    } else {
        let short_session: String = lane.owner.session.chars().take(8).collect();
        format!(
            " [lane: {} — {} {}, external]",
            lane.topic, lane.owner.harness, short_session
        )
    }
}

/// The stamp as a queue row reads it: who checked this, how long ago, and
/// whether the answer still holds. A row is scanned, not studied, so the
/// revision is abbreviated and the session is left to `--json` — a line long
/// enough to wrap costs more than the identifiers it carries are worth.
pub(super) fn render_verification(verification: Option<&VerificationStamp>) -> String {
    let Some(verification) = verification else {
        return String::new();
    };
    let age = DateTime::parse_from_rfc3339(&verification.timestamp)
        .ok()
        .map(|timestamp| {
            Utc::now()
                .signed_duration_since(timestamp.with_timezone(&Utc))
                .num_seconds()
                .max(0) as u64
        })
        .map(format_age)
        .map(|age| format!(" {age} ago"))
        .unwrap_or_default();
    let checker = verification.actor.clone().unwrap_or_else(|| {
        crate::coordinate::display_model(
            verification.harness.as_deref(),
            verification.model.as_deref(),
            verification.session.as_deref(),
            crate::coordinate::ModelStyle::Coordinate,
        )
    });
    // Where a check was made is part of what it claims: a fork's head is not
    // the anchor's, and the row says so instead of letting a reader assume
    // the revision is one they can look up on the project's line of history.
    if let Some(scope) = verification.scope.as_deref() {
        let scope = scope
            .strip_prefix("fork:")
            .map(|slug| format!("fork {slug}"));
        if let (Some(revision), Some(scope)) = (&verification.revision, scope) {
            return format!(
                " [verified at {} in {scope}{age} by {checker}]",
                short_revision(revision)
            );
        }
    }
    // Only a stamp that has stopped holding needs saying. A current one is
    // already what "verified" means, and an unrevisioned one cannot be
    // compared at all — the missing revision says so without a second word.
    match (&verification.revision, verification.moved) {
        (None, _) => format!(" [verified by {checker}{age}, no revision]"),
        (Some(revision), Some(false)) => format!(
            " [verified at {}{age} by {checker}]",
            short_revision(revision)
        ),
        (Some(revision), Some(true)) => format!(
            " [verified at {}{age} by {checker}; anchor moved since]",
            short_revision(revision)
        ),
        (Some(revision), None) => format!(
            " [verified at {}{age} by {checker}; anchor comparison unknown]",
            short_revision(revision)
        ),
    }
}

pub(super) fn short_revision(revision: &str) -> &str {
    &revision[..revision.len().min(8)]
}

#[derive(Serialize)]
pub(super) struct ListEntry {
    file: String,
    timestamp: String,
    topic: String,
    kind: String,
    heading: Option<String>,
    consumed: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    route: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parked: Option<ParkInfo>,
}

#[derive(Serialize)]
pub(super) struct ListItems {
    dir: String,
    artifacts: Vec<ListEntry>,
}

/// Return write-only `KindWrite` flags passed alongside a `.md` discussion summary read.
pub(super) fn discussion_write_flags(write: &KindWrite) -> Vec<&'static str> {
    let mut flags = Vec::new();
    if write.title.is_some() {
        flags.push("--title");
    }
    if write.body_file.is_some() {
        flags.push("--body-file");
    }
    if write.scaffold.is_some() {
        flags.push("--scaffold");
    }
    if write.no_scaffold {
        flags.push("--no-scaffold");
    }
    if write.source.source.is_some() {
        flags.push("--source");
    }
    if write.source.item_key.is_some() {
        flags.push("--item-key");
    }
    if write.spool {
        flags.push("--spool");
    }
    if !write.planned_by.is_empty() {
        flags.push("--planned-by");
    }
    if write.no_planner {
        flags.push("--no-planner");
    }
    if !write.attach.is_empty() {
        flags.push("--attach");
    }
    flags
}

/// The general artifact listing that `open` and `memories` are special cases
/// of: artifacts in hot storage (or the cold archive with `--archived`), newest
/// first, with consumption state. `--active` excludes consumed items so
/// `--kind memory --active` matches `memories`. Read-only; derives everything
/// from filenames and the event log.
pub(super) fn list(
    ctx: &Ctx,
    kind: Option<String>,
    active: bool,
    archived: bool,
    json: bool,
) -> Result<i32> {
    let hot = resolve_dir(&ctx.cwd)?;
    let dir = if archived {
        archive_dir(&hot)
    } else {
        hot.clone()
    };
    let events = read_events(&hot)?;
    let mut artifacts: Vec<ListEntry> = Vec::new();
    for name in sorted_artifact_names(&dir)? {
        let Some((ts, topic, file_kind)) = parse_artifact_name(&name) else {
            continue;
        };
        if let Some(kind) = kind.as_deref() {
            if file_kind != kind {
                continue;
            }
        }
        let consumed = consumption(&events, &name);
        if active && consumed.is_some() {
            continue;
        }
        let heading = amended_heading(&events, &dir, &name);
        let route = artifact_feedback_route(&events, &name);
        let parked = park_info(&events, &name, &file_kind);
        artifacts.push(ListEntry {
            file: name,
            timestamp: ts,
            topic,
            kind: file_kind,
            heading,
            consumed,
            route,
            parked,
        });
    }

    if json {
        let out = ListItems {
            dir: dir.display().to_string(),
            artifacts,
        };
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        print_dir_header(&dir);
        println!(
            "{}",
            if archived {
                "archived artifacts (newest first):"
            } else {
                "artifacts (newest first):"
            }
        );
        if artifacts.is_empty() {
            println!("  (none)");
        }
        for entry in &artifacts {
            let heading = entry.heading.as_deref().unwrap_or("");
            let route = render_feedback_route(entry.route.as_deref());
            let consumed = entry
                .consumed
                .as_deref()
                .map(|outcome| format!("  [consumed: {outcome}]"))
                .unwrap_or_default();
            let parked = entry
                .parked
                .as_ref()
                .map(|park| match park.reason.as_deref() {
                    Some(reason) => format!("  [parked: {reason}]"),
                    None => "  [parked]".to_string(),
                })
                .unwrap_or_default();
            println!(
                "  {}  {}{}{}{}",
                entry.file, heading, route, parked, consumed
            );
        }
    }
    Ok(0)
}
