use super::*;

#[derive(Clone, Serialize)]
pub(crate) struct ArtifactEntry {
    pub(crate) file: String,
    pub(crate) timestamp: String,
    /// The raw filename stamp parsed into time, or null when it does not
    /// parse. Kept beside `timestamp`, which stays the raw filename text.
    pub(crate) filed_at: Option<String>,
    /// How the raw stamp read: `canonical` with the `Z` the journal writes,
    /// `legacy` without it, or `invalid`. An invalid stamp is not a reason to
    /// drop the row: the artifact stays visible with null time.
    pub(crate) timestamp_status: &'static str,
    pub(crate) topic: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) kind: Option<String>,
    pub(crate) heading: Option<String>,
    /// Seconds since the artifact's latest position event for discussions, or
    /// creation stamp for other kinds. Absent only if neither timestamp parses.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) age_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) lane: Option<ArtifactLane>,
    /// The open change that has taken this item up, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) change: Option<ChangeRef>,
    /// The latest source check for this artifact, if one was recorded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) verification: Option<VerificationStamp>,
    /// Positions standing on a filed claim, which amend what it says. Absent
    /// on a discussion, which is argued by positions rather than amended by
    /// them, and on any artifact carrying none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) amendments: Option<usize>,
    /// The sources this item was distilled from. Absent on an item
    /// authored here, which is most of them.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) sources: Option<Vec<ArtifactSource>>,
    /// Every claim recorded on this artifact, oldest first, open and ended.
    /// An ended claim is what says where the last worker stopped, so a
    /// successor reads it rather than an empty row.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) claims: Vec<ArtifactClaim>,
    /// Whether the item can be picked up. Absent on listings that are not a
    /// work queue.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) availability: Option<Availability>,
    /// What is known about who has worked it, when nothing has. An artifact
    /// filed before the facility existed reads `unknown`; one filed after it
    /// with no claim was never started.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) claim_history: Option<ClaimHistory>,
    /// Whether the body was read from the active journal or its cold archive.
    pub(crate) storage: String,
    /// Terminal or explicit unresolved classification, when recorded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) resolution: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) resolution_basis: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) last_position_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) has_archived_positions: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) questions: Vec<WorkspaceQuestion>,
    pub(crate) promotions: Option<Vec<InventoryPromotion>>,
    /// A plan whose every promotion has closed, so the work it drove is over
    /// while the artifact itself is still live. Absent on a plan nobody
    /// promoted and on one with work still open, which stay ordinary rows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) promotion_state: Option<PromotionState>,
    /// Newest same-topic `conclusion` artifact written at or after this open
    /// `plan`, when one exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) concluded_by: Option<String>,
    /// Cross-session dedup key recorded on a feedback artifact, when declared.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) feedback_key: Option<String>,
    /// Routing classification recorded on a feedback artifact (`local`,
    /// `upstream`, `operator`, or `delegate`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) route: Option<String>,
    /// Standing park state when the live artifact is parked in the later tier,
    /// either by a `parked` event or by its initial `later` kind.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) parked: Option<ParkInfo>,
    #[serde(flatten)]
    pub(crate) facts: InventoryFacts,
}

/// Standing park metadata for a live artifact currently in the later tier.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct ParkInfo {
    /// Standing park ID (`prk-...` or event digest), or `"kind:later"` when
    /// parked by its initial `later` kind.
    pub(crate) park_id: String,
    /// `"event"` when parked via `journal park`, `"kind"` when parked by its
    /// initial `later` kind.
    pub(crate) basis: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) parked_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) parked_by: Option<RecordedIdentity>,
}

#[derive(Clone, Default, Serialize)]
pub(crate) struct InventoryFacts {
    #[serde(skip)]
    pub(crate) observed_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) tier: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) ledger: Option<InventoryLedger>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) checkpoint_tips: Vec<serde_json::Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) blockers: Vec<serde_json::Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) question_history: Vec<serde_json::Value>,
}

/// A patchset that recorded an artifact among the links that framed it.
#[derive(Clone, Serialize)]
pub(crate) struct PatchsetCitation {
    pub(crate) change_id: String,
    pub(crate) patchset_id: String,
    /// The head the patchset recorded, so a reader can find the work the
    /// artifact framed.
    pub(crate) head: String,
    /// The body digest recorded at link time, not a fresh reading. An
    /// artifact whose body changed since is a fact about the artifact, not
    /// about who cited it.
    pub(crate) digest: String,
    /// Which framing operation the link came from; absent on links recorded
    /// before arc named their source.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) via: Option<JournalRefVia>,
}

pub(super) fn inventory_citations<'a>(
    changes: impl IntoIterator<Item = &'a ChangeState>,
    filename: &str,
) -> Vec<PatchsetCitation> {
    let mut citations = Vec::new();
    for change in changes {
        for patchset in &change.patchsets {
            for link in &patchset.journal_refs {
                if link.file == filename {
                    citations.push(PatchsetCitation {
                        change_id: change.change_id.clone(),
                        patchset_id: patchset.id.clone(),
                        head: patchset.head.clone(),
                        digest: link.digest.clone(),
                        via: link.via,
                    });
                }
            }
        }
    }
    citations.sort_by(|a, b| (&a.change_id, &a.patchset_id).cmp(&(&b.change_id, &b.patchset_id)));
    citations
}

#[derive(Clone, Serialize)]
pub(crate) struct InventoryPromotion {
    pub(crate) change_id: String,
    pub(crate) status: String,
    pub(crate) basis: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) brief_event_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) brief_version: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) slice: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) source_digest: Option<String>,
    pub(crate) plan_source: Option<PlanSource>,
    pub(crate) stage: String,
    pub(crate) closure: Option<crate::state::ClosureState>,
    /// The repository id of the ledger that holds the change, present when
    /// it is another project's: a promotion that project's `begin
    /// --from-journal` or `brief --plan-ref` recorded in this journal.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) repository_id: Option<String>,
    /// The promoting project's checkout, beside `repository_id`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) anchor: Option<String>,
}

#[derive(Clone)]
pub(crate) struct VerificationStamp {
    pub(crate) revision: Option<String>,
    /// Which checkout `revision` names, when it is not the project anchor.
    pub(crate) scope: Option<String>,
    pub(crate) timestamp: String,
    pub(crate) actor: Option<String>,
    /// The subject the check was recorded for, when the invocation
    /// represented one. It stands beside the actor rather than replacing it,
    /// so a queue row can say a lead stamped this for an executor.
    pub(crate) on_behalf_of: Option<String>,
    pub(crate) model: Option<String>,
    pub(crate) harness: Option<String>,
    pub(crate) session: Option<String>,
    pub(crate) session_link: Option<String>,
    /// `Some(false)` is current, `Some(true)` is moved, and `None` is unknown.
    pub(crate) moved: Option<bool>,
}

impl Serialize for VerificationStamp {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("timestamp", &self.timestamp)?;
        map.serialize_entry("moved", &self.moved)?;
        for (key, value) in [
            ("revision", &self.revision),
            ("scope", &self.scope),
            ("actor", &self.actor),
            ("on_behalf_of", &self.on_behalf_of),
            ("model", &self.model),
            ("harness", &self.harness),
            ("session", &self.session),
            ("session_link", &self.session_link),
        ] {
            if let Some(value) = value {
                map.serialize_entry(key, value)?;
            }
        }
        if !crate::coordinate::model_recorded(self.model.as_deref(), self.session.as_deref()) {
            map.serialize_entry("model_recorded", &false)?;
        }
        map.end()
    }
}

#[derive(Clone, Serialize)]
pub(crate) struct ChangeRef {
    pub(crate) id: String,
    pub(crate) status: String,
}

#[derive(Serialize)]
pub(crate) struct ContextJournalItem {
    pub(crate) file: String,
    pub(crate) topic: String,
    pub(crate) kind: String,
    pub(crate) heading: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct ContextJournal {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) advisory_handoff: Option<handoffs::Advisory>,
    pub(crate) lanes: Vec<LaneEntry>,
    pub(crate) open_items: Vec<ContextJournalItem>,
    /// Artifacts filed under the fork a change was promoted from, when one
    /// was. A fork's review evidence and the findings it left open live in
    /// artifacts rather than on a change that never existed, so a promoted
    /// change reads its source's topic alongside its own.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) from_fork_items: Vec<ContextJournalItem>,
}

impl ContextJournal {
    pub(crate) fn render_markdown(&self) {
        println!("\n## Journal\n");
        println!("### Live lanes");
        if self.lanes.is_empty() {
            println!("- (none)");
        } else {
            for lane in &self.lanes {
                println!(
                    "- {}: {}/{}{}",
                    lane.topic,
                    lane.owner.harness,
                    lane.owner.session,
                    lane.status
                        .as_deref()
                        .map(|status| format!(" — {status}"))
                        .unwrap_or_default()
                );
            }
        }
        println!("\n### Open items");
        if self.open_items.is_empty() {
            println!("- (none)");
        } else {
            for item in &self.open_items {
                if let Some(link) = self
                    .advisory_handoff
                    .as_ref()
                    .filter(|link| link.file == item.file)
                {
                    link.render();
                    continue;
                }
                println!(
                    "- {} [{}]{}",
                    item.file,
                    item.kind,
                    item.heading
                        .as_deref()
                        .map(|heading| format!(" — {heading}"))
                        .unwrap_or_default()
                );
            }
        }
        if !self.from_fork_items.is_empty() {
            println!("\n### From the fork");
            for item in &self.from_fork_items {
                println!(
                    "- {} [{}]{}",
                    item.file,
                    item.kind,
                    item.heading
                        .as_deref()
                        .map(|heading| format!(" — {heading}"))
                        .unwrap_or_default()
                );
            }
        }
    }
}

/// Read the live lanes and unconsumed actionable journal items relevant to a
/// change slug, plus the artifacts filed under the fork it was promoted from.
/// This is advisory context for `arc resume`, never policy input.
pub(crate) fn context_for_change(
    ctx: &Ctx,
    store: &Store,
    state: &ChangeState,
    head: Option<&str>,
) -> Result<ContextJournal> {
    let slug = state.slug.as_str();
    let fork_slug = state.from_fork.as_ref().map(|fork| fork.slug.as_str());
    let dir = resolve_dir(&ctx.cwd)?;
    let events = read_events(&dir)?;
    let links = handoffs::Index::new(&events, &store.repository_id);
    let advisory_handoff = links.latest(&dir, &state.change_id, head);
    let fork_topic = fork_slug.map(|slug| format!("fork-{slug}"));
    let lanes = lanes_from_journal(&events, Utc::now())
        .into_iter()
        .filter(|lane| lane.state == "live")
        .collect();
    let mut open_items = Vec::new();
    let mut from_fork_items = Vec::new();
    if dir.is_dir() {
        for entry in
            std::fs::read_dir(&dir).with_context(|| format!("cannot read {}", dir.display()))?
        {
            let name = entry?.file_name().to_string_lossy().to_string();
            let Some((_, topic, kind)) = parse_artifact_name(&name) else {
                continue;
            };
            if is_consumed(&events, &name) || pending_transition(&dir, &events, &name) {
                continue;
            }
            if links.bound(&name) {
                continue;
            }
            let item = ContextJournalItem {
                heading: amended_heading(&events, &dir, &name),
                file: name,
                topic: topic.clone(),
                kind,
            };
            if fork_topic.as_deref() == Some(topic.as_str()) {
                from_fork_items.push(item);
            } else if topic.contains(slug) && is_actionable_kind(&item.kind) {
                open_items.push(item);
            }
        }
    }
    open_items.sort_by(|left, right| right.file.cmp(&left.file));
    if let Some(link) = &advisory_handoff {
        let (_, topic, kind) = parse_artifact_name(&link.file).expect("validated handoff");
        open_items.insert(
            0,
            ContextJournalItem {
                file: link.file.clone(),
                topic,
                kind,
                heading: None,
            },
        );
    }
    from_fork_items.sort_by(|left, right| right.file.cmp(&left.file));
    Ok(ContextJournal {
        advisory_handoff,
        lanes,
        open_items,
        from_fork_items,
    })
}

#[derive(Clone, Serialize)]
pub(crate) struct ArtifactLane {
    pub(super) topic: String,
    #[serde(flatten)]
    pub(super) owner: LaneOwner,
    pub(super) this_session: bool,
}

#[derive(Serialize)]
pub(super) struct Catchup {
    pub(super) schema: &'static str,
    pub(super) dir: String,
    pub(super) lanes: Vec<LaneEntry>,
    /// Every claim recorded on a listed artifact, ended ones included. A
    /// claim that has just been ended by a consumption is what tells a
    /// returning session that the work it left is gone and why.
    pub(super) claims: Vec<ArtifactClaim>,
    /// Standing references, as `journal pins` lists them.
    pub(super) pins: Vec<pins::PinRow>,
    /// Open workbenches, as `journal workbench list` lists them.
    pub(super) workbenches: Vec<WorkbenchRow>,
    pub(super) memories: Vec<ArtifactEntry>,
    pub(super) files: Vec<ArtifactEntry>,
    pub(super) journal_tail: Vec<String>,
}

/// Split `<ts>-<topic>-<kind>.md` into its parts.
/// The stem without its trailing `-<digits>` disambiguator, when it carries
/// one over a recognized kind.
pub(super) fn strip_name_suffix(stem: &str) -> Option<&str> {
    let (head, suffix) = stem.rsplit_once('-')?;
    if suffix.is_empty() || !suffix.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    recognized_journal_kinds()
        .any(|kind| head.strip_suffix(kind).is_some_and(|t| t.ends_with('-')))
        .then_some(head)
}

pub(super) fn has_unsafe_artifact_token(name: &str) -> bool {
    name.contains(['/', '\\', '\0'])
        || name.contains(REFERENCE_SEPARATOR)
        || name.contains("..")
        || name.starts_with('.')
}

pub(crate) fn parse_artifact_name(name: &str) -> Option<(String, String, String)> {
    if has_unsafe_artifact_token(name) {
        return None;
    }
    let stem = name.strip_suffix(".md")?;
    // A numeric suffix distinguishes artifacts that derive one name; it names
    // no part of the identity, so it is stripped before the identity is read.
    // Only a suffix whose removal uncovers a recognized kind is one: a kind
    // arc does not know is read as written.
    let stem = strip_name_suffix(stem).unwrap_or(stem);
    let first = stem.find('-')?;
    let ts = &stem[..first];
    let remainder = &stem[first + 1..];
    let known = recognized_journal_kinds()
        .filter_map(|kind| {
            remainder
                .strip_suffix(kind)
                .and_then(|topic| topic.strip_suffix('-'))
                .map(|topic| (topic, kind))
        })
        .max_by_key(|(_, kind)| kind.len());
    let (topic, kind) = match known {
        Some(parts) => parts,
        None => {
            let last = remainder.rfind('-')?;
            (&remainder[..last], &remainder[last + 1..])
        }
    };
    if ts.is_empty() || topic.is_empty() || kind.is_empty() {
        return None;
    }
    Some((ts.to_string(), topic.to_string(), kind.to_string()))
}

/// The heading a queue row shows: the artifact's title as corrected, and its
/// first heading otherwise. A correction is written as the heading it replaces
/// so a corrected row reads exactly like an uncorrected one.
pub(super) fn amended_heading(
    events: &[JournalEvent],
    dir: &Path,
    filename: &str,
) -> Option<String> {
    Amendments::collect(events, filename)
        .title()
        .map(|title| format!("# {title}"))
        .or_else(|| first_heading(&dir.join(filename)))
}

pub(super) fn first_heading_in_text(text: &str) -> Option<String> {
    text.lines()
        .find(|l| l.trim_start().starts_with('#'))
        .map(|l| l.trim().to_string())
}

pub(super) fn first_heading(path: &Path) -> Option<String> {
    let text = read_to_string_nofollow(path).ok()?;
    first_heading_in_text(&text)
}

pub(super) fn amended_heading_from_body(amendments: &Amendments, body: &str) -> Option<String> {
    amendments
        .title()
        .map(|title| format!("# {title}"))
        .or_else(|| first_heading_in_text(body))
}

pub(super) fn artifact_resolution(
    events: &[JournalEvent],
    filename: &str,
) -> (Option<String>, Option<String>) {
    if let Some(outcome) = consumption(events, filename) {
        return (Some(outcome), Some("consumption".to_string()));
    }
    if let Some(_event) = events.iter().rev().find(|event| {
        matches!(
            event.event.as_str(),
            "archived" | "storage-completed" | "note"
        ) && event.file.as_deref() == Some(filename)
            && event.outcome.as_deref() == Some("unresolved")
            && event.known()
    }) {
        return (Some("unresolved".to_string()), Some("explicit".to_string()));
    }
    (None, None)
}

pub(super) fn position_metadata_from_events(
    positions: &[&JournalEvent],
) -> (Option<String>, Option<bool>) {
    let last = positions.last().map(|event| event.ts.clone());
    let archived = positions
        .iter()
        .any(|event| event.storage_at_write.as_deref() == Some("archived"));
    let known = archived || positions.iter().all(|p| p.storage_at_write.is_some());
    (last, (known && !positions.is_empty()).then_some(archived))
}

pub(super) fn position_metadata(
    events: &[JournalEvent],
    filename: &str,
) -> (Option<String>, Option<bool>) {
    let positions: Vec<&JournalEvent> = events
        .iter()
        .filter(|event| {
            event.event == "position" && event.file.as_deref() == Some(filename) && event.known()
        })
        .collect();
    position_metadata_from_events(&positions)
}

/// All artifact filenames in `dir`, newest first: filenames lead with a
/// lexically sortable UTC stamp, so descending string order is newest-first.
/// `events.jsonl` and other non-artifact files never parse and drop out.
pub(super) fn sorted_artifact_names(dir: &Path) -> Result<Vec<String>> {
    let mut names: Vec<String> = Vec::new();
    if dir.is_dir() {
        for entry in
            std::fs::read_dir(dir).with_context(|| format!("cannot read {}", dir.display()))?
        {
            let name = entry?.file_name().to_string_lossy().to_string();
            if parse_artifact_name(&name).is_some() {
                names.push(name);
            }
        }
    }
    names.sort();
    names.reverse();
    Ok(names)
}
