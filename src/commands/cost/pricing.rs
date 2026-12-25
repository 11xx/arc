use super::*;

pub(super) fn kebab<T: serde::Serialize>(value: T) -> Option<String> {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
}

/// The fixed reason arc reports for each reason tapes names. No reason
/// carries a recording path, an error text, or a count of notes.
pub(super) fn arc_reason(reason: MeasurementReason) -> &'static str {
    match reason {
        MeasurementReason::MissingCounter => "some counted events did not record this category",
        MeasurementReason::MissingPrice => "some counted events recorded no price",
        MeasurementReason::Unpriced => ZERO_PRICE,
        MeasurementReason::StoppedAttempt => "a request stopped before its usage was complete",
        MeasurementReason::UnreadableRecord => "some source records could not be read",
        MeasurementReason::ReadWindow => {
            "the figure covers only the part of the recording the read reached"
        }
        MeasurementReason::SinceReset => "the counters restarted inside the recording",
        MeasurementReason::UnestablishedScope => "no accounting establishes what the figure covers",
        MeasurementReason::IncompleteAttribution => {
            "some requests could not be attributed to a model"
        }
        MeasurementReason::Undetermined => "the recorded counters do not determine this category",
        MeasurementReason::UnrecognizedUsage => "some records carrying usage were not read",
        MeasurementReason::UnlistedModel => UNLISTED_MODEL,
        MeasurementReason::TtlUnrecorded => TTL_UNRECORDED,
        MeasurementReason::RequestTermsUnknown => {
            "a price term set by the request may apply to requests the figure does not hold one by one"
        }
        MeasurementReason::BillingUnestablished => {
            "the recording does not establish whether a long-context surcharge was billed"
        }
        MeasurementReason::OutsideValidity => "no price row was in effect at the request's time",
    }
}

/// Every reason `arc_reason` names.
pub(super) const REASONS: [MeasurementReason; 16] = [
    MeasurementReason::MissingCounter,
    MeasurementReason::MissingPrice,
    MeasurementReason::Unpriced,
    MeasurementReason::StoppedAttempt,
    MeasurementReason::UnreadableRecord,
    MeasurementReason::ReadWindow,
    MeasurementReason::SinceReset,
    MeasurementReason::UnestablishedScope,
    MeasurementReason::IncompleteAttribution,
    MeasurementReason::Undetermined,
    MeasurementReason::UnrecognizedUsage,
    MeasurementReason::UnlistedModel,
    MeasurementReason::TtlUnrecorded,
    MeasurementReason::RequestTermsUnknown,
    MeasurementReason::BillingUnestablished,
    MeasurementReason::OutsideValidity,
];

/// The tapes reason arc names `text`, if it names one.
pub(super) fn tapes_reason(text: &str) -> Option<MeasurementReason> {
    REASONS
        .into_iter()
        .find(|reason| arc_reason(*reason) == text)
}

pub(super) fn arc_reasons<'a>(
    reasons: impl IntoIterator<Item = &'a MeasurementReason>,
) -> Vec<String> {
    let mut reasons: Vec<String> = reasons
        .into_iter()
        .map(|reason| arc_reason(*reason).to_string())
        .collect();
    reasons.sort();
    reasons.dedup();
    reasons
}

/// Reasons that say only that the figure holds no amount, which arc reports
/// as its own absence of a recorded category.
pub(super) fn is_absence(reason: MeasurementReason) -> bool {
    matches!(
        reason,
        MeasurementReason::MissingCounter | MeasurementReason::MissingPrice
    )
}

/// The facts arc keeps from one usage answer. The counters and the dollar
/// figure are the reader's, unchanged; what keeps them from covering the
/// session is named rather than corrected. Where the reader sums consumption
/// over every branch a recording retains, that sum is the measurement, not
/// the active branch's. Why a counter is not completely measured is tapes'
/// typed answer for the figure measured; the only prose arc still counts is
/// the reader's `--latest` selection warnings, which no typed field carries.
/// The one model the recording says served the session, if it names one.
/// It names one in its per-model split, its effort unnamed when the split
/// names several, or, with no split, in the model selections it observed,
/// or in the session's model when it observed no mix of models.
pub(super) fn served_model(
    view: &agent_tapes_core::usage::UsageView,
    harness: &str,
) -> Option<String> {
    let format_coordinate = |model: String, variant: Option<String>| match variant {
        Some(variant) => format!("{model}#{variant}"),
        None => model,
    };
    let collapse_single = |entries: Vec<(String, Option<String>)>| -> Option<String> {
        let models: Vec<&str> = entries
            .iter()
            .map(|(id, _)| id.as_str())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let [model] = models[..] else {
            return None;
        };
        let variants: BTreeSet<Option<&str>> = entries
            .iter()
            .map(|(_, variant)| variant.as_deref())
            .collect();
        match &variants.into_iter().collect::<Vec<_>>()[..] {
            [variant] => Some(format_coordinate(
                model.to_string(),
                variant.map(str::to_string),
            )),
            _ => Some(model.to_string()),
        }
    };
    let session = &view.session;
    let by_model = view.by_model.as_deref().unwrap_or_default();
    let coordinate = if !by_model.is_empty() {
        let entries = by_model
            .iter()
            .map(|model| {
                crate::session_store::normalize_model_for_harness(
                    harness,
                    &model.model,
                    model.variant.as_deref(),
                )
            })
            .collect();
        collapse_single(entries)?
    } else if !session.model_selections.is_empty() {
        // One model selected at several efforts is that model, effort unnamed.
        let entries = session
            .model_selections
            .iter()
            .map(|span| {
                crate::session_store::normalize_model_for_harness(
                    harness,
                    &span.model.id,
                    span.model.variant.as_deref(),
                )
            })
            .collect();
        collapse_single(entries)?
    } else if session
        .model_observation
        .as_ref()
        .is_none_or(|status| !status.mixed)
    {
        let model = session.model.as_ref()?;
        let (id, variant) = crate::session_store::normalize_model_for_harness(
            harness,
            &model.id,
            model.variant.as_deref(),
        );
        format_coordinate(id, variant)
    } else {
        return None;
    };
    portable_coordinate(&coordinate).then_some(coordinate)
}

/// Why a figure whose counters cover less than the whole session is
/// incomplete, in words for each accounting coverage.
pub(super) fn partial_coverage(coverage: &str) -> &'static str {
    match coverage {
        "read-window" => COUNTERS_READ_WINDOW,
        "since-reset" => COUNTERS_SINCE_RESET,
        _ => "the counters cover less than the whole session",
    }
}

pub(super) fn normalize(
    view: &agent_tapes_core::usage::UsageView,
    selection_warnings: usize,
    harness: &str,
) -> CostFacts {
    let consumption = view.consumption.as_ref();
    let completeness = consumption.map_or(&view.measurement_completeness, |consumption| {
        &consumption.measurement_completeness
    });
    let mut incomplete = Vec::new();
    let accounting = consumption
        .map(|consumption| &consumption.accounting)
        .or(view.accounting.as_ref());
    let (basis, coverage, selection) = match accounting {
        Some(accounting) => (
            kebab(accounting.basis),
            kebab(accounting.coverage),
            accounting.selection.and_then(kebab),
        ),
        None => {
            incomplete.push("the source recorded no usage counters".to_string());
            (None, None, None)
        }
    };
    if let Some(coverage) = coverage
        .as_deref()
        .filter(|coverage| *coverage != "session")
    {
        incomplete.push(partial_coverage(coverage).to_string());
    }
    if view.truncated || !view.truncation.is_empty() {
        incomplete.push("the read was bounded and withheld part of the source".to_string());
    }
    if selection_warnings > 0 {
        incomplete.push(format!("{selection_warnings} selection warnings"));
    }
    if let Some(read) = view.read.as_ref().filter(|read| !read.gaps.is_empty()) {
        incomplete.push(format!("{} source read gaps", read.gaps.len()));
    }
    let read = view.read.as_ref();
    if read.is_none() {
        incomplete.push("the reader established no source frontier".to_string());
    }
    let (tokens, cost, cost_coverage) = match consumption {
        Some(consumption) => (
            consumption.tokens.as_ref(),
            consumption.cost.as_ref(),
            consumption.cost_coverage.as_ref(),
        ),
        None => (
            view.tokens.as_ref(),
            view.cost.as_ref(),
            view.cost_coverage.as_ref(),
        ),
    };
    let disjoint = match consumption {
        Some(_) => tokens
            .zip(agent_tapes_core::model::TokenConvention::of(harness))
            .map(|(tokens, convention)| {
                agent_tapes_core::model::DisjointTokens::from_native(tokens, convention, None)
                    .with_completeness(completeness)
            }),
        None => view.disjoint.clone(),
    };
    let events = consumption.map(|consumption| CostEvents {
        counted: consumption.events.counted as u64,
        active_branch: consumption.events.active_branch as u64,
        other_branches: consumption.events.other_branches as u64,
        repeats: consumption.events.repeats as u64,
        coverage: consumption
            .measurement_coverage
            .iter()
            .filter(|(name, _)| *name == "cost" || CATEGORIES.contains(&name.as_str()))
            .map(|(name, coverage)| {
                (
                    name.clone(),
                    CostEventCoverage {
                        measured: coverage.measured as u64,
                        missing: coverage.missing as u64,
                        unpriced: coverage.unpriced as u64,
                    },
                )
            })
            .collect(),
        identity: CostEventIdentity {
            provider_response: consumption.identity.provider_response as u64,
            recording_entry: consumption.identity.recording_entry as u64,
            unidentified: consumption.identity.unidentified as u64,
            account_namespace: consumption
                .identity
                .provider_account_namespace
                .as_deref()
                .map(|namespace| {
                    if namespace == "unestablished" {
                        "unestablished"
                    } else {
                        "established"
                    }
                    .to_string()
                }),
        },
    });
    let kind_supported =
        cost.map(|cost| serde_json::to_value(cost).is_ok_and(|record| record["kind"] == USD_KIND));
    let mut facts = CostFacts {
        reader: TAPES_READER.to_string(),
        calculation: COST_CALCULATION.to_string(),
        frontier: read.map_or(0, |read| read.source_length),
        digest: read
            .and_then(|read| read.source_prefix_digest.as_ref())
            .map(|digest| format!("sha256:{}", digest.value)),
        basis,
        coverage,
        source_started_at: view.session.started_at,
        source_start_uncertain: false,
        quantity_gaps: Some(BTreeMap::new()),
        lineage: None,
        counters: CostCounters {
            input: tokens.and_then(|tokens| tokens.input),
            output: tokens.and_then(|tokens| tokens.output),
            reasoning: tokens.and_then(|tokens| tokens.reasoning),
            cache_read: tokens.and_then(|tokens| tokens.cache_read),
            cache_write: tokens.and_then(|tokens| tokens.cache_write),
        },
        harness_estimate_usd: cost
            .filter(|_| kind_supported == Some(true))
            .map(|cost| cost.usd),
        incomplete,
        selection,
        liveness: None,
        served_model: served_model(view, harness),
        attribution_uncertain: view
            .session
            .model_observation
            .as_ref()
            .is_some_and(|status| status.attribution_uncertain),
        disjoint: disjoint.as_ref().and_then(cost_disjoint),
        by_model: priced_shares(view, harness, disjoint.as_ref()),
        cost_coverage: cost_coverage.map(|coverage| CostPricing {
            complete: coverage.complete,
            zero_written_requests: coverage.zero_written_requests as u64,
            zero_written_observations: coverage.zero_written_observations as u64,
        }),
        events,
        residual: None,
        spans: None,
        list_price: None,
        // Consumption on other branches carries every branch's requests; on a
        // single active branch, prefer `view.request_uses` when present so
        // per-effort variants recorded on active-branch requests stay intact.
        request_terms: {
            let other_branches =
                consumption.is_some_and(|consumption| consumption.events.other_branches > 0);
            let requests = if other_branches {
                consumption.and_then(|consumption| consumption.request_uses.clone())
            } else {
                view.request_uses.clone().or_else(|| {
                    consumption.and_then(|consumption| consumption.request_uses.clone())
                })
            };
            CostRequestTerms {
                requests,
                billing: view.billing.clone(),
                from: view.session.started_at,
                to: view.session.last_activity_at,
                raw_shares: raw_price_shares(view, harness),
                sole_raw: sole_raw_model(view),
            }
        },
    };
    let mut gaps: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let typed = |counter: &str, absent: bool| -> Vec<String> {
        completeness
            .iter()
            .filter(|(name, _)| *name == counter)
            .flat_map(|(_, reasons)| reasons)
            .filter(|reason| !(absent && is_absence(**reason)))
            .map(|reason| arc_reason(*reason).to_string())
            .collect()
    };
    for category in CATEGORIES {
        let absent = counter(&facts.counters, category).is_none();
        let mut reasons = Vec::new();
        if absent {
            reasons.push("recorded category is absent".to_string());
        }
        if facts.basis.is_none() {
            reasons.push("accounting basis is unknown".to_string());
        }
        reasons.extend(typed(category, absent));
        if !reasons.is_empty() {
            reasons.sort();
            reasons.dedup();
            gaps.insert(category.to_string(), reasons);
        }
    }
    let zero_written = facts.cost_coverage.as_ref().is_some_and(|coverage| {
        coverage.zero_written_requests > 0 || coverage.zero_written_observations > 0
    });
    let mut usd = Vec::new();
    match facts.harness_estimate_usd {
        None if kind_supported == Some(false) => {
            usd.push("recorded cost kind is unsupported".to_string())
        }
        None if zero_written => usd.push(ZERO_PRICE.to_string()),
        None => usd.push("recorded category is absent".to_string()),
        Some(_) if facts.basis.is_none() => usd.push("accounting basis is unknown".to_string()),
        Some(_) => {}
    }
    usd.extend(typed("cost", facts.harness_estimate_usd.is_none()));
    if !usd.is_empty() {
        usd.sort();
        usd.dedup();
        gaps.insert("usd".to_string(), usd);
    }
    facts.quantity_gaps = Some(gaps);
    qualify_price(&mut facts);
    facts
}

pub(super) fn cost_disjoint(
    disjoint: &agent_tapes_core::model::DisjointTokens,
) -> Option<CostDisjoint> {
    Some(CostDisjoint {
        convention: CostConvention {
            input: kebab(disjoint.convention.input)?,
            output: kebab(disjoint.convention.output)?,
        },
        uncached_input: disjoint.uncached_input,
        cache_read: disjoint.cache_read,
        // The split sums to the writes, so an unrecorded bucket is empty.
        cache_write: disjoint.cache_write.map(|writes| CostCacheWrites {
            ephemeral_5m: writes.ephemeral_5m.unwrap_or(0),
            ephemeral_1h: writes.ephemeral_1h.unwrap_or(0),
            ttl_unrecorded: writes.ttl_unrecorded.unwrap_or(0),
        }),
        output: disjoint.output,
        reasoning: disjoint.reasoning,
        gaps: Some(
            disjoint
                .measurement_completeness
                .iter()
                .map(|(category, reasons)| (category.to_string(), arc_reasons(reasons)))
                .collect(),
        ),
    })
}

/// The model shares a figure is priced by one by one, each normalized
/// `model[#variant]` coordinate's disjoint categories; none where the one
/// coordinate `served_model` names prices it whole. A figure is priced share by
/// share where its recording names several model or effort coordinates; where
/// it counts events on other branches than the active one, by the coordinate
/// each event names, since the session's model evidence is the active
/// branch's; and where its attribution is uncertain and its shares leave part
/// of it out, so the part no model is named for stays unpriced.
pub(super) fn priced_shares(
    view: &agent_tapes_core::usage::UsageView,
    harness: &str,
    whole: Option<&agent_tapes_core::model::DisjointTokens>,
) -> Vec<crate::model::CostModelShare> {
    let Some(convention) = agent_tapes_core::model::TokenConvention::of(harness) else {
        return Vec::new();
    };
    if let Some(consumption) = view
        .consumption
        .as_ref()
        .filter(|consumption| consumption.events.other_branches > 0)
    {
        return model_shares(
            &consumption.served,
            &consumption.measurement_completeness,
            convention,
            harness,
        );
    }
    let models = view.by_model.as_deref().unwrap_or_default();
    let shares = model_shares(
        models,
        &MeasurementCompleteness::default(),
        convention,
        harness,
    );
    let coordinates: BTreeSet<String> = models
        .iter()
        .map(|model| {
            let (id, variant) = crate::session_store::normalize_model_for_harness(
                harness,
                &model.model,
                model.variant.as_deref(),
            );
            coordinate_of(&id, variant.as_deref())
        })
        .collect();
    let uncertain = view
        .session
        .model_observation
        .as_ref()
        .is_some_and(|status| status.attribution_uncertain);
    let unattributed = uncertain
        && !models.is_empty()
        && whole.is_some_and(|whole| {
            agent_tapes_core::pricing::PRICED_CATEGORIES
                .iter()
                .any(|category| {
                    category_amount(whole, category).is_some()
                        && !shares_cover(whole, &shares, category)
                })
        });
    if coordinates.len() > 1 || unattributed {
        shares
    } else {
        Vec::new()
    }
}

/// Format a normalized `(model, variant)` pair as `model#variant` when a
/// non-empty variant is present, or `model` otherwise.
pub(super) fn coordinate_of(model: &str, variant: Option<&str>) -> String {
    match variant.filter(|variant| !variant.is_empty()) {
        Some(variant) => format!("{model}#{variant}"),
        None => model.to_string(),
    }
}

/// Each normalized `model[#variant]` coordinate's disjoint categories among
/// `models`, each qualified by `completeness` beside its own and its cache
/// writes split by the TTLs its recording names.
pub(super) fn model_shares(
    models: &[agent_tapes_core::usage::ModelUsage],
    completeness: &MeasurementCompleteness,
    convention: agent_tapes_core::model::TokenConvention,
    harness: &str,
) -> Vec<crate::model::CostModelShare> {
    let mut grouped: BTreeMap<String, Vec<CostDisjoint>> = BTreeMap::new();
    for model in models {
        let (id, variant) = crate::session_store::normalize_model_for_harness(
            harness,
            &model.model,
            model.variant.as_deref(),
        );
        let coordinate = coordinate_of(&id, variant.as_deref());
        if !portable_coordinate(&coordinate) {
            continue;
        }
        let Some(tokens) = model.tokens.as_ref() else {
            continue;
        };
        let mut qualified = model.measurement_completeness.clone();
        qualified.merge(completeness);
        let disjoint = agent_tapes_core::model::DisjointTokens::from_native(
            tokens,
            convention,
            model.cache_write_by_ttl.as_ref(),
        )
        .with_completeness(&qualified);
        if let Some(disjoint) = cost_disjoint(&disjoint) {
            grouped.entry(coordinate).or_default().push(disjoint);
        }
    }
    grouped
        .into_iter()
        .map(|(model, parts)| {
            let held: Vec<(Option<&CostDisjoint>, u64)> =
                parts.iter().map(|part| (Some(part), 1)).collect();
            crate::model::CostModelShare {
                model,
                disjoint: span::sum_disjoint(parts[0].convention.clone(), &held),
            }
        })
        .collect()
}

/// A figure's amount of one priced category.
pub(super) fn category_amount(
    disjoint: &agent_tapes_core::model::DisjointTokens,
    category: &str,
) -> Option<u64> {
    match category {
        "uncached_input" => disjoint.uncached_input,
        "cache_read" => disjoint.cache_read,
        "cache_write" => disjoint.cache_write.map(|writes| writes.total()),
        _ => disjoint.output,
    }
}

/// Whether `disjoints` account for all of the figure's `category`.
pub(super) fn disjoints_cover<'a>(
    whole: &agent_tapes_core::model::DisjointTokens,
    disjoints: impl IntoIterator<Item = &'a CostDisjoint>,
    category: &str,
) -> bool {
    let Some(total) = category_amount(whole, category) else {
        return false;
    };
    disjoints
        .into_iter()
        .try_fold(0u64, |held, disjoint| {
            let part = tapes_disjoint(disjoint)?;
            held.checked_add(category_amount(&part, category)?)
        })
        .is_some_and(|covered| covered >= total)
}

/// Whether the model shares account for all of the figure's `category`.
pub(super) fn shares_cover(
    whole: &agent_tapes_core::model::DisjointTokens,
    shares: &[crate::model::CostModelShare],
    category: &str,
) -> bool {
    disjoints_cover(whole, shares.iter().map(|share| &share.disjoint), category)
}

pub(super) fn unavailable_residual(reason: &str) -> CostResidual {
    CostResidual {
        unavailable: Some(reason.to_string()),
        rules: None,
        scope_established: false,
        identity_coverage: None,
        counters: Vec::new(),
        missing: Vec::new(),
        sources: Vec::new(),
    }
}

/// The recording family's reconciliation, as tapes answers it. A failed read
/// or a parent source whose length and SHA-256 digest do not match the primary
/// measurement leaves only the residual unavailable; the session's measurement
/// stands. Recording locators, notes and errors are not kept.
pub(super) fn residual(
    backend: &dyn agent_tapes_core::backend::Backend,
    session: &agent_tapes_core::model::Session,
    read: &agent_tapes_core::backend::StreamedTranscript,
    frontier: u64,
    digest: Option<&str>,
) -> CostResidual {
    let answer = match backend.usage_reconciliation_after(session, read) {
        Ok(answer) => answer,
        Err(error)
            if error
                .chain()
                .any(|cause| cause.is::<agent_tapes_core::backend::SourceChanged>()) =>
        {
            return unavailable_residual(RECONCILIATION_SOURCE_MISMATCH);
        }
        Err(_) => return unavailable_residual("reconciliation read failed"),
    };
    let mut parents = answer
        .sources
        .iter()
        .filter(|source| source.role == agent_tapes_core::reconcile::SourceRole::Parent);
    let parent = match (parents.next(), parents.next()) {
        (Some(parent), None) => Some(parent),
        _ => None,
    };
    let matches_parent = parent.is_some_and(|source| {
        source.length == Some(frontier)
            && digest
                .and_then(|expected| expected.strip_prefix("sha256:"))
                .filter(|expected| !expected.is_empty())
                .zip(source.sha256.as_deref())
                .is_some_and(|(expected, actual)| expected == actual)
    });
    if !matches_parent {
        return unavailable_residual(RECONCILIATION_SOURCE_MISMATCH);
    }
    let mut residual = CostResidual {
        unavailable: None,
        rules: Some(answer.rules.to_string()),
        scope_established: answer.scope_established,
        identity_coverage: Some(answer.identified.identity_coverage.to_string()),
        counters: answer
            .counters
            .iter()
            .map(|row| {
                let difference = row.difference.map(i64::try_from);
                let mut reasons: Vec<String> =
                    row.reasons.iter().map(ToString::to_string).collect();
                if matches!(difference, Some(Err(_))) {
                    reasons.push("difference-out-of-range".to_string());
                }
                CostCounterResidual {
                    counter: row.counter.to_string(),
                    recorded: row.recorded,
                    identified: row.identified,
                    difference: difference.and_then(Result::ok),
                    status: kebab(row.status).unwrap_or_else(|| "withheld".to_string()),
                    reasons,
                }
            })
            .collect(),
        missing: answer.missing.iter().map(ToString::to_string).collect(),
        sources: answer
            .sources
            .iter()
            .map(|source| CostResidualSource {
                role: kebab(source.role).unwrap_or_default(),
                agent: source.agent_id.clone(),
                requests: source.requests as u64,
                identified: source.identified.as_ref().map(|tokens| CostCounters {
                    input: tokens.input,
                    output: tokens.output,
                    reasoning: tokens.reasoning,
                    cache_read: tokens.cache_read,
                    cache_write: tokens.cache_write,
                }),
                frontier: source.length,
                digest: source
                    .sha256
                    .as_ref()
                    .map(|digest| format!("sha256:{digest}")),
                complete: source.complete,
            })
            .collect(),
    };
    sanitize_residual(&mut residual);
    residual
}

/// A residual field arc cannot classify is withheld rather than kept.
pub(super) fn sanitize_residual(residual: &mut CostResidual) {
    if !residual.portable() {
        *residual = unavailable_residual("retained reconciliation gap");
    }
}

/// A recorded total below the requests it should contain understates that
/// counter.
pub(super) fn qualify_residual(facts: &mut CostFacts, harness: &str) {
    let conflicts: Vec<String> = facts
        .residual
        .iter()
        .flat_map(|residual| &residual.counters)
        .filter(|row| row.status == "conflict")
        .map(|row| row.counter.clone())
        .collect();
    let convention = agent_tapes_core::model::TokenConvention::of(harness);
    for counter in conflicts {
        // The categories restating the counter are the ones tapes derives
        // from it.
        let mut native = MeasurementCompleteness::default();
        native.qualify(&counter, MeasurementReason::Undetermined);
        let restated: Vec<String> = convention
            .as_ref()
            .map(|convention| native.disjoint(convention))
            .iter()
            .flat_map(|disjoint| disjoint.iter().map(|(category, _)| category.to_string()))
            .collect();
        if let Some(disjoint) = &mut facts.disjoint {
            for category in restated {
                push_reason(
                    disjoint
                        .gaps
                        .get_or_insert_with(BTreeMap::new)
                        .entry(category)
                        .or_default(),
                );
            }
        }
        push_reason(
            facts
                .quantity_gaps
                .get_or_insert_with(BTreeMap::new)
                .entry(counter)
                .or_default(),
        );
    }
}

pub(super) fn push_reason(reasons: &mut Vec<String>) {
    if !reasons.iter().any(|reason| reason == RESIDUAL_CONFLICT) {
        reasons.push(RESIDUAL_CONFLICT.to_string());
    }
}

pub(super) fn qualify_price(facts: &mut CostFacts) {
    let reason = facts.harness_estimate_usd.and_then(|amount| {
        if !amount.is_finite() || amount < 0.0 {
            Some("recorded price is invalid")
        } else if amount == 0.0
            && CATEGORIES
                .into_iter()
                .any(|category| counter(&facts.counters, category) != Some(0))
        {
            Some("recorded zero price accompanies nonzero or unknown usage")
        } else {
            None
        }
    });
    if let Some(reason) = reason {
        facts.harness_estimate_usd = None;
        facts
            .quantity_gaps
            .get_or_insert_with(|| {
                std::iter::once("usd")
                    .chain(CATEGORIES)
                    .map(|category| {
                        (
                            category.to_string(),
                            vec!["quantity coverage was not retained".to_string()],
                        )
                    })
                    .collect()
            })
            .entry("usd".to_string())
            .or_default()
            .push(reason.to_string());
    }
}

/// Price a figure under the view's table, or leave it unpriced without one.
pub(super) fn price(facts: &mut CostFacts, table: Option<&agent_tapes_core::pricing::PriceTable>) {
    facts.list_price = table.map(|table| list_price(facts, table));
}

/// tapes' disjoint categories of a figure, as the pricing reads them, each
/// with the tapes reasons its gaps name.
pub(super) fn tapes_disjoint(
    disjoint: &CostDisjoint,
) -> Option<agent_tapes_core::model::DisjointTokens> {
    use agent_tapes_core::model::{CacheWrites, DisjointTokens, TokenConvention};
    let mut completeness = MeasurementCompleteness::default();
    for (category, reasons) in disjoint.gaps.iter().flatten() {
        for reason in reasons.iter().filter_map(|reason| tapes_reason(reason)) {
            completeness.qualify(category, reason);
        }
    }
    Some(DisjointTokens {
        convention: serde_json::from_value::<TokenConvention>(json!(disjoint.convention)).ok()?,
        uncached_input: disjoint.uncached_input,
        cache_read: disjoint.cache_read,
        cache_write: disjoint.cache_write.map(|writes| CacheWrites {
            ephemeral_5m: Some(writes.ephemeral_5m),
            ephemeral_1h: Some(writes.ephemeral_1h),
            ttl_unrecorded: Some(writes.ttl_unrecorded),
        }),
        output: disjoint.output,
        reasoning: disjoint.reasoning,
        total: None,
        measurement_completeness: completeness,
        missing: Vec::new(),
    })
}

/// Raw per-`(model, variant)` shares exactly as the tapes reader recorded them,
/// preserving original request identifiers and casing beside normalized
/// coordinates for live list-price lookup and request-level term matching.
pub(super) fn raw_price_shares(
    view: &agent_tapes_core::usage::UsageView,
    harness: &str,
) -> Vec<crate::model::RawPriceShare> {
    let Some(convention) = agent_tapes_core::model::TokenConvention::of(harness) else {
        return Vec::new();
    };
    let (models, extra_completeness) = if let Some(consumption) = view
        .consumption
        .as_ref()
        .filter(|consumption| consumption.events.other_branches > 0)
    {
        (
            consumption.served.as_slice(),
            &consumption.measurement_completeness,
        )
    } else {
        (
            view.by_model.as_deref().unwrap_or_default(),
            &MeasurementCompleteness::default(),
        )
    };
    struct RawShareGroup {
        model: String,
        variant: Option<String>,
        parts: Vec<CostDisjoint>,
    }
    let mut grouped: BTreeMap<(String, Option<String>), RawShareGroup> = BTreeMap::new();
    for model in models {
        let (norm_id, norm_variant) = crate::session_store::normalize_model_for_harness(
            harness,
            &model.model,
            model.variant.as_deref(),
        );
        let coordinate = coordinate_of(&norm_id, norm_variant.as_deref());
        if !portable_coordinate(&coordinate) {
            continue;
        }
        let Some(tokens) = model.tokens.as_ref() else {
            continue;
        };
        let mut qualified = model.measurement_completeness.clone();
        qualified.merge(extra_completeness);
        let disjoint = agent_tapes_core::model::DisjointTokens::from_native(
            tokens,
            convention,
            model.cache_write_by_ttl.as_ref(),
        )
        .with_completeness(&qualified);
        if let Some(disjoint) = cost_disjoint(&disjoint) {
            let entry = grouped
                .entry((model.model.clone(), model.variant.clone()))
                .or_insert_with(|| RawShareGroup {
                    model: norm_id,
                    variant: norm_variant,
                    parts: Vec::new(),
                });
            entry.parts.push(disjoint);
        }
    }
    grouped
        .into_iter()
        .map(|((request_id, request_variant), group)| {
            let held: Vec<(Option<&CostDisjoint>, u64)> =
                group.parts.iter().map(|part| (Some(part), 1)).collect();
            crate::model::RawPriceShare {
                request_id,
                request_variant,
                model: group.model,
                variant: group.variant,
                disjoint: span::sum_disjoint(group.parts[0].convention.clone(), &held),
            }
        })
        .collect()
}

/// The single raw `(id, variant)` recorded on the session when no per-model
/// split was provided.
pub(super) fn sole_raw_model(
    view: &agent_tapes_core::usage::UsageView,
) -> Option<(String, Option<String>)> {
    let session = &view.session;
    if !session.model_selections.is_empty() {
        let raw: BTreeSet<(&str, Option<&str>)> = session
            .model_selections
            .iter()
            .map(|span| (span.model.id.as_str(), span.model.variant.as_deref()))
            .collect();
        let [(id, variant)] = &raw.into_iter().collect::<Vec<_>>()[..] else {
            return None;
        };
        return Some(((*id).to_string(), variant.map(str::to_string)));
    }
    if session
        .model_observation
        .as_ref()
        .is_none_or(|status| !status.mixed)
    {
        let model = session.model.as_ref()?;
        return Some((model.id.clone(), model.variant.clone()));
    }
    None
}

/// Split a `model[#effort]` coordinate into its base model id and optional
/// non-empty effort variant.
pub(super) fn split_model_effort(coordinate: &str) -> Option<(&str, Option<&str>)> {
    let (model, variant) = match coordinate.split_once('#') {
        Some((model, variant)) => {
            let variant = variant.trim();
            (model.trim(), (!variant.is_empty()).then_some(variant))
        }
        None => (coordinate.trim(), None),
    };
    (!model.is_empty()).then_some((model, variant))
}

/// Select the rows in `table` that price a share whose raw recording identity
/// is `(request_id, request_variant)` and whose normalized coordinate is
/// `(model, variant)`.
///
/// Precedence:
/// 1. Exact raw recording id when `request_variant` is absent (preserves
///    legacy case-exact rows such as `gemini-4-neon-XHIGH`, as well as
///    lowercase `<model>-<variant>` rows).
/// 2. `<model>-<variant>` then `<model>#<variant>` when a normalized variant
///    is present (also checking raw variant casing when different).
/// 3. Base `<model>` fallback.
pub(super) fn select_price_rows<'a>(
    table: &'a agent_tapes_core::pricing::PriceTable,
    request_id: &str,
    request_variant: Option<&str>,
    model: &str,
    variant: Option<&str>,
) -> Vec<&'a agent_tapes_core::pricing::ModelPrice> {
    if request_variant.is_none() && !request_id.is_empty() {
        let rows: Vec<_> = table.rows(request_id).collect();
        if !rows.is_empty() {
            return rows;
        }
    }
    if let Some(variant) = variant.filter(|variant| !variant.is_empty()) {
        for candidate in [format!("{model}-{variant}"), format!("{model}#{variant}")] {
            let rows: Vec<_> = table.rows(&candidate).collect();
            if !rows.is_empty() {
                return rows;
            }
        }
        if let Some(raw_variant) = request_variant.filter(|raw| !raw.is_empty() && *raw != variant)
        {
            for candidate in [
                format!("{model}-{raw_variant}"),
                format!("{model}#{raw_variant}"),
            ] {
                let rows: Vec<_> = table.rows(&candidate).collect();
                if !rows.is_empty() {
                    return rows;
                }
            }
        }
    }
    table.rows(model).collect()
}

/// Whether `table` carries a variant-specific row for `(model, variant)` under
/// `<model>-<variant>` or `<model>#<variant>`.
pub(super) fn has_variant_price_row(
    table: &agent_tapes_core::pricing::PriceTable,
    model: &str,
    variant: &str,
) -> bool {
    !variant.is_empty()
        && (table.price(&format!("{model}-{variant}")).is_some()
            || table.price(&format!("{model}#{variant}")).is_some())
}

/// Build a single-model `PriceTable` holding `rows` aliased to `alias` while
/// preserving each row's canonical `id`, schema, currency, and plan rules so
/// `PricedShare::estimate` matches `RequestUses` by `alias` without altering
/// which price row is applied or reported.
pub(super) fn aliased_price_table(
    table: &agent_tapes_core::pricing::PriceTable,
    rows: &[&agent_tapes_core::pricing::ModelPrice],
    alias: &str,
) -> Option<agent_tapes_core::pricing::PriceTable> {
    if alias.is_empty() || rows.is_empty() {
        return None;
    }
    let mut models: Vec<agent_tapes_core::pricing::ModelPrice> =
        rows.iter().map(|row| (*row).clone()).collect();
    for row in &mut models {
        if row.id != alias && !row.aliases.iter().any(|existing| existing == alias) {
            row.aliases.push(alias.to_string());
        }
    }
    let mut toml = agent_tapes_core::pricing::PriceTable::to_toml(&table.currency, &models).ok()?;
    if !table.plans.is_empty() {
        toml = toml.replacen(
            &format!(
                "schema = \"{}\"",
                agent_tapes_core::pricing::PRICE_TABLE_SCHEMA_V2
            ),
            &format!(
                "schema = \"{}\"",
                agent_tapes_core::pricing::PRICE_TABLE_SCHEMA_V3
            ),
            1,
        );
        for plan in &table.plans {
            let billing = match plan.billing {
                agent_tapes_core::pricing::BillingKind::Api => "api",
                agent_tapes_core::pricing::BillingKind::Subscription => "subscription",
            };
            toml.push_str(&format!(
                "\n[[plans]]\nid = {:?}\nbilling = {:?}\n",
                plan.id, billing
            ));
        }
    }
    let mut parsed = agent_tapes_core::pricing::PriceTable::parse(&toml).ok()?;
    parsed.schema = table.schema;
    Some(parsed)
}

/// Price `disjoint` against `rows` while matching request-level terms in
/// `terms.requests` by the recording's own `(request_id, request_variant)`.
pub(super) fn price_rows_for_request(
    disjoint: &agent_tapes_core::model::DisjointTokens,
    request_id: &str,
    request_variant: Option<&str>,
    sole: bool,
    rows: &[&agent_tapes_core::pricing::ModelPrice],
    table: &agent_tapes_core::pricing::PriceTable,
    terms: &CostRequestTerms,
) -> agent_tapes_core::pricing::EstimateSum {
    let is_plain = |row: &&agent_tapes_core::pricing::ModelPrice| {
        row.effective_from.is_none()
            && row.effective_until.is_none()
            && row.long_context.is_none()
            && row.time_of_day.is_empty()
    };
    match rows {
        [] => agent_tapes_core::pricing::price_share(disjoint, None, table),
        [row] if is_plain(row) => {
            agent_tapes_core::pricing::price_share(disjoint, Some(row), table)
        }
        rows => {
            let direct_matches = !request_id.is_empty()
                && table
                    .rows(request_id)
                    .map(|row| row as *const _)
                    .eq(rows.iter().map(|row| *row as *const _));
            if direct_matches {
                return price_model(disjoint, request_id, request_variant, sole, table, terms);
            }
            if let Some(aliased) = aliased_price_table(table, rows, request_id) {
                return price_model(disjoint, request_id, request_variant, sole, &aliased, terms);
            }
            price_model(disjoint, &rows[0].id, request_variant, sole, table, terms)
        }
    }
}

/// One model's part of a figure priced through tapes' share pricing: by its
/// rows' flat rates, or, where a row carries terms set by the request,
/// request by request over the requests the figure holds one by one, under
/// the billing its recording establishes, and between every rate it could
/// pay for what it does not hold, each category keeping the reasons the
/// share gives it. `sole` says the model served the whole figure, so a
/// request no model is named for is its too.
pub(super) fn price_model(
    disjoint: &agent_tapes_core::model::DisjointTokens,
    model: &str,
    variant: Option<&str>,
    sole: bool,
    table: &agent_tapes_core::pricing::PriceTable,
    terms: &CostRequestTerms,
) -> agent_tapes_core::pricing::EstimateSum {
    agent_tapes_core::pricing::PricedShare {
        disjoint,
        model,
        variant,
        sole,
        terms: agent_tapes_core::pricing::RequestTerms {
            requests: terms.requests.as_ref(),
            billing: terms.billing.as_ref(),
            from: terms.from,
            to: terms.to,
        },
    }
    .estimate(table)
}

/// A figure's list price: its disjoint categories priced by the table rows
/// of the one model that served it, not all of it certainly where its
/// attribution is uncertain, or share by share where its model shares
/// price it.
/// What the table cannot price is a fixed reason, a category the figure
/// measured incompletely qualifies the estimate, and so does any part of a
/// category the models' shares leave unattributed, a term set by the request
/// the figure's requests do not settle, and billing its recording does not
/// establish.
pub(super) fn list_price(
    facts: &CostFacts,
    table: &agent_tapes_core::pricing::PriceTable,
) -> CostListPrice {
    use agent_tapes_core::pricing::{EstimateSum, PRICED_CATEGORIES};
    let unpriced = |gaps: Vec<String>| CostListPrice {
        currency: table.currency.clone(),
        schema: table.schema,
        amount: None,
        at_most: None,
        models: Vec::new(),
        gaps,
    };
    let Some(whole) = facts.disjoint.as_ref().and_then(tapes_disjoint) else {
        return unpriced(vec!["recorded category is absent".to_string()]);
    };
    let mut gaps: BTreeSet<String> = figure_gaps(facts, Figure::Disjoint("total"))
        .into_iter()
        .collect();
    let mut sum = EstimateSum::default();
    let mut unlisted = false;
    let mut price_selected = |disjoint: &agent_tapes_core::model::DisjointTokens,
                              request_id: &str,
                              request_variant: Option<&str>,
                              model: &str,
                              variant: Option<&str>,
                              sole: bool| {
        let rows = select_price_rows(table, request_id, request_variant, model, variant);
        unlisted |= rows.is_empty();
        sum.merge(price_rows_for_request(
            disjoint,
            request_id,
            request_variant,
            sole,
            &rows,
            table,
            &facts.request_terms,
        ));
    };
    // Events on other branches than the active one are priced by the model
    // each names, never by the one model the session's evidence names.
    let other_branches = facts
        .events
        .as_ref()
        .is_some_and(|events| events.other_branches > 0);
    match facts.served_model.as_deref() {
        Some(served)
            if facts.by_model.is_empty()
                && !other_branches
                && facts.request_terms.raw_shares.len() <= 1
                && split_model_effort(served).is_some() =>
        {
            let (model, variant) = split_model_effort(served).expect("checked above");
            match facts.request_terms.raw_shares.as_slice() {
                [raw] => {
                    price_selected(
                        &whole,
                        &raw.request_id,
                        raw.request_variant.as_deref(),
                        &raw.model,
                        raw.variant.as_deref(),
                        true,
                    );
                }
                _ => {
                    if let Some((raw_id, raw_variant)) = facts.request_terms.sole_raw.as_ref() {
                        price_selected(
                            &whole,
                            raw_id,
                            raw_variant.as_deref(),
                            model,
                            variant,
                            true,
                        );
                    } else {
                        price_selected(&whole, model, variant, model, variant, true);
                    }
                }
            }
            if facts.attribution_uncertain {
                gaps.insert(arc_reason(MeasurementReason::IncompleteAttribution).to_string());
            }
        }
        _ if !facts.by_model.is_empty() || facts.request_terms.raw_shares.len() > 1 => {
            if !facts.request_terms.raw_shares.is_empty() {
                // If a single raw `request_id` appears with both a bare
                // (`None`) share and variant shares and all of them select the
                // exact same price rows, merge them into one bare share so
                // pinned `RequestUses::of_share(id, None, false)` matches the
                // combined tokens without exceeding the bare subtotal.
                let mut per_request_id: BTreeMap<&str, (bool, bool, Vec<Vec<usize>>)> =
                    BTreeMap::new();
                for share in &facts.request_terms.raw_shares {
                    let rows: Vec<usize> = select_price_rows(
                        table,
                        &share.request_id,
                        share.request_variant.as_deref(),
                        &share.model,
                        share.variant.as_deref(),
                    )
                    .into_iter()
                    .map(|row| row as *const _ as usize)
                    .collect();
                    let entry = per_request_id.entry(share.request_id.as_str()).or_default();
                    if share.request_variant.is_none() {
                        entry.0 = true;
                    } else {
                        entry.1 = true;
                    }
                    entry.2.push(rows);
                }
                let merge_raw_id: BTreeSet<&str> = per_request_id
                    .into_iter()
                    .filter_map(|(id, (has_bare, has_variant, row_sets))| {
                        let same_rows = row_sets
                            .first()
                            .is_some_and(|first| row_sets.iter().all(|rows| rows == first));
                        (has_bare && has_variant && same_rows).then_some(id)
                    })
                    .collect();
                let mut merged_raw: BTreeMap<
                    &str,
                    (&crate::model::RawPriceShare, Vec<&CostDisjoint>),
                > = BTreeMap::new();
                for share in &facts.request_terms.raw_shares {
                    if merge_raw_id.contains(share.request_id.as_str()) {
                        merged_raw
                            .entry(share.request_id.as_str())
                            .or_insert_with(|| (share, Vec::new()))
                            .1
                            .push(&share.disjoint);
                        continue;
                    }
                    if let Some(disjoint) = tapes_disjoint(&share.disjoint) {
                        price_selected(
                            &disjoint,
                            &share.request_id,
                            share.request_variant.as_deref(),
                            &share.model,
                            share.variant.as_deref(),
                            false,
                        );
                    }
                }
                for (raw_id, (rep, parts)) in merged_raw {
                    let held: Vec<(Option<&CostDisjoint>, u64)> =
                        parts.iter().map(|part| (Some(*part), 1)).collect();
                    let combined = span::sum_disjoint(parts[0].convention.clone(), &held);
                    if let Some(disjoint) = tapes_disjoint(&combined) {
                        price_selected(&disjoint, raw_id, None, &rep.model, None, false);
                    }
                }
                for category in PRICED_CATEGORIES {
                    if !disjoints_cover(
                        &whole,
                        facts
                            .request_terms
                            .raw_shares
                            .iter()
                            .map(|share| &share.disjoint),
                        category,
                    ) {
                        gaps.insert(
                            arc_reason(MeasurementReason::IncompleteAttribution).to_string(),
                        );
                    }
                }
                if facts.by_model.is_empty() && facts.attribution_uncertain {
                    gaps.insert(arc_reason(MeasurementReason::IncompleteAttribution).to_string());
                }
            } else {
                // Retained facts hold no live `raw_shares` or `requests`;
                // price each normalized share directly from `facts.by_model`.
                let mut has_variant_row: BTreeMap<&str, bool> = BTreeMap::new();
                for share in &facts.by_model {
                    if let Some((base, variant)) = split_model_effort(&share.model) {
                        let entry = has_variant_row.entry(base).or_default();
                        if let Some(variant) = variant {
                            *entry |= has_variant_price_row(table, base, variant);
                        }
                    }
                }
                let merge_base: BTreeSet<&str> = has_variant_row
                    .into_iter()
                    .filter_map(|(base, variant_priced)| (!variant_priced).then_some(base))
                    .collect();
                let mut merged: BTreeMap<&str, Vec<&CostDisjoint>> = BTreeMap::new();
                for share in &facts.by_model {
                    if let Some((base, _)) = split_model_effort(&share.model) {
                        if merge_base.contains(base) {
                            merged.entry(base).or_default().push(&share.disjoint);
                            continue;
                        }
                    }
                    if let Some(disjoint) = tapes_disjoint(&share.disjoint) {
                        if let Some((model, variant)) = split_model_effort(&share.model) {
                            price_selected(&disjoint, model, variant, model, variant, false);
                        } else {
                            price_selected(&disjoint, "", None, "", None, false);
                        }
                    }
                }
                for (base, parts) in merged {
                    let held: Vec<(Option<&CostDisjoint>, u64)> =
                        parts.iter().map(|part| (Some(*part), 1)).collect();
                    let combined = span::sum_disjoint(parts[0].convention.clone(), &held);
                    if let Some(disjoint) = tapes_disjoint(&combined) {
                        price_selected(&disjoint, base, None, base, None, false);
                    }
                }
                for category in PRICED_CATEGORIES {
                    if !shares_cover(&whole, &facts.by_model, category) {
                        gaps.insert(
                            arc_reason(MeasurementReason::IncompleteAttribution).to_string(),
                        );
                    }
                }
            }
        }
        _ if other_branches => {
            return unpriced(vec![
                arc_reason(MeasurementReason::IncompleteAttribution).to_string()
            ])
        }
        _ => return unpriced(vec![NO_SERVED_MODEL.to_string()]),
    }
    if unlisted {
        gaps.insert(UNLISTED_MODEL.to_string());
    }
    let Some(estimate) = sum.finish() else {
        if !unlisted {
            gaps.insert("recorded category is absent".to_string());
        }
        return unpriced(gaps.into_iter().collect());
    };
    gaps.extend(arc_reasons(
        estimate
            .measurement_completeness
            .iter()
            .flat_map(|(_, reasons)| reasons),
    ));
    CostListPrice {
        currency: estimate.currency,
        schema: estimate.schema,
        // A cache write with no recorded TTL, or a term the figure's requests
        // do not settle, leaves the least and the most it can cost.
        amount: estimate.amount.or(estimate.at_least),
        at_most: estimate.at_most.filter(|_| estimate.amount.is_none()),
        models: estimate.models.into_iter().map(|model| model.id).collect(),
        gaps: gaps.into_iter().collect(),
    }
}

/// The model coordinate a free-form route names: the whole route, or what
/// precedes ` via <harness>`, when that is one coordinate. A route that is a
/// profile name or prose names none.
pub(super) fn route_coordinate(route: &str) -> Option<String> {
    let head = route
        .split_once(" via ")
        .map_or(route, |(head, _)| head)
        .trim();
    portable_coordinate(head).then(|| head.to_string())
}
