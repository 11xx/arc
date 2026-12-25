//! Offline reconstruction. Forge selection, local resolution and custody are
//! independent reads; none of these projections grants workflow authority.
use crate::{
    commands::Ctx,
    forge_observation as observation,
    state::{ChangeState, VerdictEntry},
    store::Store,
};
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{json, Value};

#[derive(Debug, Clone, Default, Serialize)]
pub struct Options {
    pub change_at: Option<String>,
    pub history: bool,
    pub observation: Option<String>,
    pub body: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub provider: String,
    pub host: String,
    pub repository: String,
    pub pr: u64,
}
impl Identity {
    pub fn parse(raw: &str) -> Result<Self> {
        let (provider, rest) = raw
            .split_once(':')
            .ok_or_else(|| anyhow::anyhow!("expected PROVIDER:HOST/OWNER/REPO#NUMBER"))?;
        let (location, number) = rest
            .rsplit_once('#')
            .ok_or_else(|| anyhow::anyhow!("forge identity requires #NUMBER"))?;
        let (host, repository) = location
            .split_once('/')
            .ok_or_else(|| anyhow::anyhow!("forge identity requires HOST/OWNER/REPO"))?;
        ensure!(
            !provider.is_empty()
                && !host.is_empty()
                && repository.split('/').count() == 2
                && repository.split('/').all(|p| !p.is_empty()),
            "invalid forge identity"
        );
        let pr = number.parse()?;
        ensure!(pr > 0, "PR number must be positive");
        Ok(Self {
            provider: provider.into(),
            host: host.into(),
            repository: repository.into(),
            pr,
        })
    }
    pub fn matches(&self, state: &ChangeState) -> bool {
        state
            .forge
            .observations
            .iter()
            .any(|r| self.matches_provider(&r.document.provider_identity))
            || state.forge.links.iter().any(|link| {
                link.provider_identity
                    .as_ref()
                    .is_some_and(|p| self.matches_provider(p))
            })
    }
    fn matches_provider(&self, p: &observation::ProviderIdentity) -> bool {
        p.provider == self.provider
            && p.host == self.host
            && p.repository == self.repository
            && p.pr_number == self.pr
    }
}

pub fn drift(state: &ChangeState, verdict: &VerdictEntry) -> Option<Vec<String>> {
    verdict.forge_frontier.as_ref().map(|frontier| {
        state
            .forge
            .observations
            .iter()
            .filter(|r| !frontier.iter().any(|id| r.names_event(id)))
            .map(|r| r.event_id.clone())
            .collect()
    })
}

fn freshness(records: &[&observation::ObservationRecord], now: DateTime<Utc>) -> Value {
    let last = records.iter().rev().find(|r| {
        r.usable() && r.document.coverage.overall.state != observation::CoverageState::Failed
    });
    let latest = records.last();
    let age = last.map(|r| now.signed_duration_since(r.document.read_at).num_seconds());
    let anomalies: Vec<_> = records
        .iter()
        .enumerate()
        .filter(|(i, r)| {
            r.document.read_at > now
                || (*i > 0 && r.document.read_at < records[*i - 1].document.read_at)
        })
        .map(|(_, r)| r.event_id.clone())
        .collect();
    json!({"last_successful_read": last.map(|r| json!({"event_id":r.event_id,"read_at":r.document.read_at})),
        "latest_attempt": latest.map(|r| json!({"event_id":r.event_id,"read_at":r.document.read_at,"coverage":r.document.coverage})),
        "age_seconds": age.filter(|a| *a >= 0), "clock_anomalies": anomalies,
        "basis":"recorded acquisition times; provider agreement is not inferred"})
}

pub fn related_closure(
    states: &std::collections::BTreeMap<String, ChangeState>,
    mut selected: std::collections::BTreeSet<String>,
) -> std::collections::BTreeSet<String> {
    loop {
        let before = selected.len();
        for state in states.values() {
            let references = crate::forge_round_trip::related_to(state);
            if selected.contains(&state.change_id)
                || references.iter().any(|id| selected.contains(id))
            {
                selected.insert(state.change_id.clone());
                selected.extend(references.into_iter().filter(|id| states.contains_key(id)));
            }
        }
        if selected.len() == before {
            return selected;
        }
    }
}

fn record_sources(
    payload: &crate::model::Payload,
) -> Vec<&crate::forge_round_trip::SourceGeneration> {
    use crate::model::Payload;
    let mut sources = Vec::new();
    match payload {
        Payload::Message {
            delivery: Some(delivery),
            ..
        } => sources.extend(delivery.sources()),
        Payload::ContextDeclared {
            disclosure, origin, ..
        } => {
            if let Some(disclosure) = disclosure {
                sources.extend(disclosure.sources());
            }
            sources.extend(origin);
        }
        _ => {}
    }
    sources
}

fn registration_ids<'a>(
    events: &'a [crate::model::Event],
    change: &'a str,
) -> impl Iterator<Item = &'a str> {
    events.iter().filter_map(move |e| match &e.payload {
        crate::model::Payload::CandidateRegistered {
            candidate_id,
            brief,
            ..
        } if brief.change_id == change => Some(candidate_id.as_str()),
        _ => None,
    })
}

fn workflow_facts(
    state: &ChangeState,
    events: &[crate::model::Event],
    repo_events: &[crate::model::Event],
) -> Result<Value> {
    let candidates = crate::candidate::Ledger::replay(repo_events.iter())?;
    let registrations: Vec<_> = candidates
        .registrations()
        .filter(|r| r.brief.change_id == state.change_id)
        .collect();
    let selections: Vec<_> = candidates
        .selections()
        .filter(|s| s.change_id == state.change_id)
        .collect();
    let received: Vec<_> = registrations
        .iter()
        .filter_map(|r| candidates.received_by(&r.candidate_id))
        .collect();
    let promotions: Vec<_> = selections
        .iter()
        .filter_map(|s| candidates.promotion_of(&s.event_id))
        .collect();
    let dispatches: Vec<_> = events
        .iter()
        .chain(repo_events.iter())
        .filter(|e| match &e.payload {
            crate::model::Payload::RunDispatched { change, .. } => {
                change.as_deref() == Some(state.change_id.as_str())
            }
            _ => false,
        })
        .collect();
    let runs: Vec<_> = events
        .iter()
        .chain(repo_events.iter())
        .filter(|e| {
            dispatches.iter().any(|d| d.event_id == e.event_id)
                || match &e.payload {
                    crate::model::Payload::RunEnded {
                        dispatch_event_id, ..
                    }
                    | crate::model::Payload::RunBound {
                        dispatch_event_id, ..
                    } => dispatches.iter().any(|d| &d.event_id == dispatch_event_id),
                    _ => false,
                }
        })
        .collect();
    Ok(
        json!({"candidates":registrations,"received_evidence":received,"run_references":runs,
        "acceptance":{"selections":selections,"promotions":promotions,"local_closure":state.closure,"provider_lifecycle":state.forge.pr_states}}),
    )
}

pub fn build(
    store: &Store,
    cwd: &std::path::Path,
    state: &ChangeState,
    options: &Options,
) -> Result<Value> {
    let now = Utc::now();
    let selected = options
        .observation
        .as_deref()
        .map(|id| observation::find_observation(&state.forge, id))
        .transpose()?;
    let boundary = selected.and_then(|selected| {
        state
            .forge
            .observations
            .iter()
            .position(|r| r.event_id == selected.event_id)
    });
    let history: Vec<_> = state
        .forge
        .observations
        .iter()
        .take(boundary.map_or(state.forge.observations.len(), |i| i + 1))
        .collect();
    let content: Vec<_> = if options.history {
        history.clone()
    } else {
        selected
            .or_else(|| history.last().copied())
            .into_iter()
            .collect()
    };
    let rewrites = store.rewrites()?;
    let resolved_observations: Vec<_> = content.iter().map(|r| {
        let resolve = |sha: &Option<String>| -> Result<Option<String>> {
            sha.as_deref().map(|sha| match rewrites.fate(sha)? {
                Some(crate::rewrite::Fate::Dropped) => Ok(None),
                Some(crate::rewrite::Fate::Rewritten(successor)) => Ok(Some(successor)),
                None => Ok(Some(sha.to_string())),
            }).transpose().map(Option::flatten)
        };
        Ok(json!({"observation_id":r.event_id,"observed_head":r.document.observed_head_sha,"resolved_head":resolve(&r.document.observed_head_sha)?,"observed_base":r.document.observed_base_sha,"resolved_base":resolve(&r.document.observed_base_sha)?}))
    }).collect::<Result<Vec<_>>>()?;
    let custody = crate::custody::Custody::at(&store.root);
    let availability: Vec<_> = content.iter().flat_map(|record| record.document.contents().map(|source| {
        let available = custody.availability(&source.into());
        json!({"observation_id":record.event_id,"supports":{"responses":record.document.responses.iter().filter(|r| &r.content == source).map(|r| &r.response_id).collect::<Vec<_>>(),"generations":record.document.items.iter().filter(|i| &i.content == source).map(|i| &i.generation_id).collect::<Vec<_>>()},"source":source,"availability":available.label(),"diagnostic":match available {crate::custody::Availability::Corrupt(reason)=>Some(reason), _=>None}})
    })).collect();
    let states = store.readable_states()?;
    let identities: Vec<_> = content
        .iter()
        .map(|r| &r.document.provider_identity)
        .collect();
    let related: Vec<_> = states
        .values()
        .filter(|other| {
            other.change_id == state.change_id
                || other.forge.observations.iter().any(|r| {
                    identities
                        .iter()
                        .any(|p| p.same_pr_identity_as(&r.document.provider_identity))
                })
        })
        .map(|s| s.change_id.clone())
        .collect();
    let repo_events = store.load_repository_events()?;
    let mut events = store.load_events(&state.change_id)?;
    if let Some(at) = options.change_at.as_deref() {
        let position = events
            .iter()
            .position(|event| event.event_id == at)
            .with_context(|| format!("unknown event {at:?} in {}", state.change_id))?;
        events.truncate(position + 1);
    }
    let mut workflow = workflow_facts(state, &events, &repo_events)?;
    let mut round_trip = state.round_trip.clone();
    round_trip.join(state, &repo_events, &custody);
    let candidate_ids: std::collections::BTreeSet<_> = round_trip
        .candidate_paths
        .iter()
        .map(|p| p.candidate_id.as_str())
        .chain(registration_ids(&repo_events, &state.change_id))
        .collect();
    let candidate_context: Vec<_> = repo_events.iter().filter(|event| matches!(&event.payload,
        crate::model::Payload::ContextDeclared { subject: crate::model::RelationSubject::Candidate { candidate_id }, .. } if candidate_ids.contains(candidate_id.as_str()))).collect();
    let local_records: Vec<_> = events
        .iter()
        .chain(candidate_context.iter().copied())
        .filter(|event| {
            matches!(
                &event.payload,
                crate::model::Payload::Message {
                    delivery: Some(_),
                    ..
                } | crate::model::Payload::ContextDeclared {
                    disclosure: Some(_),
                    ..
                } | crate::model::Payload::ContextDeclared {
                    origin: Some(_),
                    ..
                }
            )
        })
        .collect();
    let wanted_sources: std::collections::BTreeSet<_> = local_records
        .iter()
        .flat_map(|event| record_sources(&event.payload))
        .map(|source| source.change_id.as_str())
        .collect();
    let mut wanted_sources = wanted_sources;
    for event in &local_records {
        if let crate::model::Payload::ContextDeclared {
            disclosure: Some(disclosure),
            ..
        } = &event.payload
        {
            for selection in &disclosure.selected {
                match &selection.source {
                    crate::forge_round_trip::DisclosureSource::Ledger(source) => {
                        if source.change_id != Store::REPOSITORY_SCOPE {
                            wanted_sources.insert(&source.change_id);
                        }
                    }
                    crate::forge_round_trip::DisclosureSource::Git(_)
                    | crate::forge_round_trip::DisclosureSource::Forge(_) => {}
                }
            }
        }
    }
    let mut source_history = repo_events.clone();
    let mut source_read_errors = Vec::new();
    for change in wanted_sources {
        match store.load_events(change) {
            Ok(events) => source_history.extend(events),
            Err(error) => {
                source_read_errors.push(json!({"change_id":change,"diagnostic":error.to_string()}))
            }
        }
    }
    let mut source_availability: Vec<_> = local_records
        .iter()
        .flat_map(|event| {
            record_sources(&event.payload).into_iter().map(|source| {
                let mut view = crate::forge_round_trip::source_view(
                    source,
                    &source_history,
                    &rewrites,
                    &custody,
                );
                view["record_event_id"] = json!(event.event_id);
                view
            })
        })
        .collect();
    for event in &local_records {
        if let crate::model::Payload::ContextDeclared {
            disclosure: Some(disclosure),
            ..
        } = &event.payload
        {
            for selection in &disclosure.selected {
                let available = match &selection.source {
                    crate::forge_round_trip::DisclosureSource::Ledger(source) => Some(
                        source_history
                            .iter()
                            .any(|e| e.change_id == source.change_id && e.event_id == source.event),
                    ),
                    crate::forge_round_trip::DisclosureSource::Git(source) => {
                        Some(crate::gitio::held_commit(cwd, &source.commit)?)
                    }
                    crate::forge_round_trip::DisclosureSource::Forge(_) => None,
                };
                if let Some(available) = available {
                    source_availability.push(json!({"record_event_id":event.event_id,"reference":selection.source,"access_basis":selection.access_basis,"fields":selection.fields,"source_status":if available {"recorded"} else {"unresolved"},"availability":if available {"available"} else {"unavailable"}}));
                }
            }
        }
    }
    let byte_references: Vec<_> = local_records.iter().flat_map(|event| crate::custody::referenced(std::iter::once(&event.payload)).into_iter().map(|content| {
        let availability = custody.availability(&content);
        json!({"record_event_id":event.event_id,"sha256":content.sha256,"byte_length":content.byte_length,"availability":availability.label()})
    })).collect();
    workflow["round_trip"] = json!(round_trip);
    workflow["deliveries"] = json!(state
        .messages
        .iter()
        .filter(|m| m.delivery.is_some())
        .collect::<Vec<_>>());
    workflow["disclosures"] = json!(state.round_trip.disclosures);
    workflow["candidate_context"] = json!(candidate_context);
    workflow["source_availability"] = json!(source_availability);
    workflow["source_read_errors"] = json!(source_read_errors);
    workflow["byte_references"] = json!(byte_references);
    workflow["local_record_scope"] =
        json!("held local workflow records, bounded by the change frontier when one is named; source and byte availability are current reads");
    let seeds: std::collections::BTreeSet<_> = related.into_iter().collect();
    let related = related_closure(&states, seeds);
    let related_workflows: Vec<_> = related.iter().filter(|id| *id != &state.change_id).filter_map(|id| states.get(id)).map(|other| {
        Ok(json!({"change_id":other.change_id,"workflow":workflow_facts(other, &store.load_events(&other.change_id)?, &repo_events)?,"round_trip":other.round_trip}))
    }).collect::<Result<Vec<_>>>()?;
    workflow["related_workflows"] = json!(related_workflows);
    let projection_in_view = |reference: &Option<String>| {
        selected.is_none()
            || reference
                .as_deref()
                .is_some_and(|id| history.iter().any(|r| r.names_event(id)))
    };
    let links: Vec<_> = state
        .forge
        .links
        .iter()
        .filter(|link| projection_in_view(&link.observation))
        .collect();
    let checks = state
        .forge
        .checks_history
        .iter()
        .rev()
        .find(|checks| projection_in_view(&checks.observation));
    workflow["acceptance"]["provider_lifecycle"] = json!(state
        .forge
        .pr_states
        .iter()
        .filter(|lifecycle| projection_in_view(&lifecycle.observation))
        .collect::<Vec<_>>());
    if selected.is_some() {
        let lifecycle = state
            .forge
            .pr_states
            .iter()
            .rev()
            .find(|l| projection_in_view(&l.observation) && !l.unresolved_binding);
        workflow["round_trip"]["provider_lifecycle"] =
            json!(
                lifecycle.map(|l| if l.state == crate::forge::ForgePrState::Closed {
                    "closed-unmerged"
                } else {
                    l.state.as_str()
                })
            );
        workflow["round_trip"]["observed_merge_sha"] =
            json!(lifecycle.and_then(|l| l.observed_merge_sha.as_ref()));
    }
    let in_history = |id: &String| selected.is_none() || history.iter().any(|r| &r.event_id == id);
    let verdicts: Vec<_> = state.verdicts.iter().map(|v| json!({"event_id":v.event_id,"sources":v.forge_sources,"frontier":v.forge_frontier,"later_observations":drift(state,v).map(|later| later.into_iter().filter(in_history).collect::<Vec<_>>()),"verdict":v.verdict})).collect();
    let mut view = json!({"schema":"arc-forge-view/1","change_id":state.change_id,
        "identity":identities,"observations":content,"generation_links":content.iter().flat_map(|r| &r.document.generations).collect::<Vec<_>>(),
        "related_changes":related,"patchsets":state.patchsets,
        "review_bindings":verdicts,"findings":state.findings,"coverage":content.iter().map(|r| &r.document.coverage).collect::<Vec<_>>(),
        "availability":availability,"freshness":freshness(&history,now),
        "frontiers":{"change_knowledge_at":options.change_at,"repository_scope":"current held history","change_events":events.iter().map(|e| &e.event_id).collect::<Vec<_>>(),"repository_events":repo_events.iter().map(|e| &e.event_id).collect::<Vec<_>>()},
        "reader_options":options,"local_resolution":{"read_at":now,"observations":resolved_observations,"links":links,"checks":checks},
        "current_byte_availability":{"read_at":now},"freshness_scope":if selected.is_some() {"selected observation history"} else if options.change_at.is_some() {"change knowledge at event"} else {"held history"}});
    view.as_object_mut()
        .expect("view is an object")
        .extend(workflow.as_object().expect("workflow is an object").clone());
    Ok(view)
}

pub fn render(view: &Value) -> String {
    use std::fmt::Write as _;

    let change_id = view["change_id"].as_str().unwrap_or("unknown");
    let mut text = format!("Forge reconstruction: {change_id}\n");
    if let Some(diagnostic) = view.get("diagnostic") {
        let msg = diagnostic
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| diagnostic.to_string());
        let _ = writeln!(text, "Unavailable: {msg}");
        return text;
    }

    // Active reader filters (only when set)
    if let Some(opts) = view.get("reader_options").and_then(Value::as_object) {
        let mut filters = Vec::new();
        if let Some(obs) = opts.get("observation").and_then(Value::as_str) {
            filters.push(format!("observation {obs}"));
        }
        if let Some(at) = opts.get("change_at").and_then(Value::as_str) {
            filters.push(format!("at event {at}"));
        }
        if opts
            .get("history")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            filters.push("full history".into());
        }
        if !filters.is_empty() {
            let _ = writeln!(text, "- Scope: {}", filters.join(", "));
        }
    }

    // Provider tuple(s), deduplicated
    if let Some(identities) = view["identity"].as_array() {
        let mut seen = std::collections::BTreeSet::new();
        for p in identities {
            let provider = p["provider"].as_str().unwrap_or("?");
            let host = p["host"].as_str().unwrap_or("?");
            let repo = p["repository"].as_str().unwrap_or("?");
            let pr = p["pr_number"].as_u64().unwrap_or(0);
            let url = p["url"].as_str().unwrap_or("");
            let base_repo = p["base_repo"].as_str().unwrap_or("");
            let base_ref = p["base_ref"].as_str().unwrap_or("");
            let head_repo = p["head_repo"].as_str().unwrap_or("");
            let head_ref = p["head_ref"].as_str().unwrap_or("");
            let key = (
                provider, host, repo, pr, url, base_repo, base_ref, head_repo, head_ref,
            );
            if !seen.insert(key) {
                continue;
            }
            let _ = writeln!(text, "- PR: {provider}:{host}/{repo}#{pr} ({url})");
            let _ = writeln!(
                text,
                "  base {base_repo}@{base_ref} <- head {head_repo}@{head_ref}"
            );
        }
    }

    // Freshness
    if let Some(freshness) = view.get("freshness").and_then(Value::as_object) {
        let last = freshness
            .get("last_successful_read")
            .and_then(Value::as_object);
        let latest = freshness.get("latest_attempt").and_then(Value::as_object);
        let scope = view["freshness_scope"].as_str().unwrap_or("held history");
        if let Some(last) = last {
            let id = last["event_id"].as_str().unwrap_or("?");
            let at = last["read_at"].as_str().unwrap_or("?");
            let age = freshness
                .get("age_seconds")
                .and_then(Value::as_u64)
                .map(|s| format!(", {} ago", format_age(s)))
                .unwrap_or_default();
            let _ = writeln!(
                text,
                "- Freshness: last successful read {id} at {at}{age} ({scope})"
            );
        }
        if let Some(latest) = latest {
            let latest_id = latest["event_id"].as_str().unwrap_or("?");
            let last_id = last.and_then(|l| l["event_id"].as_str());
            if last_id != Some(latest_id) {
                let at = latest["read_at"].as_str().unwrap_or("?");
                let state = latest["coverage"]["overall"]["state"]
                    .as_str()
                    .unwrap_or("unknown");
                let reason = latest["coverage"]["overall"]["failure_reason"]
                    .as_str()
                    .map(|r| format!(": {r}"))
                    .unwrap_or_default();
                let _ = writeln!(
                    text,
                    "  latest attempt: {latest_id} at {at} ({state}{reason})"
                );
            }
        }
        if let Some(anomalies) = freshness
            .get("clock_anomalies")
            .and_then(Value::as_array)
            .filter(|a| !a.is_empty())
        {
            let ids: Vec<&str> = anomalies.iter().filter_map(Value::as_str).collect();
            let _ = writeln!(text, "  clock anomalies: {}", ids.join(", "));
        }
    }

    // Lifecycle & local integration
    let lifecycle_state = view["round_trip"]["provider_lifecycle"].as_str();
    let merge_sha = view["round_trip"]["observed_merge_sha"].as_str();
    let local_rev = view["round_trip"]["local_integration_revision"].as_str();
    if lifecycle_state.is_some() || merge_sha.is_some() || local_rev.is_some() {
        let mut parts = Vec::new();
        if let Some(state) = lifecycle_state {
            parts.push(format!("PR {state}"));
        }
        if let Some(sha) = merge_sha {
            parts.push(format!("observed merge {}", short_sha(sha)));
        }
        if let Some(rev) = local_rev {
            parts.push(format!("local integration {}", short_sha(rev)));
        }
        let _ = writeln!(text, "- Lifecycle: {}", parts.join("; "));
    }

    // Checks rollup
    if let Some(checks) = view["local_resolution"]["checks"].as_object() {
        let state = checks
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        let obs_head = checks.get("observed_pr_head").and_then(Value::as_str);
        let res_head = checks.get("resolved_pr_head").and_then(Value::as_str);
        let detail = checks.get("detail").and_then(Value::as_str);
        let mut line = format!("- Checks: {state}");
        if let Some(head) = obs_head {
            let _ = write!(line, " at head {}", short_sha(head));
            if let Some(resolved) = res_head.filter(|r| *r != head) {
                let _ = write!(line, " -> {}", short_sha(resolved));
            }
        }
        if let Some(detail) = detail {
            let _ = write!(line, " ({detail})");
        }
        let _ = writeln!(text, "{line}");
    }

    // Index local resolution and custody availability by observation / generation
    let resolved_by_obs: std::collections::BTreeMap<&str, &Value> = view["local_resolution"]
        ["observations"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|entry| entry["observation_id"].as_str().map(|id| (id, entry)))
        .collect();
    let mut gen_availability: std::collections::BTreeMap<(&str, &str), &str> =
        std::collections::BTreeMap::new();
    let mut obs_custody_counts: std::collections::BTreeMap<&str, (usize, usize, usize)> =
        std::collections::BTreeMap::new();
    if let Some(entries) = view["availability"].as_array() {
        for entry in entries {
            let Some(obs_id) = entry["observation_id"].as_str() else {
                continue;
            };
            let status = entry["availability"].as_str().unwrap_or("unavailable");
            let counts = obs_custody_counts.entry(obs_id).or_default();
            match status {
                "available" => counts.0 += 1,
                "corrupt" => counts.2 += 1,
                _ => counts.1 += 1,
            }
            if let Some(gens) = entry["supports"]["generations"].as_array() {
                for gen_id in gens.iter().filter_map(Value::as_str) {
                    gen_availability.insert((obs_id, gen_id), status);
                }
            }
        }
    }

    // Observations
    if let Some(observations) = view["observations"]
        .as_array()
        .filter(|arr| !arr.is_empty())
    {
        let _ = writeln!(text, "- Observations ({}):", observations.len());
        for record in observations {
            let event_id = record["event_id"].as_str().unwrap_or("?");
            let doc = &record["document"];
            let read_id = doc["read_id"].as_str().unwrap_or("?");
            let read_at = doc["read_at"].as_str().unwrap_or("?");
            let cov = doc["coverage"]["overall"]["state"]
                .as_str()
                .unwrap_or("unknown");
            let conflict = record["conflict"].as_bool().unwrap_or(false);
            let invalid = record["invalid"].as_str();
            let mut flags = String::new();
            if conflict {
                flags.push_str(", CONFLICT");
            }
            if let Some(reason) = invalid {
                let _ = write!(flags, ", INVALID: {reason}");
            }
            let _ = writeln!(
                text,
                "  - {event_id} (read {read_id}, {read_at}, coverage {cov}{flags})"
            );
            let mut details = Vec::new();
            if let Some(obs_head) = doc["observed_head_sha"].as_str() {
                let resolved = resolved_by_obs
                    .get(event_id)
                    .and_then(|r| r["resolved_head"].as_str());
                let head_str = match resolved {
                    Some(res) if res != obs_head => {
                        format!("head {} -> {}", short_sha(obs_head), short_sha(res))
                    }
                    None if resolved_by_obs.contains_key(event_id) => {
                        format!("head {} -> dropped", short_sha(obs_head))
                    }
                    _ => format!("head {}", short_sha(obs_head)),
                };
                details.push(head_str);
            }
            if let Some(obs_base) = doc["observed_base_sha"].as_str() {
                details.push(format!("base {}", short_sha(obs_base)));
            }
            if let Some((avail, unavail, corrupt)) = obs_custody_counts.get(event_id).copied() {
                let mut parts = vec![format!("{avail} available")];
                if unavail > 0 {
                    parts.push(format!("{unavail} unavailable"));
                }
                if corrupt > 0 {
                    parts.push(format!("{corrupt} corrupt"));
                }
                details.push(format!("custody: {}", parts.join(", ")));
            }
            if !details.is_empty() {
                let _ = writeln!(text, "    {}", details.join("; "));
            }
            if let Some(gens) = doc["generations"].as_array().filter(|g| !g.is_empty()) {
                for g in gens {
                    let gid = g["generation_id"].as_str().unwrap_or("?");
                    let kind = g["kind"].as_str().unwrap_or("?");
                    let node = g["node_id"].as_str().unwrap_or("?");
                    let pred = g["predecessor"]
                        .as_str()
                        .map(|p| format!(" <- {p}"))
                        .unwrap_or_default();
                    let avail = gen_availability
                        .get(&(event_id, gid))
                        .copied()
                        .map(|s| format!(" ({s})"))
                        .unwrap_or_default();
                    let _ = writeln!(text, "    - {gid} [{kind} {node}]{pred}{avail}");
                }
            }
        }
    }

    // Review bindings with forge sources or frontiers
    if let Some(bindings) = view["review_bindings"].as_array() {
        let forge_bound: Vec<&Value> = bindings
            .iter()
            .filter(|b| {
                b["sources"].as_array().is_some_and(|s| !s.is_empty()) || !b["frontier"].is_null()
            })
            .collect();
        if !forge_bound.is_empty() {
            let _ = writeln!(text, "- Review bindings ({}):", forge_bound.len());
            for b in forge_bound {
                let eid = b["event_id"].as_str().unwrap_or("?");
                let verdict = b["verdict"].as_str().unwrap_or("?");
                let sources: Vec<String> = b["sources"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|s| {
                        format!(
                            "{}:{}",
                            s["observation_id"].as_str().unwrap_or("?"),
                            s["generation_id"].as_str().unwrap_or("?")
                        )
                    })
                    .collect();
                let later = b["later_observations"]
                    .as_array()
                    .map(Vec::len)
                    .unwrap_or(0);
                let mut line = format!("  - {eid} ({verdict})");
                if !sources.is_empty() {
                    let _ = write!(line, ": sources {}", sources.join(", "));
                }
                if later > 0 {
                    let _ = write!(line, "; {later} later observation(s)");
                }
                let _ = writeln!(text, "{line}");
            }
        }
    }

    // Bound findings (only those citing forge sources)
    if let Some(findings) = view["findings"].as_object() {
        let bound: Vec<(&String, &Value)> = findings
            .iter()
            .filter(|(_, f)| f["forge_sources"].as_array().is_some_and(|s| !s.is_empty()))
            .collect();
        if !bound.is_empty() {
            let _ = writeln!(text, "- Bound findings ({}):", bound.len());
            for (fid, f) in bound {
                let blocking = if f["blocking"].as_bool().unwrap_or(false) {
                    "blocking/"
                } else {
                    ""
                };
                let severity = f["severity"].as_str().unwrap_or("minor");
                let summary = f["summary"].as_str().unwrap_or("");
                let sources: Vec<String> = f["forge_sources"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|s| {
                        format!(
                            "{}:{}",
                            s["observation_id"].as_str().unwrap_or("?"),
                            s["generation_id"].as_str().unwrap_or("?")
                        )
                    })
                    .collect();
                let _ = writeln!(
                    text,
                    "  - {fid} [{blocking}{severity}] {summary}, sources: {}",
                    sources.join(", ")
                );
            }
        }
    }

    // Deliveries
    if let Some(deliveries) = view["deliveries"].as_array().filter(|d| !d.is_empty()) {
        let _ = writeln!(text, "- Deliveries ({}):", deliveries.len());
        for entry in deliveries {
            let d = &entry["delivery"];
            let msg_id = d["message_id"].as_str().unwrap_or("?");
            let attempt = d["attempt_id"].as_str().unwrap_or("?");
            let ev_id = d["evidence_id"].as_str().unwrap_or("?");
            let del = d["delivery"]["standing"].as_str().unwrap_or("?");
            let ack = d["acknowledgement"]["standing"].as_str().unwrap_or("?");
            let acted = d["acted_on"]["standing"].as_str().unwrap_or("?");
            let _ = writeln!(
                text,
                "  - {msg_id}/{attempt} ({ev_id}): delivery {del}, ack {ack}, acted-on {acted}"
            );
        }
    }

    // Disclosures
    if let Some(disclosures) = view["disclosures"].as_array().filter(|d| !d.is_empty()) {
        let provenance_by_id: std::collections::BTreeMap<&str, Option<&str>> = view["round_trip"]
            ["disclosure_availability"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|entry| {
                entry["disclosure_id"]
                    .as_str()
                    .map(|id| (id, entry["compact_provenance"].as_str()))
            })
            .collect();
        let _ = writeln!(text, "- Disclosures ({}):", disclosures.len());
        for d in disclosures {
            let id = d["disclosure_id"].as_str().unwrap_or("?");
            let author = d["author"].as_str().unwrap_or("?");
            let discloser = d["discloser"].as_str().unwrap_or("?");
            let sha = d["outgoing"]["sha256"].as_str().unwrap_or("?");
            let len = d["outgoing"]["byte_length"].as_u64().unwrap_or(0);
            let _ = writeln!(
                text,
                "  - {id} (author {author}, discloser {discloser}, outgoing {}, {len} bytes)",
                short_sha(sha)
            );
            if let Some(Some(line)) = provenance_by_id.get(id) {
                let _ = writeln!(text, "    {line}");
            }
        }
    }

    // Preparation origins
    if let Some(origins) = view["round_trip"]["origins"]
        .as_array()
        .filter(|o| !o.is_empty())
    {
        let formatted: Vec<String> = origins
            .iter()
            .map(|o| {
                format!(
                    "{}:{}:{}",
                    o["change_id"].as_str().unwrap_or("?"),
                    o["observation"].as_str().unwrap_or("?"),
                    o["generation"].as_str().unwrap_or("?")
                )
            })
            .collect();
        let _ = writeln!(text, "- Origins: {}", formatted.join(", "));
    }

    // Source/byte diagnostics (only when degraded or errors exist)
    let mut degraded = Vec::new();
    if let Some(sources) = view["source_availability"].as_array() {
        for s in sources {
            let status = s["source_status"].as_str().unwrap_or("valid");
            let avail = s["availability"].as_str().unwrap_or("available");
            if !matches!(status, "valid" | "recorded") || avail != "available" {
                let rec = s["record_event_id"].as_str().unwrap_or("?");
                degraded.push(format!("{rec}: source {status}, bytes {avail}"));
            }
        }
    }
    if let Some(bytes) = view["byte_references"].as_array() {
        for b in bytes {
            let avail = b["availability"].as_str().unwrap_or("available");
            if avail != "available" {
                let rec = b["record_event_id"].as_str().unwrap_or("?");
                let sha = b["sha256"].as_str().unwrap_or("?");
                degraded.push(format!("{rec}: byte {} {avail}", short_sha(sha)));
            }
        }
    }
    if let Some(errors) = view["source_read_errors"].as_array() {
        for err in errors {
            let cid = err["change_id"].as_str().unwrap_or("?");
            let diag = err["diagnostic"].as_str().unwrap_or("read error");
            degraded.push(format!("{cid}: {diag}"));
        }
    }
    if !degraded.is_empty() {
        let _ = writeln!(text, "- Custody/source diagnostics:");
        for item in degraded {
            let _ = writeln!(text, "  - {item}");
        }
    }

    // Related changes (excluding self)
    if let Some(related) = view["related_changes"].as_array() {
        let others: Vec<&str> = related
            .iter()
            .filter_map(Value::as_str)
            .filter(|id| *id != change_id)
            .collect();
        if !others.is_empty() {
            let _ = writeln!(text, "- Related changes: {}", others.join(", "));
        }
    }

    // Workflow counts (only when non-empty)
    let mut workflow_parts = Vec::new();
    let count_of = |v: &Value| v.as_array().map_or(0, Vec::len);
    let candidates = count_of(&view["candidates"]);
    let selections = count_of(&view["acceptance"]["selections"]);
    let promotions = count_of(&view["acceptance"]["promotions"]);
    let runs = count_of(&view["run_references"]);
    if candidates > 0 {
        workflow_parts.push(format!("{candidates} candidate(s)"));
    }
    if selections > 0 {
        workflow_parts.push(format!("{selections} selection(s)"));
    }
    if promotions > 0 {
        workflow_parts.push(format!("{promotions} promotion(s)"));
    }
    if runs > 0 {
        workflow_parts.push(format!("{runs} run event(s)"));
    }
    if !workflow_parts.is_empty() {
        let _ = writeln!(text, "- Workflow: {}", workflow_parts.join(", "));
    }

    text
}

fn short_sha(sha: &str) -> &str {
    &sha[..sha.len().min(12)]
}

fn format_age(seconds: u64) -> String {
    if seconds < 60 {
        format!("{seconds}s")
    } else if seconds < 3600 {
        format!("{}m", seconds / 60)
    } else if seconds < 86_400 {
        let h = seconds / 3600;
        let m = (seconds % 3600) / 60;
        if m == 0 {
            format!("{h}h")
        } else {
            format!("{h}h {m}m")
        }
    } else {
        let d = seconds / 86_400;
        let h = (seconds % 86_400) / 3600;
        if h == 0 {
            format!("{d}d")
        } else {
            format!("{d}d {h}h")
        }
    }
}

pub fn show(
    ctx: &Ctx,
    change: Option<&str>,
    identity: Option<Identity>,
    options: Options,
    json_output: bool,
) -> Result<()> {
    use std::io::Write;
    ensure!(
        change.is_some() || identity.is_some(),
        "name a change or complete provider identity"
    );
    let Some(store) = Store::discover_existing_for_reading(&ctx.cwd)? else {
        ensure!(
            change.is_none() && options.body.is_none(),
            "no recorded forge history"
        );
        if json_output {
            println!("[]");
        }
        return Ok(());
    };
    let states = store.readable_states()?;
    let selected: Vec<_> = match change {
        Some(id) => vec![store.state(&store.resolve_change(id)?)?],
        None => {
            let identity = identity
                .ok_or_else(|| anyhow::anyhow!("name a change or complete provider identity"))?;
            let matches = related_closure(
                &states,
                states
                    .values()
                    .filter(|s| identity.matches(s))
                    .map(|s| s.change_id.clone())
                    .collect(),
            );
            states
                .into_values()
                .filter(|s| matches.contains(&s.change_id))
                .collect()
        }
    };
    ensure!(
        options.body.is_none() || selected.len() == 1,
        "--body requires exactly one change"
    );
    // A provider lookup spans changes, and only some of them hold the read.
    // The others are shown without a frontier rather than refused.
    let holds: Vec<bool> = selected
        .iter()
        .map(|state| {
            options
                .observation
                .as_deref()
                .is_none_or(|id| observation::find_observation(&state.forge, id).is_ok())
        })
        .collect();
    if let Some(id) = options.observation.as_deref() {
        ensure!(
            holds.iter().any(|holds| *holds),
            "observation {id} must name one usable exact recorded read"
        );
    }
    let mut views = Vec::new();
    for (state, holds) in selected.into_iter().zip(holds) {
        let bounded = Options {
            observation: options.observation.clone().filter(|_| holds),
            ..options.clone()
        };
        let mut view = build(&store, &ctx.cwd, &state, &bounded)?;
        if let Some(generation) = &options.body {
            let records: Vec<_> = if let Some(obs) = &options.observation {
                vec![observation::find_observation(&state.forge, obs)?]
            } else {
                state
                    .forge
                    .observations
                    .iter()
                    .filter(|r| r.usable())
                    .collect()
            };
            let items: Vec<_> = records
                .iter()
                .flat_map(|r| &r.document.items)
                .filter(|i| &i.generation_id == generation)
                .collect();
            ensure!(
                !items.is_empty(),
                "generation {generation} has no retained source in selected history"
            );
            ensure!(
                items
                    .iter()
                    .all(|i| i.sha256 == items[0].sha256 && i.byte_length == items[0].byte_length),
                "generation has conflicting source claims"
            );
            let source = &items[0].content;
            let custody = crate::custody::Custody::at(&store.root);
            let available = custody.availability(&source.into());
            let bytes = custody.read_bytes(&source.into());
            view["body"] = match &bytes {
                Ok(bytes) => {
                    json!({"generation_id":generation,"source":source,"availability":"available","encoding":"base64","bytes":base64(bytes)})
                }
                Err(error) => {
                    json!({"generation_id":generation,"source":source,"availability":if available.is_available() {"unavailable"} else {available.label()},"diagnostic":error.to_string(),"bytes":null})
                }
            };
            if !json_output {
                eprintln!(
                    "{}",
                    view["body"]
                        .as_object()
                        .map(|o| {
                            let mut o = o.clone();
                            o.remove("bytes");
                            Value::Object(o)
                        })
                        .unwrap()
                );
                std::io::stdout().write_all(&bytes?)?;
                return Ok(());
            }
        }
        views.push(view);
    }
    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&if change.is_some() {
                views.remove(0)
            } else {
                json!(views)
            })?
        );
    } else {
        for view in views {
            print!("{}", render(&view));
        }
    }
    Ok(())
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut result = String::new();
    for chunk in bytes.chunks(3) {
        let n = ((chunk[0] as u32) << 16)
            | ((chunk.get(1).copied().unwrap_or(0) as u32) << 8)
            | chunk.get(2).copied().unwrap_or(0) as u32;
        for shift in [18, 12] {
            result.push(ALPHABET[((n >> shift) & 63) as usize] as char);
        }
        result.push(if chunk.len() > 1 {
            ALPHABET[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        result.push(if chunk.len() > 2 {
            ALPHABET[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_bound_findings_avoids_em_dash() {
        let view = json!({
            "change_id": "chg-1",
            "slug": "demo",
            "profile": "forge",
            "observations": [],
            "links": [],
            "checks": [],
            "pr_states": [],
            "verdicts": [],
            "findings": {
                "f-1": {
                    "blocking": true,
                    "severity": "major",
                    "summary": "missing null check",
                    "forge_sources": [
                        { "observation_id": "obs-1", "generation_id": "gen-1" }
                    ]
                }
            },
            "deliveries": [],
            "disclosures": [],
            "round_trip": {
                "origins": [],
                "disclosure_availability": []
            },
            "source_availability": [],
            "byte_references": [],
            "workflow": {}
        });
        let rendered = render(&view);
        assert!(
            rendered.contains("  - f-1 [blocking/major] missing null check, sources: obs-1:gen-1"),
            "unexpected rendered output:\n{rendered}"
        );
        assert!(!rendered.contains('\u{2014}'));
    }
}
