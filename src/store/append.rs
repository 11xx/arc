use super::*;

impl Store {
    /// Issue and publish under the same ledger-wide lock. No caller work,
    /// hook, or subprocess runs between these two operations.
    pub(crate) fn append_local_event(&self, event: &mut LocalEvent) -> Result<()> {
        let _ledger = self.lock_event_ids()?;
        if !event.event_id.is_empty() {
            bail!("local event already has an issued identity");
        }
        self.issue_identity(event)?;
        self.write_event(event)
    }

    /// Publish a single change's local facts together. Hard links preserve
    /// existing records byte for byte, including fields this reader ignores.
    /// The ledger lock excludes other writers throughout staging and exchange.
    pub(crate) fn append_local_events(&self, events: &mut [LocalEvent]) -> Result<()> {
        use std::os::unix::fs::DirBuilderExt;
        let change = match events {
            [] => bail!("empty event batch"),
            [event] => return self.append_local_event(event),
            [first, ..] => first.change_id.clone(),
        };
        ids::validate_id_component(&change)?;
        if events
            .iter()
            .any(|ev| ev.change_id != change || !ev.event_id.is_empty())
        {
            bail!("a batch requires unissued local events for one change");
        }
        let _ledger = self.lock_event_ids()?;
        let live = self.events_dir(&change);
        create_private_dir_all(&live)?;
        anyhow::ensure!(
            fs::symlink_metadata(&live)?.is_dir(),
            "invalid events directory"
        );
        let parent = live.parent().expect("events directory has a parent");
        let staging = parent.join(format!(".events-{}.tmp", ids::new_identifier()));
        fs::DirBuilder::new().mode(0o700).create(&staging)?;
        let staged = (|| -> Result<()> {
            for entry in fs::read_dir(&live)? {
                let entry = entry?;
                anyhow::ensure!(
                    entry.file_type()?.is_file(),
                    "unexpected entry in {}",
                    live.display()
                );
                fs::hard_link(entry.path(), staging.join(entry.file_name()))?;
            }
            for event in events.iter_mut() {
                self.issue_identity(event)?;
                let body = self.event_bytes(event)?;
                let mut file = File::create_new(staging.join(format!("{}.json", event.event_id)))?;
                file.write_all(&body)?;
                file.sync_all()?;
            }
            File::open(&staging)?.sync_all()?;
            exchange_event_dirs(&staging, &live)
        })();
        if let Err(error) = staged {
            let _ = fs::remove_dir_all(&staging);
            return Err(error).context("cannot publish event batch");
        }
        forget_shared_reads(Some(&live));
        File::open(parent)
            .and_then(|dir| dir.sync_all())
            .context("event batch published but directory sync failed")?;
        for event in events {
            crate::feed::ledger_written(&live.join(format!("{}.json", event.event_id)));
        }
        if let Err(error) = fs::remove_dir_all(&staging) {
            eprintln!(
                "warning: batch published but cannot retire {}: {error}",
                staging.display()
            );
        }
        Ok(())
    }

    pub(crate) fn append_local_repository_event(&self, event: &mut LocalEvent) -> Result<()> {
        let _ledger = self.lock_event_ids()?;
        if !event.event_id.is_empty() {
            bail!("local event already has an issued identity");
        }
        self.issue_identity(event)?;
        self.append_repository_event_locked(event)
    }
}

impl Store {
    /// Append one event. The file is created exclusively; a collision on
    /// a ULID event ID indicates a real bug and fails loudly.
    #[cfg(test)]
    pub fn append_event(&self, event: &Event) -> Result<()> {
        let _ledger = self.lock_event_ids()?;
        self.advance_event_id(&event.event_id)?;
        self.append_event_locked(event)
    }

    #[cfg(test)]
    fn append_event_locked(&self, event: &Event) -> Result<()> {
        self.refuse_read_only()?;
        self.refuse_undeclared_author(event)?;
        ids::validate_id_component(&event.change_id)?;
        ids::validate_id_component(&event.event_id)?;
        let key = (self.root.clone(), event.change_id.clone());
        let known = OPENING_IDS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&key)
            .cloned();
        let opening_id = if let Some(id) = known {
            let path = self.events_dir(&event.change_id).join(format!("{id}.json"));
            match fs::read(&path) {
                Ok(bytes) => {
                    let value: serde_json::Value = serde_json::from_slice(&bytes)?;
                    if value["event_id"] != id
                        || value["change_id"] != event.change_id
                        || value["event_type"] != "change-opened"
                    {
                        bail!("known opening event changed; refusing append");
                    }
                    Some(id)
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => self
                    .raw_events(&event.change_id)?
                    .into_iter()
                    .find(|(_, value)| value["event_type"] == "change-opened")
                    .map(|(id, _)| id),
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!("cannot inspect opening event {}", path.display())
                    })
                }
            }
        } else if self
            .list_change_ids()?
            .iter()
            .any(|id| id == &event.change_id)
        {
            self.raw_events(&event.change_id)?
                .into_iter()
                .find(|(_, value)| value["event_type"] == "change-opened")
                .map(|(id, _)| id)
        } else {
            None
        };
        if let Some(opening_id) = opening_id {
            if event.event_id < opening_id {
                bail!(
                    "event {} sorts before change {} opening {}; nothing was written",
                    event.event_id,
                    event.change_id,
                    opening_id
                );
            }
        }
        self.write_event(event)
    }

    fn event_bytes(&self, event: &Event) -> Result<Vec<u8>> {
        crate::gate_work::validate_event(event)?;
        #[cfg(test)]
        if let Some((issued, release)) = LOCAL_PUBLICATION_PAUSE.take() {
            issued.send(()).unwrap();
            release.recv().unwrap();
        }
        self.refuse_read_only()?;
        self.refuse_undeclared_author(event)?;
        self.stamp_session_resolution(event.session_resolution)?;
        self.stamp_format_for(&event.payload)?;
        ids::validate_id_component(&event.change_id)?;
        ids::validate_id_component(&event.event_id)?;
        let mut body = serde_json::to_vec_pretty(event)?;
        body.push(b'\n');
        Ok(body)
    }

    pub(super) fn write_event(&self, event: &Event) -> Result<()> {
        let body = self.event_bytes(event)?;
        let dir = self.events_dir(&event.change_id);
        create_private_dir_all(&dir)?;
        let path = dir.join(format!("{}.json", event.event_id));
        write_exclusive(&path, &body)
            .with_context(|| format!("cannot append event {}", event.event_id))
    }

    /// Check the exact event after an append error, including a directory
    /// fsync failure after publication. An unreadable or different file is
    /// ambiguous and must not be treated as an absent event.
    pub fn event_is_published(&self, event: &Event) -> Result<bool> {
        ids::validate_id_component(&event.change_id)?;
        self.event_is_published_at(event, &self.events_dir(&event.change_id), false)
    }

    /// Where an event stands after its append reported an error: `visible-unconfirmed`
    /// when the exact event is readable but its publication did not complete,
    /// `absent` when it is not in the ledger, `unknown` when the ledger could
    /// not be read to tell.
    pub(crate) fn publication_after_failed_append(&self, event: &Event) -> &'static str {
        match self.event_is_published(event) {
            Ok(true) => "visible-unconfirmed",
            Ok(false) => "absent",
            Err(_) => "unknown",
        }
    }

    pub(crate) fn repository_event_is_published(&self, event: &Event) -> Result<bool> {
        self.event_is_published_at(event, &self.repository_events_dir(), true)
    }

    fn event_is_published_at(
        &self,
        event: &Event,
        directory: &Path,
        repository: bool,
    ) -> Result<bool> {
        if event.event_id.is_empty() {
            return Ok(false);
        }
        Ok(self
            .published_event_file(&serde_json::to_value(event)?, directory, repository)?
            .is_some())
    }

    /// Retain the descriptor whose complete content was checked, so durability
    /// confirmation flushes that publication rather than reopening its name.
    pub(super) fn published_event_file(
        &self,
        expected: &serde_json::Value,
        directory: &Path,
        repository: bool,
    ) -> Result<Option<(File, PathBuf)>> {
        let id = expected["event_id"].as_str().context("event has no ID")?;
        ids::validate_id_component(id)?;
        let path = directory.join(format!("{id}.json"));
        let mut backing = None;
        match File::open(&path) {
            Ok(file) => {
                let published: serde_json::Value = serde_json::from_reader(&file)?;
                if &published != expected {
                    bail!("published event {id} differs from the attempted event");
                }
                backing = Some((file, directory.to_path_buf()));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("cannot inspect {}", path.display()))
            }
        }
        for (path, batch) in import_batches_with_paths(&self.root)? {
            let values = if repository {
                &batch.repository_events
            } else if expected["change_id"].as_str() == Some(batch.change_id.as_str()) {
                &batch.events
            } else {
                continue;
            };
            let mut matching = values
                .iter()
                .filter(|value| value["event_id"].as_str() == Some(id));
            let Some(published) = matching.next() else {
                continue;
            };
            if published != expected || matching.any(|value| value != expected) {
                bail!("published event {id} differs from the attempted event");
            }
            if backing.is_none() {
                let file = File::open(&path)?;
                let held: ImportBatch = serde_json::from_reader(&file)?;
                if serde_json::to_value(&held)? != serde_json::to_value(&batch)? {
                    bail!("import backing event {id} changed during confirmation");
                }
                backing = Some((
                    file,
                    path.parent().context("import has no parent")?.to_path_buf(),
                ));
            }
        }
        Ok(backing)
    }

    /// Record that this store now holds events an older build would skip.
    ///
    /// The format barrier only works if the store says which format it is. A
    /// ledger created by an older arc keeps its stamp until something writes
    /// an event that older arc would not understand — and a skipped lifecycle
    /// event is how a closed change gets read as open and closed a second way.
    /// Stamping at that moment, rather than on every open, means a build that
    /// only read a ledger never locks its owner out of it.
    pub(super) fn stamp_session_resolution(
        &self,
        resolution: Option<crate::model::SessionResolution>,
    ) -> Result<()> {
        if resolution == Some(crate::model::SessionResolution::Unresolved) {
            self.stamp_format(Some(5))?;
        }
        Ok(())
    }
}

impl Store {
    #[cfg(test)]
    pub fn publish_import(&self, batch: &ImportBatch) -> Result<()> {
        self.publish_import_with_budget_adoption(batch, false)
    }

    pub(crate) fn publish_import_with_budget_adoption(
        &self,
        batch: &ImportBatch,
        adopt_budgets: bool,
    ) -> Result<()> {
        self.refuse_read_only()?;
        let _ledger = self.lock_event_ids()?;
        #[cfg(debug_assertions)]
        crate::import_authorization::test_rendezvous("format")?;
        let _format = self.lock_format()?;
        let policy_path = self
            .operator_policy_path
            .clone()
            .unwrap_or_else(|| self.root.join("operator-policy.toml"));
        let _publication = crate::policy::lock_publication(&policy_path)?;
        let current = crate::policy::replica_at(&policy_path)?;
        let values: Vec<_> = batch
            .events
            .iter()
            .cloned()
            .map(|value| ("change".into(), value))
            .chain(
                batch
                    .repository_events
                    .iter()
                    .cloned()
                    .map(|value| ("repository".into(), value)),
            )
            .collect();
        if let Some(receipt) = &batch.authorization {
            if crate::import_authorization::policy_digest(&current)? != receipt.policy_sha256 {
                return Err(crate::import_authorization::Refusal(
                    "authorization configuration moved before publication: operator replica policy"
                        .into(),
                )
                .into());
            }
            crate::import_authorization::validate_receipt_events(receipt, &values)?;
        } else if !current.publishers.is_empty()
            || crate::replica::status(self)?.project_id.is_some()
        {
            return Err(crate::import_authorization::Refusal("authorization configuration moved before publication: publishing enrollment required".into()).into());
        }
        crate::import_authorization::validate_import_identities(self, &values)?;
        if let Some(newest) = values
            .iter()
            .map(|(_, event)| {
                event["event_id"]
                    .as_str()
                    .context("imported event has no ID")
            })
            .collect::<Result<Vec<_>>>()?
            .into_iter()
            .max()
        {
            self.advance_event_id(newest)?;
        }
        let dir = self.root.join("imports");
        create_private_dir_all(&dir).map_err(|error| crate::model::OperationFailure {
            published: false,
            message: format!("batch directory preparation failed: {error:#}"),
        })?;
        let path = dir.join(format!("{}.json", ids::new_identifier()));
        // Written out first, so running out of room for the batch is found
        // before the format rises.
        let staged = crate::replica::StagedRecord::write(&path, &serde_json::to_vec_pretty(batch)?)
            .context("import admission publication failed; nothing was published")?;
        type Needs = fn(&serde_json::Value) -> bool;
        let semantics: [(u32, Needs); 9] = [
            (9, has_budget_semantics),
            (10, has_base_pass_semantics),
            (11, has_concurrent_semantics),
            (12, has_work_semantics),
            (13, has_suspension_semantics),
            (14, has_review_round_semantics),
            (15, has_cross_repo_lands_with_semantics),
            (16, has_final_round_max_lines_semantics),
            (17, has_budget_mode_semantics),
        ];
        let format = semantics
            .into_iter()
            .filter(|(_, needs)| {
                batch
                    .events
                    .iter()
                    .chain(&batch.repository_events)
                    .any(needs)
            })
            .map(|(introduced_in, _)| introduced_in)
            .chain([7])
            .chain(adopt_budgets.then_some(9))
            .max()
            .unwrap_or(7);
        self.publish_at_format_locked(format, || staged.publish())
            .context(
                "import admission publication failed; inspect the published batch before retrying",
            )
    }

    /// Raise the store format to `introduced_in`, then run `publish`. The
    /// format rises first so that no older binary reads a record it cannot
    /// interpret, and returns to what it was when `publish` reports that it
    /// published nothing. A process killed between the two leaves the higher
    /// format with no record that needs it, which only keeps older binaries
    /// out; publishing again completes it.
    pub(super) fn publish_at_format_locked(
        &self,
        introduced_in: u32,
        publish: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let config = self.root.join("config.json");
        // Held on disk from here, so putting it back needs no room.
        let earlier = match fs::read(&config) {
            Ok(bytes)
                if serde_json::from_slice::<StoreConfig>(&bytes)
                    .is_ok_and(|config| config.schema_version < introduced_in) =>
            {
                let earlier = crate::replica::StagedRecord::write(&config, &bytes)?;
                Some(earlier.with_present_permissions()?)
            }
            _ => None,
        };
        let raised = self.stamp_format_locked(introduced_in);
        let stamped = raised.is_ok();
        raised.and_then(|()| publish()).map_err(|error| {
            let published = stamped
                && error
                    .downcast_ref::<crate::model::OperationFailure>()
                    .is_none_or(|failure| failure.published);
            match earlier
                .filter(|_| !published)
                .map(|earlier| earlier.replace())
            {
                Some(Err(restore)) => {
                    error.context(format!("the store format stays raised: {restore:#}"))
                }
                _ => error,
            }
        })
    }

    /// Write a repository-scoped event verbatim, as import does for a change.
    /// Idempotent: a rewrite already recorded here is the same fact.
    #[cfg(test)]
    pub fn append_raw_repository_event(&self, event_id: &str, bytes: &[u8]) -> Result<bool> {
        self.refuse_read_only()?;
        let _ledger = self.lock_event_ids()?;
        ids::validate_id_component(event_id)?;
        let value = serde_json::from_slice::<serde_json::Value>(bytes).ok();
        self.stamp_format_for_value(value.as_ref())?;
        let dir = self.repository_events_dir();
        create_private_dir_all(&dir)?;
        let path = dir.join(format!("{event_id}.json"));
        if path.exists() {
            // Same ID, different bytes is a contradiction, not a duplicate:
            // accepting it would keep the local mapping while reporting the
            // bundle imported, and every later resolution would use history
            // the bundle disagrees with.
            let existing: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
            let incoming: serde_json::Value = serde_json::from_slice(bytes)?;
            if !same_repository_event(&existing, &incoming) {
                bail!(
                    "repository event {event_id} already exists here with different content; \
                     nothing was imported"
                );
            }
            return Ok(false);
        }
        self.advance_event_id(event_id)?;
        write_exclusive(&path, bytes)
            .with_context(|| format!("repository event {event_id} already exists during import"))?;
        Ok(true)
    }

    #[cfg(test)]
    pub fn append_raw_event(&self, change_id: &str, event_id: &str, bytes: &[u8]) -> Result<()> {
        self.refuse_read_only()?;
        let _ledger = self.lock_event_ids()?;
        ids::validate_id_component(change_id)?;
        ids::validate_id_component(event_id)?;
        // Import writes bytes rather than a typed payload, but the store it
        // writes into is the same one an older build may reopen. A bundle
        // carrying an integration event must stamp the format exactly as a
        // locally recorded one does.
        let value = serde_json::from_slice::<serde_json::Value>(bytes).ok();
        self.stamp_format_for_value(value.as_ref())?;
        let dir = self.events_dir(change_id);
        create_private_dir_all(&dir)?;
        let path = dir.join(format!("{event_id}.json"));
        self.advance_event_id(event_id)?;
        write_exclusive(&path, bytes).with_context(|| format!("cannot import event {event_id}"))
    }
}
