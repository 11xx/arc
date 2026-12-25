use super::*;

/// Retain the normalized facts a fresh read of each bound or participating
/// session gives. Facts identical to ones already retained for the session
/// record nothing.
pub fn retain_cost(ctx: &Ctx, target: &str) -> Result<()> {
    let store = ctx.store()?;
    let mut read = CostRead::new(&store);
    let backends = Backends::default();
    let ledger_snapshot = LedgerSnapshot::from_read(&mut read, &store, &backends, false);
    let subjects = &ledger_snapshot.subjects;
    let mut selection = select(ctx, &ledger_snapshot, target)?;
    qualify_ledger(&mut selection, &ledger_snapshot.gaps);
    let assigned = assign(ctx, &mut selection, &ledger_snapshot.repository);
    if !selection.readable && assigned.runs.is_empty() && assigned.sessions.is_empty() {
        bail!("cost target has no readable metadata");
    }
    let ledger = read_ledger(&ledger_snapshot, &selection, &assigned);
    print_read_gaps(&selection.gaps, &ledger_snapshot.gaps);
    let plans = span_plans(&assigned.sessions, &ledger);
    let mut keys: BTreeSet<(String, String)> = assigned.sessions.into_keys().collect();
    keys.extend(ledger.participants().map(|(key, _)| key.clone()));
    if keys.is_empty() {
        println!("no bound or participating sessions");
        return Ok(());
    }
    // Read every source before taking the ledger lock: a recording can be
    // large, and other writers wait on the lock.
    let snapshot = ledger_snapshot.liveness();
    let (unlocated, keys): (BTreeSet<_>, BTreeSet<_>) = keys
        .into_iter()
        .partition(|key| subjects.unlocated.contains(key));
    let mut reads = read_all(&backends, keys, &plans, DEFAULT_IDLE_MS);
    reads.extend(
        unlocated
            .into_iter()
            .map(|key| (key, Err(NOT_LOCATED.to_string()))),
    );
    let reads: Vec<(String, String, std::result::Result<CostFacts, String>)> = reads
        .into_iter()
        .map(|((harness, session), read)| {
            let read = read.map(|mut facts| {
                facts.liveness = Some(snapshot.of(&harness, &session).answer().to_string());
                facts
            });
            (harness, session, read)
        })
        .collect();
    // Under the lock, only records published since the first read are
    // opened, so a retention another writer just made is seen.
    let _repository_events = store.lock_repository_events()?;
    let known_gaps = read.gaps.len();
    let events = read.refreshed(Store::REPOSITORY_SCOPE);
    print_read_gaps(&[], &read.gaps[known_gaps..]);
    for (harness, session, read) in reads {
        let key = format!("{harness}:{session}");
        let facts = match read {
            Ok(facts) => facts,
            Err(reason) => {
                println!("not retained: {key}: {reason}");
                continue;
            }
        };
        let liveness = facts.liveness.clone().unwrap_or_default();
        if let Some((event, _)) = retained_for(&events, &harness, &session)
            .into_iter()
            .find(|(_, held)| **held == facts)
        {
            println!(
                "already retained: {key} frontier={} liveness={liveness}",
                facts.frontier
            );
            println!("event: {}", event.event_id);
            continue;
        }
        let frontier = facts.frontier;
        let mut event = ctx.event(
            &store,
            Store::REPOSITORY_SCOPE,
            Payload::CostFactsRetained {
                executor_harness: harness,
                executor_session: session,
                facts: Box::new(facts),
            },
        )?;
        store.append_local_repository_event(&mut event)?;
        println!("retained: {key} frontier={frontier} liveness={liveness}");
        println!("event: {}", event.event_id);
    }
    Ok(())
}

pub(super) fn print_read_gaps(selection: &[Value], ledger: &[Value]) {
    let mut out = String::new();
    write_read_gaps(&mut out, selection, ledger);
    print!("{out}");
}

pub(super) fn write_read_gaps(out: &mut String, selection: &[Value], ledger: &[Value]) {
    for gap in selection.iter().chain(ledger) {
        emit!(
            out,
            "coverage incomplete: {}: {}",
            gap["record"].as_str().unwrap_or("record"),
            gap["reason"].as_str().unwrap_or("record unavailable")
        );
    }
}

pub(super) fn looks_like_journal(target: &str) -> bool {
    target.ends_with(".md") || crate::journal::split_qualified(target).is_some()
}

pub(super) fn reference_file(reference: &str) -> &str {
    crate::journal::split_qualified(reference).map_or(reference, |(_, file)| file)
}

/// The bare filename of a journal artifact reference for portable
/// presentation, stripped of any journal qualifier or path prefix.
pub(super) fn portable_journal_file(reference: &str) -> Option<String> {
    let name = reference
        .rsplit_once(crate::journal::REFERENCE_SEPARATOR)
        .map_or(reference, |(_, file)| file);
    let name = name.rsplit(['/', '\\']).next().unwrap_or(name);
    (!name.is_empty() && !matches!(name, "." | "..") && portable_cost_metadata(name))
        .then(|| name.to_string())
}

pub(super) fn selection_gap(gaps: &mut Vec<Value>, record: &str, reason: &str, keys: &[WorkKey]) {
    gaps.push(json!({"record": record, "reason": reason, "work": keys.iter().map(WorkKey::label).collect::<Vec<_>>()}));
}

/// Whether a ledger read gap lies in repository scope or an import batch,
/// where repository-scoped records such as `run-dispatched`, `run-bound`, and
/// `run-ended` live.
pub(super) fn is_repository_gap(gap: &Value) -> bool {
    gap["record"].as_str().is_some_and(|record| {
        record == Store::REPOSITORY_SCOPE
            || record.starts_with(&format!("{}:", Store::REPOSITORY_SCOPE))
            || record == "import"
            || record.starts_with("import:")
    })
}

pub(super) fn qualify_ledger(selection: &mut Selection, gaps: &[Value]) {
    let keys: Vec<_> = selection
        .items
        .iter()
        .map(|item| item.key.clone())
        .collect();
    for gap in gaps
        .iter()
        .filter(|gap| gap["assignment"] != false && is_repository_gap(gap))
    {
        selection_gap(
            &mut selection.gaps,
            gap["record"].as_str().unwrap_or("ledger"),
            "repository assignment records unavailable",
            &keys,
        );
    }
    let journals: Vec<_> = keys
        .into_iter()
        .filter(|key| matches!(key, WorkKey::Journal(_)))
        .collect();
    for gap in gaps.iter().filter(|gap| gap["record"] == "changes") {
        selection_gap(
            &mut selection.gaps,
            gap["record"].as_str().unwrap_or("changes"),
            "change journal membership unavailable",
            &journals,
        );
    }
}

pub(super) fn selected_journal(ctx: &Ctx, reference: &str, gaps: &mut Vec<Value>) -> WorkItem {
    match journal_item(ctx, reference) {
        Ok(item) => item,
        Err(_) => {
            let identity = artifact_identity(ctx, reference).unwrap_or_else(|_| {
                (
                    std::path::PathBuf::new(),
                    reference_file(reference).to_string(),
                )
            });
            let key = WorkKey::Journal(identity);
            selection_gap(
                gaps,
                &key.label(),
                "journal lineage or identity unavailable",
                std::slice::from_ref(&key),
            );
            WorkItem {
                key,
                lineage: vec![reference.to_string()],
                journal_members: BTreeSet::new(),
                source: None,
                complete: false,
            }
        }
    }
}

pub(super) fn opened_reference(events: &[Event]) -> Option<Option<String>> {
    events.iter().find_map(|event| match &event.payload {
        Payload::ChangeOpened { journal_ref, .. } => Some(journal_ref.clone()),
        _ => None,
    })
}

pub(super) fn possible_journal(item: &WorkItem, reference: &str) -> bool {
    !item.complete
        || item
            .lineage
            .iter()
            .any(|name| reference_file(name) == reference_file(reference))
}
