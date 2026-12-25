use super::*;

impl Store {
    /// The current view of one change: its events reduced, with every
    /// recorded revision followed forward through the repository's recorded
    /// history rewrites.
    ///
    /// Reducing the events directly answers in the revisions that were
    /// recorded, which after a rewrite name commits this repository does not
    /// hold. Both answers are legitimate and they are wanted in different
    /// places, so the store offers the resolved one and every reader that
    /// wants the repository's own terms takes it from here rather than
    /// remembering to resolve.
    ///
    /// A projection whose rewrites cannot be read is refused rather than
    /// answered without them. An unreadable map and no rewrite at all are
    /// different facts that look identical in the answer: every revision would
    /// come back at its pre-rewrite value, naming commits this repository does
    /// not hold, and every reader would present that as the current state.
    /// `arc doctor` reports the contradiction as `invalid-rewrite-mapping`,
    /// which is where the refusal points.
    pub fn project_state(
        &self,
        events: &[Event],
        rewrites: &crate::rewrite::RewriteMap,
    ) -> Result<crate::state::ChangeState> {
        self.project_state_in(&self.privilege_scope()?, events, rewrites)
    }

    /// `project_state` judged by a scope the caller derived for this read.
    pub fn project_state_in(
        &self,
        scope: &Arc<PrivilegeScope>,
        events: &[Event],
        rewrites: &crate::rewrite::RewriteMap,
    ) -> Result<crate::state::ChangeState> {
        self.project_state_with_repository(scope, events, rewrites, &self.repository_events()?)
    }

    /// `project_state` as of `event_id`: the relations and landings recorded
    /// after it are left out, so a landing completed later neither closes
    /// the change nor holds it pending.
    pub fn project_state_before(
        &self,
        events: &[Event],
        rewrites: &crate::rewrite::RewriteMap,
        event_id: &str,
    ) -> Result<crate::state::ChangeState> {
        let repository_events: Vec<Event> = self
            .repository_events()?
            .iter()
            .filter(|event| {
                event.event_id.as_str() <= event_id || !crate::landing::is_landing_fact(event)
            })
            .cloned()
            .collect();
        self.project_state_with_repository(
            &self.privilege_scope()?,
            events,
            rewrites,
            &repository_events,
        )
    }

    fn project_state_with_repository(
        &self,
        scope: &Arc<PrivilegeScope>,
        events: &[Event],
        rewrites: &crate::rewrite::RewriteMap,
        repository_events: &[Event],
    ) -> Result<crate::state::ChangeState> {
        self.project_state_with_landings(
            scope,
            events,
            rewrites,
            repository_events,
            &crate::landing::Landings::from_events(repository_events),
        )
    }

    /// `project_state_with_repository` with the landings of
    /// `repository_events` already gathered.
    fn project_state_with_landings(
        &self,
        scope: &Arc<PrivilegeScope>,
        events: &[Event],
        rewrites: &crate::rewrite::RewriteMap,
        repository_events: &[Event],
        landings: &crate::landing::Landings,
    ) -> Result<crate::state::ChangeState> {
        let shared = if rewrites.is_empty() {
            crate::state::empty_rewrites()
        } else {
            Arc::new(rewrites.clone())
        };
        self.project_state_with_shared_rewrites(scope, events, &shared, repository_events, landings)
    }

    pub(super) fn project_state_with_shared_rewrites(
        &self,
        scope: &Arc<PrivilegeScope>,
        events: &[Event],
        rewrites: &Arc<crate::rewrite::RewriteMap>,
        repository_events: &[Event],
        landings: &crate::landing::Landings,
    ) -> Result<crate::state::ChangeState> {
        let reduce = crate::perf::phase("reduce");
        crate::perf::count("changes_reduced", 1);
        let change_id = events.first().map(|event| event.change_id.clone());
        let derived = change_id
            .as_deref()
            .map(|change_id| landings.derived_events(change_id))
            .unwrap_or_default();
        let joined;
        let events = if derived.is_empty() {
            events
        } else {
            joined = crate::landing::with_derived(events, derived);
            joined.as_slice()
        };
        let full_repo_events;
        let reduction_repo_events = if events
            .iter()
            .any(|event| matches!(event.payload, Payload::VerificationBaseReused { .. }))
        {
            let cwd = self
                .operator_policy_path
                .as_deref()
                .and_then(Path::parent)
                .and_then(Path::parent)
                .context("base-pass replay needs the retained Git object store")?;
            full_repo_events = self.repository_events()?;
            crate::base_pass::validate_events(cwd, events, &full_repo_events, scope)?;
            full_repo_events.as_slice()
        } else {
            repository_events
        };
        let mut state = crate::state::reduce_following_with_shared_rewrites(
            events,
            rewrites,
            reduction_repo_events,
        )?;
        state.review_clearance = self.review_clearance;
        state.budget_suspensions =
            crate::gate_suspension::recorded(reduction_repo_events, &self.repository_id);
        state.privilege_scope = Some(Arc::clone(scope));
        if let Some(git_dir) = self.review_context_git_dir() {
            state.review_context = crate::review_context::load(git_dir, &state, None);
        }
        if let Some(change_id) = change_id.as_deref() {
            state.lands_with = landings.partners(change_id);
            state.cross_repo_lands_with = landings.cross_repo_partners(change_id);
            state.pending_landing = landings.pending(change_id).map(str::to_string);
        }
        state.apply_privilege_scope(Arc::clone(scope), events);
        crate::replica::localize_change(&self.repository_id, events, &mut state);
        drop(reduce);
        let _round_trip = crate::perf::phase("round_trip");
        let mut round_trip = std::mem::take(&mut state.round_trip);
        round_trip.join(
            &state,
            reduction_repo_events,
            &crate::custody::Custody::at(&self.root),
        );
        state.round_trip = round_trip;
        Ok(state)
    }

    /// One change's state from one read of the ledger: its import batches,
    /// repository events and scope each read once.
    pub fn state(&self, change_id: &str) -> Result<crate::state::ChangeState> {
        let read = self.read()?;
        read.scope()?;
        read.state(change_id)
    }

    /// One change's state, reduced once per process while it shares reads:
    /// every input of the reduction is then a shared read, so a later reader
    /// of the same change would reduce the same events to the same state.
    pub(super) fn shared_state(
        &self,
        change_id: &str,
        reduce: impl FnOnce() -> Result<crate::state::ChangeState>,
    ) -> Result<crate::state::ChangeState> {
        if !self.shares_reads() {
            return reduce();
        }
        if let Some(held) = self.held_state(change_id) {
            crate::perf::cache("change_states", true);
            return Ok(held.as_ref().clone());
        }
        crate::perf::cache("change_states", false);
        let state = Arc::new(reduce()?);
        shared::with(&self.root, |memo| {
            memo.change_states
                .insert(change_id.to_string(), Arc::clone(&state))
        });
        Ok(Arc::unwrap_or_clone(state))
    }

    /// A change's state as the process already holds it: from the ledger's
    /// readable states once read, else from an earlier read of the change.
    /// A change forgotten since the readable states were held is not served
    /// from them: its entry there is the one the forgetting made stale.
    pub(super) fn held_state(&self, change_id: &str) -> Option<HeldState> {
        if !self.shares_reads() {
            return None;
        }
        shared::with(&self.root, |memo| {
            if let Some((states, _)) = &memo.states {
                if !memo.stale.contains(change_id) && states.contains_key(change_id) {
                    return Some(HeldState::InMap(Arc::clone(states), change_id.to_string()));
                }
            }
            memo.change_states
                .get(change_id)
                .map(|state| HeldState::Alone(Arc::clone(state)))
        })
    }

    /// The writers held for a change while this handle shares reads.
    pub(super) fn held_writers(&self, change_id: &str) -> Option<Vec<SessionWriter>> {
        if !self.shares_reads() {
            return None;
        }
        let held = shared::with(&self.root, |memo| {
            memo.change_writers.get(change_id).cloned()
        });
        crate::perf::cache("change_writers", held.is_some());
        held
    }

    /// Hold a change's writers while this handle shares reads.
    pub(super) fn hold_writers(
        &self,
        change_id: &str,
        writers: impl FnOnce() -> Vec<SessionWriter>,
    ) {
        if !self.shares_reads() {
            return;
        }
        let writers = writers();
        shared::with(&self.root, |memo| {
            memo.change_writers.insert(change_id.to_string(), writers)
        });
    }

    /// What the receiver permits, derived from the ledger as it stands.
    ///
    /// The scope is a value the caller holds for one read, never state kept on
    /// the store: an import, an append or a replica change made through any
    /// handle in the process changes what the next derivation answers, and a
    /// scope kept past that would judge events by permissions that no longer
    /// hold. A reader of several changes reads them through one `read`, or
    /// derives the scope once and passes it to `project_state_in`; a reader
    /// that writes between reads derives a fresh one for each.
    pub fn privilege_scope(&self) -> Result<Arc<PrivilegeScope>> {
        self.shared_or(
            "scope",
            |memo| &mut memo.scope,
            || Ok(Arc::new(PrivilegeScope::for_store(self)?)),
        )
    }

    /// `privilege_scope` judging import batches a read already holds.
    pub(super) fn privilege_scope_over(
        &self,
        batches: &[ImportBatch],
    ) -> Result<Arc<PrivilegeScope>> {
        self.shared_or(
            "scope",
            |memo| &mut memo.scope,
            || Ok(Arc::new(PrivilegeScope::for_batches(self, batches)?)),
        )
    }

    /// Whether this handle shares the process's reads of its ledger.
    pub(super) fn shares_reads(&self) -> bool {
        shared::enabled()
    }

    /// A shared value when this handle shares reads and one is held, else the
    /// value `read` gives, held for later reads when it succeeds.
    pub(super) fn shared_or<T: Clone>(
        &self,
        name: &'static str,
        held: impl Fn(&mut shared::Memo) -> &mut Option<T>,
        read: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        if !self.shares_reads() {
            return read();
        }
        if let Some(value) = shared::with(&self.root, |memo| held(memo).clone()) {
            crate::perf::cache(name, true);
            return Ok(value);
        }
        crate::perf::cache(name, false);
        let value = read()?;
        // A read that ran while the memo was unlocked holds the same files.
        shared::with(&self.root, |memo| *held(memo) = Some(value.clone()));
        Ok(value)
    }

    /// The replica events `read` gives, read once when this handle shares reads.
    pub(crate) fn shared_replica_events(
        &self,
        read: impl FnOnce() -> Result<Vec<crate::replica::ReplicaEvent>>,
    ) -> Result<Vec<crate::replica::ReplicaEvent>> {
        self.shared_or("replica_events", |memo| &mut memo.replica_events, read)
    }

    /// The published import batches, read once when this handle shares reads.
    pub(crate) fn import_batches(&self) -> Result<Vec<ImportBatch>> {
        self.shared_or(
            "import_batches",
            |memo| &mut memo.import_batches,
            || import_batches(&self.root),
        )
    }

    /// Open one read of the ledger as it stands.
    pub fn read(&self) -> Result<LedgerRead<'_>> {
        Ok(LedgerRead {
            store: self,
            batches: self.import_batches()?,
            scope: Default::default(),
            rewrites: Default::default(),
            repository_events: Default::default(),
            landings: Default::default(),
            closed_cache: Default::default(),
        })
    }

    pub(crate) fn review_context_git_dir(&self) -> Option<&Path> {
        self.operator_policy_path
            .as_deref()
            .and_then(Path::parent)
            .and_then(Path::parent)
            .filter(|directory| directory.join("HEAD").is_file())
    }

    /// Readable changes for an aggregate view. A per-change failure is named
    /// on stderr; failures reading the shared ledger or rewrite map refuse
    /// the observation because they cannot be attributed to one change.
    ///
    /// The scope is derived once for the whole view, so the cost of an
    /// aggregate read does not multiply by the number of changes.
    pub fn readable_states(&self) -> Result<BTreeMap<String, crate::state::ChangeState>> {
        Ok(self.readable_states_shared()?.as_ref().clone())
    }

    /// Print per-change unreadable warnings at most once per store until
    /// invalidated when read sharing is active.
    fn report_warnings_once(&self, warnings: &[String]) {
        if warnings.is_empty() {
            return;
        }
        let should_print = if self.shares_reads() {
            shared::with(&self.root, |memo| {
                if memo.warnings_reported {
                    false
                } else {
                    memo.warnings_reported = true;
                    true
                }
            })
        } else {
            true
        };
        if should_print {
            for warning in warnings {
                eprintln!("{warning}");
            }
        }
    }

    /// `readable_states`, shared with every other reader in the process
    /// rather than copied.
    pub fn readable_states_shared(
        &self,
    ) -> Result<Arc<BTreeMap<String, crate::state::ChangeState>>> {
        if self.shares_reads() {
            self.refresh_stale_states()?;
        }
        let (states, warnings) = self.shared_or(
            "states",
            |memo| &mut memo.states,
            || {
                let (states, warnings) = self.read_states()?;
                Ok((Arc::new(states), Arc::new(warnings)))
            },
        )?;
        self.report_warnings_once(&warnings);
        Ok(states)
    }

    /// Reduce again each change forgotten since the readable states were held,
    /// and put it back in place; a change gone from the ledger leaves them.
    fn refresh_stale_states(&self) -> Result<()> {
        let taken = shared::with(&self.root, |memo| {
            if memo.stale.is_empty() {
                return None;
            }
            let stale = std::mem::take(&mut memo.stale);
            memo.warnings_reported = false;
            Some((memo.states.take()?, stale))
        });
        let Some(((mut states, mut warnings), stale)) = taken else {
            return Ok(());
        };
        let read = self.read()?;
        read.rewrites()?;
        let present: BTreeSet<String> = read.change_ids()?.into_iter().collect();
        let held = Arc::make_mut(&mut states);
        let notes = Arc::make_mut(&mut warnings);
        for change_id in stale {
            let warning = format!("warning: unreadable change {change_id}:");
            notes.retain(|note| !note.starts_with(&warning));
            held.remove(&change_id);
            if !present.contains(&change_id) {
                continue;
            }
            match read.reduce(&change_id) {
                Ok(state) => {
                    held.insert(change_id, state);
                }
                Err(error) => notes.push(format!("{warning} {error:#}")),
            }
        }
        shared::with(&self.root, |memo| memo.states = Some((states, warnings)));
        Ok(())
    }

    /// Load orientation-ready change states along with any per-change
    /// unreadable warnings. When `claim_warnings` is true, marks the store's
    /// warnings as reported in the shared memo so later callers in the same
    /// process do not print them to stderr before the caller renders them.
    fn load_orientation_states_shared(&self, claim_warnings: bool) -> Result<ReadableStates> {
        if self.shares_reads() {
            if let Some((states, warnings)) = shared::with(&self.root, |memo| {
                let hit = memo.orientation_states.clone();
                if hit.is_some() && claim_warnings {
                    memo.warnings_reported = true;
                }
                hit
            }) {
                crate::perf::cache("states", true);
                return Ok((states, warnings));
            }
            // If full states are already loaded cleanly in this process, reuse
            // them directly without reading the summary index.
            self.refresh_stale_states()?;
            if let Some((states, warnings)) = shared::with(&self.root, |memo| {
                let hit = memo.states.clone();
                if hit.is_some() && claim_warnings {
                    memo.warnings_reported = true;
                }
                hit
            }) {
                crate::perf::cache("states", true);
                return Ok((states, warnings));
            }
        }
        let (states, warnings) = self.read_orientation_states()?;
        let shared_states = Arc::new(states);
        let shared_warnings = Arc::new(warnings);
        if self.shares_reads() {
            crate::perf::cache("states", false);
            shared::with(&self.root, |memo| {
                memo.orientation_states =
                    Some((Arc::clone(&shared_states), Arc::clone(&shared_warnings)));
                if claim_warnings {
                    memo.warnings_reported = true;
                }
            });
        }
        Ok((shared_states, shared_warnings))
    }

    /// Orientation-ready change states along with per-change unreadable
    /// warnings, suppressing direct stderr emission so aggregate views can
    /// fold or prefix warnings themselves.
    pub(crate) fn readable_orientation_states_with_warnings_shared(
        &self,
    ) -> Result<ReadableStates> {
        self.load_orientation_states_shared(true)
    }

    /// Orientation-ready change states: full `ChangeState` for every open or
    /// uncacheable change, and compact validated summaries from
    /// `.git/arc/cache/closed-summary-v1.json` for closed changes. Kept
    /// separate from full `states` in the process memo so full-history readers
    /// never observe summary-trimmed closed states.
    pub(crate) fn readable_orientation_states_shared(
        &self,
    ) -> Result<Arc<BTreeMap<String, crate::state::ChangeState>>> {
        let (states, warnings) = self.load_orientation_states_shared(false)?;
        self.report_warnings_once(&warnings);
        Ok(states)
    }

    /// Whether the process holds clean shared orientation or full states.
    pub(crate) fn has_clean_shared_orientation_states(&self) -> bool {
        if !self.shares_reads() {
            return false;
        }
        shared::with(&self.root, |memo| {
            memo.orientation_states
                .as_ref()
                .is_some_and(|(_, warnings)| warnings.is_empty())
                || memo
                    .states
                    .as_ref()
                    .is_some_and(|(_, warnings)| warnings.is_empty())
        })
    }

    /// Repository events for read-only orientation projections (`open_deferrals`,
    /// `gate_suspension::in_force_on`), reusing the validated
    /// `repo-inputs-v1.json` cache when present.
    pub(crate) fn orientation_repository_events(&self) -> Result<Arc<Vec<Event>>> {
        if self.shares_reads() {
            if let Some(held) = shared::with(&self.root, |memo| {
                memo.orientation_repository_events
                    .clone()
                    .or_else(|| memo.repository_events.clone())
            }) {
                crate::perf::cache("repository_events", true);
                return Ok(held);
            }
        }
        self.repository_events()
    }

    /// Session writers of repository-scoped events for `catchup` session
    /// recency ranking, reusing compacted writers from `repo-inputs-v1.json`
    /// when present.
    pub(crate) fn orientation_repository_writers(&self) -> Result<Vec<SessionWriter>> {
        if self.shares_reads() {
            if let Some(held) = shared::with(&self.root, |memo| {
                memo.orientation_repository_writers.clone()
            }) {
                return Ok(held);
            }
        }
        Ok(SessionWriter::of(&self.repository_events()?))
    }

    /// Every readable change's orientation-ready state, using the validated
    /// repository-inputs cache and packed closed-summary cache for closed
    /// changes.
    pub(crate) fn read_orientation_states(
        &self,
    ) -> Result<(BTreeMap<String, crate::state::ChangeState>, Vec<String>)> {
        self.read_orientation_states_inner(true)
    }

    /// Read orientation-ready states using existing validated caches without
    /// writing or modifying any cache files on disk.
    pub(crate) fn read_orientation_states_readonly(
        &self,
    ) -> Result<(BTreeMap<String, crate::state::ChangeState>, Vec<String>)> {
        self.read_orientation_states_inner(false)
    }

    fn read_orientation_states_inner(
        &self,
        persist: bool,
    ) -> Result<(BTreeMap<String, crate::state::ChangeState>, Vec<String>)> {
        // Parse `closed-summary-v1.json` in parallel with `repo-inputs-v1.json`
        // so the two independent cache files overlap rather than serialize.
        let (cached_read, preloaded_summary) = std::thread::scope(|scope| {
            let summary_handle = scope.spawn(|| closed_cache::preload_summary_index(self));
            let cached_read = closed_cache::try_open_cached_read(self);
            let preloaded_summary = summary_handle.join().unwrap_or(None);
            (cached_read, preloaded_summary)
        });
        let (read, repo_inputs_hit) = match cached_read {
            Some(read) => (read, true),
            None => (self.read()?, false),
        };
        read.rewrites()?;
        let change_ids = read.change_ids()?;
        let read_states =
            closed_cache::read_orientation_states(&read, &change_ids, preloaded_summary, persist);
        if persist && !repo_inputs_hit {
            closed_cache::write_repo_inputs(&read);
        }
        let mut states = BTreeMap::new();
        let mut warnings = Vec::new();
        for (change_id, state) in change_ids.into_iter().zip(read_states) {
            match state {
                Ok(state) => {
                    states.insert(change_id, state);
                }
                Err(error) => {
                    warnings.push(format!("warning: unreadable change {change_id}: {error:#}"))
                }
            }
        }
        Ok((states, warnings))
    }

    /// Whether any change in this ledger records `branch` as its change branch.
    /// Uses orientation states when reading so closed changes do not incur full
    /// deserialization or per-change clones.
    pub(crate) fn has_recorded_branch(&self, branch: &str) -> Result<bool> {
        let (states, warnings) = if self.shares_reads() {
            let shared = self.readable_orientation_states_shared()?;
            let clean = self.has_clean_shared_orientation_states();
            if !clean {
                bail!("unreadable change in ledger");
            }
            return Ok(shared.values().any(|state| state.branch == branch));
        } else {
            self.read_orientation_states()?
        };
        if !warnings.is_empty() {
            bail!("unreadable change in ledger");
        }
        Ok(states.values().any(|state| state.branch == branch))
    }

    /// Every readable change's state, and a warning naming each unreadable one.
    pub(crate) fn read_states(
        &self,
    ) -> Result<(BTreeMap<String, crate::state::ChangeState>, Vec<String>)> {
        let read = self.read()?;
        read.rewrites()?;
        let mut states = BTreeMap::new();
        let mut warnings = Vec::new();
        let change_ids = read.change_ids()?;
        let read_states = read.states_held_once(&change_ids);
        for (change_id, state) in change_ids.into_iter().zip(read_states) {
            match state {
                Ok(state) => {
                    states.insert(change_id, state);
                }
                Err(error) => {
                    warnings.push(format!("warning: unreadable change {change_id}: {error:#}"))
                }
            }
        }
        Ok((states, warnings))
    }

    /// Every change's state in the ledger, failing on the first unreadable
    /// change. Reuses the process's shared map when already loaded with no
    /// unreadable changes; otherwise reduces changes in parallel.
    pub(crate) fn all_states_shared(&self) -> Result<AllStates> {
        if self.shares_reads() {
            self.refresh_stale_states()?;
            if let Some((states, warnings)) = shared::with(&self.root, |memo| memo.states.clone()) {
                if warnings.is_empty() {
                    crate::perf::cache("states", true);
                    return Ok(AllStates::Shared(states));
                }
            }
        }
        let read = self.read()?;
        read.rewrites()?;
        let change_ids = read.change_ids()?;
        let read_states = read.states_held_once(&change_ids);
        if self.shares_reads() {
            let mut map = BTreeMap::new();
            for (change_id, state) in change_ids.into_iter().zip(read_states) {
                let state = state.with_context(|| format!("cannot read change {change_id}"))?;
                map.insert(change_id, state);
            }
            let shared_map = Arc::new(map);
            let warnings = Arc::new(Vec::new());
            shared::with(&self.root, |memo| {
                memo.states = Some((Arc::clone(&shared_map), warnings));
            });
            crate::perf::cache("states", false);
            Ok(AllStates::Shared(shared_map))
        } else {
            let mut changes = Vec::with_capacity(change_ids.len());
            for (change_id, state) in change_ids.into_iter().zip(read_states) {
                changes.push(state.with_context(|| format!("cannot read change {change_id}"))?);
            }
            Ok(AllStates::Owned(changes))
        }
    }

    /// Every active rewrite this repository admits, flattened into one
    /// old-to-fate mapping. For readers that hold events already and still
    /// need the repository's own terms.
    pub fn rewrites(&self) -> Result<crate::rewrite::RewriteMap> {
        crate::rewrite::RewriteMap::load(self)
            .context("cannot read the recorded history rewrites; `arc doctor` reports which")
    }

    /// Whether this ledger holds `change_id`, in its own event files or in an
    /// import batch. An absent change is an answer here, where `load_events`
    /// refuses one.
    pub fn holds_change(&self, change_id: &str) -> Result<bool> {
        ids::validate_id_component(change_id)?;
        // Absence is the one answer that is not an error: a directory that
        // cannot be examined, or a link standing where one should be, is a
        // ledger that cannot be read. Both the change's directory and the
        // events directory beneath it are examined without following links.
        let events = self.events_dir(change_id);
        let mut present = true;
        for dir in [self.changes_dir().join(change_id), events] {
            match fs::symlink_metadata(&dir) {
                Ok(found) if found.is_dir() => {}
                Ok(_) => bail!("{} is not a directory of this ledger", dir.display()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    present = false;
                    break;
                }
                Err(error) => {
                    return Err(error).with_context(|| format!("cannot read {}", dir.display()))
                }
            }
        }
        if present {
            return Ok(true);
        }
        Ok(self
            .import_batches()?
            .iter()
            .any(|batch| batch.change_id == change_id))
    }
}
