use super::*;

impl Store {
    /// One exact staging transition is retained per change until its event is durable.
    pub(crate) fn provisional_intent_path(&self, change: &str) -> Result<PathBuf> {
        ids::validate_id_component(change)?;
        Ok(self.root.join("provisional").join(format!("{change}.json")))
    }

    pub(crate) fn provisional_intent(
        &self,
        change: &str,
    ) -> Result<Option<crate::commands::provisional::Intent>> {
        let path = self.provisional_intent_path(change)?;
        match fs::read(&path) {
            Ok(bytes) => {
                let intent: crate::commands::provisional::Intent =
                    serde_json::from_slice(&bytes).context("malformed provisional intent")?;
                if intent.event.change_id != change
                    || intent.event.repository_id != self.repository_id
                {
                    bail!("provisional intent identity conflicts with this store/change");
                }
                Ok(Some(intent))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub(crate) fn write_provisional_intent(
        &self,
        intent: &mut crate::commands::provisional::Intent,
    ) -> Result<()> {
        self.refuse_read_only()?;
        let _ledger = self.lock_event_ids()?;
        if !intent.event.event_id.is_empty() {
            bail!("provisional intent already has an issued identity");
        }
        self.issue_identity(&mut intent.event)?;
        self.stamp_format_for(&intent.event.payload)?;
        let path = self.provisional_intent_path(&intent.event.change_id)?;
        create_private_dir_all(path.parent().context("intent has no parent")?)?;
        write_exclusive(&path, &serde_json::to_vec(intent)?)
    }

    pub(crate) fn provisional_intents(&self) -> Result<Vec<crate::commands::provisional::Intent>> {
        let directory = self.root.join("provisional");
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error).context("cannot read provisional intents"),
        };
        let mut changes = Vec::new();
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            if let Some(change) = name.to_str().and_then(|name| name.strip_suffix(".json")) {
                changes.push(change.to_string());
            }
        }
        changes.sort();
        changes
            .into_iter()
            .map(|change| {
                self.provisional_intent(&change)?
                    .with_context(|| format!("provisional intent for {change} disappeared"))
            })
            .collect()
    }

    pub(crate) fn publish_provisional_event(&self, event: &Event) -> Result<()> {
        self.refuse_read_only()?;
        let _ledger = self.lock_event_ids()?;
        if self.reservation_abandoned(event)? {
            bail!(
                "provisional reservation {} was abandoned by recovery",
                event.event_id
            );
        }
        if !self.event_is_published(event)? {
            self.advance_event_id(&event.event_id)?;
            self.write_event(event)?;
        }
        self.sync_published_event(&serde_json::to_value(event)?)
    }

    /// Confirm the exact event's backing publication, loose or imported, by
    /// syncing its file and directory entry to stable storage.
    pub(crate) fn sync_published_event(&self, expected: &serde_json::Value) -> Result<()> {
        let change_id = expected["change_id"]
            .as_str()
            .context("event has no change ID")?;
        let event_id = expected["event_id"].as_str().context("event has no ID")?;
        ids::validate_id_component(change_id)?;
        ids::validate_id_component(event_id)?;
        let (file, directory) = self
            .published_event_file(expected, &self.events_dir(change_id), false)?
            .with_context(|| format!("published event {event_id} has no backing publication"))?;
        file.sync_all()?;
        File::open(directory)?.sync_all()?;
        Ok(())
    }

    pub(crate) fn clear_provisional_intent(&self, change: &str) -> Result<()> {
        let path = self.provisional_intent_path(change)?;
        fs::remove_file(&path)?;
        File::open(path.parent().context("intent has no parent")?)?
            .sync_all()
            .map_err(Into::into)
    }

    fn landing_intents_dir(&self) -> PathBuf {
        self.root.join("landing-intents")
    }

    pub(crate) fn landing_intent_path(&self, attempt: &str) -> Result<PathBuf> {
        ids::validate_id_component(attempt)?;
        Ok(self.landing_intents_dir().join(format!("{attempt}.json")))
    }

    /// The intent a landing attempt left, if it left one.
    pub(crate) fn landing_intent(&self, attempt: &str) -> Result<Option<crate::landing::Intent>> {
        let path = self.landing_intent_path(attempt)?;
        match fs::read(&path) {
            Ok(bytes) => {
                let intent: crate::landing::Intent = serde_json::from_slice(&bytes)
                    .with_context(|| format!("malformed landing intent {}", path.display()))?;
                if intent.attempt != attempt {
                    bail!(
                        "landing intent {} names attempt {}",
                        path.display(),
                        intent.attempt
                    );
                }
                Ok(Some(intent))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error).with_context(|| format!("cannot read {}", path.display())),
        }
    }

    pub(crate) fn landing_intents(&self) -> Result<Vec<crate::landing::Intent>> {
        let mut attempts = Vec::new();
        for id in event_file_stems(&self.landing_intents_dir())? {
            attempts.push(id);
        }
        attempts.sort();
        let mut intents = Vec::new();
        for attempt in attempts {
            if let Some(intent) = self.landing_intent(&attempt)? {
                intents.push(intent);
            }
        }
        Ok(intents)
    }

    /// Replace the attempt's intent with `intent`, synced before returning.
    pub(crate) fn write_landing_intent(&self, intent: &crate::landing::Intent) -> Result<()> {
        self.refuse_read_only()?;
        let path = self.landing_intent_path(&intent.attempt)?;
        create_private_dir_all(&self.landing_intents_dir())?;
        let mut body = serde_json::to_vec_pretty(intent)?;
        body.push(b'\n');
        crate::commands::write_atomically(&path, &body, crate::commands::FileMode::Create(0o600))
    }

    /// Issue `count` event IDs and save `intent` with them under one hold of
    /// the ledger ID lock, so no cursor reads past an ID the intent reserves.
    pub(crate) fn reserve_landing_ids(
        &self,
        count: usize,
        save: impl FnOnce(Vec<String>) -> Result<crate::landing::Intent>,
    ) -> Result<crate::landing::Intent> {
        let _ledger = self.lock_event_ids()?;
        let mut issued = Vec::with_capacity(count);
        for _ in 0..count {
            issued.push(self.issue_event_id()?.to_string());
        }
        let intent = save(issued)?;
        self.write_landing_intent(&intent)?;
        Ok(intent)
    }

    pub(crate) fn clear_landing_intent(&self, attempt: &str) -> Result<()> {
        let path = self.landing_intent_path(attempt)?;
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(error).with_context(|| format!("cannot remove {}", path.display()))
            }
        }
        File::open(self.landing_intents_dir())?
            .sync_all()
            .map_err(Into::into)
    }

    fn rebase_intents_dir(&self) -> PathBuf {
        self.root.join("rebase-intents")
    }

    pub(crate) fn rebase_intent_path(&self, change_id: &str) -> Result<PathBuf> {
        ids::validate_id_component(change_id)?;
        Ok(self.rebase_intents_dir().join(format!("{change_id}.json")))
    }

    /// The persisted state of an interrupted guarded stacked rebase, if one stands.
    pub(crate) fn rebase_intent(&self, change_id: &str) -> Result<Option<StackedRebaseState>> {
        let path = self.rebase_intent_path(change_id)?;
        match fs::read(&path) {
            Ok(bytes) => {
                let state: StackedRebaseState = serde_json::from_slice(&bytes)
                    .with_context(|| format!("malformed rebase state {}", path.display()))?;
                if state.change_id != change_id {
                    bail!(
                        "rebase state {} names change {} instead of {change_id}",
                        path.display(),
                        state.change_id
                    );
                }
                if state.version != StackedRebaseState::VERSION {
                    bail!(
                        "unsupported rebase state version {} in {}",
                        state.version,
                        path.display()
                    );
                }
                Ok(Some(state))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error).with_context(|| format!("cannot read {}", path.display())),
        }
    }

    pub(crate) fn rebase_intents(&self) -> Result<Vec<StackedRebaseState>> {
        let mut states = Vec::new();
        for change_id in event_file_stems(&self.rebase_intents_dir())? {
            if let Some(state) = self.rebase_intent(&change_id)? {
                states.push(state);
            }
        }
        Ok(states)
    }

    /// Persist or update the guarded stacked rebase state atomically.
    pub(crate) fn write_rebase_intent(&self, state: &StackedRebaseState) -> Result<()> {
        self.refuse_read_only()?;
        let path = self.rebase_intent_path(&state.change_id)?;
        create_private_dir_all(&self.rebase_intents_dir())?;
        let mut body = serde_json::to_vec_pretty(state)?;
        body.push(b'\n');
        crate::commands::write_atomically(&path, &body, crate::commands::FileMode::Create(0o600))
    }

    /// Remove the persisted guarded stacked rebase state once finished or aborted.
    pub(crate) fn clear_rebase_intent(&self, change_id: &str) -> Result<()> {
        let path = self.rebase_intent_path(change_id)?;
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(error).with_context(|| format!("cannot remove {}", path.display()))
            }
        }
        if self.rebase_intents_dir().exists() {
            File::open(self.rebase_intents_dir())?.sync_all()?;
        }
        Ok(())
    }

    /// Publish a repository event whose ID an intent reserved, once, and
    /// confirm it durable.
    pub(crate) fn publish_reserved_repository_event(&self, event: &Event) -> Result<()> {
        self.refuse_read_only()?;
        let _ledger = self.lock_event_ids()?;
        if !self.repository_event_is_published(event)? {
            self.advance_event_id(&event.event_id)?;
            self.append_repository_event_locked(event)?;
        }
        let path = self
            .repository_events_dir()
            .join(format!("{}.json", event.event_id));
        File::open(&path)?.sync_all()?;
        File::open(self.repository_events_dir())?.sync_all()?;
        Ok(())
    }

    /// Where a rewrite writes down what it is about to do, beside the events
    /// its map will become. One repository, one rewrite at a time.
    pub fn rewrite_intent_path(&self) -> PathBuf {
        self.root.join("repository").join("rewrite-intent.json")
    }

    /// The rewrite an interrupted run left to be finished, if there is one.
    pub fn rewrite_intent(&self) -> Result<Option<crate::rewrite::RewriteIntent>> {
        let path = self.rewrite_intent_path();
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error).with_context(|| format!("cannot read {}", path.display()))
            }
        };
        // An unreadable intent is fatal rather than absent: it stands between
        // a half-applied rewrite and the run that would finish it, and
        // treating it as absent is exactly the second rewrite it exists to
        // prevent.
        serde_json::from_slice(&bytes)
            .map(Some)
            .with_context(|| format!("malformed rewrite intent {}", path.display()))
    }

    /// Write down a rewrite before any of it is applied. Fsynced and linked
    /// into place, because a rewrite that outlived its own intent file is the
    /// case the file exists to rule out.
    pub fn write_rewrite_intent(&self, intent: &crate::rewrite::RewriteIntent) -> Result<()> {
        let path = self.rewrite_intent_path();
        create_private_dir_all(
            path.parent()
                .context("the rewrite intent path has no parent directory")?,
        )?;
        let mut body = serde_json::to_vec_pretty(intent)?;
        body.push(b'\n');
        write_exclusive(&path, &body).with_context(|| {
            format!(
                "a rewrite is already in progress; finish it by running `arc history rewrite sign` or \
                 `arc history rewrite trailers` again, or remove {}",
                path.display()
            )
        })
    }

    /// Drop the intent, which is what says the rewrite finished.
    pub fn clear_rewrite_intent(&self) -> Result<()> {
        let path = self.rewrite_intent_path();
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error).with_context(|| format!("cannot remove {}", path.display())),
        }
    }
}
