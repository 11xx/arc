use super::*;

#[derive(Serialize)]
pub(crate) struct FiledItem {
    pub(crate) file: String,
    kind: String,
    title: Option<String>,
    filed_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    supersedes: Option<String>,
    /// Whether the artifact `supersedes` names was relocated out of the
    /// journal.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    supersedes_relocated: bool,
    last_activity: String,
    pub(crate) fate: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    parked: Option<ParkInfo>,
    untouched_days: Option<i64>,
    changes: Vec<String>,
    /// Evidence blocks appended to the item.
    evidence: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    relations: Vec<serde_json::Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    deployments: Vec<serde_json::Value>,
    sources: Vec<ArtifactSource>,
}

pub(crate) struct FiledSession {
    pub(super) harness: Option<String>,
    pub(super) session: Option<String>,
    pub(super) model: Option<String>,
    pub(crate) items: Vec<FiledItem>,
}

impl Serialize for FiledSession {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(None)?;
        if let Some(value) = &self.harness {
            map.serialize_entry("harness", value)?;
        }
        if let Some(value) = &self.session {
            map.serialize_entry("session", value)?;
        }
        map.serialize_entry("model", &self.model)?;
        map.serialize_entry("items", &self.items)?;
        if !crate::coordinate::model_recorded(self.model.as_deref(), self.session.as_deref()) {
            map.serialize_entry("model_recorded", &false)?;
        }
        map.end()
    }
}

#[derive(Serialize)]
pub(crate) struct FiledReport {
    schema: &'static str,
    stale_days: u64,
    pub(crate) stale_count: usize,
    counts: std::collections::BTreeMap<String, usize>,
    pub(crate) sessions: Vec<FiledSession>,
}

/// One derivation supplies the origin query and proactive stale counts.
/// Fate records consumption except when supersession names the promoting change.
pub(crate) fn filed_report(
    ctx: &Ctx,
    session: Option<&str>,
    stale_days: u64,
) -> Result<FiledReport> {
    filed_report_with_states(ctx, session, stale_days, None)
}

pub(crate) fn filed_report_with_states(
    ctx: &Ctx,
    session: Option<&str>,
    stale_days: u64,
    shared_states: Option<(&Path, &std::sync::Arc<BTreeMap<String, ChangeState>>)>,
) -> Result<FiledReport> {
    let dir = resolve_dir(&ctx.cwd)?;
    let project = recorded_anchor(&dir)?
        .map(PathBuf::from)
        .unwrap_or_else(|| ctx.cwd.clone());
    filed_report_in_with_states(&dir, &project, session, stale_days, shared_states)
}

pub(super) fn filed_store(dir: &Path, project: &Path) -> Result<Option<Store>> {
    if is_global_dir(dir)? {
        return Ok(None);
    }
    match Store::resolve_root(project) {
        Ok(root) => Store::open_at(&root),
        Err(error) if error.is::<gitio::OutsideRepository>() => {
            // Git can give the same answer when HEAD or the administrative
            // directory is inaccessible. Only markers within Git's discovery
            // scope contradict an explicit non-repository answer.
            let limits = std::env::var_os("GIT_CEILING_DIRECTORIES").unwrap_or_default();
            let ceilings: Vec<_> = std::env::split_paths(&limits)
                .filter(|path| path.is_absolute())
                .map(|path| config::resolved(&path))
                .collect();
            for ancestor in project.ancestors() {
                if ancestor != project && ceilings.iter().any(|limit| limit == ancestor) {
                    break;
                }
                let marker = ancestor.join(".git");
                match marker.symlink_metadata() {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(e) => {
                        return Err(e)
                            .with_context(|| format!("cannot inspect {}", marker.display()))
                    }
                    Ok(_) => {
                        return Err(error).with_context(|| {
                            format!("cannot resolve Git metadata at {}", marker.display())
                        })
                    }
                }
            }
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

pub(super) fn filing_fate(related: &[JournalEvent], file: &str, promotions: &[String]) -> String {
    let consumed = standing_consumption(related, file);
    let promoted_consumption = consumed.is_some_and(|event| {
        event.outcome.as_deref() == Some("superseded")
            && (event.promotion.is_some()
                || event.note.as_deref().is_some_and(|note| {
                    promotions
                        .iter()
                        .any(|change| note == format!("change {change}"))
                }))
    });
    if relocation(related, file).is_some() {
        "relocated".to_string()
    } else if promoted_consumption || (consumed.is_none() && !promotions.is_empty()) {
        "taken".to_string()
    } else if let Some(outcome) = consumption(related, file) {
        outcome
    } else if parse_artifact_name(file).is_some_and(|(_, _, kind)| is_parked(related, file, &kind))
    {
        "parked".to_string()
    } else {
        "open".to_string()
    }
}

pub(super) fn filing_is_stale(
    fate: &str,
    kind: &str,
    claimed: bool,
    pinned: bool,
    activity: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    stale_days: u64,
) -> bool {
    fate == "open"
        && is_actionable_kind(kind)
        && !claimed
        && !pinned
        && activity.is_some_and(|at| {
            now.signed_duration_since(at).num_seconds().max(0) as u64
                > stale_days.saturating_mul(86_400)
        })
}

pub(crate) fn filed_report_in(
    dir: &Path,
    project: &Path,
    session: Option<&str>,
    stale_days: u64,
) -> Result<FiledReport> {
    filed_report_in_with_states(dir, project, session, stale_days, None)
}

pub(super) fn filed_report_in_with_states(
    dir: &Path,
    project: &Path,
    session: Option<&str>,
    stale_days: u64,
    shared_states: Option<(&Path, &std::sync::Arc<BTreeMap<String, ChangeState>>)>,
) -> Result<FiledReport> {
    let events = read_events(dir)?;
    let index = FileIndex::new(&events);
    let pinned = pins::pinned_files(&events);
    let changes = filed_store(dir, project)
        .with_context(|| format!("cannot discover filing ledger for {}", project.display()))?
        .map(|store| {
            if let Some((shared_root, states)) = shared_states {
                if canonical_dir(&store.root) == canonical_dir(shared_root) {
                    return Ok(std::sync::Arc::clone(states));
                }
            }
            store.readable_orientation_states_shared()
        })
        .transpose()?
        .unwrap_or_default();
    // Pre-index change promotions by journal artifact filename once so filing
    // lookup is O(|changes| + |artifacts|) instead of O(|artifacts| * |changes|).
    let mut promotions_by_file: HashMap<&str, Vec<&str>> = HashMap::new();
    for change in changes.values() {
        if let Some(ref_file) = change.journal_ref.as_deref() {
            promotions_by_file
                .entry(ref_file)
                .or_default()
                .push(change.change_id.as_str());
        }
        for brief in &change.briefs {
            if let Some(plan_ref) = brief.plan_ref.as_deref() {
                promotions_by_file
                    .entry(plan_ref)
                    .or_default()
                    .push(change.change_id.as_str());
            }
        }
    }
    let now = Utc::now();
    let mut groups: std::collections::BTreeMap<(Option<String>, Option<String>), FiledSession> =
        std::collections::BTreeMap::new();
    let mut seen = HashSet::new();
    let mut stale_count = 0;
    for event in events
        .iter()
        .filter(|event| event.creates_artifact_in(dir, |file| index.of(file)))
    {
        let Some(file) = event.file.as_deref() else {
            continue;
        };
        let Some((_, _, kind)) = parse_artifact_name(file) else {
            continue;
        };
        if !seen.insert(file.to_string()) {
            continue;
        }
        let related = index.of(file);
        let sources = artifact_sources(related, file);
        if session.is_some_and(|session| {
            event.session() != Some(session)
                && !sources.iter().any(|source| {
                    source
                        .source
                        .recording()
                        .is_some_and(|(_, recorded)| recorded == session)
                })
        }) {
            continue;
        }
        let activity = related
            .iter()
            .filter(|event| event.file.as_deref() == Some(file))
            .filter_map(JournalEvent::timestamp)
            .max()
            .unwrap_or(now);
        let age = now.signed_duration_since(activity).num_days().max(0);
        let mut promotions: Vec<String> = promotions_by_file
            .get(file)
            .map(|ids| ids.iter().map(|id| (*id).to_string()).collect())
            .unwrap_or_default();
        promotions.extend(
            related
                .iter()
                .filter(|event| event.file.as_deref() == Some(file))
                .filter_map(|event| {
                    event
                        .promotion
                        .as_ref()
                        .map(|promotion| promotion.change_id.clone())
                }),
        );
        promotions.sort();
        promotions.dedup();
        let fate = filing_fate(related, file, &promotions);
        let parked = park_info(related, file, &kind);
        let evidence = related
            .iter()
            .filter(|event| event.event == "evidence" && event.file.as_deref() == Some(file))
            .count();
        let claimed = open_artifact_claims(related, file)
            .iter()
            .any(|claim| state::claim_timing_at(&claim.state, now).active);
        let stale = filing_is_stale(
            &fate,
            &kind,
            claimed,
            pinned.contains(file),
            Some(activity),
            now,
            stale_days,
        );
        let untouched_days = (fate == "open").then_some(age);
        let fate = if stale {
            stale_count += 1;
            "stale".to_string()
        } else {
            fate
        };
        let group = groups
            .entry((
                event.harness().map(str::to_string),
                event.session().map(str::to_string),
            ))
            .or_insert_with(|| FiledSession {
                harness: event.harness().map(str::to_string),
                session: event.session().map(str::to_string),
                model: event.model.clone(),
                items: Vec::new(),
            });
        group.items.push(FiledItem {
            file: file.to_string(),
            kind,
            title: event.title.clone(),
            filed_at: event.ts.clone(),
            supersedes: event.supersedes.clone(),
            supersedes_relocated: event
                .supersedes
                .as_deref()
                .is_some_and(|origin| relocation(index.of(origin), origin).is_some()),
            last_activity: activity.to_rfc3339(),
            fate,
            parked,
            untouched_days,
            changes: promotions,
            evidence,
            deployments: related
                .iter()
                .filter(|e| e.file.as_deref() == Some(file) && e.deployment.is_some())
                .map(|e| deployment::describe(e, related))
                .collect(),
            relations: related
                .iter()
                .filter(|e| e.file.as_deref() == Some(file) && e.relation.is_some())
                .map(|e| relations::describe(e, related))
                .collect(),
            sources,
        });
    }
    let sessions: Vec<_> = groups.into_values().collect();
    let mut counts: std::collections::BTreeMap<String, usize> = [
        "open",
        "taken",
        "done",
        "superseded",
        "discarded",
        "relocated",
        "stale",
    ]
    .into_iter()
    .map(|fate| (fate.to_string(), 0))
    .collect();
    for item in sessions.iter().flat_map(|group| &group.items) {
        *counts.entry(item.fate.clone()).or_default() += 1;
    }
    Ok(FiledReport {
        schema: "arc-journal-filed/1",
        stale_days,
        stale_count,
        counts,
        sessions,
    })
}

pub(super) fn filed(ctx: &Ctx, session: Option<&str>, stale_days: u64, json: bool) -> Result<i32> {
    let report = filed_report(ctx, session, stale_days)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        for group in &report.sessions {
            println!(
                "{} ({})",
                session_label(group.harness.as_deref(), group.session.as_deref()),
                crate::coordinate::display_model(
                    None,
                    group.model.as_deref(),
                    group.session.as_deref(),
                    crate::coordinate::ModelStyle::Coordinate
                )
            );
            for item in &group.items {
                let age = item
                    .untouched_days
                    .map(|days| format!(", untouched {days} days"))
                    .unwrap_or_default();
                let changes = if item.changes.is_empty() {
                    String::new()
                } else {
                    format!(", change {}", item.changes.join(", "))
                };
                let evidence = if item.evidence == 0 {
                    String::new()
                } else {
                    format!(", evidence {}", item.evidence)
                };
                println!("  {} [{}{age}{changes}{evidence}]", item.file, item.fate);
                if let Some(origin) = &item.supersedes {
                    let relocated = if item.supersedes_relocated {
                        " (relocated)"
                    } else {
                        ""
                    };
                    println!("    supersedes: {origin}{relocated}");
                }
                for source in &item.sources {
                    println!(
                        "    source: {}{}",
                        source.source.spec(),
                        source
                            .item_key
                            .as_deref()
                            .map(|key| format!(" item-key={key}"))
                            .unwrap_or_default()
                    );
                }
            }
        }
        if report.sessions.is_empty() {
            println!("no filed items");
        }
    }
    Ok(0)
}

/// Recent recordings and event writers share a harness/session key.
pub(crate) fn recent_sessions(
    ctx: &Ctx,
    limit: usize,
) -> Result<(Vec<crate::session_store::RecentSession>, Vec<String>)> {
    recent_sessions_from(ctx, limit, || {
        crate::session_store::project_sessions(&ctx.cwd, limit)
    })
}

/// `recent_sessions` with the project's recordings discovered by `discover`,
/// so a caller can discover them while it reads everything else.
pub(crate) fn recent_sessions_from(
    ctx: &Ctx,
    limit: usize,
    discover: impl FnOnce() -> Result<(Vec<crate::session_store::RecentSession>, Vec<String>)>,
) -> Result<(Vec<crate::session_store::RecentSession>, Vec<String>)> {
    use crate::session_store::RecentSession;
    if limit == 0 {
        return Ok((Vec::new(), Vec::new()));
    }
    let (recordings, mut unavailable) = match discover() {
        Ok(result) => result,
        Err(error) => (Vec::new(), vec![format!("recording discovery: {error:#}")]),
    };
    let mut rows: std::collections::BTreeMap<(String, String), RecentSession> =
        std::collections::BTreeMap::new();
    for row in recordings {
        let target = rows
            .entry((row.harness.clone(), row.session.clone()))
            .or_insert_with(|| RecentSession::new(&row.harness, &row.session));
        target.merge_models_from(&row);
        target.observe(row.last_activity, row.model.as_deref());
    }
    let store = match Store::discover_existing_for_reading(&ctx.cwd) {
        Ok(store) => store,
        Err(error) if crate::context::not_inside_git_repository(&error) => None,
        Err(error) => return Err(error),
    };
    if let Some(store) = store {
        let mut writers = match store.orientation_repository_writers() {
            Ok(writers) => writers,
            Err(error) => {
                unavailable.push(format!("repository events: {error:#}"));
                Vec::new()
            }
        };
        let read = store.read()?;
        for change in read.change_ids()? {
            match read.writers(&change) {
                Ok(held) => writers.extend(held),
                Err(error) => unavailable.push(format!("change {change}: {error:#}")),
            }
        }
        for writer in writers {
            let (harness, session) = (writer.harness.as_str(), writer.session.as_str());
            if present(session).is_none() || present(harness).is_none() {
                continue;
            }
            let row = rows
                .entry((harness.to_string(), session.to_string()))
                .or_insert_with(|| RecentSession::new(harness, session));
            row.has_recorded_activity = true;
            row.observe(Some(writer.created_at), writer.model.as_deref());
        }
    }
    let (dir, events) =
        match resolve_dir(&ctx.cwd).and_then(|dir| read_events(&dir).map(|events| (dir, events))) {
            Ok((dir, events)) => (Some(dir), events),
            Err(error) => {
                unavailable.push(format!("journal sessions: {error:#}"));
                (None, Vec::new())
            }
        };
    let mut published = HashSet::new();
    let creations: Vec<_> = events
        .iter()
        .map(|event| {
            let created = dir
                .as_deref()
                .is_some_and(|dir| event.creates_artifact(dir, &events));
            if created {
                if let Some(file) = event.file.as_deref() {
                    published.insert(file);
                }
            } else if event.event == "transition" {
                unavailable.push(format!(
                    "journal transition pending: {} → {}; successor body is missing, unreadable, or unverified",
                    event.supersedes.as_deref().unwrap_or("unknown"),
                    event.file.as_deref().unwrap_or("unknown")
                ));
            }
            created
        })
        .collect();
    let consumed = consumed_files(&events);
    let mut open_workbenches: HashSet<&str> = HashSet::new();
    for event in &events {
        let Some(name) = event.workbench.as_deref() else {
            continue;
        };
        if !workbench::well_formed(event) {
            continue;
        }
        match event.event.as_str() {
            "workbench-opened" | "workbench-adopted" | "workbench-unarchived" => {
                open_workbenches.insert(name);
            }
            "workbench-closed" | "workbench-archived" => {
                open_workbenches.remove(name);
            }
            _ => {}
        }
    }
    let is_hot_open = |file: &str| {
        !consumed.contains(file) && dir.as_deref().is_some_and(|d| d.join(file).is_file())
    };
    let mut filed = HashSet::new();
    let mut file_creation_model: HashMap<&str, &str> = HashMap::new();
    for (event_index, (event, created)) in events.iter().zip(&creations).enumerate() {
        let (Some(harness), Some(session)) = (event.harness(), event.session()) else {
            continue;
        };
        let row = rows
            .entry((harness.to_string(), session.to_string()))
            .or_insert_with(|| RecentSession::new(harness, session));
        row.has_recorded_activity = true;
        let event_ts = event.timestamp();
        let event_pos = Some((event_ts, event_index));
        row.observe(event_ts, event.model.as_deref());
        if *created {
            row.observe_journal_write(event_ts);
            if let Some((file, (_, _, kind))) = event
                .file
                .as_deref()
                .and_then(|file| parse_artifact_name(file).map(|parsed| (file, parsed)))
            {
                if let Some(model) = event
                    .model
                    .as_deref()
                    .filter(|model| crate::coordinate::model_recorded(Some(model), Some(session)))
                {
                    file_creation_model.insert(file, model);
                    row.artifact_models
                        .insert(file.to_string(), model.to_string());
                }
                if filed.insert(file.to_string()) {
                    row.journal_items += 1;
                }
                if ["plan", "discussion", "todo", "progress"].contains(&kind.as_str())
                    && is_hot_open(file)
                {
                    if !row.recent_artifacts.iter().any(|name| name == file) {
                        row.recent_artifacts.push(file.to_string());
                    }
                    if event_pos > row.latest_open_artifact_at {
                        row.latest_open_artifact_at = event_pos;
                    }
                }
            }
        }
        if matches!(
            event.event.as_str(),
            "workbench-opened"
                | "workbench-adopted"
                | "workbench-linked"
                | "workbench-closed"
                | "workbench-archived"
                | "workbench-unarchived"
        ) && workbench::well_formed(event)
        {
            row.observe_journal_write(event_ts);
            row.workbench_acts += 1;
            if let Some(wb) = event.workbench.as_deref() {
                if !row.workbenches.iter().any(|name| name == wb) {
                    row.workbenches.push(wb.to_string());
                }
                if open_workbenches.contains(wb) && event_pos > row.latest_open_artifact_at {
                    row.latest_open_artifact_at = event_pos;
                }
            }
        }
    }
    for (event_index, (event, created)) in events.iter().zip(&creations).enumerate() {
        let Some(file) = event.file.as_deref() else {
            continue;
        };
        let Some((_, _, kind)) = parse_artifact_name(file) else {
            continue;
        };
        if !["handoff", "conclusion"].contains(&kind.as_str())
            || !(*created || (event.event == "source-attach" && published.contains(file)))
        {
            continue;
        }
        let event_ts = event.timestamp();
        let event_pos = Some((event_ts, event_index));
        let mut named = Vec::new();
        if let (true, Some(harness), Some(session)) = (*created, event.harness(), event.session()) {
            named.push((harness, session));
        }
        if let Some(recording) = event.source.as_ref().and_then(SourceRef::recording) {
            named.push(recording);
        }
        for (harness, session) in named {
            if present(harness).is_none() || present(session).is_none() {
                continue;
            }
            let row = rows
                .entry((harness.to_string(), session.to_string()))
                .or_insert_with(|| RecentSession::new(harness, session));
            row.has_recorded_activity = true;
            row.observe_journal_write(event_ts);
            if let Some(model) = file_creation_model.get(file).copied().or_else(|| {
                (*created)
                    .then_some(event.model.as_deref())
                    .flatten()
                    .filter(|model| crate::coordinate::model_recorded(Some(model), Some(session)))
            }) {
                row.artifact_models
                    .entry(file.to_string())
                    .or_insert_with(|| model.to_string());
            }
            let names = if kind == "handoff" {
                &mut row.handoffs
            } else {
                &mut row.conclusions
            };
            if !names.iter().any(|name| name == file) {
                names.push(file.to_string());
            }
            if event_pos > row.latest_handoff_or_conclusion_at {
                row.latest_handoff_or_conclusion_at = event_pos;
            }
        }
    }
    let (invoking_harness, invoking_session) = identity(ctx);
    let mut rows: Vec<_> = rows.into_values().collect();
    let now = Utc::now();
    for row in &mut rows {
        row.current = invoking_harness.as_deref() == Some(row.harness.as_str())
            && invoking_session.as_deref() == Some(row.session.as_str());
        row.latest_handoff_is_open = row.handoffs.last().is_some_and(|file| is_hot_open(file));
        row.unfiled = row
            .last_activity
            .is_some_and(|activity| activity >= now - chrono::Duration::days(7))
            && row.journal_items == 0
            && row.workbench_acts == 0
            && row.handoffs.is_empty()
            && row.conclusions.is_empty();
        row.tail_unfiled_since = if !row.unfiled {
            match (row.last_activity, row.last_journal_write) {
                (Some(activity), Some(last_write))
                    if activity >= now - chrono::Duration::days(7)
                        && activity.signed_duration_since(last_write)
                            >= chrono::Duration::seconds(60) =>
                {
                    Some(last_write)
                }
                _ => None,
            }
        } else {
            None
        };
    }
    rows.sort_by(|left, right| {
        right
            .last_activity
            .cmp(&left.last_activity)
            .then_with(|| (&left.harness, &left.session).cmp(&(&right.harness, &right.session)))
    });
    rows.truncate(limit);
    Ok((rows, unavailable))
}

/// Compact summary of one active (unretired) progress series for `arc catchup`.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct ActiveSeriesSummary {
    pub(crate) file: String,
    pub(crate) topic: String,
    pub(crate) title: String,
    pub(crate) complete: usize,
    pub(crate) in_flight: usize,
    pub(crate) open: usize,
    pub(crate) total: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) last_activity: Option<chrono::DateTime<Utc>>,
}

/// Active progress series in this project's journal, newest activity first.
/// Best-effort: returns an empty list when the journal cannot be read.
pub(crate) fn active_series_summary(
    ctx: &Ctx,
    states: &std::collections::BTreeMap<String, crate::state::ChangeState>,
) -> Vec<ActiveSeriesSummary> {
    let Ok(dir) = resolve_dir(&ctx.cwd) else {
        return Vec::new();
    };
    let Ok(events) = read_events(&dir) else {
        return Vec::new();
    };
    let active = series::active_in(&events);
    if active.is_empty() {
        return Vec::new();
    }
    let mut latest_by_file: HashMap<&str, chrono::DateTime<Utc>> = HashMap::new();
    for event in &events {
        if let (Some(file), Some(ts)) = (event.file.as_deref(), event.timestamp()) {
            latest_by_file
                .entry(file)
                .and_modify(|prev| {
                    if ts > *prev {
                        *prev = ts;
                    }
                })
                .or_insert(ts);
        }
    }
    let mut rows: Vec<ActiveSeriesSummary> = active
        .into_iter()
        .map(|s| {
            let topic = parse_artifact_name(&s.file)
                .map(|(_, topic, _)| topic)
                .unwrap_or_else(|| s.file.clone());
            let mut total = 0;
            let mut complete = 0;
            let mut in_flight = 0;
            let mut open = 0;
            for item in s.items.iter().filter(|item| item.stands()) {
                total += 1;
                if item.state == series::ItemState::Done {
                    complete += 1;
                } else if let Some(change_id) = item.change.as_deref() {
                    if item.project.is_none() {
                        match states.get(change_id) {
                            Some(st)
                                if st.closure.as_ref().is_some_and(|c| {
                                    c.outcome == crate::model::Closure::Integrated
                                }) =>
                            {
                                complete += 1;
                            }
                            Some(st) if !st.is_closed() => {
                                in_flight += 1;
                            }
                            _ => {
                                open += 1;
                            }
                        }
                    } else {
                        in_flight += 1;
                    }
                } else {
                    open += 1;
                }
            }
            let last_activity = latest_by_file.get(s.file.as_str()).copied().or_else(|| {
                s.started_at
                    .as_deref()
                    .and_then(|raw| chrono::DateTime::parse_from_rfc3339(raw).ok())
                    .map(|dt| dt.with_timezone(&Utc))
            });
            ActiveSeriesSummary {
                file: s.file,
                topic,
                title: s.title,
                complete,
                in_flight,
                open,
                total,
                last_activity,
            }
        })
        .collect();
    rows.sort_by(|a, b| {
        b.last_activity
            .cmp(&a.last_activity)
            .then_with(|| b.file.cmp(&a.file))
    });
    rows
}
