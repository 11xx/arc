use super::*;

#[derive(Serialize)]
pub(super) struct JournalInventory {
    schema: &'static str,
    journal_dir: String,
    anchor: Option<String>,
    observed_at: String,
    ledger: InventoryLedger,
    pub(super) items: Vec<ArtifactEntry>,
    /// Patchsets that recorded each artifact among the links that framed
    /// them, keyed by filename. Kept beside the artifact rows rather than on
    /// them so the projections that reuse a row keep their shape.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    patchset_citations: BTreeMap<String, Vec<PatchsetCitation>>,
    #[serde(skip)]
    pub(super) questions: Vec<WorkspaceQuestion>,
    /// The events the inventory was read from, for a view that derives more
    /// from the same read.
    #[serde(skip)]
    pub(super) events: Vec<JournalEvent>,
}

#[derive(Clone, Serialize)]
pub(crate) struct InventoryLedger {
    pub(super) state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) reason: Option<String>,
}

/// Every change's state, through the read's own rewrites, so a process that
/// shares reads reduces each change once across all its views.
pub(super) fn all_changes_in(store: &Store) -> Result<Vec<ChangeState>> {
    Ok(store.all_states_shared()?.into_vec())
}

/// The promotion state a plan's row carries: `Closed` once at least one
/// change names the plan and every one of them has closed. A plan nobody
/// promoted, or one with work still open, carries no state and stays an
/// ordinary queue row.
pub(super) fn promotion_state_of(
    kind: &str,
    promotions: Option<&[InventoryPromotion]>,
) -> Option<PromotionState> {
    if kind != JournalKind::Plan.as_str() {
        return None;
    }
    let promotions = promotions?;
    (!promotions.is_empty()
        && promotions
            .iter()
            .all(|promotion| promotion.status == "closed"))
    .then_some(PromotionState::Closed)
}

/// Whether `filename` names a still-open plan that at least one change
/// promoted and every one of them has closed. The closure advice reads this;
/// it consumes nothing and writes nothing.
pub(crate) fn last_promotion_closed(store: &Store, filename: &str) -> Result<bool> {
    // Another project's journal counts promotions this ledger cannot see, and
    // only that project may consume the plan.
    if split_qualified(filename).is_some() {
        return Ok(false);
    }
    if parse_artifact_name(filename).is_none_or(|(_, _, kind)| kind != JournalKind::Plan.as_str()) {
        return Ok(false);
    }
    if store.rewrites().is_err() {
        return Ok(false);
    }
    let journal_dir = store
        .review_context_git_dir()
        .and_then(|git_dir| {
            let candidate = git_dir
                .file_name()
                .filter(|name| *name == ".git")
                .and_then(|_| git_dir.parent())
                .unwrap_or(git_dir);
            resolve_dir(candidate).ok()
        })
        .or_else(|| {
            std::env::current_dir()
                .ok()
                .and_then(|cwd| resolve_dir(&cwd).ok())
        });
    if let Some(dir) = journal_dir.filter(|dir| dir.is_dir()) {
        if !dir.join(filename).is_file() {
            return Ok(false);
        }
        if let Ok(events) = read_events(&dir) {
            if is_consumed(&events, filename) {
                return Ok(false);
            }
        }
    }
    let changes = all_changes_in(store)?;
    let promotions = inventory_promotions(&changes, filename);
    Ok(!promotions.is_empty()
        && promotions
            .iter()
            .all(|promotion| promotion.status == "closed"))
}

pub(super) fn inventory_promotions<'a>(
    changes: impl IntoIterator<Item = &'a ChangeState>,
    filename: &str,
) -> Vec<InventoryPromotion> {
    let mut promotions = Vec::new();
    for change in changes {
        if change.journal_ref.as_deref() == Some(filename) {
            promotions.push(InventoryPromotion {
                change_id: change.change_id.clone(),
                status: if change.is_closed() { "closed" } else { "open" }.to_string(),
                basis: "journal_ref".to_string(),
                brief_event_id: None,
                brief_version: None,
                slice: None,
                source_digest: None,
                plan_source: None,
                stage: stage_label(change),
                closure: change.closure.clone(),
                repository_id: None,
                anchor: None,
            });
        }
        for (version, brief) in change.briefs.iter().enumerate() {
            if brief.plan_ref.as_deref() != Some(filename) {
                continue;
            }
            promotions.push(InventoryPromotion {
                change_id: change.change_id.clone(),
                status: if change.is_closed() { "closed" } else { "open" }.to_string(),
                basis: "brief.plan_ref".to_string(),
                brief_event_id: Some(brief.event_id.clone()),
                brief_version: Some(version + 1),
                slice: brief.plan_slice.clone(),
                source_digest: brief
                    .plan_source
                    .as_ref()
                    .map(|source| source.sha256.clone()),
                plan_source: brief.plan_source.clone(),
                stage: stage_label(change),
                closure: change.closure.clone(),
                repository_id: None,
                anchor: None,
            });
        }
    }
    promotions
        .sort_by(|a, b| (&a.change_id, a.brief_version).cmp(&(&b.change_id, b.brief_version)));
    promotions
}

/// Promoting ledgers read once per anchor for one observation, each judged by
/// one privilege scope for the whole observation.
#[derive(Default)]
pub(super) struct ForeignLedgers {
    stores: HashMap<String, Option<ForeignLedger>>,
}

pub(super) struct ForeignLedger {
    store: Store,
    scope: std::cell::OnceCell<Option<std::sync::Arc<crate::import_authorization::PrivilegeScope>>>,
}

impl ForeignLedgers {
    fn change(&mut self, promotion: &ForeignPromotion) -> Option<ChangeState> {
        let anchor = promotion.anchor.as_deref()?;
        let ledger = self
            .stores
            .entry(anchor.to_string())
            .or_insert_with(|| {
                Store::resolve_root(Path::new(anchor))
                    .ok()
                    .and_then(|root| Store::open_at_for(&root, Path::new(anchor)).ok().flatten())
                    .map(|store| ForeignLedger {
                        store,
                        scope: Default::default(),
                    })
            })
            .as_ref()
            .filter(|ledger| ledger.store.repository_id == promotion.repository_id)?;
        let store = &ledger.store;
        let rewrites = store.rewrites().ok()?;
        let scope = ledger
            .scope
            .get_or_init(|| store.privilege_scope().ok())
            .as_ref()?;
        store
            .project_state_in(
                scope,
                &store.load_events(&promotion.change_id).ok()?,
                &rewrites,
            )
            .ok()
    }
}

pub(super) fn project_inventory(
    ctx: &Ctx,
    hot: &Path,
    project: &Path,
    file: Option<&str>,
    archived: bool,
    kind: Option<&str>,
    all_artifacts: bool,
) -> Result<JournalInventory> {
    project_inventory_bounded(ctx, hot, project, file, archived, kind, all_artifacts, None)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn project_inventory_bounded(
    ctx: &Ctx,
    hot: &Path,
    project: &Path,
    file: Option<&str>,
    archived: bool,
    kind: Option<&str>,
    all_artifacts: bool,
    max_items: Option<usize>,
) -> Result<JournalInventory> {
    project_inventory_bounded_with_states(
        ctx,
        hot,
        project,
        file,
        archived,
        kind,
        all_artifacts,
        max_items,
        None,
        true,
    )
}

pub(super) fn pending_transition_in(dir: &Path, index: &FileIndex, file: &str) -> bool {
    let related = index.of(file);
    if relocation(related, file).is_some() {
        return false;
    }
    related.iter().any(|event| {
        event.event == "transition"
            && event.file.as_deref() == Some(file)
            && !event.creates_artifact_in(dir, |target| index.of(target))
    })
}

pub(super) fn artifact_availability_indexed(
    consumed: bool,
    claim_covered: bool,
    claims: &[ArtifactClaim],
    now: DateTime<Utc>,
) -> (Availability, Option<ClaimHistory>) {
    if consumed {
        return (Availability::Terminal, None);
    }
    let open: Vec<&ArtifactClaim> = claims.iter().filter(|claim| claim.is_open()).collect();
    if open
        .iter()
        .any(|claim| state::claim_timing_at(&claim.state, now).active)
    {
        return (Availability::Occupied, None);
    }
    if !open.is_empty() {
        return (Availability::Reclaimable, None);
    }
    let history = if claims.is_empty() {
        Some(match claim_covered {
            true => ClaimHistory::NeverStarted,
            false => ClaimHistory::Unknown,
        })
    } else {
        None
    };
    (Availability::Available, history)
}

pub(super) fn verified_event_for(
    related: &[JournalEvent],
    filename: &str,
) -> Option<projection_cache::CachedVerifiedEvent> {
    let event = related
        .iter()
        .rev()
        .find(|event| event.event == "verified" && event.file.as_deref() == Some(filename))?;
    Some(projection_cache::CachedVerifiedEvent {
        revision: event.verified_revision.clone(),
        scope: event.verified_scope.clone(),
        timestamp: event.ts.clone(),
        actor: event.actor.clone(),
        on_behalf_of: event.on_behalf_of.clone(),
        model: event.model.clone(),
        harness: event.harness().map(str::to_string),
        session: event.session().map(str::to_string),
        session_link: event.session_link.clone(),
    })
}

pub(super) struct ProjectedRow {
    entry: ArtifactEntry,
    cached: projection_cache::CachedInventoryItem,
    citations: Vec<PatchsetCitation>,
}

pub(super) struct InventoryProjectionEnv<'a> {
    hot: &'a Path,
    selected_dir: &'a Path,
    archived: bool,
    index: &'a FileIndex,
    claim_capability_pos: Option<usize>,
    first_event_pos: &'a HashMap<&'a str, usize>,
    observed: DateTime<Utc>,
    lanes: &'a [LaneEntry],
    caller: Option<&'a LaneOwner>,
    current_revision: Option<&'a str>,
    rewrites: Option<&'a crate::rewrite::RewriteMap>,
    ledger: &'a InventoryLedger,
    ledger_summary: Option<&'a projection_cache::CachedLedgerSummary>,
    questions_by_file: &'a HashMap<&'a str, Vec<WorkspaceQuestion>>,
    all_questions_by_file: &'a HashMap<&'a str, Vec<&'a OpenQuestion>>,
    conclusions_by_topic: &'a HashMap<String, Vec<(String, String)>>,
}

pub(super) fn concluded_by_for_plan(
    file_kind: &str,
    topic: &str,
    plan_ts: &str,
    archived: bool,
    consumed: bool,
    conclusions_by_topic: &HashMap<String, Vec<(String, String)>>,
) -> Option<String> {
    if file_kind != JournalKind::Plan.as_str() || archived || consumed {
        return None;
    }
    let candidates = conclusions_by_topic.get(topic)?;
    let plan_parsed = parse_artifact_timestamp(plan_ts);
    candidates
        .iter()
        .find(
            |(c_ts, _)| match (parse_artifact_timestamp(c_ts), plan_parsed) {
                (Some(c), Some(p)) => c >= p,
                _ => c_ts.as_str() >= plan_ts,
            },
        )
        .map(|(_, file)| file.clone())
}

pub(super) fn project_one_inventory_item(
    env: &InventoryProjectionEnv<'_>,
    name: &str,
    body_cache: &mut HashMap<String, String>,
    known_digests: &mut HashMap<String, String>,
) -> Result<Option<ProjectedRow>> {
    let related = env.index.of(name);
    ensure_storage_settled(env.hot, related, name)?;
    let Some((ts, topic, file_kind)) = parse_artifact_name(name) else {
        return Ok(None);
    };
    let claims = artifact_claims(related, name);
    let superseded = superseded_checkpoints(&claims);
    let is_pending_transition = pending_transition_in(env.hot, env.index, name);
    let consumed = is_consumed(related, name);
    let claim_covered = env.claim_capability_pos.is_some_and(|cap| {
        env.first_event_pos
            .get(name)
            .is_some_and(|&filed| cap < filed)
    });
    let (availability, claim_history) = if is_pending_transition {
        (Availability::PendingTransition, None)
    } else {
        artifact_availability_indexed(consumed, claim_covered, &claims, env.observed)
    };
    let (resolution_value, resolution_basis) = artifact_resolution(related, name);
    let (last_position_at, has_archived_positions) = position_metadata(related, name);
    let questions = env.questions_by_file.get(name).cloned().unwrap_or_default();
    // Reading the body is part of the observation: an unreadable file
    // must not be presented as a successfully observed empty heading.
    if !body_cache.contains_key(name) {
        let text = std::fs::read_to_string(env.selected_dir.join(name))
            .with_context(|| format!("cannot read artifact {name}"))?;
        if !env.archived {
            known_digests.insert(
                format!("hot/{name}"),
                projection_cache::sha256_hex(text.as_bytes()),
            );
        }
        body_cache.insert(name.to_string(), text);
    }
    let body = body_cache.get(name).map(String::as_str).unwrap_or("");
    let mut checkpoint_tips = Vec::new();
    let mut blockers = Vec::new();
    for claim in &claims {
        for tip in claim.tip_checkpoints(&superseded) {
            checkpoint_tips.push(serde_json::json!({"claim_id": claim.state.claim_id, "claim_open": claim.is_open(), "checkpoint": tip}));
        }
        if let Some(blocker) = &claim.blocker {
            blockers.push(serde_json::json!({"claim_id": claim.state.claim_id, "claim_open": claim.is_open(), "reference": blocker, "typed": artifact_blocker_ref(blocker)}));
        }
        for checkpoint in &claim.checkpoints {
            if let Some(blocker) = &checkpoint.blocker {
                blockers.push(serde_json::json!({"claim_id": claim.state.claim_id, "claim_open": claim.is_open(), "checkpoint_id": checkpoint.checkpoint_id, "reference": blocker, "typed": artifact_blocker_ref(blocker)}));
            }
        }
    }
    let amendments = Amendments::collect(related, name);
    let promotions = env
        .ledger_summary
        .map(|summary| summary.promotions_for(name));
    let citations = env
        .ledger_summary
        .map(|summary| summary.citations_for(name))
        .unwrap_or_default();
    let promotion_state = promotion_state_of(&file_kind, promotions.as_deref());
    let concluded_by = concluded_by_for_plan(
        &file_kind,
        &topic,
        &ts,
        env.archived,
        consumed,
        env.conclusions_by_topic,
    );
    let question_history = env
        .all_questions_by_file
        .get(name)
        .into_iter()
        .flat_map(|qs| qs.iter())
        .map(|question| {
            let answer = amendments.settlement(&question.question);
            let state = if answer.is_none() {
                "unanswered"
            } else if amendments.answer_stands(&question.question) {
                "answered"
            } else {
                "retracted"
            };
            serde_json::json!({"question": question, "state": state, "answer": answer.and_then(|settlement| amendments.answer_field(&question.question, "option", settlement.option.as_deref()))})
        })
        .collect();
    let latest_position_ts = related
        .iter()
        .filter(|event| event.event == "position" && event.file.as_deref() == Some(name))
        .filter_map(JournalEvent::timestamp)
        .max();
    let age_seconds = if file_kind == "discussion" {
        latest_position_ts
            .map(|activity| {
                env.observed
                    .signed_duration_since(activity)
                    .num_seconds()
                    .max(0) as u64
            })
            .or_else(|| artifact_age_seconds(env.observed, &ts))
    } else {
        artifact_age_seconds(env.observed, &ts)
    };
    let standing_amendment_count = if file_kind == JournalKind::Discussion.as_str() {
        None
    } else {
        let standing = position_events(related, name)
            .into_iter()
            .filter(|event| !amendments.position_retracted(event))
            .count();
        (standing > 0).then_some(standing)
    };
    let verified_event = verified_event_for(related, name);
    let parked = (!env.archived)
        .then(|| park_info(related, name, &file_kind))
        .flatten();
    let tier = effective_tier(&file_kind, parked.is_some());
    let entry = ArtifactEntry {
        file: name.to_string(),
        timestamp: ts.clone(),
        filed_at: filed_at_of(&ts),
        timestamp_status: TimestampStatus::classify(&ts).as_str(),
        topic: topic.clone(),
        kind: Some(file_kind.clone()),
        heading: amended_heading_from_body(&amendments, body),
        age_seconds,
        lane: lane_for_topic(env.lanes, &topic, env.caller),
        change: env
            .ledger_summary
            .and_then(|summary| summary.change_annotation(&topic, name)),
        verification: verification_stamp(related, name, env.current_revision, env.rewrites),
        amendments: standing_amendment_count,
        sources: queue_sources(related, name),
        claims,
        availability: Some(availability),
        claim_history,
        storage: if env.archived {
            "archived".to_string()
        } else {
            "hot".to_string()
        },
        resolution: resolution_value,
        resolution_basis,
        last_position_at,
        has_archived_positions,
        questions,
        promotions,
        promotion_state,
        concluded_by,
        feedback_key: artifact_feedback_key(related, name),
        route: artifact_feedback_route(related, name),
        parked,
        facts: InventoryFacts {
            observed_at: Some(env.observed),
            tier: Some(tier),
            ledger: Some(env.ledger.clone()),
            checkpoint_tips,
            blockers,
            question_history,
        },
    };
    let cached = projection_cache::CachedInventoryItem::from_entry(
        &entry,
        latest_position_ts,
        verified_event,
        is_pending_transition,
        consumed,
        claim_covered,
    );
    Ok(Some(ProjectedRow {
        entry,
        cached,
        citations,
    }))
}

pub(super) fn foreign_promotions_map(
    events: &[JournalEvent],
) -> BTreeMap<String, Vec<InventoryPromotion>> {
    let mut ledgers = ForeignLedgers::default();
    let mut by_file: BTreeMap<String, Vec<InventoryPromotion>> = BTreeMap::new();
    for event in events {
        if event.event != "promoted" || !event.known() {
            continue;
        }
        let (Some(filename), Some(promotion)) = (event.file.as_deref(), event.promotion.as_ref())
        else {
            continue;
        };
        let change = ledgers.change(promotion);
        by_file
            .entry(filename.to_string())
            .or_default()
            .push(InventoryPromotion {
                change_id: promotion.change_id.clone(),
                status: match &change {
                    Some(change) if change.is_closed() => "closed",
                    Some(_) => "open",
                    None => "unknown",
                }
                .to_string(),
                basis: promotion.basis.clone(),
                brief_event_id: promotion.brief_event_id.clone(),
                brief_version: None,
                slice: promotion.slice.clone(),
                source_digest: None,
                plan_source: None,
                stage: change
                    .as_ref()
                    .map_or_else(|| "unknown".to_string(), stage_label),
                closure: change.and_then(|change| change.closure),
                repository_id: Some(promotion.repository_id.clone()),
                anchor: promotion.anchor.clone(),
            });
    }
    by_file
}

pub(super) fn question_dispositions_from_all(
    dir: &Path,
    index: &FileIndex,
    events: &[JournalEvent],
    all_questions: &[OpenQuestion],
) -> (Vec<OpenQuestion>, Vec<WorkspaceQuestion>) {
    let answered = answered_questions_in(events);
    let (archived, relocated) = archived_and_relocated_files(events);
    let unanswered: Vec<OpenQuestion> = all_questions
        .iter()
        .filter(|q| !answered.contains(&(q.file.as_str(), q.question.as_str())))
        .cloned()
        .collect();
    let archive = archive_dir(dir);
    let rows: Vec<WorkspaceQuestion> = unanswered
        .iter()
        .map(|question| {
            let file = question.file.as_str();
            let disposition = if is_consumed(index.of(file), file) {
                QuestionDisposition::Consumed
            } else if relocated.contains(file) {
                QuestionDisposition::Missing
            } else if archived.contains(file)
                || (!dir.join(file).is_file() && archive.join(file).is_file())
            {
                QuestionDisposition::Archived
            } else if dir.join(file).is_file() {
                QuestionDisposition::Open
            } else {
                QuestionDisposition::Missing
            };
            WorkspaceQuestion {
                question: question.clone(),
                disposition,
            }
        })
        .collect();
    let open = rows
        .iter()
        .filter(|row| row.disposition == QuestionDisposition::Open)
        .map(|row| row.question.clone())
        .collect();
    (open, rows)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn project_inventory_bounded_with_states(
    ctx: &Ctx,
    hot: &Path,
    project: &Path,
    file: Option<&str>,
    archived: bool,
    kind: Option<&str>,
    all_artifacts: bool,
    max_items: Option<usize>,
    shared_states: Option<SharedStatesHint<'_>>,
    try_cache: bool,
) -> Result<JournalInventory> {
    if let Some(kind) = kind {
        if !is_actionable_kind(kind) {
            bail!("--kind {kind} is not actionable; inventory accepts todo|handoff|plan|discussion|later|feature-request|feedback");
        }
    }
    if let Some(file) = file {
        if file.contains(['/', '\\']) || parse_artifact_name(file).is_none() {
            bail!("{file:?} is not a journal artifact filename");
        }
    }
    let hot = hot.to_path_buf();
    let selected_dir = if archived {
        archive_dir(&hot)
    } else {
        hot.clone()
    };
    let events = read_events(&hot)?;
    let observed = Utc::now();

    let mut opened_store: Option<Store> = None;
    let mut cached_projection: Option<projection_cache::CachedJournalProjection> = None;
    let (ledger, ledger_summary, rewrites) = match Store::resolve_root(project) {
        Ok(root) => match Store::open_at_for(&root, project) {
            Ok(Some(store)) => {
                let hit = if try_cache {
                    projection_cache::read(&store, &hot)
                } else {
                    None
                };
                if let Some(cached) = hit {
                    let rewrites =
                        crate::rewrite::RewriteMap::from_cache(cached.ledger.rewrites.clone());
                    let summary = cached.ledger.clone();
                    cached_projection = Some(cached);
                    opened_store = Some(store);
                    (
                        InventoryLedger {
                            state: "readable",
                            reason: None,
                        },
                        Some(summary),
                        Some(rewrites),
                    )
                } else {
                    let rewrites = store.rewrites().ok();
                    let loaded: Result<crate::store::AllStates> = rewrites
                        .as_ref()
                        .context("rewrite map unreadable")
                        .and_then(|_| {
                            if let Some(hint) = shared_states.as_ref() {
                                if hint.all_readable
                                    && canonical_dir(&store.root) == canonical_dir(hint.store_root)
                                {
                                    return Ok(crate::store::AllStates::Shared(
                                        std::sync::Arc::clone(hint.states),
                                    ));
                                }
                            }
                            store.all_states_shared()
                        });
                    let reason = loaded.as_ref().err().map(|e| format!("{e:#}"));
                    let state = if reason.is_none() {
                        "readable"
                    } else {
                        "unreadable"
                    };
                    let summary = match (&rewrites, loaded) {
                        (Some(rewrites), Ok(changes)) => {
                            let foreign = foreign_promotions_map(&events);
                            Some(projection_cache::CachedLedgerSummary::from_changes(
                                rewrites,
                                changes.iter(),
                                foreign,
                            ))
                        }
                        _ => None,
                    };
                    if state == "readable" {
                        opened_store = Some(store);
                    }
                    (InventoryLedger { state, reason }, summary, rewrites)
                }
            }
            Ok(None) => {
                let empty_rewrites = crate::rewrite::RewriteMap::default();
                let foreign = foreign_promotions_map(&events);
                let summary = projection_cache::CachedLedgerSummary::from_changes(
                    &empty_rewrites,
                    std::iter::empty(),
                    foreign,
                );
                (
                    InventoryLedger {
                        state: "absent",
                        reason: None,
                    },
                    Some(summary),
                    Some(empty_rewrites),
                )
            }
            Err(error) => (
                InventoryLedger {
                    state: "unreadable",
                    reason: Some(error.to_string()),
                },
                None,
                None,
            ),
        },
        Err(error) => (
            InventoryLedger {
                state: "unreadable",
                reason: Some(error.to_string()),
            },
            None,
            None,
        ),
    };

    let active_lanes = active_lanes_from_journal(&events);
    let lanes = projection_cache::CachedActiveLane::materialize(&active_lanes, observed);
    let caller = caller_owner(ctx);
    let index = FileIndex::new(&events);
    let claim_capability_pos = capability(&events, ARTIFACT_CLAIM_CAPABILITY).map(|m| m.position);
    let mut first_event_pos: HashMap<&str, usize> = HashMap::new();
    for (pos, event) in events.iter().enumerate() {
        if let Some(f) = event.file.as_deref() {
            first_event_pos.entry(f).or_insert(pos);
        }
    }

    let all_questions = questions_from(&hot, &events, true)?;
    let (open_questions, question_rows) =
        question_dispositions_from_all(&hot, &index, &events, &all_questions);
    let mut questions_by_file: HashMap<&str, Vec<WorkspaceQuestion>> = HashMap::new();
    for q in &question_rows {
        questions_by_file
            .entry(q.question.file.as_str())
            .or_default()
            .push(q.clone());
    }
    let mut all_questions_by_file: HashMap<&str, Vec<&OpenQuestion>> = HashMap::new();
    for q in &all_questions {
        all_questions_by_file
            .entry(q.file.as_str())
            .or_default()
            .push(q);
    }

    let current_revision = gitio::head_if_present(project).ok().flatten();
    let pinned = pins::pinned_files(&events);
    let all_hot_sorted = if !archived && file.is_none() {
        Some(sorted_artifact_names(&hot)?)
    } else {
        None
    };

    let mut conclusions_by_topic: HashMap<String, Vec<(String, String)>> = HashMap::new();
    let mut seen_conclusions: HashSet<String> = HashSet::new();
    let cold_dir = archive_dir(&hot);
    let conclusion_candidates: Vec<String> = match &all_hot_sorted {
        Some(hot_names) => hot_names.clone(),
        None => sorted_artifact_names(&hot).unwrap_or_default(),
    };
    for cand in conclusion_candidates {
        if let Some((c_ts, c_topic, c_kind)) = parse_artifact_name(&cand) {
            if c_kind == JournalKind::Conclusion.as_str() && seen_conclusions.insert(cand.clone()) {
                conclusions_by_topic
                    .entry(c_topic)
                    .or_default()
                    .push((c_ts, cand));
            }
        }
    }
    for event in &events {
        let Some(f) = event.file.as_deref() else {
            continue;
        };
        if seen_conclusions.contains(f) {
            continue;
        }
        let Some((c_ts, c_topic, c_kind)) = parse_artifact_name(f) else {
            continue;
        };
        if c_kind == JournalKind::Conclusion.as_str()
            && (hot.join(f).is_file() || cold_dir.join(f).is_file())
            && seen_conclusions.insert(f.to_string())
        {
            conclusions_by_topic
                .entry(c_topic)
                .or_default()
                .push((c_ts, f.to_string()));
        }
    }
    for list in conclusions_by_topic.values_mut() {
        list.sort_by(|a, b| b.1.cmp(&a.1));
    }

    let names = if let Some(file) = file {
        if !selected_dir.join(file).is_file() {
            bail!("no such artifact {file} in {}", selected_dir.display());
        }
        vec![file.to_string()]
    } else {
        let source_names = match &all_hot_sorted {
            Some(hot_names) => hot_names.clone(),
            None => sorted_artifact_names(&selected_dir)?,
        };
        let mut names: Vec<String> = source_names
            .into_iter()
            .filter(|name| {
                parse_artifact_name(name).is_some_and(|(_, _, file_kind)| {
                    kind.is_none_or(|wanted| wanted == file_kind)
                        && (all_artifacts || is_actionable_kind(&file_kind))
                        && (all_artifacts || archived || !is_consumed(index.of(name), name))
                        && (all_artifacts || !pinned.contains(name))
                })
            })
            .collect();
        if let Some(max_items) = max_items {
            names.truncate(max_items);
        }
        names
    };

    let env = InventoryProjectionEnv {
        hot: &hot,
        selected_dir: &selected_dir,
        archived,
        index: &index,
        claim_capability_pos,
        first_event_pos: &first_event_pos,
        observed,
        lanes: &lanes,
        caller: caller.as_ref(),
        current_revision: current_revision.as_deref(),
        rewrites: rewrites.as_ref(),
        ledger: &ledger,
        ledger_summary: ledger_summary.as_ref(),
        questions_by_file: &questions_by_file,
        all_questions_by_file: &all_questions_by_file,
        conclusions_by_topic: &conclusions_by_topic,
    };

    let mut items = Vec::with_capacity(names.len());
    let mut patchset_citations: BTreeMap<String, Vec<PatchsetCitation>> = BTreeMap::new();
    let mut body_cache: HashMap<String, String> = HashMap::new();
    let mut known_digests: HashMap<String, String> = HashMap::new();
    let mut projected_cached: HashMap<String, projection_cache::CachedInventoryItem> =
        HashMap::new();

    for name in &names {
        if let Some(row) =
            project_one_inventory_item(&env, name, &mut body_cache, &mut known_digests)?
        {
            if !row.citations.is_empty() {
                patchset_citations.insert(name.clone(), row.citations);
            }
            if !archived {
                projected_cached.insert(name.clone(), row.cached);
            }
            items.push(row.entry);
        }
    }

    // Best-effort population of the derived projection cache on a cache miss
    // when the ledger is readable. Failures computing supplemental cached
    // views never fail the caller's command.
    if cached_projection.is_none() && ledger_summary.is_some() {
        if let Some(store) = opened_store.as_ref() {
            if let Ok(hot_sorted) = match all_hot_sorted {
                Some(v) => Ok(v),
                None => sorted_artifact_names(&hot),
            } {
                let hot_env = InventoryProjectionEnv {
                    selected_dir: &hot,
                    archived: false,
                    ..env
                };
                let open_names: Vec<&str> = hot_sorted
                    .iter()
                    .map(String::as_str)
                    .filter(|name| {
                        parse_artifact_name(name).is_some_and(|(_, _, file_kind)| {
                            is_actionable_kind(&file_kind)
                                && !is_consumed(index.of(name), name)
                                && !pinned.contains(*name)
                        })
                    })
                    .collect();
                let recent_limit = projection_cache::CATCHUP_RECENT_CACHE_LIMIT;
                let hot_recent_complete = hot_sorted.len() <= recent_limit;
                let recent_names: Vec<&str> = hot_sorted
                    .iter()
                    .take(recent_limit)
                    .map(String::as_str)
                    .collect();

                let mut build_cached_list =
                    |list: &[&str]| -> Option<Vec<projection_cache::CachedInventoryItem>> {
                        let mut out = Vec::with_capacity(list.len());
                        for &name in list {
                            if let Some(existing) = projected_cached.get(name) {
                                out.push(existing.clone());
                                continue;
                            }
                            let row = project_one_inventory_item(
                                &hot_env,
                                name,
                                &mut body_cache,
                                &mut known_digests,
                            )
                            .ok()??;
                            projected_cached.insert(name.to_string(), row.cached.clone());
                            out.push(row.cached);
                        }
                        Some(out)
                    };

                let cached_lists = (
                    build_cached_list(&open_names),
                    build_cached_list(&recent_names),
                );
                if let (Some(hot_open_items), Some(hot_recent_items)) = cached_lists {
                    if let (Ok(memories), Ok(pin_rows)) = (
                        live_memories_from(&hot, &events),
                        pins::pin_rows_from(&hot, &events),
                    ) {
                        let known_rendered: Vec<String> = events
                            .iter()
                            .filter(|event| event.known())
                            .map(render_event)
                            .collect();
                        let tail_complete = known_rendered.len() <= recent_limit;
                        let tail_start = known_rendered.len().saturating_sub(recent_limit);
                        let tail_lines = known_rendered[tail_start..].to_vec();
                        let workbench_events: Vec<JournalEvent> = events
                            .iter()
                            .filter(|event| event.event.starts_with("workbench-"))
                            .cloned()
                            .collect();
                        if let Some(summary) = ledger_summary {
                            let snapshot = projection_cache::ProjectionSnapshot {
                                ledger: summary,
                                foreign_targets: projection_cache::collect_foreign_targets(&events),
                                active_lanes,
                                workbench_events,
                                questions_with_disposition: question_rows.clone(),
                                open_questions,
                                memories: memories
                                    .iter()
                                    .map(projection_cache::CachedMemoryEntry::from_entry)
                                    .collect(),
                                pins: pin_rows.iter().map(pins::CachedPinRow::from_row).collect(),
                                tail_lines,
                                tail_complete,
                                hot_open_items,
                                hot_recent_items,
                                hot_recent_complete,
                                known_journal_digests: known_digests,
                            };
                            projection_cache::write(store, &hot, snapshot);
                        }
                    }
                }
            }
        }
    }

    Ok(JournalInventory {
        schema: "arc-journal-inventory/6",
        journal_dir: hot.display().to_string(),
        anchor: project.is_dir().then(|| project.display().to_string()),
        observed_at: observed.to_rfc3339_opts(SecondsFormat::AutoSi, true),
        ledger,
        items,
        patchset_citations,
        questions: question_rows,
        events,
    })
}

/// Every artifact the selected store holds, with the inventory projection's
/// storage, resolution, claim, and promotion facts. Shared with the workspace
/// reconciliation so one projection answers what a project tour would.
pub(crate) fn inventory_artifacts(
    ctx: &Ctx,
    hot: &Path,
    project: &Path,
    archived: bool,
) -> Result<Vec<ArtifactEntry>> {
    Ok(project_inventory(ctx, hot, project, None, archived, None, true)?.items)
}

/// A lightweight library row. Events supply amendments and fate; reading a
/// body is limited to the same first-heading lookup the actionable rows use.
#[derive(Debug, Serialize)]
pub(crate) struct LibraryEntry {
    file: String,
    path: String,
    #[serde(skip)]
    pub(crate) heading: Option<String>,
    kind: String,
    pub(crate) topic: String,
    timestamp: String,
    filed_at: Option<String>,
    changed_at: Option<DateTime<Utc>>,
    storage: &'static str,
    status: &'static str,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pinned: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    parked: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    resolution: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    resolution_basis: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    superseded_by: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    superseded_by_relocated: bool,
}

/// All hot and archived artifacts, plus recorded relocation tombstones, in
/// descending filename order. Each artifact's events are indexed once, so a
/// library read does not reconcile every body or scan the whole log per row.
pub(crate) fn library_artifacts(hot: &Path) -> Result<Vec<LibraryEntry>> {
    let events = read_events(hot)?;
    let indexed = FileIndex::new(&events);
    let facts = reconciliation_facts_from(hot, &events);
    let cold = archive_dir(hot);
    let mut locations = BTreeMap::new();
    for (dir, storage) in [(cold.as_path(), "archived"), (hot, "hot")] {
        for file in sorted_artifact_names(dir)? {
            locations.insert(file, (dir.to_path_buf(), storage));
        }
    }
    for (file, destination) in &facts.relocated {
        let path = Path::new(destination);
        if let Some(parent) = path.parent() {
            locations.insert(file.clone(), (parent.to_path_buf(), "relocated"));
        }
    }
    let mut rows = Vec::with_capacity(locations.len());
    for (file, (dir, storage)) in locations.into_iter().rev() {
        let Some((timestamp, topic, kind)) = parse_artifact_name(&file) else {
            continue;
        };
        let related = indexed.of(&file);
        let (resolution, resolution_basis) = artifact_resolution(related, &file);
        let superseded_by = facts.successors.get(&file).cloned();
        let status = if storage == "relocated" {
            "relocated"
        } else if superseded_by.is_some() {
            "superseded"
        } else if facts.consumed.contains_key(&file) {
            "consumed"
        } else if storage == "archived" {
            "archived"
        } else if is_actionable_kind(&kind) || resolution.as_deref() == Some("unresolved") {
            "unresolved"
        } else {
            "present"
        };
        let path = facts
            .relocated
            .get(&file)
            .map_or_else(|| dir.join(&file), PathBuf::from);
        let heading = if storage == "relocated" {
            Amendments::collect(related, &file)
                .title()
                .map(|title| format!("# {title}"))
                .or_else(|| first_heading(&path))
        } else {
            amended_heading(related, &dir, &file)
        };
        rows.push(LibraryEntry {
            filed_at: filed_at_of(&timestamp),
            pinned: pins::is_pinned(related, &file),
            parked: storage == "hot" && is_parked(related, &file, &kind),
            changed_at: related
                .iter()
                .filter(|event| event.known())
                .filter_map(JournalEvent::timestamp)
                .max(),
            path: std::path::absolute(path)?.display().to_string(),
            file,
            heading,
            kind,
            topic,
            timestamp,
            storage,
            status,
            resolution,
            resolution_basis,
            superseded_by_relocated: superseded_by
                .as_ref()
                .is_some_and(|successor| facts.relocated.contains_key(successor)),
            superseded_by,
        });
    }
    Ok(rows)
}

/// What the event log says about an artifact's place in the queues, for a
/// reconciliation across two collections: which files a consumption terminal
/// closed, and which file a transition superseded. The events live in the hot
/// journal whichever store holds the artifact, so a cold artifact keeps its
/// explanation.
#[derive(Default)]
pub(crate) struct ReconciliationFacts {
    /// Consumption outcome per consumed artifact filename.
    pub consumed: HashMap<String, String>,
    /// Successor filename per superseded artifact filename.
    pub successors: HashMap<String, String>,
    /// Destination per artifact relocated out of the journal.
    pub relocated: HashMap<String, String>,
}

/// Replay consumption and reversal events once without looking up artifact bodies.
pub(super) fn consumptions_by_file(
    events: &[JournalEvent],
) -> HashMap<&str, Vec<ActiveConsumption<'_>>> {
    let mut active_by_file: HashMap<&str, Vec<ActiveConsumption<'_>>> = HashMap::new();
    for (index, event) in events.iter().enumerate() {
        if !event.known() {
            continue;
        }
        let Some(file) = event.file.as_deref() else {
            continue;
        };
        match event.event.as_str() {
            "consumed" if is_valid_consumption_event(event) => {
                let id = event.consumption_id();
                let list = active_by_file.entry(file).or_default();
                if let Some(existing) = list
                    .iter_mut()
                    .find(|entry| entry.id.is_some() && entry.id == id)
                {
                    existing.index = index;
                    existing.event = event;
                } else {
                    list.push(ActiveConsumption { index, id, event });
                }
            }
            "reopened" => {
                if let Some(list) = active_by_file.get_mut(file) {
                    match event.reopens.as_deref() {
                        Some(target) => list.retain(|entry| entry.id.as_deref() != Some(target)),
                        None => list.clear(),
                    }
                }
            }
            _ => {}
        }
    }
    active_by_file
}

pub(crate) fn consumed_files(events: &[JournalEvent]) -> HashSet<&str> {
    consumptions_by_file(events)
        .into_iter()
        .filter_map(|(file, active)| (!active.is_empty()).then_some(file))
        .collect()
}

pub(crate) fn reconciliation_facts(dir: &Path) -> Result<ReconciliationFacts> {
    Ok(reconciliation_facts_from(dir, &read_events(dir)?))
}

pub(super) fn reconciliation_facts_from(
    dir: &Path,
    events: &[JournalEvent],
) -> ReconciliationFacts {
    let mut facts = ReconciliationFacts::default();
    let mut transition_successors: HashSet<String> = HashSet::new();
    for event in events {
        if !event.known() {
            continue;
        }
        let Some(file) = event.file.as_deref() else {
            continue;
        };
        match event.event.as_str() {
            "transition" => {
                if let Some(source) = event.supersedes.as_deref() {
                    transition_successors.insert(source.to_string());
                    facts
                        .successors
                        .entry(source.to_string())
                        .or_insert_with(|| file.to_string());
                }
            }
            "relocated" => {
                facts.relocated.insert(
                    file.to_string(),
                    event.storage_destination.clone().unwrap_or_default(),
                );
            }
            _ => {}
        }
    }
    for (file, active) in consumptions_by_file(events) {
        let Some(standing) = select_standing_consumption(&active).map(|entry| entry.event) else {
            continue;
        };
        if let Some(outcome) = standing.outcome.as_deref() {
            facts.consumed.insert(file.to_string(), outcome.to_string());
            // A superseded consumption that names an artifact this journal
            // holds as what resolved it records that artifact as its successor,
            // as a transition records the artifact it wrote. A name the
            // journal does not hold, or one that is not a bare artifact name,
            // records none.
            let successor = standing.decision.as_deref().filter(|decision| {
                outcome == "superseded"
                    && standing.decision_project.is_none()
                    && artifact_body_path(dir, decision).is_some()
            });
            if let Some(successor) = successor {
                if !transition_successors.contains(file) {
                    facts
                        .successors
                        .insert(file.to_string(), successor.to_string());
                }
            }
        }
    }
    facts
}

pub(super) fn inventory(
    ctx: &Ctx,
    file: Option<&str>,
    archived: bool,
    kind: Option<&str>,
    json: bool,
) -> Result<i32> {
    let resolution = resolve(&ctx.cwd)?;
    let project = resolution.anchor.as_deref().unwrap_or(&ctx.cwd);
    let mut report = project_inventory(
        ctx,
        &resolution.directory,
        project,
        file,
        archived,
        kind,
        false,
    )?;
    report.anchor = resolution.anchor.map(|p| p.display().to_string());
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!(
            "ledger: {}{}",
            report.ledger.state,
            report
                .ledger
                .reason
                .as_ref()
                .map(|s| format!(" ({s})"))
                .unwrap_or_default()
        );
        for item in &report.items {
            render_open_entry(item);
            for citation in report
                .patchset_citations
                .get(&item.file)
                .into_iter()
                .flatten()
            {
                println!(
                    "  cited by {} {} ({}){}",
                    citation.change_id,
                    citation.patchset_id,
                    citation.digest,
                    citation
                        .via
                        .map(|via| format!(", via {}", via.as_str()))
                        .unwrap_or_default()
                );
            }
        }
        if report.items.is_empty() {
            println!("no inventory items");
        }
    }
    Ok(0)
}
