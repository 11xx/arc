use super::*;

/// How a figure with estimates was estimated: its basis and the idle gap
/// that ends a working stretch.
pub(super) fn estimate_label(idle_ms: u64) -> Value {
    json!({"basis": Basis::WorkingStretch.as_str(), "idle_ms": idle_ms, "idle": idle_text(idle_ms),
        "statement": "a participant's requests no item's span holds, given to an item by its own events in the same working stretch: those up to an event serve that event's item, those after a stretch's last event serve the same item, and a stretch with no event serves none; measured, estimated and unattributed parts add up to the whole"})
}

/// An idle gap as a duration: whole hours, else whole minutes, else seconds.
pub(super) fn idle_text(idle_ms: u64) -> String {
    let seconds = idle_ms / 1000;
    if seconds.is_multiple_of(3600) && seconds > 0 {
        format!("{}h", seconds / 3600)
    } else if seconds.is_multiple_of(60) && seconds > 0 {
        format!("{}m", seconds / 60)
    } else {
        format!("{seconds}s")
    }
}

/// The idle gap that ends a participant's working stretch unless a view
/// names another: 45 minutes, as `tapes stats` reads active time.
pub(in crate::commands) const DEFAULT_IDLE_MS: u64 = 45 * 60 * 1000;

/// What a view shows beside the figures: its groupings, its price table,
/// and whether it allocates overlapped requests.
pub(super) struct View<'a> {
    pub(super) by: &'a [String],
    pub(super) prices: &'a agent_tapes_core::pricing::PriceLookup,
    pub(super) allocation: Option<Allocation>,
    /// The idle gap that ends a participant's working stretch.
    pub(super) idle_ms: u64,
    /// The fresh reads of spawned children no row holds, by harness and id.
    pub(super) children: &'a Children,
    /// Every session any dispatch binds, selected or not.
    pub(super) bound: &'a BTreeSet<(String, String)>,
}

pub(super) type Children = BTreeMap<(String, String), std::result::Result<CostFacts, String>>;

impl SessionRow {
    /// The session's segment figures, when its figure is divided.
    fn segments(&self) -> Option<&CostSpans> {
        if self.split != Split::Divided {
            return None;
        }
        self.measured.facts.as_ref()?.spans.as_ref()
    }

    /// This session carrying `facts`, part of its figure, as its measurement.
    pub(super) fn with_facts(&self, facts: CostFacts) -> SessionRow {
        SessionRow {
            harness: self.harness.clone(),
            session: self.session.clone(),
            spans: self.spans.clone(),
            membership: self.membership.clone(),
            measured: Measured {
                source: self.measured.source.clone(),
                facts: Some(facts),
                conflict: None,
                retained_liveness: self.measured.retained_liveness.clone(),
                retained_at: self.measured.retained_at,
            },
            split: self.split,
            overlap: self.overlap.clone(),
            participation: self.participation.clone(),
            acted: self.acted.clone(),
            liveness: self.liveness.clone(),
            agent: self.agent.clone(),
            agent_conflict: self.agent_conflict.clone(),
            parent: self.parent.clone(),
        }
    }

    /// The session's retained figures as the engine divides them, when its
    /// figure is divided.
    fn retained(&self) -> Option<span::Retained<'_>> {
        let spans = self.segments()?;
        Some(span::Retained::new(self.measured.facts.as_ref()?, spans))
    }

    /// This session carrying the figure `parts` of its division add up to.
    fn part(
        &self,
        retained: &span::Retained<'_>,
        parts: &[agent_tapes_core::attribution::Part],
        table: Option<&agent_tapes_core::pricing::PriceTable>,
    ) -> Option<SessionRow> {
        let mut share = retained.sum(parts)?;
        price(&mut share, table);
        Some(self.with_facts(share))
    }

    /// The share of the work items `keys` hold in the layer `take` names: the
    /// segments one of them alone covers, and as `take` asks, the estimate
    /// parts given to one of them, an even share of each segment several
    /// items cover for every one of them, or what remains between items for
    /// the next item.
    fn share(
        &self,
        keys: &[&WorkKey],
        take: Take,
        table: Option<&agent_tapes_core::pricing::PriceTable>,
    ) -> Option<SessionRow> {
        let retained = self.retained()?;
        let labels: BTreeSet<String> = keys.iter().map(|key| key.label()).collect();
        let parts = retained.layer(take)?.figure(&labels);
        self.part(&retained, &parts, table)
    }

    /// The estimate parts given to `work`; with none, what the estimate
    /// leaves unattributed: its parts given to no item, the segments no
    /// single item covers that it did not cut, and the requests no segment
    /// holds.
    fn estimate_part(
        &self,
        table: Option<&agent_tapes_core::pricing::PriceTable>,
        work: Option<&str>,
    ) -> Option<SessionRow> {
        let retained = self.retained()?;
        let layer = retained.layer(Take::Estimated)?;
        let parts = match work {
            Some(work) => {
                let parts = layer.parts_of(|owner| {
                    matches!(owner, Owner::Item { work: held, evidence }
                        if held == work && evidence.basis == Basis::WorkingStretch)
                });
                if parts.is_empty() {
                    return None;
                }
                parts
            }
            None => layer.unattributed(),
        };
        self.part(&retained, &parts, table)
    }

    /// Whether the read estimated any of this session's unattributed part.
    fn estimated(&self) -> bool {
        self.retained()
            .is_some_and(|retained| retained.plan.estimates())
    }

    /// One run's figure: the segments that run alone covers.
    fn run_share(
        &self,
        dispatch: &str,
        table: Option<&agent_tapes_core::pricing::PriceTable>,
    ) -> Option<SessionRow> {
        let retained = self.retained()?;
        let parts = retained.plan.run_share(dispatch, &retained.requests);
        self.part(&retained, &parts, table)
    }

    /// What no single work item holds, by fixed reason, with the requests
    /// each part holds: segments several items cover, segments none covers,
    /// and requests whose time the recording leaves unrecorded.
    fn unattributed(
        &self,
        table: Option<&agent_tapes_core::pricing::PriceTable>,
    ) -> Vec<(&'static str, u64, SessionRow)> {
        let Some(retained) = self.retained() else {
            return Vec::new();
        };
        let Some(layer) = retained.layer(Take::Conserving) else {
            return Vec::new();
        };
        layer
            .remainders()
            .into_iter()
            .filter_map(|remainder| {
                let row = self.part(&retained, &remainder.parts, table)?;
                Some((remainder.reason.as_str(), remainder.requests, row))
            })
            .collect()
    }

    /// The figure outside the selection's total, with why: a divided
    /// session's unattributed part and its shares of the items `selected`
    /// does not hold, or an undivided one's whole figure.
    fn outside_figure(
        &self,
        table: Option<&agent_tapes_core::pricing::PriceTable>,
        selected: &BTreeSet<String>,
    ) -> Option<(SessionRow, Vec<&'static str>)> {
        let Some(retained) = self.retained() else {
            return self.unattributed_figure(table);
        };
        let (parts, reasons) = retained.attribute(None)?.outside(selected)?;
        let row = self.part(&retained, &parts, table)?;
        Some((
            row,
            reasons.into_iter().map(|reason| reason.as_str()).collect(),
        ))
    }

    /// The figure outside every work item's share, with why: a divided
    /// session's unattributed part, or an undivided one's whole figure.
    fn unattributed_figure(
        &self,
        table: Option<&agent_tapes_core::pricing::PriceTable>,
    ) -> Option<(SessionRow, Vec<&'static str>)> {
        let Some(retained) = self.retained() else {
            let reason = match self.split {
                Split::Unsplit(reason) => reason,
                _ => span::INCOMPLETE_MEMBERSHIP,
            };
            return Some((self.clone(), vec![reason]));
        };
        let (parts, reasons) = retained.attribute(None)?.unattributed()?;
        let row = self.part(&retained, &parts, table)?;
        Some((
            row,
            reasons.into_iter().map(|reason| reason.as_str()).collect(),
        ))
    }
}

/// The sessions one figure holds: those it counts whole, the shares of
/// divided sessions it counts in part, and the sessions it holds neither way.
pub(super) struct Members<'a> {
    whole: Vec<&'a SessionRow>,
    shares: Vec<SessionRow>,
    shared: Vec<String>,
}

impl Members<'_> {
    fn rows(&self) -> Vec<&SessionRow> {
        self.whole
            .iter()
            .copied()
            .chain(self.shares.iter())
            .collect()
    }

    fn share_keys(&self) -> Vec<String> {
        self.shares.iter().map(SessionRow::key).collect()
    }
}

/// Report entries rendered and not yet written, and the most held at once.
pub(super) static ENTRIES_HELD: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

pub(super) static ENTRIES_HELD_MOST: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// The most work-item and session entries of a cost report this process
/// held rendered and unwritten at once.
pub(crate) fn entries_held_most() -> usize {
    ENTRIES_HELD_MOST.load(std::sync::atomic::Ordering::Relaxed)
}

/// Report entries held from rendering until they are written or dropped.
pub(super) struct Held(usize);

impl Held {
    pub(super) fn new(entries: usize) -> Self {
        use std::sync::atomic::Ordering::Relaxed;
        let held = ENTRIES_HELD.fetch_add(entries, Relaxed) + entries;
        ENTRIES_HELD_MOST.fetch_max(held, Relaxed);
        Self(entries)
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        ENTRIES_HELD.fetch_sub(self.0, std::sync::atomic::Ordering::Relaxed);
    }
}

/// An undivided session counts whole for these items when they hold every
/// work item it acted on, and for a participant when that membership is
/// complete. A divided session always joins by its items' shares: its
/// consumption no item holds is unattributed, never charged.
pub(super) fn counted(row: &SessionRow, keys: &[&WorkKey]) -> bool {
    row.split != Split::Divided
        && row
            .participation
            .as_ref()
            .is_none_or(|participation| participation.membership_complete)
        && row.membership.iter().all(|work| keys.contains(&work))
}

/// What renders one read's report: [`Render::frame`] is every part but the
/// work-item and session entries, and each entry renders on its own from
/// the sessions, so a report can be written without holding every entry.
pub(super) struct Render<'a> {
    output: CostOutput,
    pub(super) selection: &'a Selection,
    runs: &'a Runs,
    pub(super) sessions: &'a [SessionRow],
    outside: &'a [Value],
    ledger: &'a Ledger,
    view: &'a View<'a>,
    footprint: Option<&'a str>,
    table: Option<&'a agent_tapes_core::pricing::PriceTable>,
    /// Each session's family, in session order: its entry and the table's
    /// family lines both show it.
    families: Vec<Option<Value>>,
    unmeasured_host_delegates: &'a [crate::host::t3::UnmeasuredT3Delegate],
}

impl<'a> Render<'a> {
    pub(super) fn new(assembled: &'a Assembled, view: &'a View<'a>, output: CostOutput) -> Self {
        let sessions = assembled.sessions.as_slice();
        Self {
            output,
            selection: &assembled.selection,
            runs: &assembled.runs,
            sessions,
            outside: &assembled.outside,
            ledger: &assembled.ledger,
            view,
            footprint: assembled.footprint.as_deref(),
            table: view.prices.table(),
            families: sessions
                .iter()
                .map(|row| family_json(row, sessions, view))
                .collect(),
            unmeasured_host_delegates: assembled.unmeasured_host_delegates.as_slice(),
        }
    }

    /// The whole report, and the entries it holds.
    pub(super) fn report(&self) -> (Value, Held) {
        let held = Held::new(self.selection.items.len() + self.sessions.len());
        let mut report = self.frame();
        report["work"] = self
            .selection
            .items
            .iter()
            .map(|item| self.work_entry(item))
            .collect();
        report["sessions"] = (0..self.sessions.len())
            .map(|index| self.session_entry(index))
            .collect();
        (report, held)
    }

    fn unbound_in(&self, key: &WorkKey) -> Vec<String> {
        self.runs
            .get(key)
            .into_iter()
            .flatten()
            .filter(|run| run.candidates.is_empty())
            .map(|run| run.dispatch_event_id.clone())
            .collect()
    }

    fn withheld_for(&self, keys: &[&WorkKey], scope: &str) -> Vec<String> {
        let mut reasons: Vec<String> = keys
            .iter()
            .flat_map(|key| self.unbound_in(key))
            .map(|id| format!("dispatch {id} is unbound, so its consumption is unassigned"))
            .collect();
        for key in keys {
            for run in self
                .runs
                .get(key)
                .into_iter()
                .flatten()
                .filter(|run| run.conflicting)
            {
                reasons.push(format!(
                    "dispatch {} has a binding conflict, so its consumption is unassigned",
                    run.dispatch_event_id
                ));
            }
        }
        // A participant has no dispatch to start from: its whole recording is
        // its figure. A divided executor's consumption before its first
        // dispatch is outside every share.
        for row in self.sessions.iter().filter(|row| {
            row.participation.is_none()
                && row.membership.iter().any(|work| keys.contains(&work))
                && !(row.split == Split::Divided && !counted(row, keys))
        }) {
            let first = row.spans.iter().map(|span| span.dispatched_at).min();
            match row.measured.facts.as_ref() {
                Some(facts)
                    if !facts.source_start_uncertain && facts.source_started_at.is_some() =>
                {
                    if facts.source_started_at < first {
                        reasons.push(format!("session {} has pre-dispatch consumption: its recording begins before its first dispatch", row.key()));
                    }
                }
                _ => reasons.push(format!(
                    "session {} has an unknown source start, so its consumption is unassigned",
                    row.key()
                )),
            }
        }
        for gap in &self.selection.gaps {
            if gap["work"]
                .as_array()
                .is_some_and(|work| keys.iter().any(|key| work.contains(&json!(key.label()))))
                && gap["scopes"]
                    .as_array()
                    .is_none_or(|scopes| scopes.contains(&json!(scope)))
            {
                reasons.push(format!(
                    "{}: {}",
                    gap["record"].as_str().unwrap_or("record"),
                    gap["reason"].as_str().unwrap_or("membership unavailable")
                ));
            }
        }
        reasons
    }

    /// A divided session the items do not hold whole joins with its share.
    fn within(&self, keys: &[&WorkKey], take: Take) -> Members<'a> {
        let mut members = Members {
            whole: Vec::new(),
            shares: Vec::new(),
            shared: Vec::new(),
        };
        for row in self.sessions {
            if counted(row, keys) {
                members.whole.push(row);
            } else if row.membership.iter().any(|work| keys.contains(&work)) {
                match row.share(keys, take, self.table) {
                    Some(share) => members.shares.push(share),
                    None => members.shared.push(row.key()),
                }
            }
        }
        members
    }

    /// A session these items share with other work and cannot divide has an
    /// unknown share in them, so every figure it would join is withheld.
    fn shared_withheld(&self, members: &Members<'_>) -> Vec<String> {
        members
            .shared
            .iter()
            .map(|key| {
                let reason = self
                    .sessions
                    .iter()
                    .find(|row| &row.key() == key)
                    .and_then(|row| match row.split {
                        Split::Unsplit(reason) => Some(reason),
                        _ => None,
                    })
                    .unwrap_or(span::INCOMPLETE_MEMBERSHIP);
                format!("session {key} also acted on other work and is not divided ({reason}), so its share here is unknown")
            })
            .collect()
    }

    /// The figure `take` gives these items, each quantity labelled `label`
    /// when it is not the conserving one.
    fn taken(&self, keys: &[&WorkKey], scope: &str, take: Take, label: Option<&str>) -> Value {
        let members = self.within(keys, take);
        let mut withheld = self.withheld_for(keys, scope);
        withheld.extend(self.shared_withheld(&members));
        let mut figure = totals_for(&members.rows(), &withheld, scope, self.output);
        if let Some(label) = label {
            for quantity in figure["quantities"].as_array_mut().into_iter().flatten() {
                quantity[label] = json!(true);
            }
        }
        figure["shares"] = json!(members.share_keys());
        figure
    }

    /// The identity of the conserving figure these items hold, as
    /// [`Render::taken`] gives it.
    fn identity_of(&self, keys: &[&WorkKey]) -> Value {
        identity(&self.within(keys, Take::Conserving).rows())
    }

    /// A figure; when the view allocates, the allocated figure beside it;
    /// and when a participant's read estimated part of what no item holds,
    /// the figure with those estimates beside it.
    fn figure(&self, keys: &[&WorkKey], scope: &str) -> Figures {
        let allocated = self.view.allocation.map(|allocation| {
            let mut allocated =
                self.taken(keys, scope, Take::Allocated(allocation), Some("allocated"));
            allocated["allocation"] = json!(allocation.as_str());
            allocated
        });
        let estimates = self
            .sessions
            .iter()
            .any(|row| row.estimated() && row.membership.iter().any(|work| keys.contains(&work)));
        let estimated = estimates.then(|| {
            let mut estimated = self.taken(keys, scope, Take::Estimated, Some("estimated"));
            estimated["estimate"] = estimate_label(self.view.idle_ms);
            estimated
        });
        Figures {
            conserving: self.taken(keys, scope, Take::Conserving, None),
            allocated,
            estimated,
        }
    }

    /// Every participant that acted on these items, with its whole figure. It
    /// is `counted` where the items hold every change its events name.
    fn participants_in(&self, keys: &[&WorkKey]) -> Vec<Value> {
        self.sessions
            .iter()
            .filter_map(|row| {
                let participation = row.participation.as_ref()?;
                if !row.membership.iter().any(|work| keys.contains(&work)) {
                    return None;
                }
                Some(json!({
                    "key": row.key(),
                    "roles": participation.role_names_for(keys),
                    "spans": row.membership.len(),
                    "counted": counted(row, keys),
                    "share": !counted(row, keys) && row.split == Split::Divided,
                    "totals": totals(&[row], &[], &format!("session {}", row.key())),
                }))
            })
            .collect()
    }

    fn row_of(&self, key: &str) -> Option<&'a SessionRow> {
        self.sessions.iter().find(|row| row.key() == key)
    }

    /// One work item's entry: its runs, its direct and inclusive figures and
    /// its participants.
    pub(super) fn work_entry(&self, item: &WorkItem) -> Value {
        let table = self.table;
        let shared = self.within(&[&item.key], Take::Conserving).shared;
        let item_runs: Vec<Value> = self
            .runs
            .get(&item.key)
            .into_iter()
            .flatten()
            .map(|run| {
                let session = (!run.conflicting).then(|| run.candidates.first()).flatten();
                let row = session.and_then(|key| self.row_of(key));
                let divided = row.filter(|row| row.split == Split::Divided);
                let per_run = match &session {
                    _ if run.invalid => "invalid-binding",
                    _ if run.conflicting => "conflicting-bindings",
                    None => "unbound",
                    Some(_) if divided.is_some() => "split",
                    Some(_) if row.is_some_and(|row| row.spans.len() > 1) => "shared-among-spans",
                    Some(_) => "whole-session",
                };
                let mut entry = json!({"dispatch_event_id": run.dispatch_event_id, "round": run.round,
                    "session": session, "binding_candidates": run.candidates, "per_run": per_run});
                if let Some(share) = divided.and_then(|row| row.run_share(&run.dispatch_event_id, table)) {
                    entry["totals"] = totals(&[&share], &[], &format!("run {}", run.dispatch_event_id));
                }
                entry
            })
            .collect();
        let Figures {
            conserving: direct,
            allocated,
            estimated,
        } = self.figure(&[&item.key], "direct");
        let mut entry = json!({
            "key": item.key.label(),
            "runs": item_runs,
            "unbound": self.unbound_in(&item.key),
            "direct": direct,
            "shared": shared,
            "participants": self.participants_in(&[&item.key]),
        });
        if let Some(allocated) = allocated {
            entry["allocated"] = json!({"direct": allocated});
        }
        if let Some(estimated) = estimated {
            entry["estimated"] = json!({"direct": estimated});
        }
        match &item.key {
            WorkKey::Change(id) => {
                entry["kind"] = json!("change");
                entry["id"] = json!(id);
            }
            WorkKey::Journal((_, file)) => {
                entry["kind"] = json!("journal");
                entry["file"] = json!(item.lineage.last().unwrap_or(file));
                entry["lineage"] = json!(item.lineage);
            }
            WorkKey::UnselectedJournal { .. } | WorkKey::Other(_) => {}
        }
        if let Some(source) = &item.source {
            let keys = [&item.key, source];
            let Figures {
                conserving: mut totals,
                allocated,
                estimated,
            } = self.figure(&keys, "inclusive");
            totals["members"] = json!([item.key.label(), source.label()]);
            totals["shared"] = json!(self.within(&keys, Take::Conserving).shared);
            totals["participants"] = json!(self.participants_in(&keys));
            entry["inclusive"] = totals;
            if let Some(allocated) = allocated {
                entry["allocated"]["inclusive"] = allocated;
            }
            if let Some(estimated) = estimated {
                entry["estimated"]["inclusive"] = estimated;
            }
        }
        entry
    }

    /// The entry of the session at `index`, with its family.
    pub(super) fn session_entry(&self, index: usize) -> Value {
        let mut value = session_json(&self.sessions[index], self.table);
        if let Some(family) = &self.families[index] {
            value["family"] = family.clone();
        }
        value
    }

    /// Every part of the report but its `work` and `sessions` entries,
    /// which hold `null` in their place.
    pub(super) fn frame(&self) -> Value {
        let sessions = self.sessions;
        let selection = self.selection;
        let ledger = self.ledger;
        let all: Vec<&WorkKey> = selection.items.iter().map(|item| &item.key).collect();
        let union_members = self.within(&all, Take::Conserving);
        let Figures {
            conserving: mut union,
            allocated: union_allocated,
            estimated: union_estimated,
        } = self.figure(&all, "union");
        union["members"] = json!(all.iter().map(|key| key.label()).collect::<Vec<_>>());
        union["shared"] = json!(union_members.shared);
        union["participants"] = json!(self.participants_in(&all));
        if let Some(allocated) = &union_allocated {
            union["allocated"] = allocated.clone();
        }
        if let Some(estimated) = union_estimated {
            union["estimated"] = estimated;
        }

        let unmeasured: BTreeMap<String, Vec<String>> = sessions
            .iter()
            .filter_map(|row| match (&row.measured.facts, &row.measured.source) {
                (None, Source::Unavailable(reason)) => Some((row.key(), vec![reason.clone()])),
                (Some(facts), _) if !measurement_reasons(facts).is_empty() => {
                    Some((row.key(), measurement_reasons(facts)))
                }
                _ => None,
            })
            .collect();
        let unbound: Vec<String> = all.iter().flat_map(|key| self.unbound_in(key)).collect();
        let mut assignment_gaps = self.withheld_for(&all, "union");
        if !ledger.complete && sessions.iter().any(|row| row.participation.is_some()) {
            assignment_gaps.push(
                "ledger records are unreadable, so a participant's membership may be incomplete and it is never counted as the work's alone".to_string(),
            );
        }
        for session in self
            .outside
            .iter()
            .filter(|session| session["reason"].is_string())
        {
            assignment_gaps.push(format!(
                "participant {}:{} acted on the selected work and is not measured ({}), so its consumption is outside assignment coverage",
                session["harness"].as_str().unwrap_or_default(),
                session["session"].as_str().unwrap_or_default(),
                session["reason"].as_str().unwrap_or_default(),
            ));
        }
        if ledger.unattributed_events > 0 {
            assignment_gaps.push(format!(
                "{} acting events carry no session identity, so their sessions are not measured here",
                ledger.unattributed_events
            ));
        }
        assignment_gaps.extend(selection.gaps.iter().map(|gap| {
            format!(
                "{}: {}",
                gap["record"].as_str().unwrap_or("record"),
                gap["reason"].as_str().unwrap_or("membership unavailable")
            )
        }));
        let count = self.unmeasured_host_delegates.len();
        if self.output == CostOutput::Note && count > 0 {
            let noun = if count == 1 { "delegate" } else { "delegates" };
            assignment_gaps.push(format!(
                "{count} T3 {noun} unmeasured on associated threads (advisory)"
            ));
        } else {
            assignment_gaps.extend(unmeasured_host_delegate_lines(
                self.unmeasured_host_delegates,
            ));
        }
        let unavailable_sources: BTreeMap<String, &str> = sessions
            .iter()
            .filter_map(|row| match &row.measured.source {
                Source::Fresh => None,
                Source::Retained(_, reason) | Source::Unavailable(reason) => {
                    Some((row.key(), reason.as_str()))
                }
            })
            .collect();
        let mut identities = vec![json!({"scope": "union", "identity": union["identity"]})];
        for item in &selection.items {
            identities.push(json!({"work": item.key.label(), "scope": "direct",
                "identity": self.identity_of(&[&item.key])}));
            if let Some(source) = &item.source {
                identities.push(json!({"work": item.key.label(), "scope": "inclusive",
                    "identity": self.identity_of(&[&item.key, source])}));
            }
        }
        let identity_complete = identities
            .iter()
            .all(|figure| figure["identity"]["status"] == "complete");
        let mut union_withheld = self.withheld_for(&all, "union");
        union_withheld.extend(self.shared_withheld(&union_members));
        let mut report = json!({
            "schema": COST_SCHEMA,
            "target": selection.target,
            "work": null,
            "union": union,
            "sessions": null,
            "coverage": {
                "selection": {"status": if selection.gaps.is_empty() { "complete" } else { "incomplete" }, "records": selection.gaps},
                "ledger": {"status": if selection.ledger_gaps.is_empty() { "complete" } else { "incomplete" }, "records": selection.ledger_gaps},
                "measurement": {
                    "status": if unmeasured.is_empty() && unavailable_sources.is_empty() { "complete" } else { "incomplete" },
                    "sessions": unmeasured,
                    "current_sources": {"status": if unavailable_sources.is_empty() { "complete" } else { "incomplete" }, "unavailable": unavailable_sources},
                    "residual": residual_coverage(sessions),
                },
                "assignment": {
                    "status": if assignment_gaps.is_empty() { "complete" } else { "incomplete" },
                    "unbound": unbound,
                    "reasons": assignment_gaps,
                    "participants": {
                        "statement": "a participant is a session no dispatch binds whose ledger events act on the selected work, or a divided participant whose own events place a share on it; its span on each work item runs from its first to its last event there, and it may also act in other repositories' ledgers, which this ledger cannot see",
                        "sessions": sessions
                            .iter()
                            .filter(|row| row.participation.is_some())
                            .map(SessionRow::key)
                            .collect::<Vec<_>>(),
                    },
                    "outside": {
                        "statement": "a session that acted on the selected work without a measured recording, such as one the store cannot resolve, is outside assignment coverage: it is not measured here and is never zero",
                        "sessions": self.outside,
                        "unattributed_events": ledger.unattributed_events,
                    },
                },
                "identity": {
                    "status": if identity_complete { "complete" } else { "incomplete" },
                    "key": "executor harness and native session",
                    "figures": identities,
                },
            },
        });
        report["prices"] = prices_json(self.view.prices);
        report["table"] = cost_table(
            &report,
            sessions,
            &self.families,
            &union_members,
            &union_withheld,
            self.view,
        );
        if let Some(footprint) = self.footprint {
            report["footprint"] = footprint_figure(&report, footprint);
        }
        if !self.unmeasured_host_delegates.is_empty() {
            report["unmeasured_host_delegates"] = json!(self.unmeasured_host_delegates);
        }
        report
    }
}

/// Which price table the view priced with, or why it has none.
pub(super) fn prices_json(prices: &agent_tapes_core::pricing::PriceLookup) -> Value {
    use agent_tapes_core::pricing::{PriceLookup, PriceOrigin};
    let schema = agent_tapes_core::pricing::PRICE_TABLE_SCHEMA;
    match prices {
        PriceLookup::Loaded(loaded) => {
            let origin = match loaded.origin {
                PriceOrigin::Config => Some("default".to_string()),
                origin => kebab(origin),
            };
            json!({"status": "loaded", "schema": loaded.table.schema,
                "origin": origin, "currency": loaded.table.currency,
                "models": loaded.table.models.len()})
        }
        PriceLookup::Absent => json!({"status": "absent", "schema": schema}),
        PriceLookup::ConfigInvalid { .. } => {
            json!({"status": "invalid", "schema": schema, "origin": "default"})
        }
    }
}

/// The footprint session's whole figure beside the work it selects, or why
/// there is none.
pub(super) fn footprint_figure(report: &Value, footprint: &str) -> Value {
    let row = report["table"]["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|row| row["key"] == footprint);
    let figure = row.map(|row| {
        let tokens = super::super::cost_table::cell_text(&row["tokens"], false);
        let list = super::super::cost_table::cell_text(&row["list"], true);
        let usd = super::super::cost_table::cell_text(&row["usd"], true);
        [
            tokens,
            if list.is_empty() {
                String::new()
            } else {
                format!("list {list}")
            },
            usd,
            row["status"].as_str().unwrap_or_default().to_string(),
        ]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
    });
    json!({"session": footprint, "row": row, "figure": figure})
}

/// Each row's session id, cut to the shortest prefix of at least eight
/// characters no other row's different id shares; the agent column tells
/// apart one id under two harnesses. Time-ordered ids share long prefixes,
/// so the cut is per view.
pub(super) fn short_ids(sessions: &[SessionRow]) -> Vec<String> {
    // A native child's key is its parent's id and its agent id: each part is
    // shortened among the ids in its own position.
    let parts = |row: &SessionRow| match row.session.split_once("::") {
        Some((parent, agent)) => (parent.to_string(), Some(agent.to_string())),
        None => (row.session.clone(), None),
    };
    let held: Vec<(String, Option<String>)> = sessions.iter().map(parts).collect();
    let shortest = |id: &str, among: &mut dyn Iterator<Item = &str>| {
        let others: Vec<&str> = among.filter(|other| *other != id).collect();
        let chars: Vec<char> = id.chars().collect();
        (8..chars.len())
            .map(|length| chars[..length].iter().collect::<String>())
            .find(|prefix| {
                others
                    .iter()
                    .all(|other| !other.starts_with(prefix.as_str()))
            })
            .unwrap_or_else(|| id.to_string())
    };
    held.iter()
        .map(|(session, agent)| {
            let head = shortest(session, &mut held.iter().map(|(other, _)| other.as_str()));
            match agent {
                Some(agent) => format!(
                    "{head}::{}",
                    shortest(
                        agent,
                        &mut held.iter().filter_map(|(_, other)| other.as_deref())
                    )
                ),
                None => head,
            }
        })
        .collect()
}

/// The groupings `--by` accepts.
pub const GROUPINGS: [&str; 6] = ["agent", "role", "model", "harness", "change", "session"];

/// The table's columns: the disjoint token total, the list-price estimate,
/// and the harness-written dollar estimate.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Column {
    Tokens,
    List,
    Usd,
}

impl Column {
    const ALL: [Column; 3] = [Column::Tokens, Column::List, Column::Usd];

    fn name(self) -> &'static str {
        match self {
            Column::Tokens => "tokens",
            Column::List => "list",
            Column::Usd => "usd",
        }
    }
}

/// The combined figure of one table column.
pub(super) fn column(totals: &Value, column: Column, partition: bool) -> Vec<&Value> {
    totals["quantities"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|quantity| {
            quantity.get("partition").is_some() == partition
                && match column {
                    Column::Usd => quantity["kind"] == USD_KIND,
                    Column::List => quantity["kind"] == LIST_KIND,
                    Column::Tokens => {
                        quantity["categories"] == "disjoint" && quantity["category"] == "total"
                    }
                }
        })
        .collect()
}

/// One table cell: the figure's status and the amount, known subtotal, or
/// bound it shows.
pub(super) fn cell(quantity: Option<&Value>) -> Value {
    let Some(quantity) = quantity else {
        return json!({"status": "absent"});
    };
    let mut cell = json!({"status": quantity["status"]});
    for field in ["amount", "known_subtotal", "bound", "known_bound"] {
        if !quantity[field].is_null() {
            cell[field] = quantity[field].clone();
        }
    }
    cell
}

/// The status word of a figure from its cells. A money column with nothing
/// recorded, as for a harness that writes no estimate or a figure no table
/// prices, qualifies nothing.
pub(super) fn figure_status(tokens: &Value, usd: &Value, list: &Value) -> &'static str {
    let recorded = |cell: &Value| {
        ["amount", "known_subtotal", "bound", "known_bound"]
            .iter()
            .any(|field| !cell[field].is_null())
    };
    let word = |cell: &Value| match cell["status"].as_str() {
        Some("complete") => 0,
        Some("withheld" | "refused") => 2,
        _ if recorded(cell) => 1,
        _ => 3,
    };
    let money = |cell: &Value| {
        if cell["status"] == "absent" && !recorded(cell) {
            0
        } else {
            word(cell)
        }
    };
    match word(tokens).max(money(usd)).max(money(list)) {
        0 => "complete",
        1 => "subtotal",
        2 => "withheld",
        _ => "absent",
    }
}

/// The table's view of a figure: its columns, their status word, and each
/// accounting partition when the combined figure spans several.
pub(super) fn table_figure(totals: &Value) -> Value {
    let tokens = cell(column(totals, Column::Tokens, false).first().copied());
    let list = cell(column(totals, Column::List, false).first().copied());
    let usd = cell(column(totals, Column::Usd, false).first().copied());
    let partitions: Vec<Value> = Column::ALL
        .into_iter()
        .flat_map(|named| {
            column(totals, named, true)
                .into_iter()
                .map(move |quantity| {
                    json!({"column": named.name(), "harness": quantity["harness"],
                    "accounting_basis": quantity["accounting_basis"], "cell": cell(Some(quantity))})
                })
        })
        .collect();
    let status = figure_status(&tokens, &usd, &list);
    json!({"status": status, "tokens": tokens, "list": list, "usd": usd, "partitions": partitions})
}

pub(super) fn group_value(row: &SessionRow, grouping: &str) -> String {
    match grouping {
        "agent" => row.agent_label(),
        "role" => row.roles().join(", "),
        "model" => row
            .agent
            .as_ref()
            .and_then(|(coordinate, _)| model_of(coordinate))
            .unwrap_or_else(|| "unestablished".to_string()),
        "harness" => row.harness.clone(),
        _ => row.key(),
    }
}

pub(super) fn membership_label(row: &SessionRow) -> String {
    row.membership
        .iter()
        .map(WorkKey::label)
        .collect::<Vec<_>>()
        .join(", ")
}

/// The rows the text table shows, the total it ends with, what of each
/// session is outside that total and why, a count of the qualifications
/// `--detail` explains, and one subtotal per group. The total is the union
/// figure, with its status.
pub(super) fn cost_table(
    report: &Value,
    sessions: &[SessionRow],
    families: &[Option<Value>],
    union: &Members<'_>,
    union_withheld: &[String],
    view: &View<'_>,
) -> Value {
    let table = view.prices.table();
    let whole = |row: &SessionRow| union.whole.iter().any(|member| member.key() == row.key());
    let share = |row: &SessionRow| union.shares.iter().any(|member| member.key() == row.key());
    let short = short_ids(sessions);
    let rows: Vec<Value> = sessions
        .iter()
        .zip(&short)
        .map(|(row, short)| {
            let figure = table_figure(&totals(&[row], &[], &format!("session {}", row.key())));
            let running = row.liveness.as_ref().is_some_and(SessionLiveness::running);
            let status = if row.measured.facts.is_none() {
                "unmeasured".to_string()
            } else if share(row) {
                format!("split ×{}", row.membership.len())
            } else if !whole(row) {
                format!("shared ×{}", row.membership.len())
            } else if running {
                "live".to_string()
            } else {
                figure["status"].as_str().unwrap_or_default().to_string()
            };
            json!({"key": row.key(), "agent": row.agent_label(), "roles": row.roles(),
                "session": short,
                "runs": row.spans.len(), "spans": row.membership.len(),
                "counted": whole(row), "share": share(row), "status": status,
                "tokens": figure["tokens"], "list": figure["list"], "usd": figure["usd"]})
        })
        .collect();
    let selected: BTreeSet<String> = report["union"]["members"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|label| label.as_str().map(str::to_string))
        .collect();
    let unattributed: Vec<(SessionRow, Vec<&'static str>, &String)> = sessions
        .iter()
        .zip(&short)
        .filter(|(row, _)| !whole(row))
        .filter_map(|(row, short)| {
            let (figure, reasons) = row.outside_figure(table, &selected)?;
            Some((figure, reasons, short))
        })
        .collect();
    let coverage = &report["coverage"];
    let count = |value: &Value| {
        value.as_array().map_or(0, Vec::len) + value.as_object().map_or(0, serde_json::Map::len)
    };
    let qualifications = json!({
        "measurement": count(&coverage["measurement"]["sessions"]),
        "assignment": count(&coverage["assignment"]["reasons"]),
        "identity": (coverage["identity"]["status"] != "complete") as usize,
        "selection": count(&coverage["selection"]["records"]),
        "ledger": count(&coverage["ledger"]["records"]),
    });
    let total_qualifications: u64 = qualifications
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(_, count)| count.as_u64())
        .sum();
    // Each union row with the change it is counted for. Under `change`, a
    // divided session's union share is its share of each selected change,
    // and a session counted whole is counted for its whole membership.
    let mut counted_for: Vec<(String, std::borrow::Cow<'_, SessionRow>)> = union
        .whole
        .iter()
        .map(|row| (membership_label(row), std::borrow::Cow::Borrowed(*row)))
        .collect();
    if view.by.iter().any(|grouping| grouping == "change") {
        for share in &union.shares {
            let Some(row) = sessions.iter().find(|row| row.key() == share.key()) else {
                continue;
            };
            for key in row
                .membership
                .iter()
                .filter(|key| selected.contains(&key.label()))
            {
                if let Some(part) = row.share(&[key], Take::Conserving, table) {
                    counted_for.push((key.label(), std::borrow::Cow::Owned(part)));
                }
            }
        }
    } else {
        counted_for.extend(
            union
                .shares
                .iter()
                .map(|row| (membership_label(row), std::borrow::Cow::Borrowed(row))),
        );
    }
    let mut groups: BTreeMap<Vec<String>, Vec<&SessionRow>> = BTreeMap::new();
    if !view.by.is_empty() {
        for (change, row) in &counted_for {
            groups
                .entry(
                    view.by
                        .iter()
                        .map(|grouping| match grouping.as_str() {
                            "change" => change.clone(),
                            _ => group_value(row, grouping),
                        })
                        .collect(),
                )
                .or_default()
                .push(&**row);
        }
    }
    let groups: Vec<Value> = groups
        .into_iter()
        .map(|(values, members)| {
            let mut figure = table_figure(&totals(&members, union_withheld, "group"));
            figure["by"] = json!(view
                .by
                .iter()
                .zip(&values)
                .map(|(grouping, value)| (grouping.clone(), json!(value)))
                .collect::<serde_json::Map<_, _>>());
            figure["sessions"] = json!(members.iter().map(|row| row.key()).collect::<Vec<_>>());
            figure
        })
        .collect();
    let mut total = table_figure(&report["union"]);
    total["scope"] = json!("union");
    let held: Vec<&SessionRow> = unattributed.iter().map(|(row, _, _)| row).collect();
    let mut outside = table_figure(&totals(&held, &[], "unattributed shared"));
    outside["sessions"] = json!(unattributed
        .iter()
        .map(|(row, reasons, short)| {
            let mut figure = table_figure(&totals(&[row], &[], &format!("session {}", row.key())));
            figure["key"] = json!(row.key());
            figure["session"] = json!(short);
            figure["reasons"] = json!(reasons);
            figure
        })
        .collect::<Vec<_>>());
    let short_of = |key: &str| {
        sessions
            .iter()
            .zip(&short)
            .find(|(row, _)| row.key() == key)
            .map(|(_, short)| short.clone())
    };
    let families: Vec<Value> = sessions
        .iter()
        .zip(families)
        .filter_map(|(row, family)| Some((row.key(), family.as_ref()?)))
        .map(|(key, family)| {
            let key = key.as_str();
            let mut unassigned = table_figure(&family["unassigned"]["totals"]);
            unassigned["children"] = family["unassigned"]["children"].clone();
            unassigned["unmeasured"] = family["unassigned"]["unmeasured"].clone();
            let residual: Vec<Value> = family["reconciliation"]["residual"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|counter| counter["status"] != "reconciled")
                .map(|counter| json!({"counter": counter["counter"], "difference": counter["difference"], "status": counter["status"]}))
                .collect();
            json!({
                "key": key,
                "session": short_of(key),
                "bound": family["bound"].as_array().into_iter().flatten()
                    .filter_map(|key| short_of(key.as_str()?)).collect::<Vec<_>>(),
                "unassigned": unassigned,
                "elsewhere": family["children"].as_array().into_iter().flatten()
                    .filter(|child| child["bound"] == true && child["row"] != true).count(),
                "missing": family["children"].as_array().into_iter().flatten()
                    .filter(|child| child["recording"] == "missing").count(),
                "reconciliation": family["reconciliation"]["status"],
                "residual": residual,
            })
        })
        .collect();
    let mut value = json!({
        "rows": rows,
        "total": total,
        "families": families,
        "unattributed": outside,
        "coverage": {"qualifications": total_qualifications, "by_kind": qualifications},
        "by": view.by,
        "groups": groups,
        "prices": report["prices"],
    });
    if report["union"]["allocated"].is_object() {
        let mut allocated = table_figure(&report["union"]["allocated"]);
        allocated["allocation"] = report["union"]["allocated"]["allocation"].clone();
        value["allocated"] = allocated;
    }
    if report["union"]["estimated"].is_object() {
        let mut estimated = table_figure(&report["union"]["estimated"]);
        estimated["estimate"] = report["union"]["estimated"]["estimate"].clone();
        value["estimated"] = estimated;
    }
    value
}

/// Where each Claude session's recorded total stands against the requests its
/// recording family identifies. A counter that is not `reconciled` keeps its
/// tapes status; a withheld one is never read as zero.
pub(super) fn residual_coverage(sessions: &[SessionRow]) -> Value {
    let mut rows = BTreeMap::new();
    let mut complete = true;
    for row in sessions {
        let Some(residual) = row
            .measured
            .facts
            .as_ref()
            .and_then(|facts| facts.residual.as_ref())
        else {
            continue;
        };
        let counters: BTreeMap<&str, &str> = residual
            .counters
            .iter()
            .map(|counter| (counter.counter.as_str(), counter.status.as_str()))
            .collect();
        let reconciled = residual.unavailable.is_none()
            && !counters.is_empty()
            && counters.values().all(|status| *status == "reconciled");
        complete &= reconciled;
        rows.insert(
            row.key(),
            json!({"status": if reconciled { "reconciled" } else if residual.unavailable.is_some() { "unavailable" } else { "unreconciled" },
                "unavailable": residual.unavailable, "counters": counters}),
        );
    }
    json!({
        "status": if rows.is_empty() { "not-applicable" } else if complete { "complete" } else { "incomplete" },
        "statement": "a recorded total is reconciled per counter with the requests its recording family identifies; the difference is signed and never clamped, and a withheld counter has no residual",
        "sessions": rows,
    })
}

/// How a session's figure divides among the work its spans cover: each
/// segment with its covering items and runs, each item's share and run's
/// figure, the unattributed part by reason, and the whole in the segments'
/// basis, which the shares and the unattributed part add up to.
pub(super) fn split_json(
    row: &SessionRow,
    table: Option<&agent_tapes_core::pricing::PriceTable>,
) -> Value {
    match row.split {
        Split::Whole => return json!({"status": "whole"}),
        Split::Unsplit(reason) => return json!({"status": "unsplit", "reason": reason}),
        Split::Divided => {}
    }
    let Some(spans) = row.segments() else {
        return json!({"status": "unsplit", "reason": span::UNMEASURED});
    };
    let scope = |what: &str| format!("session {} {what}", row.key());
    let plan = span::retained_plan(spans);
    let segments: Vec<Value> = spans
        .segments
        .iter()
        .enumerate()
        .map(|(index, segment)| {
            json!({"from": segment.from, "to": segment.to, "work": segment.work,
                "runs": segment.runs, "requests": segment.requests,
                "unattributed": plan.reason(index).map(|reason| reason.as_str())})
        })
        .collect();
    let shares: Vec<Value> = row
        .membership
        .iter()
        .filter_map(|work| {
            let share = row.share(&[work], Take::Conserving, table)?;
            Some(json!({"work": work.label(), "totals": totals(&[&share], &[], &scope(&format!("share of {}", work.label())))}))
        })
        .collect();
    let runs: Vec<Value> = row
        .spans
        .iter()
        .filter_map(|run| {
            let share = row.run_share(&run.dispatch_event_id, table)?;
            Some(json!({"dispatch_event_id": run.dispatch_event_id,
                "totals": totals(&[&share], &[], &format!("run {}", run.dispatch_event_id))}))
        })
        .collect();
    let parts: Vec<Value> = row
        .unattributed(table)
        .iter()
        .map(|(reason, requests, part)| {
            json!({"reason": reason, "requests": requests,
                "totals": totals(&[part], &[], &scope(&format!("unattributed {reason}")))})
        })
        .collect();
    let unattributed = row.unattributed_figure(table).map(|(figure, reasons)| {
        json!({"reasons": reasons, "totals": totals(&[&figure], &[], &scope("unattributed"))})
    });
    let whole = spans
        .whole
        .as_deref()
        .zip(row.measured.facts.as_ref())
        .map(|(whole, facts)| {
            let mut figure = span::sum_facts(facts, whole, &[(whole, 1)]);
            price(&mut figure, table);
            totals(
                &[&row.with_facts(figure)],
                &[],
                &scope("in the segments' basis"),
            )
        });
    let mut value = json!({"status": "divided", "basis": spans.whole.as_ref().and_then(|whole| whole.basis.clone()),
        "segments": segments, "shares": shares, "runs": runs,
        "unattributed": unattributed, "unattributed_parts": parts, "whole": whole,
        "conservation": conservation(row.measured.facts.as_ref().map(|facts| span::conservation(facts, spans))),
        "statement": "the shares and the unattributed part add up to the whole in the segments' basis, per counter, unless conservation names a counter they do not"});
    if let Some(estimate) = estimate_json(row, spans, table) {
        value["estimate"] = estimate;
    }
    value
}

/// A participant's working-stretch estimate of its unattributed part: each
/// item's estimated share, what stays unattributed, and whether the measured
/// shares, the estimated shares and that remainder add up to the whole.
pub(super) fn estimate_json(
    row: &SessionRow,
    spans: &CostSpans,
    table: Option<&agent_tapes_core::pricing::PriceTable>,
) -> Option<Value> {
    let estimate = spans.estimate.as_ref()?;
    let mut value = estimate_label(estimate.idle_ms);
    if let Some(reason) = &estimate.withheld {
        value["status"] = json!("withheld");
        value["reason"] = json!(reason);
        return Some(value);
    }
    let scope = |what: &str| format!("session {} {what}", row.key());
    let shares: Vec<Value> = row
        .membership
        .iter()
        .filter_map(|work| {
            let label = work.label();
            let share = row.estimate_part(table, Some(&label))?;
            Some(json!({"work": label, "estimated": true,
                "totals": totals(&[&share], &[], &scope(&format!("estimated share of {label}")))}))
        })
        .collect();
    let remaining = row
        .estimate_part(table, None)
        .map(|part| totals(&[&part], &[], &scope("unattributed after estimates")));
    // The estimate parts stand in for the segments they cut, so the parts
    // adding up to the whole is the estimate's own conservation.
    value["status"] = json!("estimated");
    value["shares"] = json!(shares);
    value["unattributed"] = json!(remaining);
    value["conservation"] = conservation(
        row.measured
            .facts
            .as_ref()
            .map(|facts| span::Retained::new(facts, spans).conservation(Take::Estimated)),
    );
    Some(value)
}

/// Whether a division's parts add up to the whole, and the counters where
/// they do not; with no measured session, the whole is not compared.
pub(super) fn conservation(held: Option<agent_tapes_core::attribution::Conservation>) -> Value {
    let held = held.unwrap_or_else(|| agent_tapes_core::attribution::Conservation {
        uncompared: vec!["whole".to_string()],
        ..Default::default()
    });
    json!({"status": held.status(), "differs": held.differs, "uncompared": held.uncompared})
}

pub(super) fn session_json(
    row: &SessionRow,
    table: Option<&agent_tapes_core::pricing::PriceTable>,
) -> Value {
    let measured = &row.measured;
    let mut measurement = json!({});
    match &measured.source {
        Source::Fresh => measurement["source"] = json!("fresh"),
        Source::Retained(event_id, reason) => {
            measurement["source"] = json!("retained");
            measurement["retained_event_id"] = json!(event_id);
            measurement["fresh_read"] = json!({"status": "unavailable", "reason": reason});
        }
        Source::Unavailable(reason) => {
            measurement["source"] = json!("unavailable");
            measurement["reasons"] = json!([reason]);
        }
    }
    match &measured.facts {
        Some(facts) => {
            let reasons = measurement_reasons(facts);
            measurement["status"] = json!(if reasons.is_empty() {
                "complete"
            } else {
                "incomplete"
            });
            measurement["reasons"] = json!(reasons);
            measurement["quantity_gaps"] = json!(facts.quantity_gaps);
            measurement["reader"] = json!(facts.reader);
            measurement["calculation"] = json!(facts.calculation);
            measurement["frontier"] = json!(facts.frontier);
            measurement["digest"] = json!(facts.digest);
            measurement["lineage"] = json!(facts.lineage);
            measurement["basis"] = json!(facts.basis);
            measurement["coverage"] = json!(facts.coverage);
            measurement["source_started_at"] = json!(facts.source_started_at);
            measurement["source_start_uncertain"] = json!(facts.source_start_uncertain);
            measurement["selection"] = json!(facts.selection);
            measurement["disjoint"] = json!(facts.disjoint);
            measurement["cost_coverage"] = json!(facts.cost_coverage);
            measurement["events"] = json!(facts.events);
            measurement["residual"] = json!(facts.residual);
        }
        None => measurement["status"] = json!("unmeasured"),
    }
    if let Some(conflict) = &measured.conflict {
        measurement["conflict"] = conflict.clone();
    }
    let scope = format!("session {}", row.key());
    let mut value = json!({
        "key": row.key(),
        "harness": row.harness,
        "session": row.session,
        "kind": if row.participation.is_some() { "participant" } else { "executor" },
        "agent": row.agent_label(),
        "agent_source": row.agent.as_ref().map(|(_, source)| *source),
        "agent_conflict": row.agent_conflict.as_ref().map(|(coordinate, source)| json!({"coordinate": coordinate, "source": source})),
        "roles": row.roles(),
        "spans": row.spans.iter().map(|span| json!({
            "dispatch_event_id": span.dispatch_event_id,
            "dispatched_at": span.dispatched_at,
            "ended_at": span.ended_at,
            "forked_from": span.forked_from,
            "round": span.round,
            "work": span.work.label(),
        })).collect::<Vec<_>>(),
        "membership": row.membership.iter().map(WorkKey::label).collect::<Vec<_>>(),
        "per_run": if row.participation.is_some() { "not-a-run" } else if row.spans.len() > 1 && row.split == Split::Divided { "split" } else if row.spans.len() > 1 { "shared-among-spans" } else { "whole-session" },
        "measurement": measurement,
        "totals": totals(&[row], &[], &scope),
        "split": split_json(row, table),
    });
    if let Some(participation) = &row.participation {
        value["participant"] = json!({
            "roles": participation.role_names(),
            "spans": row.membership.len(),
        });
    }
    if let Some(liveness) = &row.liveness {
        value["measurement"]["liveness"] = liveness.json();
    }
    if let Some(parent) = &row.parent {
        value["parent"] = json!(format!("{}:{parent}", row.harness));
    }
    value
}

pub(super) fn describe_quantity(quantity: &Value) -> String {
    let unit = quantity["unit"].as_str().unwrap_or_default();
    let label = match quantity["kind"].as_str() {
        Some(USD_KIND) => "harness-calculated estimate".to_string(),
        Some(LIST_KIND) => "list-price estimate".to_string(),
        _ => match quantity["categories"].as_str() {
            Some("disjoint") => format!(
                "disjoint {}",
                quantity["category"].as_str().unwrap_or_default()
            ),
            _ => quantity["category"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
        },
    };
    let label = match quantity["harness"].as_str() {
        Some(harness) => format!("{label} ({harness})"),
        None => label,
    };
    let label = match quantity["accounting_basis"].as_str() {
        Some(basis) => format!("{label} [{basis}]"),
        None => format!("{label} [accounting basis unknown]"),
    };
    let status = quantity["status"].as_str().unwrap_or_default();
    match (&quantity["amount"], &quantity["known_subtotal"]) {
        (Value::Number(amount), _) => format!("{label} {amount} {unit}"),
        (_, Value::Number(known)) => match quantity["bound"]
            .get("at_most")
            .or_else(|| quantity["known_bound"].get("at_most"))
        {
            Some(most) => {
                format!("{label} {status} (known subtotal {known} {unit}, at most {most} {unit})")
            }
            None => format!("{label} {status} (known subtotal {known} {unit})"),
        },
        _ if quantity["bound"].is_object() || quantity["known_bound"].is_object() => {
            let (bound, qualifier) = if quantity["bound"].is_object() {
                (&quantity["bound"], "")
            } else {
                (&quantity["known_bound"], "known recorded amounts: ")
            };
            format!(
                "{label} {status} ({qualifier}at least {} {unit}, at most {} {unit})",
                bound["at_least"], bound["at_most"]
            )
        }
        _ => format!("{label} {status}"),
    }
}

pub(in crate::commands) fn write_totals(
    out: &mut String,
    indent: &str,
    heading: &str,
    totals: &Value,
) {
    let quantities = totals["quantities"].as_array().cloned().unwrap_or_default();
    let parts: Vec<String> = quantities.iter().map(describe_quantity).collect();
    emit!(out, "{indent}{heading}: {}", parts.join("; "));
    emit!(
        out,
        "{indent}  identity: {}",
        totals["identity"]["status"].as_str().unwrap_or_default()
    );
    let reasons: BTreeSet<String> = quantities
        .iter()
        .flat_map(|quantity| {
            quantity["reasons"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter_map(|reason| reason.as_str().map(str::to_string))
        })
        .collect();
    for reason in reasons {
        emit!(out, "{indent}  {}", crate::render::one_line(&reason));
    }
    if let Some(unknown) = totals["identity"]["unknown"].as_object() {
        for (session, reasons) in unknown {
            for reason in reasons.as_array().into_iter().flatten() {
                emit!(
                    out,
                    "{indent}  {session}: {}",
                    reason.as_str().unwrap_or_default()
                );
            }
        }
    }
}

/// The text form of a cost report.
pub(in crate::commands) fn report_text(report: &Value) -> String {
    let mut out = String::new();
    write_report(&mut out, report);
    out
}

pub(super) fn write_report(out: &mut String, report: &Value) {
    write_heading(out, &report["target"]);
    for item in report["work"].as_array().into_iter().flatten() {
        write_work(out, item);
    }
    write_union(out, &report["union"]);
    emit!(out, "sessions");
    for session in report["sessions"].as_array().into_iter().flatten() {
        write_session(out, session);
    }
    write_coverage(out, &report["coverage"]);
}

impl Render<'_> {
    /// The `--detail` text of the report `frame` heads, each work-item and
    /// session entry rendered as its section is written.
    pub(super) fn write_detail(
        &self,
        out: &mut impl std::io::Write,
        frame: &Value,
    ) -> std::io::Result<()> {
        let mut text = String::new();
        let mut flush = |text: &mut String| {
            let written = out.write_all(text.as_bytes());
            text.clear();
            written
        };
        write_heading(&mut text, &frame["target"]);
        for item in &self.selection.items {
            let _held = Held::new(1);
            write_work(&mut text, &self.work_entry(item));
            flush(&mut text)?;
        }
        write_union(&mut text, &frame["union"]);
        emit!(text, "sessions");
        for index in 0..self.sessions.len() {
            let _held = Held::new(1);
            write_session(&mut text, &self.session_entry(index));
            flush(&mut text)?;
        }
        write_coverage(&mut text, &frame["coverage"]);
        flush(&mut text)?;
        write_unmeasured_host_delegates(out, self.unmeasured_host_delegates)
    }
}

pub(super) fn write_heading(out: &mut String, target: &Value) {
    match target["kind"].as_str() {
        Some("journal") => {
            let lineage: Vec<&str> = target["lineage"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            emit!(
                out,
                "cost: journal {}  lineage: {}",
                target["file"].as_str().unwrap_or_default(),
                lineage.join(" -> ")
            );
        }
        _ => emit!(
            out,
            "cost: change {}",
            target["id"].as_str().unwrap_or_default()
        ),
    }
}

pub(super) fn write_work(out: &mut String, item: &Value) {
    let runs = item["runs"].as_array().map_or(0, Vec::len);
    emit!(
        out,
        "{}  runs={runs}",
        item["key"].as_str().unwrap_or_default()
    );
    for unbound in item["unbound"].as_array().into_iter().flatten() {
        emit!(
            out,
            "  unbound dispatch {}",
            unbound.as_str().unwrap_or_default()
        );
    }
    write_totals(out, "  ", "direct", &item["direct"]);
    let shares: Vec<&str> = item["direct"]["shares"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if !shares.is_empty() {
        emit!(out, "  span shares: {}", shares.join(", "));
    }
    if item["estimated"]["direct"].is_object() {
        write_totals(out, "  ", "with estimates", &item["estimated"]["direct"]);
    }
    if item["allocated"]["direct"].is_object() {
        let label = format!(
            "allocated {}",
            item["allocated"]["direct"]["allocation"]
                .as_str()
                .unwrap_or_default()
        );
        write_totals(out, "  ", &label, &item["allocated"]["direct"]);
    }
    let shared: Vec<&str> = item["shared"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    if !shared.is_empty() {
        emit!(out, "  shared: {}", shared.join(", "));
    }
    write_participants(out, "  ", &item["participants"]);
    if item["inclusive"].is_object() {
        write_totals(out, "  ", "inclusive", &item["inclusive"]);
    }
}

pub(super) fn write_union(out: &mut String, union: &Value) {
    emit!(out, "union");
    write_totals(out, "  ", "total", union);
    if union["estimated"].is_object() {
        write_totals(out, "  ", "with estimates", &union["estimated"]);
    }
    if union["allocated"].is_object() {
        let label = format!(
            "allocated {}",
            union["allocated"]["allocation"]
                .as_str()
                .unwrap_or_default()
        );
        write_totals(out, "  ", &label, &union["allocated"]);
    }
    write_participants(out, "  ", &union["participants"]);
}

pub(super) fn write_session(out: &mut String, session: &Value) {
    let measurement = &session["measurement"];
    emit!(
        out,
        "  {}  {} {}  frontier={}  spans={}  {}",
        session["key"].as_str().unwrap_or_default(),
        measurement["source"].as_str().unwrap_or_default(),
        measurement["status"].as_str().unwrap_or_default(),
        measurement["frontier"],
        if session["kind"] == "participant" {
            session["participant"]["spans"].clone()
        } else {
            json!(session["spans"].as_array().map_or(0, Vec::len))
        },
        if session["kind"] == "participant" {
            format!(
                "participant ({})",
                role_names(&session["participant"]["roles"])
            )
        } else {
            session["per_run"].as_str().unwrap_or_default().to_string()
        },
    );
    let liveness = &measurement["liveness"];
    if let Some(answer) = liveness["answer"].as_str() {
        emit!(
            out,
            "    liveness: {answer}{}{}",
            liveness["reason"]
                .as_str()
                .map_or(String::new(), |reason| format!(" ({reason})")),
            liveness["retained"]
                .as_str()
                .map_or(String::new(), |retained| format!("; retained {retained}"))
        );
    }
    if measurement["conflict"].is_object() {
        emit!(
            out,
            "    conflict: a fresh read disagrees with retained facts at the same frontier"
        );
    }
    if measurement["fresh_read"]["status"] == "unavailable" {
        emit!(
            out,
            "    fresh read unavailable: {}",
            measurement["fresh_read"]["reason"]
                .as_str()
                .unwrap_or_default()
        );
    }
    if let Some(selection) = measurement["selection"].as_str() {
        emit!(
            out,
            "    counts {selection}: {} events, {} beyond the active branch",
            measurement["events"]["counted"],
            measurement["events"]["other_branches"]
        );
    }
    for reason in measurement["reasons"].as_array().into_iter().flatten() {
        emit!(out, "    {}", reason.as_str().unwrap_or_default());
    }
    write_totals(out, "    ", "measured", &session["totals"]);
    write_split(out, &session["split"]);
}

pub(super) fn write_coverage(out: &mut String, coverage: &Value) {
    emit!(out, "coverage");
    write_read_gaps(
        out,
        coverage["selection"]["records"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default(),
        coverage["ledger"]["records"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default(),
    );
    emit!(
        out,
        "  measurement: {}",
        coverage["measurement"]["status"]
            .as_str()
            .unwrap_or_default()
    );
    let residual = &coverage["measurement"]["residual"];
    emit!(
        out,
        "  residual: {}",
        residual["status"].as_str().unwrap_or_default()
    );
    for (session, row) in residual["sessions"].as_object().into_iter().flatten() {
        let counters: Vec<String> = row["counters"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(_, status)| *status != "reconciled")
            .map(|(counter, status)| format!("{counter} {}", status.as_str().unwrap_or_default()))
            .collect();
        emit!(
            out,
            "    {session}: {}{}{}",
            row["status"].as_str().unwrap_or_default(),
            row["unavailable"]
                .as_str()
                .map_or(String::new(), |reason| format!(" ({reason})")),
            if counters.is_empty() {
                String::new()
            } else {
                format!(": {}", counters.join(", "))
            }
        );
    }
    emit!(
        out,
        "  assignment: {}",
        coverage["assignment"]["status"]
            .as_str()
            .unwrap_or_default()
    );
    for reason in coverage["assignment"]["reasons"]
        .as_array()
        .into_iter()
        .flatten()
    {
        emit!(out, "    {}", reason.as_str().unwrap_or_default());
    }
    emit!(
        out,
        "  identity: {}",
        coverage["identity"]["status"].as_str().unwrap_or_default()
    );
    let outside = &coverage["assignment"]["outside"];
    emit!(
        out,
        "  {}",
        outside["statement"].as_str().unwrap_or_default()
    );
    for session in outside["sessions"].as_array().into_iter().flatten() {
        emit!(
            out,
            "    {}:{} ({} events){}",
            session["harness"].as_str().unwrap_or_default(),
            session["session"].as_str().unwrap_or_default(),
            session["events"],
            session["reason"]
                .as_str()
                .map_or(String::new(), |reason| format!(": {reason}"))
        );
    }
    if outside["unattributed_events"].as_u64().unwrap_or(0) > 0 {
        emit!(
            out,
            "    {} acting events name no session",
            outside["unattributed_events"]
        );
    }
    emit!(
        out,
        "  {}",
        coverage["assignment"]["participants"]["statement"]
            .as_str()
            .unwrap_or_default()
    );
}

/// A divided session's segments, shares and unattributed part, or why a
/// session with several spans is not divided.
pub(super) fn write_split(out: &mut String, split: &Value) {
    match split["status"].as_str() {
        Some("unsplit") => emit!(
            out,
            "    not divided: {}",
            split["reason"].as_str().unwrap_or_default()
        ),
        Some("divided") => {
            emit!(
                out,
                "    divided into {} segments [{}]",
                split["segments"].as_array().map_or(0, Vec::len),
                split["basis"]
                    .as_str()
                    .unwrap_or("accounting basis unknown")
            );
            if split["conservation"]["status"] == "not-conserved" {
                emit!(
                    out,
                    "    the segments do not add up to the whole in: {}",
                    role_names(&split["conservation"]["differs"])
                );
            }
            for share in split["shares"].as_array().into_iter().flatten() {
                let label = format!("share of {}", share["work"].as_str().unwrap_or_default());
                write_totals(out, "      ", &label, &share["totals"]);
            }
            for run in split["runs"].as_array().into_iter().flatten() {
                let label = format!(
                    "run {}",
                    run["dispatch_event_id"].as_str().unwrap_or_default()
                );
                write_totals(out, "      ", &label, &run["totals"]);
            }
            if split["unattributed"].is_object() {
                let label = format!(
                    "unattributed ({})",
                    role_names(&split["unattributed"]["reasons"])
                );
                write_totals(out, "      ", &label, &split["unattributed"]["totals"]);
            }
        }
        _ => {}
    }
}

pub(super) fn role_names(roles: &Value) -> String {
    roles
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(", ")
}

pub(super) fn write_participants(out: &mut String, indent: &str, participants: &Value) {
    for participant in participants.as_array().into_iter().flatten() {
        emit!(
            out,
            "{indent}participant {} ({}) spans={} {}",
            participant["key"].as_str().unwrap_or_default(),
            role_names(&participant["roles"]),
            participant["spans"],
            if participant["counted"] == true {
                "counted"
            } else {
                "shared"
            }
        );
        write_totals(out, &format!("{indent}  "), "whole", &participant["totals"]);
    }
}
