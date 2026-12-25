use super::*;

impl Store {
    /// All events of one change in ID order, preserving imported identities.
    pub fn load_events(&self, change_id: &str) -> Result<Vec<Event>> {
        self.load_events_in(change_id, &self.import_batches()?)
    }

    /// A change's events with those its completed landings derive for it,
    /// in ID order: the history a reader of its closure or debt reduces.
    pub fn load_events_with_landings(&self, change_id: &str) -> Result<Vec<Event>> {
        Ok(crate::landing::joined(
            &self.load_events(change_id)?,
            &self.repository_events()?,
        ))
    }

    /// `load_events` over import batches the caller already holds.
    pub fn load_events_in(&self, change_id: &str, batches: &[ImportBatch]) -> Result<Vec<Event>> {
        Ok(self.change_events(change_id, batches)?.as_ref().clone())
    }

    /// One change's typed events in ID order, as `typed_events` makes them
    /// from `raw_events_in`, typed once per process while it shares reads.
    pub(super) fn change_events(
        &self,
        change_id: &str,
        batches: &[ImportBatch],
    ) -> Result<Arc<Vec<Event>>> {
        if self.shares_reads() {
            if let Some(held) = shared::with(&self.root, |memo| {
                memo.change_events.get(change_id).cloned()
            }) {
                crate::perf::cache("change_events", true);
                return Ok(held);
            }
            crate::perf::cache("change_events", false);
        }
        let events = Arc::new(match self.typed_event_files(change_id, batches) {
            Some(events) => events,
            None => typed_events(self.raw_events_in(change_id, batches)?)?,
        });
        if self.shares_reads() {
            shared::with(&self.root, |memo| {
                memo.change_events
                    .insert(change_id.to_string(), Arc::clone(&events))
            });
        }
        Ok(events)
    }

    /// A change's typed events parsed straight from its event files, without
    /// the JSON tree a raw read builds. `None` when the change has imported
    /// events, or any file fails to read, parse or belong to the change: the
    /// raw read then answers, with its errors.
    fn typed_event_files(&self, change_id: &str, batches: &[ImportBatch]) -> Option<Vec<Event>> {
        if batches.iter().any(|batch| batch.change_id == change_id)
            || ids::validate_id_component(change_id).is_err()
        {
            return None;
        }
        let _phase = crate::perf::phase("enumerate");
        let entries = event_entries(&self.events_dir(change_id)).ok()?;
        crate::perf::ledger("change", "enumerations", 1);
        let mut events = Vec::new();
        for entry in entries {
            crate::perf::ledger("change", "entries", 1);
            let entry = entry.ok()?;
            if !entry.file_type().ok()?.is_file() {
                continue;
            }
            let name = entry.file_name();
            let Some(event_id) = name.to_str()?.strip_suffix(".json") else {
                continue;
            };
            ids::validate_id_component(event_id).ok()?;
            let bytes = shared::file(&entry.path()).ok()?;
            let event: Event = {
                let _phase = crate::perf::phase("decode");
                crate::perf::ledger("change", "decoded", 1);
                serde_json::from_slice(&bytes).ok()?
            };
            if event.change_id != change_id {
                return None;
            }
            events.push((event_id.to_string(), event));
        }
        events.sort_by(|a, b| a.0.cmp(&b.0));
        crate::perf::ledger("change", "typed", events.len() as u64);
        if let Some((id, _)) = events
            .iter()
            .find(|(_, event)| matches!(event.payload, Payload::ChangeOpened { .. }))
        {
            OPENING_IDS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert((self.root.clone(), change_id.to_string()), id.clone());
        }
        Some(
            events
                .into_iter()
                .map(|(_, event)| event)
                .filter(|event| !matches!(event.payload, Payload::Unknown))
                .collect(),
        )
    }

    /// Raw JSON events of one change. Export deliberately bypasses the
    /// typed Event enum so future event types and fields survive intact.
    pub fn raw_events(&self, change_id: &str) -> Result<Vec<(String, serde_json::Value)>> {
        self.raw_events_unseen(change_id, &BTreeSet::new())
    }

    /// `raw_events` over import batches the caller already holds.
    pub fn raw_events_in(
        &self,
        change_id: &str,
        batches: &[ImportBatch],
    ) -> Result<Vec<(String, serde_json::Value)>> {
        let (events, directory_present) = self.event_files_unseen(change_id, &BTreeSet::new())?;
        self.finish_raw_events(
            change_id,
            events,
            directory_present,
            batches,
            &BTreeSet::new(),
        )
    }

    /// Read only raw events whose IDs the caller has not already observed.
    /// Follow mode uses this to rescan directory entries without reparsing the
    /// complete ledger on every poll.
    pub fn raw_events_unseen(
        &self,
        change_id: &str,
        seen: &BTreeSet<String>,
    ) -> Result<Vec<(String, serde_json::Value)>> {
        let (events, directory_present) = self.event_files_unseen(change_id, seen)?;
        self.finish_raw_events(
            change_id,
            events,
            directory_present,
            &self.import_batches()?,
            seen,
        )
    }

    /// The change's event files not in `seen`, and whether its directory
    /// exists.
    fn event_files_unseen(
        &self,
        change_id: &str,
        seen: &BTreeSet<String>,
    ) -> Result<(Vec<(String, serde_json::Value)>, bool)> {
        if !seen.is_empty() || !self.shares_reads() {
            return self.read_event_files(change_id, seen);
        }
        if let Some(held) =
            shared::with(&self.root, |memo| memo.change_files.get(change_id).cloned())
        {
            crate::perf::cache("change_files", true);
            return Ok(held);
        }
        crate::perf::cache("change_files", false);
        let read = self.read_event_files(change_id, seen)?;
        shared::with(&self.root, |memo| {
            memo.change_files
                .insert(change_id.to_string(), read.clone())
        });
        Ok(read)
    }

    fn read_event_files(
        &self,
        change_id: &str,
        seen: &BTreeSet<String>,
    ) -> Result<(Vec<(String, serde_json::Value)>, bool)> {
        ids::validate_id_component(change_id)?;
        let _phase = crate::perf::phase("enumerate");
        let dir = self.events_dir(change_id);
        let entries = match event_entries(&dir) {
            Ok(entries) => Some(entries),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                return Err(error).with_context(|| format!("cannot read {}", dir.display()))
            }
        };
        if entries.is_some() {
            crate::perf::ledger("change", "enumerations", 1);
        }
        let mut events = Vec::new();
        for entry in entries.into_iter().flatten() {
            crate::perf::ledger("change", "entries", 1);
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(event_id) = name.strip_suffix(".json") else {
                continue;
            };
            ids::validate_id_component(event_id)?;
            if seen.contains(event_id) {
                continue;
            }
            let value = event_file_value(&entry.path())?;
            events.push((event_id.to_string(), value));
        }
        Ok((events, dir.is_dir()))
    }

    /// Merge the batches' events into one change's file events, then check and
    /// order the result.
    fn finish_raw_events(
        &self,
        change_id: &str,
        mut events: Vec<(String, serde_json::Value)>,
        directory_present: bool,
        batches: &[ImportBatch],
        seen: &BTreeSet<String>,
    ) -> Result<Vec<(String, serde_json::Value)>> {
        let mut found = directory_present;
        for batch in batches {
            if batch.change_id == change_id {
                found = true;
                merge_raw(&mut events, batch.events.iter().cloned(), seen)?;
            }
        }
        if !found {
            bail!("unknown change {change_id:?}");
        }
        for (id, value) in &events {
            if value["change_id"].as_str() != Some(change_id) {
                bail!("event {id} belongs to another change");
            }
        }
        events.sort_by(|a, b| a.0.cmp(&b.0));
        if let Some((id, _)) = events
            .iter()
            .find(|(_, value)| value["event_type"] == "change-opened")
        {
            OPENING_IDS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert((self.root.clone(), change_id.to_string()), id.clone());
        }
        Ok(events)
    }

    /// Unseen raw JSON events from every change, globally ordered by event ID.
    /// This avoids decoding the typed Event enum so readers can forward unknown
    /// imported fields and event types.
    pub fn raw_events_all_unseen(
        &self,
        seen: &BTreeSet<String>,
    ) -> Result<Vec<(String, serde_json::Value)>> {
        let mut events = Vec::new();
        for change_id in self.list_change_ids()? {
            events.extend(self.raw_events_unseen(&change_id, seen)?);
        }
        // Repository-scoped events are part of this repository's history, and
        // an unscoped stream that omitted them would make them write-only.
        events.extend(self.raw_repository_events_unseen(seen)?);
        events.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(events)
    }

    /// Resolve one raw event by exact event ID across repository and/or change
    /// event files and import batches without replaying or reducing any change.
    pub fn find_raw_event_by_id(
        &self,
        event_id: &str,
        change_id: Option<&str>,
        repository_only: bool,
    ) -> Result<EventLookup> {
        ids::validate_id_component(event_id)?;
        if let Some(cid) = change_id {
            ids::validate_id_component(cid)?;
        }

        let mut matches: BTreeMap<EventScope, serde_json::Value> = BTreeMap::new();
        let mut errors: Vec<String> = Vec::new();

        let inspect_file = |path: PathBuf,
                            scope: EventScope,
                            matches: &mut BTreeMap<EventScope, serde_json::Value>,
                            errors: &mut Vec<String>| {
            let bytes = match fs::read(&path) {
                Ok(bytes) => bytes,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
                Err(error) => {
                    errors.push(format!(
                        "{}: cannot read {}: {error}",
                        scope.label(),
                        path.display()
                    ));
                    return;
                }
            };
            let value: serde_json::Value = match serde_json::from_slice(&bytes) {
                Ok(value) => value,
                Err(error) => {
                    errors.push(format!(
                        "{}: malformed event file {}: {error}",
                        scope.label(),
                        path.display()
                    ));
                    return;
                }
            };
            if let Err(reason) = validate_raw_event_record(&scope, event_id, &value) {
                errors.push(format!(
                    "{}: malformed event file {}: {reason}",
                    scope.label(),
                    path.display()
                ));
                return;
            }
            matches.insert(scope, value);
        };

        let inspect_batch = |scope: EventScope,
                             value: serde_json::Value,
                             matches: &mut BTreeMap<EventScope, serde_json::Value>,
                             errors: &mut Vec<String>| {
            if let Err(reason) = validate_raw_event_record(&scope, event_id, &value) {
                errors.push(format!(
                    "{}: malformed imported event {event_id}: {reason}",
                    scope.label()
                ));
                return;
            }
            if let Some(existing) = matches.get(&scope) {
                if existing != &value {
                    errors.push(format!(
                        "{}: event {event_id} has conflicting stored contents",
                        scope.label()
                    ));
                }
            } else {
                matches.insert(scope, value);
            }
        };

        let filename = format!("{event_id}.json");
        let searched = if repository_only {
            inspect_file(
                self.repository_events_dir().join(&filename),
                EventScope::Repository,
                &mut matches,
                &mut errors,
            );
            match self.import_batches() {
                Ok(batches) => {
                    for batch in batches {
                        for value in batch.repository_events {
                            if value.get("event_id").and_then(serde_json::Value::as_str)
                                == Some(event_id)
                            {
                                inspect_batch(
                                    EventScope::Repository,
                                    value,
                                    &mut matches,
                                    &mut errors,
                                );
                            }
                        }
                    }
                }
                Err(error) => errors.push(format!("imports: {error:#}")),
            }
            "repository events".to_string()
        } else if let Some(cid) = change_id {
            let scope = EventScope::Change(cid.to_string());
            inspect_file(
                self.events_dir(cid).join(&filename),
                scope.clone(),
                &mut matches,
                &mut errors,
            );
            match self.import_batches() {
                Ok(batches) => {
                    for batch in batches {
                        if batch.change_id != cid {
                            continue;
                        }
                        for value in batch.events {
                            if value.get("event_id").and_then(serde_json::Value::as_str)
                                == Some(event_id)
                            {
                                inspect_batch(scope.clone(), value, &mut matches, &mut errors);
                            }
                        }
                    }
                }
                Err(error) => errors.push(format!("imports: {error:#}")),
            }
            format!("change {cid}")
        } else {
            inspect_file(
                self.repository_events_dir().join(&filename),
                EventScope::Repository,
                &mut matches,
                &mut errors,
            );
            match self.change_dir_ids(&self.changes_dir()) {
                Ok(change_ids) => {
                    for cid in change_ids {
                        inspect_file(
                            self.events_dir(&cid).join(&filename),
                            EventScope::Change(cid),
                            &mut matches,
                            &mut errors,
                        );
                    }
                }
                Err(error) => errors.push(format!("changes: {error:#}")),
            }
            match self.import_batches() {
                Ok(batches) => {
                    for batch in batches {
                        for value in batch.repository_events {
                            if value.get("event_id").and_then(serde_json::Value::as_str)
                                == Some(event_id)
                            {
                                inspect_batch(
                                    EventScope::Repository,
                                    value,
                                    &mut matches,
                                    &mut errors,
                                );
                            }
                        }
                        for value in batch.events {
                            if value.get("event_id").and_then(serde_json::Value::as_str)
                                == Some(event_id)
                            {
                                inspect_batch(
                                    EventScope::Change(batch.change_id.clone()),
                                    value,
                                    &mut matches,
                                    &mut errors,
                                );
                            }
                        }
                    }
                }
                Err(error) => errors.push(format!("imports: {error:#}")),
            }
            "repository and change events".to_string()
        };

        if !errors.is_empty() {
            Ok(EventLookup::Unreadable { errors })
        } else if matches.len() > 1 {
            Ok(EventLookup::Ambiguous {
                matches: matches.into_keys().collect(),
            })
        } else if let Some((scope, event)) = matches.into_iter().next() {
            Ok(EventLookup::Found(RawEventRecord {
                scope,
                event_id: event_id.to_string(),
                event,
            }))
        } else {
            Ok(EventLookup::Missing { searched })
        }
    }

    /// Every repository event file, readable or not, as (id, bytes). Doctor
    /// walks this rather than the parsed listing: one unreadable file must not
    /// hide the state of every other, which is the whole point of the report.
    pub fn repository_event_files(&self) -> Result<Vec<(String, Vec<u8>)>> {
        let _phase = crate::perf::phase("enumerate");
        let dir = self.repository_events_dir();
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => Some(entries),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                return Err(error).with_context(|| format!("cannot read {}", dir.display()))
            }
        };
        if entries.is_some() {
            crate::perf::ledger("repository", "enumerations", 1);
        }
        let mut files = Vec::new();
        for entry in entries.into_iter().flatten() {
            crate::perf::ledger("repository", "entries", 1);
            let name = entry?.file_name().to_string_lossy().into_owned();
            let Some(event_id) = name.strip_suffix(".json") else {
                continue;
            };
            files.push((
                event_id.to_string(),
                read_ledger_file(&dir.join(&name))?.to_vec(),
            ));
        }
        for batch in self.import_batches()? {
            for value in batch.repository_events {
                let id = value["event_id"]
                    .as_str()
                    .context("imported repository event has no ID")?;
                if !files.iter().any(|(existing, _)| existing == id) {
                    files.push((id.to_string(), serde_json::to_vec(&value)?));
                }
            }
        }
        files.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(files)
    }

    /// Repository-scoped raw events not already seen, in ID order.
    pub fn raw_repository_events_unseen(
        &self,
        seen: &BTreeSet<String>,
    ) -> Result<Vec<(String, serde_json::Value)>> {
        let mut events = self.repository_event_files_unseen(seen)?;
        for batch in self.import_batches()? {
            merge_raw(&mut events, batch.repository_events, seen)?;
        }
        events.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(events)
    }

    /// `raw_repository_events_unseen` over import batches the caller already
    /// holds.
    pub fn raw_repository_events_in(
        &self,
        batches: &[ImportBatch],
    ) -> Result<Vec<(String, serde_json::Value)>> {
        let seen = BTreeSet::new();
        let mut events = self.repository_event_files_unseen(&seen)?;
        for batch in batches {
            merge_raw(&mut events, batch.repository_events.iter().cloned(), &seen)?;
        }
        events.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(events)
    }

    /// The IDs of the event files one change holds, named by file without
    /// reading any of them. A file `raw_events` would reject is listed too, so
    /// the answer is a superset of the IDs a read returns.
    pub fn event_file_ids(&self, change_id: &str) -> Result<BTreeSet<String>> {
        ids::validate_id_component(change_id)?;
        event_file_stems(&self.events_dir(change_id))
    }

    /// `event_file_ids` for the repository-scoped events.
    pub fn repository_event_file_ids(&self) -> Result<BTreeSet<String>> {
        event_file_stems(&self.repository_events_dir())
    }

    fn repository_event_files_unseen(
        &self,
        seen: &BTreeSet<String>,
    ) -> Result<Vec<(String, serde_json::Value)>> {
        if seen.is_empty() {
            return self.shared_or(
                "repository_files",
                |memo| &mut memo.repository_files,
                || self.read_repository_event_files(seen),
            );
        }
        self.read_repository_event_files(seen)
    }

    fn read_repository_event_files(
        &self,
        seen: &BTreeSet<String>,
    ) -> Result<Vec<(String, serde_json::Value)>> {
        let pending = {
            let _phase = crate::perf::phase("enumerate");
            let dir = self.repository_events_dir();
            let entries = match fs::read_dir(&dir) {
                Ok(entries) => Some(entries),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => {
                    return Err(error).with_context(|| format!("cannot read {}", dir.display()))
                }
            };
            crate::perf::count("repository_materializations", 1);
            if entries.is_some() {
                crate::perf::ledger("repository", "enumerations", 1);
            }
            let mut pending = Vec::new();
            for entry in entries.into_iter().flatten() {
                crate::perf::ledger("repository", "entries", 1);
                let name = entry?.file_name().to_string_lossy().into_owned();
                let Some(event_id) = name.strip_suffix(".json") else {
                    continue;
                };
                if seen.contains(event_id) {
                    continue;
                }
                pending.push((event_id.to_string(), dir.join(&name)));
            }
            pending
        };
        const FILES_PER_THREAD: usize = 64;
        let workers = std::thread::available_parallelism()
            .map_or(1, |count| count.get())
            .min(8)
            .min(pending.len() / FILES_PER_THREAD);
        if workers <= 1 || std::env::var_os(READ_COUNTS_VAR).is_some() {
            let mut events = Vec::with_capacity(pending.len());
            for (event_id, path) in pending {
                let value = event_file_value(&path)?;
                events.push((event_id, value));
            }
            return Ok(events);
        }
        let share = shared::enabled();
        let chunk_size = pending.len().div_ceil(workers);
        let mut chunks: Vec<Vec<(String, PathBuf)>> = Vec::with_capacity(workers);
        let mut iter = pending.into_iter();
        loop {
            let chunk: Vec<_> = iter.by_ref().take(chunk_size).collect();
            if chunk.is_empty() {
                break;
            }
            chunks.push(chunk);
        }
        type ChunkOut = Result<(
            Vec<(String, serde_json::Value)>,
            Vec<(PathBuf, Arc<Vec<u8>>)>,
            u64,
            u64,
        )>;
        let mut outputs: Vec<ChunkOut> = Vec::with_capacity(chunks.len());
        std::thread::scope(|scope| {
            let handles: Vec<_> = chunks
                .into_iter()
                .map(|chunk| {
                    scope.spawn(move || -> ChunkOut {
                        let mut decoded = Vec::with_capacity(chunk.len());
                        let mut cached = if share {
                            Vec::with_capacity(chunk.len())
                        } else {
                            Vec::new()
                        };
                        let mut total_bytes = 0u64;
                        let mut count = 0u64;
                        for (event_id, path) in chunk {
                            let bytes = {
                                let _phase = crate::perf::phase("read");
                                fs::read(&path)?
                            };
                            total_bytes += bytes.len() as u64;
                            count += 1;
                            let value: serde_json::Value = {
                                let _phase = crate::perf::phase("decode");
                                serde_json::from_slice(&bytes).with_context(|| {
                                    format!("malformed event file {}", path.display())
                                })?
                            };
                            if share {
                                cached.push((path, Arc::new(bytes)));
                            }
                            decoded.push((event_id, value));
                        }
                        Ok((decoded, cached, count, total_bytes))
                    })
                })
                .collect();
            for handle in handles {
                outputs.push(handle.join().expect("repository read worker panicked"));
            }
        });
        let mut events = Vec::new();
        let mut to_cache = Vec::new();
        let mut opened = 0u64;
        let mut total_bytes = 0u64;
        for part in outputs {
            let (decoded, cached, count, bytes) = part?;
            events.extend(decoded);
            to_cache.extend(cached);
            opened += count;
            total_bytes += bytes;
        }
        if opened > 0 {
            crate::perf::ledger("repository", "opens", opened);
            crate::perf::ledger("repository", "opened", opened);
            crate::perf::ledger("repository", "bytes", total_bytes);
            crate::perf::ledger("repository", "decoded", opened);
        }
        if !to_cache.is_empty() {
            shared::cache_files(to_cache);
        }
        Ok(events)
    }

    /// Read an event without creating the store. Import uses this during
    /// its validate-and-plan phase so conflicts and dry-runs write nothing.
    pub fn raw_event_at(root: &Path, change_id: &str, event_id: &str) -> Result<Option<Vec<u8>>> {
        ids::validate_id_component(change_id)?;
        ids::validate_id_component(event_id)?;
        let path = root
            .join("changes")
            .join(change_id)
            .join("events")
            .join(format!("{event_id}.json"));
        match fs::read(&path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                for batch in import_batches(root)? {
                    if batch.change_id == change_id {
                        if let Some(value) = batch
                            .events
                            .iter()
                            .find(|value| value["event_id"].as_str() == Some(event_id))
                        {
                            return Ok(Some(serde_json::to_vec(value)?));
                        }
                    }
                }
                Ok(None)
            }
            Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
        }
    }

    /// Return the local repository ID when the store already exists,
    /// without creating it for a dry-run.
    pub fn repository_id_at(root: &Path) -> Result<Option<String>> {
        let path = root.join("config.json");
        match fs::read(&path) {
            Ok(bytes) => {
                let cfg: StoreConfig = serde_json::from_slice(&bytes)
                    .with_context(|| format!("malformed {}", path.display()))?;
                ensure_readable_format(cfg.schema_version, &path)?;
                Ok(Some(cfg.repository_id))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
        }
    }

    /// Whether a repository event can be written: absent, or present with
    /// byte-identical content. Checked for every event before the first is
    /// written, so a contradiction cannot leave a partial import behind.
    pub fn repository_event_conflicts(&self, event_id: &str, bytes: &[u8]) -> Result<bool> {
        ids::validate_id_component(event_id)?;
        let incoming: serde_json::Value = serde_json::from_slice(bytes)?;
        Ok(self
            .raw_repository_events_unseen(&BTreeSet::new())?
            .iter()
            .any(|(id, existing)| id == event_id && !same_repository_event(existing, &incoming)))
    }
}
