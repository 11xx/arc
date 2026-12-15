//! Advisory links live in the project journal. A declaration attaches to an
//! existing note without changing its bytes, age, consumption or claim.

use super::*;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct Link {
    pub(super) repository_id: String,
    pub(super) change_id: String,
    pub(super) observed_head: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct Advisory {
    pub(crate) file: String,
    pub(crate) change_id: String,
    observed_head: Option<String>,
    head_status: &'static str,
    origin: &'static str,
}

impl Link {
    pub(super) fn valid(&self, event: &JournalEvent) -> bool {
        !self.repository_id.is_empty()
            && crate::ids::validate_id_component(&self.change_id).is_ok()
            && self
                .observed_head
                .as_deref()
                .is_none_or(gitio::is_full_object_id)
            && matches!(event.event.as_str(), "note" | "handoff-linked")
            && event.file.as_deref().is_some_and(|file| {
                series::bare_artifact_kind(file).as_deref() == Some("handoff")
                    && parse_artifact_name(file).is_some_and(|(_, topic, _)| topic == event.topic)
            })
    }
}

pub(super) fn declare(ctx: &Ctx, file: &str, change_id: &str, head: &str) -> Result<i32> {
    let store =
        Store::discover_existing_for_reading(&ctx.cwd)?.context("missing local change ledger")?;
    crate::ids::validate_id_component(change_id)?;
    if store.state(change_id)?.change_id != change_id || !gitio::held_commit(&ctx.cwd, head)? {
        bail!("supply an exact local change ID and the full observed commit ID");
    }
    if series::bare_artifact_kind(file).as_deref() != Some("handoff") {
        bail!("expected a bare local handoff filename");
    }
    let dir = resolve_dir(&ctx.cwd)?;
    let _lock = lock_journal_transition(&dir)?;
    let events = local_events(&dir)?.context("missing local journal")?;
    ensure_storage_settled(&dir, &events, file)?;
    refuse_pending_successor(&dir, &events, file)?;
    open_artifact_body_nofollow(&dir, file)?.context("missing local handoff")?;
    let mut notes = events
        .iter()
        .filter(|e| e.file.as_deref() == Some(file) && e.event == "note");
    let note = notes.next().context("no recorded handoff note")?;
    if notes.next().is_some()
        || events
            .iter()
            .any(|e| e.file.as_deref() == Some(file) && e.handoff_link.is_some())
    {
        bail!("handoff already linked or ambiguous");
    }
    let mut event = JournalEvent::base(ctx, Utc::now(), &note.topic, "handoff-linked");
    event.file = Some(file.to_owned());
    event.handoff_link = Some(Link {
        repository_id: store.repository_id,
        change_id: change_id.to_owned(),
        observed_head: Some(head.to_owned()),
    });
    if !event.known() {
        bail!("handoff note does not match its local filename");
    }
    append_event(ctx, &dir, &event)?;
    println!("Advisory handoff: {file} -> {change_id} at {head}");
    Ok(0)
}

/// Preserve note order even when an older handoff is linked later. Conflicting
/// links suppress discovery rather than letting append order choose a subject.
pub(crate) struct Index<'a> {
    events: &'a [JournalEvent],
    links: HashMap<&'a str, Option<&'a JournalEvent>>,
    repository_id: &'a str,
}

impl<'a> Index<'a> {
    pub(crate) fn new(events: &'a [JournalEvent], repository_id: &'a str) -> Self {
        let mut links = HashMap::new();
        for event in events.iter().filter(|event| event.handoff_link.is_some()) {
            if let Some(file) = event.file.as_deref() {
                links
                    .entry(file)
                    .and_modify(|link| *link = None)
                    .or_insert(Some(event));
            }
        }
        Self {
            events,
            links,
            repository_id,
        }
    }

    pub(super) fn bound(&self, file: &str) -> bool {
        self.links.contains_key(file)
    }

    pub(crate) fn subject(&self, file: &str) -> Option<&str> {
        let event = self.links.get(file)?.as_ref()?;
        let link = event.handoff_link.as_ref()?;
        (link.repository_id == self.repository_id).then_some(&link.change_id)
    }

    pub(crate) fn advisory(&self, file: &str, head: Option<&str>) -> Option<Advisory> {
        let change_id = self.subject(file)?;
        let event = self.links.get(file)?.as_ref()?;
        let link = event.handoff_link.as_ref()?;
        let head_status = match link
            .observed_head
            .as_deref()
            .zip(head.filter(|h| gitio::is_full_object_id(h)))
        {
            None => "unknown",
            Some((a, b)) if a == b => "match",
            Some(_) => "mismatch",
        };
        Some(Advisory {
            file: file.to_owned(),
            change_id: change_id.to_owned(),
            observed_head: link.observed_head.clone(),
            head_status,
            origin: if event.event == "note" {
                "derived"
            } else {
                "declared"
            },
        })
    }

    pub(crate) fn latest(&self, dir: &Path, change: &str, head: Option<&str>) -> Option<Advisory> {
        if self.links.is_empty() {
            return None;
        }
        let consumed = consumed_files(self.events);
        self.events
            .iter()
            .rev()
            .filter(|e| e.event == "note")
            .find_map(|event| {
                let file = event.file.as_deref()?;
                if self.subject(file) != Some(change)
                    || consumed.contains(file)
                    || pending_transition(dir, self.events, file)
                    || !dir.join(file).is_file()
                {
                    return None;
                }
                ensure_storage_settled(dir, self.events, file).ok()?;
                open_artifact_body_nofollow(dir, file).ok()??;
                self.advisory(file, head)
            })
    }
}

impl Advisory {
    pub(super) fn render(&self) {
        println!(
            "- {} [advisory handoff, {}] — {} at {} (head: {})",
            self.file,
            self.origin,
            self.change_id,
            self.observed_head.as_deref().unwrap_or("unknown"),
            self.head_status
        );
    }
}
