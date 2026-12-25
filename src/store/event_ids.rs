use super::*;

impl Store {
    /// Take after transition/replica locks and before format/publication locks.
    /// Only filesystem work belongs inside this guard.
    pub(crate) fn lock_event_ids(&self) -> Result<TransitionLock> {
        self.refuse_read_only()?;
        self.lock_file(EVENT_IDS_LOCK, "ledger event IDs", LOCK_TIMEOUT)
    }

    /// Run `read` against a consistent view of reservations and visible
    /// events. Readers share the event-ID lock with each other and exclude
    /// writers, and they never create it: the lock is opened read-only, so a
    /// ledger that cannot be written can still be read. A ledger with no lock
    /// file has had no writer, and a writer creates the file before it
    /// publishes anything, so a read that finishes with the file still absent
    /// saw no concurrent write. `read` must not run Git, hooks, or any
    /// consumer of the event stream, and may run more than once.
    pub(crate) fn read_event_cursor<T>(&self, read: impl Fn() -> Result<T>) -> Result<T> {
        let path = self.root.join("locks").join(EVENT_IDS_LOCK);
        loop {
            let file = match File::open(&path) {
                Ok(file) => file,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    let value = read()?;
                    if path.exists() {
                        continue;
                    }
                    return Ok(value);
                }
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!("cannot open ledger event IDs lock {}", path.display())
                    });
                }
            };
            wait_for_lock(
                &file,
                &path,
                "ledger event IDs",
                LOCK_TIMEOUT,
                LockMode::Shared,
            )?;
            let _held = TransitionLock(file);
            return read();
        }
    }

    fn read_id_marker(&self, name: &str) -> Result<Option<String>> {
        match fs::read_to_string(self.root.join(name)) {
            Ok(value) => {
                let id = value.trim();
                if !id.is_empty() {
                    ids::validate_id_component(id)?;
                }
                Ok(Some(id.to_string()))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error).with_context(|| format!("cannot read {name} marker")),
        }
    }

    fn write_id_marker(&self, name: &str, id: &str) -> Result<()> {
        crate::commands::write_atomically(
            &self.root.join(name),
            id.as_bytes(),
            crate::commands::FileMode::Create(0o600),
        )
    }

    /// Recover the sequence from each event namespace once. Ordinary appends
    /// read only the two constant-size markers. The floor is written first,
    /// before publication, so interruption cannot hide an issued ID.
    fn event_id_floor(&self) -> Result<String> {
        let marker = self.read_id_marker("event-id")?;
        let witness = self.read_id_marker("event-id-floor")?;
        if let (Some(marker), Some(witness)) = (marker.as_ref(), witness.as_ref()) {
            if marker >= witness {
                return Ok(marker.clone());
            }
        }
        let mut newest = marker.into_iter().chain(witness).max().unwrap_or_default();
        let mut include = |id: &str| -> Result<()> {
            ids::validate_id_component(id)?;
            if id > newest.as_str() {
                newest = id.to_string();
            }
            Ok(())
        };
        for change in self.change_dir_ids(&self.changes_dir())? {
            for id in event_file_stems(&self.events_dir(&change))? {
                include(&id)?;
            }
        }
        for id in event_file_stems(&self.repository_events_dir())? {
            include(&id)?;
        }
        for batch in self.import_batches()? {
            for event in batch.events.iter().chain(&batch.repository_events) {
                include(
                    event["event_id"]
                        .as_str()
                        .context("imported event has no ID")?,
                )?;
            }
        }
        for event in crate::replica::load_events(self)? {
            include(&event.event_id)?;
        }
        for intent in self.provisional_intents()? {
            include(&intent.event.event_id)?;
        }
        for intent in self.landing_intents()? {
            if let Some(completion) = &intent.completion {
                include(&completion.event_id)?;
            }
        }
        for id in event_file_stems(&self.root.join("provisional-abandoned"))? {
            include(&id)?;
        }
        self.write_id_marker("event-id-floor", &newest)?;
        self.write_id_marker("event-id", &newest)?;
        Ok(newest)
    }

    /// Advance before publication; imported identities are preserved and only
    /// contribute a floor for subsequent local issuance.
    /// The caller holds the ledger ID lock through the subsequent publication.
    pub(crate) fn advance_event_id(&self, id: &str) -> Result<()> {
        ids::validate_id_component(id)?;
        let newest = self.event_id_floor()?.max(id.to_string());
        self.write_id_marker("event-id-floor", &newest)?;
        self.write_id_marker("event-id", &newest)
    }

    pub(super) fn reservation_abandoned(&self, event: &Event) -> Result<bool> {
        ids::validate_id_component(&event.event_id)?;
        let path = self
            .root
            .join("provisional-abandoned")
            .join(format!("{}.json", event.event_id));
        match fs::read(&path) {
            Ok(bytes) => {
                if serde_json::from_slice::<serde_json::Value>(&bytes)?
                    != serde_json::to_value(event)?
                {
                    bail!(
                        "abandoned reservation {} differs from its retained intent",
                        event.event_id
                    );
                }
                Ok(true)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error).context("cannot read abandoned event reservation"),
        }
    }

    /// The recovery caller has proved that this exact transition is unapplied
    /// and its change abandoned. Keep the intent as evidence; release its cursor.
    pub(crate) fn abandon_provisional_reservation(&self, event: &Event) -> Result<()> {
        let _ledger = self.lock_event_ids()?;
        let held = self
            .provisional_intent(&event.change_id)?
            .context("no retained provisional intent to abandon")?;
        if serde_json::to_value(&held.event)? != serde_json::to_value(event)? {
            bail!("provisional intent changed before abandoning its reservation");
        }
        if self.event_is_published(event)? {
            bail!("a published provisional event cannot be abandoned");
        }
        let directory = self.root.join("provisional-abandoned");
        create_private_dir_all(&directory)?;
        let path = directory.join(format!("{}.json", event.event_id));
        if !self.reservation_abandoned(event)? {
            write_exclusive(&path, &serde_json::to_vec(event)?)?;
        }
        File::open(&path)?.sync_all()?;
        File::open(directory)?.sync_all()?;
        Ok(())
    }

    /// Called under the ledger cursor lock. A reservation is its durable intent;
    /// exact publication or a durable recovery abandonment resolves it.
    pub(crate) fn oldest_event_reservation(&self) -> Result<Option<String>> {
        let mut oldest: Option<String> = None;
        for intent in self.provisional_intents()? {
            if !self.event_is_published(&intent.event)?
                && !self.reservation_abandoned(&intent.event)?
            {
                let id = intent.event.event_id;
                if oldest.as_ref().is_none_or(|held| id < *held) {
                    oldest = Some(id);
                }
            }
        }
        for intent in self.landing_intents()? {
            let Some(id) = intent.reservation() else {
                continue;
            };
            let completion = intent
                .completion
                .as_ref()
                .expect("a reservation is its completion");
            if !self.repository_event_is_published(completion)?
                && oldest.as_deref().is_none_or(|held| id < held)
            {
                oldest = Some(id.to_string());
            }
        }
        Ok(oldest)
    }

    /// The caller holds the ledger ID lock through publication or reservation.
    pub(crate) fn issue_event_id(&self) -> Result<ulid::Ulid> {
        let floor = self.event_id_floor()?;
        let unfloored = floor.is_empty();
        let floor = if floor.is_empty() {
            ulid::Ulid::default()
        } else {
            let parsed: ulid::Ulid = floor.parse().with_context(|| {
                format!("cannot issue a local event after non-ULID history {floor:?}")
            })?;
            if parsed.to_string() != floor {
                bail!("cannot issue a local event after noncanonical ULID history {floor:?}");
            }
            parsed
        };
        let issue = || -> Result<ulid::Ulid> {
            if unfloored {
                Ok(ids::new_event_id()?.parse()?)
            } else {
                ids::new_event_id_after(floor)
            }
        };
        #[cfg(test)]
        let id = match EVENT_ID_CANDIDATE.take() {
            Some(candidate) => {
                ids::after_floor(candidate, floor).context("event ID sequence exhausted")?
            }
            None => issue()?,
        };
        #[cfg(not(test))]
        let id = issue()?;
        self.write_id_marker("event-id-floor", &id.to_string())?;
        self.write_id_marker("event-id", &id.to_string())?;
        Ok(id)
    }

    /// Give a local event its identity and the invocation that issued it,
    /// for a caller holding the ledger lock. Every change or repository event
    /// this process writes is stamped here, except a landing completion, whose
    /// identity the landing reserved and which is stamped when it is built.
    pub(crate) fn issue_identity(&self, event: &mut Event) -> Result<()> {
        event.event_id = self.issue_event_id()?.to_string();
        event.stamp_invocation();
        Ok(())
    }
}
