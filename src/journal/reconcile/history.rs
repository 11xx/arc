//! One-hop expansion from an exact local subject. Text is quoted context,
//! never an instruction, conclusion or automatic revisit trigger.
use super::*;

const LIMIT: usize = 20;

fn excerpt(text: &str) -> Value {
    let mut chars = text.chars();
    let prefix: String = chars.by_ref().take(1024).collect();
    json!({"text":prefix,"truncated":chars.next().is_some()})
}

pub(super) fn subject(
    options: &Options,
    events: &[JournalEvent],
) -> Result<(Option<String>, Option<String>)> {
    let Some(raw) = options.file.as_deref() else {
        let change = options.change.as_deref().context(
            "--history requires a local file, entry ID or --cite-change and --cite-event",
        )?;
        crate::ids::validate_id_component(change)?;
        crate::ids::validate_id_component(
            options.event.as_deref().context("missing --cite-event")?,
        )?;
        return Ok((None, None));
    };
    let address =
        JournalAddress::parse(raw)?.context("expected an exact local file or entry ID")?;
    if !matches!(address.journal, AddressJournal::Own) {
        bail!("history requires a local subject");
    }
    let Some(id) = address.entry else {
        return Ok((address.file, None));
    };
    let mut records = events
        .iter()
        .filter(|e| e.event != "answer" && e.entry_identity().is_some_and(|(_, key)| key == id));
    let file = records
        .next()
        .and_then(|e| e.file.clone())
        .with_context(|| format!("no local entry {id}"))?;
    if records.next().is_some() || address.file.is_some_and(|expected| expected != file) {
        bail!("ambiguous or mismatched entry {id}");
    }
    Ok((Some(file), Some(id)))
}

pub(super) struct Observation<'a> {
    pub dir: &'a Path,
    pub global: bool,
    pub events: &'a [JournalEvent],
    pub files: &'a FileIndex,
    pub states: &'a BTreeMap<String, ChangeState>,
    pub index: &'a Index<'a>,
    pub transitions: &'a Transitions,
    pub coverage: &'a mut Coverage,
    pub keys_valid: bool,
    pub focus_body: &'a mut Option<String>,
}

impl Observation<'_> {
    fn limit(&mut self, count: usize, kind: &str) {
        if count > LIMIT {
            self.coverage
                .gaps
                .push(format!("history: {} {kind} omitted", count - LIMIT));
        }
    }

    fn artifact(
        &mut self,
        file: &str,
        entry: Option<&str>,
        primary: bool,
        targets: &[&relations::Link],
    ) -> Value {
        let own = self.files.of(file);
        let mut result =
            json!({"file":file,"inspect":read_command(self.global,entry.unwrap_or(file))});
        result["records"] = self.records(own, file, entry);
        result["resolution"] = json!(artifact_resolution(own, file).0);
        if let Some(basis) = derive_decision_basis_view(self.dir, self.events, file).or_else(|| {
            standing_consumption(own, file).and_then(|event| {
                derive_consumption_decision_basis_view(self.dir, self.events, event)
            })
        }) {
            result["decision_basis"] = json!(basis);
        }
        if self.transitions.pending.contains(file) || relocation(own, file).is_some() {
            self.coverage
                .gaps
                .push(format!("{file}: pending or relocated history"));
            return result;
        }
        let body = match self.coverage.body(self.dir, file, own) {
            Ok(value) => value,
            Err(error) => {
                self.coverage.gaps.push(format!("{file}: {error:#}"));
                return result;
            }
        };
        let storage = if self.dir.join(file).is_file() {
            "hot"
        } else {
            "archived"
        };
        result["storage"] = json!(storage);
        result["digest"] = json!(digest(&body));
        result["receipts_verified"] = json!(
            self.keys_valid
                && check_evidence_blocks(&body, own, file)
                    .map_err(|error| self.coverage.gaps.push(format!("{file}: {error:#}")))
                    .is_ok()
        );
        for target in targets {
            if let Err(error) = target.check_entry(own, &body) {
                self.coverage.gaps.push(format!("{file}: {error:#}"));
                result["receipts_verified"] = json!(false);
            }
        }
        result["excerpt"] = match entry {
            Some(id) => {
                let sections = entry_sections(&body, own, file, id);
                if sections.is_empty() {
                    self.coverage
                        .gaps
                        .push(format!("{file}: detached entry {id}"));
                    Value::Null
                } else {
                    excerpt(sections[0])
                }
            }
            None => excerpt(&body),
        };
        if primary {
            *self.focus_body = Some(body);
        }
        result
    }

    fn records(&mut self, own: &[JournalEvent], file: &str, entry: Option<&str>) -> Value {
        let amendments = Amendments::collect(own, file);
        let active = active_consumptions(own, file);
        let active_park_list = parse_artifact_name(file)
            .map(|(_, _, kind)| active_parks(own, file, &kind))
            .unwrap_or_default();
        let mut records = Vec::new();
        let mut count = 0;
        for e in own.iter().rev().filter(|e| e.file.as_deref() == Some(file)) {
            let id = e.entry_identity().map(|(_, id)| id);
            if !matches!(
                e.event.as_str(),
                "note"
                    | "transition"
                    | "consumed"
                    | "reopened"
                    | "parked"
                    | "unparked"
                    | "answer"
                    | "question"
                    | "retraction"
                    | "correction"
                    | "position"
                    | "evidence"
                    | "checkpoint"
            ) {
                continue;
            }
            if let Some(query) = entry {
                if id != Some(query)
                    && e.target
                        .as_deref()
                        .is_none_or(|t| t != query && t.strip_prefix("answer:") != Some(query))
                {
                    continue;
                }
            }
            count += 1;
            if count > LIMIT {
                continue;
            }
            let mut row = json!({"event":e.event,"at":e.ts,"id":id,"writer":RecordedIdentity::from(e),"on_behalf_of":e.on_behalf_of,
                "title":e.title,"target":e.target,"field":e.field,"value":e.value,"reason":e.note.as_deref().map(excerpt),
                "option":e.option,"stance":e.stance,"settlement":e.settlement,"reopens":e.reopens,"outcome":e.outcome,
                "decision":e.decision,"decision_project":e.decision_project,"decision_digest":e.decision_digest});
            if let Some(basis) = &e.decision_basis {
                row["decision_basis"] = json!(basis);
            }
            if let Some(id) = id {
                row["inspect"] = json!(read_command(self.global, id));
                row["retracted"] = json!(amendments.is_retracted(id));
                row["corrected"] = json!(amendments.corrected_fields(id));
                if e.event == "question" {
                    row["standing_answer"] = json!(amendments.standing_answer(id));
                }
                if e.event == "answer" {
                    let key = e.settlement_id();
                    row["settlement"] = json!(key);
                    row["standing"] = json!(
                        amendments.answer_stands(id)
                            && amendments.settlement_id(id) == key.as_deref()
                    );
                    row.as_object_mut().unwrap().remove("retracted");
                }
            }
            if e.event == "consumed" {
                disposition::history(e, &amendments, &mut row);
                row["id"] = json!(e.consumption_id());
                row["active"] = json!(active.iter().any(|a| std::ptr::eq(a.event, e)));
            }
            if e.event == "parked" {
                row["id"] = json!(e.effective_park_id());
                row["active"] = json!(active_park_list
                    .iter()
                    .any(|p| p.event.is_some_and(|ev| std::ptr::eq(ev, e))));
            }
            if e.event == "unparked" {
                row["unparks"] = json!(e.unparks);
            }
            records.push(row);
        }
        self.limit(count, "earlier records");
        records.reverse();
        Value::Array(records)
    }

    fn ledger(&mut self, change: &str, requested: &BTreeSet<String>) -> Value {
        let Some(state) = self.states.get(change) else {
            self.coverage.gaps.push(format!(
                "{change}: local change unavailable ({})",
                self.coverage.ledger
            ));
            return json!({"change":change,"status":"unavailable","requested":requested});
        };
        let mut cites = requested.clone();
        let mut kept: Vec<_> = state.kept.iter().rev().collect();
        kept.sort_by_key(|k| !requested.contains(&k.event_id));
        self.limit(kept.len(), "kept records");
        let kept: Vec<_> = kept.into_iter().take(LIMIT).map(|k| {
            cites.extend(k.cites.iter().take(LIMIT).cloned());
            self.limit(k.cites.len(), "citations");
            json!({"event_id":k.event_id,"at":k.created_at,"writer":k.actor,"kind":k.kind,
                "body":excerpt(&k.body),"basis":if k.evidence.is_some() {"declared evidence"}else{"claim"},
                "evidence":k.evidence.as_deref().map(excerpt),"cites":k.cites.iter().take(LIMIT).collect::<Vec<_>>()})
        }).collect();
        let mut records = Vec::new();
        if !cites.is_empty() {
            let read = self
                .coverage
                .store
                .as_ref()
                .context("ledger unavailable")
                .and_then(|s| s.load_events(change));
            match read {
                Err(err) => self.coverage.gaps.push(format!("{change}: {err:#}")),
                Ok(events) => {
                    self.limit(cites.len(), "ledger events");
                    let mut selected: Vec<_> = cites.iter().collect();
                    selected.sort_by_key(|id| !requested.contains(*id));
                    for id in selected.into_iter().take(LIMIT) {
                        let mut found = events
                            .iter()
                            .filter(|e| e.change_id == change && &e.event_id == id);
                        let Some(event) = found.next().filter(|_| found.next().is_none()) else {
                            self.coverage
                                .gaps
                                .push(format!("{change}: missing or ambiguous event {id}"));
                            continue;
                        };
                        let payload = json!(event.payload);
                        records.push(json!({"event_id":id,"event_type":payload["event_type"],"at":event.created_at,
                            "writer":event.actor,"revision":payload["revision"],"result":payload["result"]}));
                    }
                }
            }
        }
        json!({"change":change,"status":"readable","closure":state.closure.as_ref().map(|c|c.outcome),
            "kept":kept,"events":records,"requested":requested,"inspect":format!("arc explain {}",shell_quote(change))})
    }

    pub(super) fn expand(
        &mut self,
        options: &Options,
        focus: Option<&str>,
        entry: Option<&str>,
    ) -> Value {
        let mut names = Vec::new();
        let mut changes = BTreeMap::<String, BTreeSet<String>>::new();
        if let Some(file) = focus {
            names.push(file.to_string());
        }
        if let (Some(change), Some(event)) = (&options.change, &options.event) {
            changes
                .entry(change.clone())
                .or_default()
                .insert(event.clone());
        }
        let matches: Vec<_> = self
            .events
            .iter()
            .rev()
            .filter_map(|e| {
                let link = e.relation.as_ref()?;
                let hit = if let Some(file) = focus {
                    (e.file.as_deref() == Some(file)
                        && entry.is_none_or(|id| e.evidence_id.as_deref() == Some(id)))
                        || (link.file.as_deref() == Some(file)
                            && entry.is_none_or(|id| link.entry.as_deref() == Some(id)))
                        || (entry.is_none() && link.residual.as_deref() == Some(file))
                } else {
                    link.change == options.change && link.event == options.event
                };
                hit.then_some((e, link))
            })
            .collect();
        self.limit(matches.len(), "links");
        for (e, link) in matches.iter().take(LIMIT) {
            names.extend(e.file.iter().chain(link.local()).cloned());
            if let (Some(change), Some(id)) = (&link.change, &link.event) {
                changes
                    .entry(change.clone())
                    .or_default()
                    .insert(id.clone());
            }
        }
        if let Some(file) = focus {
            for e in self.files.of(file) {
                if e.decision_project.is_none() {
                    names.extend(
                        e.decision
                            .iter()
                            .filter(|s| series::bare_artifact_kind(s).is_some())
                            .cloned(),
                    );
                }
                if let Some(resolves) = e
                    .decision_basis
                    .as_ref()
                    .and_then(|basis| basis.resolves.as_deref())
                    .filter(|s| series::bare_artifact_kind(s).is_some())
                {
                    names.push(resolves.to_string());
                }
            }
            for e in self.events {
                if e.decision_project.is_none() && e.decision.as_deref() == Some(file) {
                    names.extend(e.file.iter().cloned());
                }
                if e.decision_basis
                    .as_ref()
                    .and_then(|basis| basis.resolves.as_deref())
                    == Some(file)
                {
                    names.extend(e.file.iter().cloned());
                }
            }
            for (a, b) in self.transitions.edges.get(file).into_iter().flatten() {
                names.extend([a.clone(), b.clone()]);
            }
        }
        let mut seen = BTreeSet::new();
        names.retain(|f| series::bare_artifact_kind(f).is_some() && seen.insert(f.clone()));
        self.limit(names.len(), "artifacts");
        let mut targets: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for (_, link) in matches.iter().take(LIMIT) {
            if let Some(file) = link.file.as_ref().filter(|_| link.entry.is_some()) {
                targets.entry(file).or_default().push(*link);
            }
        }
        let mut artifacts = BTreeMap::new();
        for file in names.into_iter().take(LIMIT) {
            let selected = if focus == Some(&file) { entry } else { None };
            artifacts.insert(
                file.clone(),
                self.artifact(
                    &file,
                    selected,
                    focus == Some(&file),
                    targets.get(&file).map_or(&[], Vec::as_slice),
                ),
            );
            if let Some(links) = self.index.get(&file) {
                for c in &links.changes {
                    changes.entry(c.change_id.clone()).or_default();
                }
            }
        }
        let digests: BTreeMap<_, _> = artifacts
            .iter()
            .filter_map(|(file, row)| Some((file.clone(), row["digest"].as_str()?.to_string())))
            .collect();
        for row in artifacts.values_mut() {
            for record in row["records"].as_array_mut().into_iter().flatten() {
                if let Some(decision) = record["decision"]
                    .as_str()
                    .filter(|_| record["decision_project"].is_null())
                {
                    record["comparison"] = json!(comparison(
                        record["decision_digest"].as_str(),
                        digests.get(decision).map(String::as_str)
                    ));
                }
            }
        }
        self.limit(changes.len(), "changes");
        let mut ordered: Vec<_> = changes.iter().collect();
        ordered.sort_by_key(|(_, ids)| ids.is_empty());
        let ledger: Vec<_> = ordered
            .into_iter()
            .take(LIMIT)
            .map(|(change, ids)| self.ledger(change, ids))
            .collect();
        let mut edges = Vec::new();
        for (event, link) in matches.into_iter().take(LIMIT) {
            let source = event.file.as_ref().unwrap();
            let mut edge = relations::describe(event, self.files.of(source));
            let current = |name: &String| artifacts.get(name).and_then(|a| a["digest"].as_str());
            let target = link
                .file
                .as_ref()
                .map(|f| comparison(link.basis.as_deref(), current(f)));
            let source_scope = comparison(event.relation_scope.as_deref(), current(source));
            let event_known = link.event.as_ref().map(|id| {
                ledger.iter().any(|c| {
                    c["change"] == link.change.as_deref().unwrap()
                        && c["events"]
                            .as_array()
                            .is_some_and(|events| events.iter().any(|e| e["event_id"] == *id))
                })
            });
            let verified = artifacts
                .get(source)
                .is_some_and(|a| a["receipts_verified"] == true);
            let target_verified = link.file.as_ref().is_none_or(|file| {
                artifacts
                    .get(file)
                    .is_some_and(|row| row["receipts_verified"] == true)
            });
            edge["inspect"] = json!(read_command(
                self.global,
                event.evidence_id.as_deref().unwrap()
            ));
            edge["comparison"] = json!(target);
            edge["source_scope"] = json!(source_scope);
            edge["ledger_event_found"] =
                json!(event_known.filter(|found| *found || self.coverage.ledger == "readable"));
            edge["residual_available"] =
                json!(link.residual.as_ref().map(|file| current(file).is_some()));
            edge["standing"] = json!(if edge["retracted"] == true {
                "withdrawn"
            } else if !verified || !target_verified || event_known == Some(false) {
                "unknown"
            } else if target == Some("amended")
                || (link.distinct_pair().is_some() && source_scope != "same")
            {
                "amended"
            } else {
                "recorded"
            });
            if let (Some(file), Some(id)) = (&link.file, &link.entry) {
                edge["target_retracted"] =
                    json!(Amendments::collect(self.files.of(file), file).is_retracted(id));
            }
            edges.push(edge);
        }
        let possible: Vec<_> = self
            .files
            .by_file
            .keys()
            .filter(|file| {
                options.context_topic.as_ref().is_some_and(|topic| {
                    series::bare_artifact_kind(file).is_some()
                        && parse_artifact_name(file).is_some_and(|(_, t, _)| t == *topic)
                        && !seen.contains(*file)
                })
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        self.limit(possible.len(), "possible context records");
        json!({"file":focus,"entry":entry,"artifacts":artifacts,"relations":edges,"changes":ledger,
            "possible_context":possible.into_iter().take(LIMIT).map(|f|read_command(self.global,f)).collect::<Vec<_>>(),
            "conditions":"unassessed","acceptance":"unknown","limit":LIMIT})
    }
}

fn fields(row: &Value, keys: &[&str]) -> String {
    keys.iter()
        .filter_map(|key| {
            let value = &row[key];
            if value.is_null() {
                return None;
            }
            let display = value
                .as_str()
                .or_else(|| value["text"].as_str())
                .map_or_else(|| value.to_string(), str::to_owned);
            Some(format!("{key} {display}"))
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

pub(super) fn render(view: &Value) {
    println!("History · conditions unassessed");
    for edge in view["relations"].as_array().unwrap() {
        let link = &edge["relation"];
        println!(
            "  {} on {} [{}] {} · {}",
            text(&edge["evidence_id"]),
            text(&edge["file"]),
            text(&edge["standing"]),
            text(&link["kind"]),
            text(&link["reason"])
        );
        println!(
            "    {}",
            fields(
                link,
                &[
                    "file",
                    "entry",
                    "basis",
                    "change",
                    "event",
                    "portion",
                    "residual",
                    "condition"
                ]
            )
        );
        println!(
            "    {}",
            fields(
                edge,
                &[
                    "comparison",
                    "target_retracted",
                    "source_scope",
                    "ledger_event_found",
                    "writer"
                ]
            )
        );
        for withdrawal in edge["withdrawals"].as_array().into_iter().flatten() {
            println!(
                "    withdrawn · {}",
                fields(withdrawal, &["id", "at", "reason", "writer"])
            );
        }
    }
    for artifact in view["artifacts"].as_object().unwrap().values() {
        println!(
            "  {} [{}]",
            text(&artifact["inspect"]),
            text(&artifact["storage"])
        );
        if let Some(quote) = artifact["excerpt"]["text"].as_str() {
            for line in quote.lines() {
                println!("    > {line}");
            }
            if artifact["excerpt"]["truncated"] == true {
                println!("    … excerpt truncated");
            }
        }
        for record in artifact["records"].as_array().into_iter().flatten() {
            println!(
                "    {} · {}",
                text(&record["event"]),
                fields(
                    record,
                    &[
                        "id",
                        "at",
                        "title",
                        "stance",
                        "target",
                        "field",
                        "value",
                        "reason",
                        "option",
                        "standing",
                        "standing_answer",
                        "outcome",
                        "active",
                        "disputed",
                        "disposition",
                        "reopens",
                        "decision",
                        "comparison",
                        "inspect"
                    ]
                )
            );
        }
    }
    for change in view["changes"].as_array().unwrap() {
        println!(
            "  {} [{}] · {}",
            text(&change["change"]),
            text(&change["status"]),
            fields(change, &["closure", "inspect"])
        );
        for kept in change["kept"].as_array().into_iter().flatten() {
            println!(
                "    {} · {}",
                text(&kept["kind"]),
                fields(kept, &["event_id", "body", "basis", "evidence", "cites"])
            );
        }
        for event in change["events"].as_array().into_iter().flatten() {
            println!(
                "    {}",
                fields(event, &["event_id", "event_type", "revision", "result"])
            );
        }
    }
    for hint in view["possible_context"].as_array().unwrap() {
        println!("  possible context · {}", text(hint));
    }
}
