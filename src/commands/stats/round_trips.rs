use super::*;

/// One landing: the integrated patchset's recording, or the start of the
/// `arc rebase` that recorded it, to the integration event.
///
/// The phases partition that window. `rebase` runs from the recorded rebase
/// start to the patchset. `gates` is the union of the arc-observed gate runs
/// recorded after the patchset, each run spanning its `run_ms` (or legacy
/// `duration_ms`) back from its own event, so concurrent runs count once.
/// `integration` runs from the
/// recorded start of `arc land`, or without one from the last event
/// before the integration event, to that event. `waiting` is the rest. A
/// reuse runs nothing and takes no time.
#[derive(Serialize, Debug, PartialEq)]
pub(super) struct Landing {
    change_id: String,
    slug: String,
    pub(super) patchset_id: String,
    /// The `patchset-added` event that opens the window.
    pub(super) start_event_id: String,
    /// The final integration event, which closes it.
    pub(super) integration_event_id: String,
    /// The opening patchset's base differs from the base recorded before it.
    pub(super) rebased: bool,
    /// The pool slot whose kept checkout the change used, when it leased
    /// one before its integration; null for an ordinary checkout.
    pub(super) slot: Option<String>,
    pub(super) round_trip_seconds: u64,
    /// Null unless the opening patchset records when its `arc rebase`
    /// started.
    pub(super) rebase_seconds: Option<u64>,
    pub(super) gate_seconds: u64,
    pub(super) waiting_seconds: u64,
    pub(super) integration_seconds: u64,
    /// `recorded` when the integration event records when `arc land`
    /// started; `last-event` when the phase opens at the last event before it.
    pub(super) integration_start: &'static str,
    /// Each gate's own observed run time inside the window, keyed by gate
    /// name, or by command for an unnamed run. Concurrent runs overlap, so
    /// these may sum above `gate_seconds`.
    pub(super) gates: BTreeMap<String, u64>,
    pub(super) gate_runs: usize,
    /// `verification-reused` events inside the window. Counted, never timed.
    pub(super) reused: usize,
    /// The longest of gates, waiting, integration and rebase; the first on a
    /// tie.
    pub(super) dominant_phase: &'static str,
    /// Shared landing attempt when this closure came from `landing-completed`.
    #[serde(skip_serializing_if = "Option::is_none")]
    landing_attempt: Option<String>,
    /// Monotonic landing stage timings recorded at closure; absent on legacy
    /// closures or unrecorded landings.
    #[serde(skip_serializing_if = "Option::is_none")]
    stage_timings: Option<crate::verification_timing::LandingStageTimings>,
    /// Sum of executed gate command wall times (`run_ms`) inside the window,
    /// present only when every executed run in the window recorded `run_ms`.
    #[serde(skip_serializing_if = "Option::is_none")]
    gate_wall_ms: Option<u64>,
    /// Sum of executed gate tree CPU times inside the window, present only
    /// when every executed run in the window recorded CPU usage.
    #[serde(skip_serializing_if = "Option::is_none")]
    gate_cpu_ms: Option<u64>,
    /// Sum of executed gate preparation times (`prepare_ms`) inside the window,
    /// present only when every executed run in the window recorded `prepare_ms`.
    #[serde(skip_serializing_if = "Option::is_none")]
    prepare_ms: Option<u64>,
}

#[derive(Serialize)]
pub(super) struct SlowLanding {
    change_id: String,
    round_trip_seconds: u64,
    dominant_phase: &'static str,
}

#[derive(Serialize, Default)]
pub(super) struct RoundTripGateCoverage {
    executed_runs: usize,
    legacy_duration_samples: usize,
    excluded: super::super::gate_reports::distributions::ExcludedCounts,
    wall: super::super::gate_reports::distributions::MetricDistribution,
    cpu: super::super::gate_reports::distributions::MetricDistribution,
    prepare_cold: super::super::gate_reports::distributions::MetricDistribution,
    prepare_warm: super::super::gate_reports::distributions::MetricDistribution,
}

#[derive(Serialize)]
pub(super) struct RoundTripAggregate {
    landings: usize,
    /// Lower median of `round_trip_seconds`; absent with no landings.
    median_seconds: Option<u64>,
    /// Nearest-rank p90 of `round_trip_seconds`; absent with no landings.
    p90_seconds: Option<u64>,
    worst_seconds: Option<u64>,
    excluded_by_window: usize,
    excluded_unintegrated: usize,
    /// The five longest landings, longest first.
    slowest: Vec<SlowLanding>,
    /// Deduplicated landing-stage distributions (multi-member atomic landings
    /// counted once) with cold vs warm checkout breakdown.
    stages: super::super::gate_reports::distributions::StageDistributions,
    /// Executed gate wall, CPU, and cold vs warm preparation coverage across
    /// the selected landings.
    gate_timing_coverage: RoundTripGateCoverage,
}

#[derive(Serialize)]
pub(super) struct RoundTripOutput {
    schema: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    window: Option<StatsWindowEcho>,
    landings: Vec<Landing>,
    aggregate: RoundTripAggregate,
}

pub(super) fn is_integration(payload: &Payload) -> bool {
    matches!(
        payload,
        Payload::ChangeIntegrated { .. }
            | Payload::IntegrationAsserted { .. }
            | Payload::ChangeClosed {
                outcome: Closure::Integrated,
                ..
            }
    )
}

/// Where the change's final landing opens and closes in `events`: the
/// `patchset-added` of the patchset the last integration event names (on a
/// legacy close, the last one before it) and that integration event. `None`
/// when nothing integrated the change or that patchset was never recorded on
/// this ledger.
pub(in crate::commands) fn final_landing(events: &[Event]) -> Option<(usize, usize)> {
    let end = events
        .iter()
        .rposition(|event| is_integration(&event.payload))?;
    let integrated_patchset = match &events[end].payload {
        Payload::ChangeIntegrated {
            source_patchset_id, ..
        }
        | Payload::IntegrationAsserted {
            source_patchset_id, ..
        } => Some(source_patchset_id.as_str()),
        // An integration closed before arc named its patchset landed the
        // latest one recorded before it.
        _ => None,
    };
    let start = events[..end]
        .iter()
        .rposition(|event| match &event.payload {
            Payload::PatchsetAdded { patchset_id, .. } => {
                integrated_patchset.is_none_or(|wanted| wanted == patchset_id)
            }
            _ => false,
        })?;
    Some((start, end))
}

/// The change's final landing, or `None` when nothing integrated it or the
/// integrated patchset was never recorded on this ledger.
pub(super) fn landing(change_id: &str, slug: &str, events: &[Event]) -> Option<Landing> {
    let (start, end) = final_landing(events)?;
    let Payload::PatchsetAdded {
        patchset_id,
        base,
        rebase_started_at,
        ..
    } = &events[start].payload
    else {
        unreachable!("the window opens on a patchset");
    };
    let slot = events[..end]
        .iter()
        .rev()
        .find_map(|event| match &event.payload {
            Payload::SlotLeased { slot, .. } => Some(slot.clone()),
            _ => None,
        });
    let prior_base = events[..start]
        .iter()
        .rev()
        .find_map(|event| match &event.payload {
            Payload::PatchsetAdded { base, .. } | Payload::ChangeOpened { base, .. } => Some(base),
            _ => None,
        });

    let recorded = events[start].created_at.timestamp_millis();
    let opened = rebase_started_at.map_or(recorded, |at| at.timestamp_millis().min(recorded));
    let closed = events[end].created_at.timestamp_millis().max(recorded);
    let integrate_started = match &events[end].payload {
        Payload::ChangeIntegrated {
            started_at: Some(at),
            ..
        } => Some(at.timestamp_millis().clamp(recorded, closed)),
        _ => None,
    };
    let integration_from = integrate_started.unwrap_or_else(|| {
        if end > start + 1 {
            events[end - 1].created_at.timestamp_millis()
        } else {
            recorded
        }
        .clamp(recorded, closed)
    });

    let mut gates: BTreeMap<String, i64> = BTreeMap::new();
    let mut spans: Vec<(i64, i64)> = Vec::new();
    let mut reused = 0;
    let mut gate_wall_sum: Option<u64> = Some(0);
    let mut gate_cpu_sum: Option<u64> = Some(0);
    let mut prepare_sum: Option<u64> = Some(0);
    let mut executed_for_sums = 0usize;
    for event in &events[start + 1..end] {
        match &event.payload {
            Payload::VerificationRecorded {
                gate,
                command,
                result,
                duration_ms,
                timing,
                attested: false,
                ..
            } => {
                if *result != VerifyResult::NotAdmitted && !timing.work_copied {
                    executed_for_sums += 1;
                    gate_wall_sum = gate_wall_sum
                        .zip(timing.run_ms)
                        .and_then(|(a, b)| a.checked_add(b));
                    gate_cpu_sum = gate_cpu_sum
                        .zip(crate::gate_work::observed_tree_cpu_ms(timing))
                        .and_then(|(a, b)| a.checked_add(b));
                    prepare_sum = prepare_sum
                        .zip(timing.prepare_ms)
                        .and_then(|(a, b)| a.checked_add(b));
                }
                if let Some(duration_ms) = duration_ms {
                    let ran_until = event.created_at.timestamp_millis();
                    let duration_ms = timing.run_ms.unwrap_or(*duration_ms);
                    let from = (ran_until - duration_ms as i64).clamp(recorded, integration_from);
                    let to = ran_until.clamp(recorded, integration_from);
                    *gates
                        .entry(gate.clone().unwrap_or_else(|| command.clone()))
                        .or_default() += to - from;
                    spans.push((from, to));
                }
            }
            Payload::VerificationReused { .. } => reused += 1,
            _ => {}
        }
    }
    let (landing_attempt, stage_timings) =
        super::super::gate_reports::landing::stage_timings(events);
    let gate_runs = spans.len();
    spans.sort_unstable();
    let mut busy = 0;
    let mut covered = recorded;
    for (from, to) in spans {
        let from = from.max(covered);
        if to > from {
            busy += to - from;
            covered = to;
        }
    }

    let seconds = |millis: i64| (millis / 1000) as u64;
    let round_trip_seconds = seconds(closed - opened);
    let rebase_seconds = rebase_started_at.map(|_| seconds(recorded - opened));
    let gate_seconds = seconds(busy);
    let integration_seconds = seconds(closed - integration_from);
    // Flooring each phase separately can only lose time to the remainder, so
    // the phases still sum to the round trip.
    let waiting_seconds =
        round_trip_seconds - rebase_seconds.unwrap_or(0) - gate_seconds - integration_seconds;
    let dominant_phase = [
        ("gates", gate_seconds),
        ("waiting", waiting_seconds),
        ("integration", integration_seconds),
        ("rebase", rebase_seconds.unwrap_or(0)),
    ]
    .into_iter()
    .rev()
    .max_by_key(|(_, phase)| *phase)
    .map(|(name, _)| name)
    .unwrap_or("gates");

    Some(Landing {
        change_id: change_id.to_string(),
        slug: slug.to_string(),
        patchset_id: patchset_id.clone(),
        start_event_id: events[start].event_id.clone(),
        integration_event_id: events[end].event_id.clone(),
        rebased: prior_base.is_some_and(|prior| prior != base),
        slot,
        round_trip_seconds,
        rebase_seconds,
        gate_seconds,
        waiting_seconds,
        integration_seconds,
        integration_start: if integrate_started.is_some() {
            "recorded"
        } else {
            "last-event"
        },
        gates: gates
            .into_iter()
            .map(|(gate, millis)| (gate, seconds(millis)))
            .collect(),
        gate_runs,
        reused,
        dominant_phase,
        landing_attempt,
        stage_timings,
        gate_wall_ms: (executed_for_sums > 0).then_some(gate_wall_sum).flatten(),
        gate_cpu_ms: (executed_for_sums > 0).then_some(gate_cpu_sum).flatten(),
        prepare_ms: (executed_for_sums > 0).then_some(prepare_sum).flatten(),
    })
}

pub(super) fn round_trip_aggregate(
    landings: &[Landing],
    excluded_by_window: usize,
    excluded_unintegrated: usize,
    stages: super::super::gate_reports::distributions::StageDistributions,
    gate_timing_coverage: RoundTripGateCoverage,
) -> RoundTripAggregate {
    let mut by_length: Vec<&Landing> = landings.iter().collect();
    by_length.sort_by(|a, b| {
        b.round_trip_seconds
            .cmp(&a.round_trip_seconds)
            .then_with(|| a.change_id.cmp(&b.change_id))
    });
    let mut samples: Vec<u64> = landings.iter().map(|l| l.round_trip_seconds).collect();
    samples.sort_unstable();
    RoundTripAggregate {
        landings: landings.len(),
        median_seconds: super::super::gate_reports::distributions::lower_median(&samples),
        p90_seconds: super::super::gate_reports::distributions::nearest_rank_p90(&samples),
        worst_seconds: samples.last().copied(),
        excluded_by_window,
        excluded_unintegrated,
        slowest: by_length
            .into_iter()
            .take(5)
            .map(|landing| SlowLanding {
                change_id: landing.change_id.clone(),
                round_trip_seconds: landing.round_trip_seconds,
                dominant_phase: landing.dominant_phase,
            })
            .collect(),
        stages,
        gate_timing_coverage,
    }
}

pub(super) fn round_trips(
    store: &Store,
    change_ids: &[String],
    json: bool,
    window: &StatsWindow,
) -> Result<()> {
    let read = store.read()?;
    read.rewrites()?;
    let mut landings = Vec::new();
    let mut costs = super::super::gate_reports::landing::Costs::default();
    let mut excluded_by_window = 0usize;
    let mut excluded_unintegrated = 0usize;

    let mut executed_runs = 0usize;
    let mut legacy_duration_samples = 0usize;
    let mut excluded = super::super::gate_reports::distributions::ExcludedCounts::default();
    let mut wall_vals = Vec::new();
    let mut cpu_vals = Vec::new();
    let mut cold_prep_runs = 0usize;
    let mut cold_prep_vals = Vec::new();
    let mut warm_prep_runs = 0usize;
    let mut warm_prep_vals = Vec::new();

    for change_id in change_ids {
        let events = read.events(change_id)?;
        let state = read.project(&events)?;
        let events = read.events_with_landings(change_id)?;
        let Some((start, end)) = final_landing(&events) else {
            excluded_unintegrated += 1;
            continue;
        };
        let integrated_ts = events[end].created_at;
        if window.is_active() && !window.contains(integrated_ts) {
            excluded_by_window += 1;
            continue;
        }
        let Some(row) = landing(change_id, &state.slug, &events) else {
            excluded_unintegrated += 1;
            continue;
        };
        let is_warm = row.slot.is_some();
        for event in &events[start + 1..end] {
            match &event.payload {
                Payload::VerificationRecorded {
                    result,
                    duration_ms,
                    timing,
                    attested,
                    ..
                } => {
                    if *attested {
                        excluded.attested += 1;
                    } else if *result == VerifyResult::NotAdmitted {
                        excluded.not_admitted += 1;
                    } else if timing.work_copied {
                        excluded.copied_receipts += 1;
                    } else {
                        executed_runs += 1;
                        match timing.run_ms {
                            Some(ms) => wall_vals.push(ms),
                            None if duration_ms.is_some() => legacy_duration_samples += 1,
                            None => {}
                        }
                        if let Some(cpu_ms) = crate::gate_work::observed_tree_cpu_ms(timing) {
                            cpu_vals.push(cpu_ms);
                        }
                        if is_warm {
                            warm_prep_runs += 1;
                            if let Some(prep_ms) = timing.prepare_ms {
                                warm_prep_vals.push(prep_ms);
                            }
                        } else {
                            cold_prep_runs += 1;
                            if let Some(prep_ms) = timing.prepare_ms {
                                cold_prep_vals.push(prep_ms);
                            }
                        }
                    }
                }
                Payload::VerificationReused { delta, .. } => {
                    if delta.is_some() {
                        excluded.selected_out += 1;
                    } else {
                        excluded.reused += 1;
                    }
                }
                Payload::VerificationBaseReused { .. } => {
                    excluded.base_passes += 1;
                }
                _ => {}
            }
        }
        costs.observe(change_id, &events, Some(integrated_ts));
        landings.push(row);
    }

    let stage_receipts = costs.unique_stage_receipts();
    let stages = super::super::gate_reports::distributions::StageDistributions::from_receipts(
        &stage_receipts,
        excluded_by_window,
    );
    let gate_timing_coverage = RoundTripGateCoverage {
        executed_runs,
        legacy_duration_samples,
        excluded,
        wall: super::super::gate_reports::distributions::MetricDistribution::from_values(
            wall_vals,
            executed_runs,
        ),
        cpu: super::super::gate_reports::distributions::MetricDistribution::from_values(
            cpu_vals,
            executed_runs,
        ),
        prepare_cold: super::super::gate_reports::distributions::MetricDistribution::from_values(
            cold_prep_vals,
            cold_prep_runs,
        ),
        prepare_warm: super::super::gate_reports::distributions::MetricDistribution::from_values(
            warm_prep_vals,
            warm_prep_runs,
        ),
    };
    let aggregate = round_trip_aggregate(
        &landings,
        excluded_by_window,
        excluded_unintegrated,
        stages,
        gate_timing_coverage,
    );
    if json {
        let output = RoundTripOutput {
            schema: "arc-stats-round-trip/1",
            window: window
                .is_active()
                .then(|| window.echo("integration-time", "integration-time")),
            landings,
            aggregate,
        };
        println!("{}", serde_json::to_string_pretty(&output)?);
        return Ok(());
    }
    println!(
        "{:<28} {:>10} {:>8} {:>8} {:>8} {:>8} {:>6} {:>7} {:>7} dominant",
        "change", "round-trip", "rebase", "gates", "waiting", "integ", "reused", "rebased", "slot"
    );
    for landing in &landings {
        println!(
            "{:<28} {:>10} {:>8} {:>8} {:>8} {:>8} {:>6} {:>7} {:>7} {}",
            truncate(&landing.slug, 28),
            format_duration(landing.round_trip_seconds),
            landing
                .rebase_seconds
                .map_or_else(|| "-".to_string(), format_duration),
            format_duration(landing.gate_seconds),
            format_duration(landing.waiting_seconds),
            format_duration(landing.integration_seconds),
            landing.reused,
            if landing.rebased { "yes" } else { "no" },
            landing.slot.as_deref().unwrap_or("-"),
            landing.dominant_phase
        );
    }
    match (aggregate.median_seconds, aggregate.worst_seconds) {
        (Some(median), Some(worst)) => {
            println!(
                "\nRound trip ({} landings; {} excluded by window, {} unintegrated): median {}, p90 {}, worst {}",
                aggregate.landings,
                aggregate.excluded_by_window,
                aggregate.excluded_unintegrated,
                format_duration(median),
                aggregate
                    .p90_seconds
                    .map_or_else(|| "-".to_string(), format_duration),
                format_duration(worst)
            );
            println!("slowest:");
            for slow in &aggregate.slowest {
                println!(
                    "  {:<40} {:>10} {}",
                    slow.change_id,
                    format_duration(slow.round_trip_seconds),
                    slow.dominant_phase
                );
            }
            println!();
            aggregate.stages.render("");
            let cov = &aggregate.gate_timing_coverage;
            let ex = &cov.excluded;
            println!(
                "gate timing coverage ({} executed runs, {} legacy duration_ms; excluded: {} [reused {}, selected-out {}, base-passes {}, attested {}, not-admitted {}, copied {}]):",
                cov.executed_runs,
                cov.legacy_duration_samples,
                ex.total(),
                ex.reused,
                ex.selected_out,
                ex.base_passes,
                ex.attested,
                ex.not_admitted,
                ex.copied_receipts
            );
            println!("  wall: {}", cov.wall.summary_line());
            println!("  cpu: {}", cov.cpu.summary_line());
            println!(
                "  preparation (cold checkouts): {}",
                cov.prepare_cold.summary_line()
            );
            println!(
                "  preparation (warm slots): {}",
                cov.prepare_warm.summary_line()
            );
        }
        _ => println!(
            "\nno landings: no selected change is integrated ({} excluded by window, {} unintegrated)",
            aggregate.excluded_by_window, aggregate.excluded_unintegrated
        ),
    }
    Ok(())
}
