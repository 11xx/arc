//! Exact timing distributions, stage-timing summaries, and comparable
//! per-gate coverage groups over recorded verification and landing receipts.
//!
//! Percentiles use lower median (`(n - 1) / 2`) and nearest-rank p90
//! (`ceil(0.9 * n)` 1-indexed, clamped to `[1, n]`). Missing measurements are
//! counted explicitly as `unknown` and never imputed as `0 ms`.

use super::landing::StageReceipt;
use super::ms;
use crate::verification_timing::{VerificationStageKind, VerificationTiming};
use anyhow::{bail, Result};
use chrono::{DateTime, Duration, NaiveDate, Utc};
use serde::Serialize;

/// Exact lower median over a non-empty sorted slice (`(n - 1) / 2`).
pub(in crate::commands) fn lower_median(sorted: &[u64]) -> Option<u64> {
    (!sorted.is_empty()).then(|| sorted[(sorted.len() - 1) / 2])
}

/// Exact nearest-rank p90 over a non-empty sorted slice
/// (`ceil(0.9 * n)` 1-indexed, clamped to `[1, n]`).
pub(in crate::commands) fn nearest_rank_p90(sorted: &[u64]) -> Option<u64> {
    let n = sorted.len();
    if n == 0 {
        return None;
    }
    let rank_1 = ((n as u128).saturating_mul(9).div_ceil(10)) as usize;
    let index = rank_1.clamp(1, n) - 1;
    Some(sorted[index])
}

/// Observed timing distribution for one metric over a known population.
///
/// Missing/unknown samples are counted explicitly and never imputed as `0 ms`.
/// `median_ms`, `p90_ms`, and `worst_ms` summarize the `samples` observed
/// values; when `unknown > 0`, `uncertain` is `true` and `determined_median_ms`
/// / `determined_p90_ms` are stated only when no assignment of the unknown
/// samples could move the population percentile.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub(in crate::commands) struct MetricDistribution {
    pub(in crate::commands) population: usize,
    pub(in crate::commands) samples: usize,
    pub(in crate::commands) unknown: usize,
    pub(in crate::commands) coverage: Option<f64>,
    pub(in crate::commands) uncertain: bool,
    pub(in crate::commands) median_ms: Option<u64>,
    pub(in crate::commands) p90_ms: Option<u64>,
    pub(in crate::commands) worst_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(in crate::commands) determined_median_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(in crate::commands) determined_p90_ms: Option<u64>,
}

impl MetricDistribution {
    pub(in crate::commands) fn from_values(mut values: Vec<u64>, population: usize) -> Self {
        values.sort_unstable();
        let samples = values.len();
        let population = population.max(samples);
        let unknown = population - samples;
        let median_ms = lower_median(&values);
        let p90_ms = nearest_rank_p90(&values);
        let worst_ms = values.last().copied();
        let coverage = (population > 0).then(|| samples as f64 / population as f64);
        let uncertain = unknown > 0;
        let (determined_median_ms, determined_p90_ms) = if population == 0 {
            (None, None)
        } else if unknown == 0 {
            (median_ms, p90_ms)
        } else {
            let determined = |rank: usize| -> Option<u64> {
                let lower = if rank < unknown {
                    0
                } else {
                    values[rank - unknown]
                };
                values.get(rank).copied().filter(|upper| *upper == lower)
            };
            let med_rank = (population - 1) / 2;
            let p90_rank = ((population as u128).saturating_mul(9).div_ceil(10)) as usize;
            let p90_rank = p90_rank.clamp(1, population) - 1;
            (determined(med_rank), determined(p90_rank))
        };
        Self {
            population,
            samples,
            unknown,
            coverage,
            uncertain,
            median_ms,
            p90_ms,
            worst_ms,
            determined_median_ms,
            determined_p90_ms,
        }
    }

    pub(in crate::commands) fn summary_line(&self) -> String {
        let pct = self
            .coverage
            .map_or_else(|| "-".to_string(), |c| format!("{:.1}%", c * 100.0));
        let uncertainty = if self.uncertain {
            format!(", {} unknown (uncertain)", self.unknown)
        } else {
            String::new()
        };
        if self.samples == 0 {
            format!(
                "{}/{} measured ({pct}{uncertainty}); unmeasured",
                self.samples, self.population
            )
        } else {
            format!(
                "{}/{} measured ({pct}{uncertainty}); median {}, p90 {}, worst {}",
                self.samples,
                self.population,
                ms(self.median_ms),
                ms(self.p90_ms),
                ms(self.worst_ms)
            )
        }
    }
}

/// Parse `--since` for reporting windows: accepts relative durations
/// (`<N>s`, `<N>m`, `<N>h`, `<N>d`, `<N>w`), calendar dates (`YYYY-MM-DD`),
/// journal stamps (`YYYYMMDDTHHMMSSZ`), or RFC 3339 timestamps.
pub(in crate::commands) fn parse_period_since(
    raw: &str,
    now: DateTime<Utc>,
) -> Result<DateTime<Utc>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("--since value is empty");
    }
    if let Some((num, unit)) = split_relative_duration(trimmed) {
        let seconds: i64 = match unit {
            's' => num.checked_mul(1),
            'm' => num.checked_mul(60),
            'h' => num.checked_mul(3_600),
            'd' => num.checked_mul(86_400),
            'w' => num.checked_mul(604_800),
            _ => None,
        }
        .and_then(|s| i64::try_from(s).ok())
        .ok_or_else(|| anyhow::anyhow!("--since duration {trimmed:?} is out of range"))?;
        return Ok(now - Duration::seconds(seconds));
    }
    if let Ok(date) = NaiveDate::parse_from_str(trimmed, "%Y-%m-%d") {
        let naive = date
            .and_hms_opt(0, 0, 0)
            .ok_or_else(|| anyhow::anyhow!("invalid calendar date: {trimmed}"))?;
        return Ok(DateTime::<Utc>::from_naive_utc_and_offset(naive, Utc));
    }
    crate::journal::parse_since(trimmed).map_err(|_| {
        anyhow::anyhow!(
            "invalid --since value {trimmed:?}: expected a duration (e.g. 7d, 24h, 30m), YYYY-MM-DD, journal stamp (20260101T000000Z), or RFC 3339 timestamp"
        )
    })
}

fn split_relative_duration(raw: &str) -> Option<(u64, char)> {
    let (idx, unit) = raw.char_indices().last()?;
    if !matches!(unit, 's' | 'm' | 'h' | 'd' | 'w') {
        return None;
    }
    let digits = &raw[..idx];
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let value: u64 = digits.parse().ok()?;
    (value > 0).then_some((value, unit))
}

/// Breakdown of how verification stages were satisfied across deduplicated landings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(in crate::commands) struct VerificationKindCounts {
    pub(in crate::commands) executed: usize,
    pub(in crate::commands) reused: usize,
    pub(in crate::commands) mixed: usize,
    pub(in crate::commands) none_required: usize,
    pub(in crate::commands) unknown: usize,
}

/// Preparation and execution cost distributions for one checkout warmth bucket
/// (cold/ordinary checkout vs warm pool slot).
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub(in crate::commands) struct ColdWarmBucket {
    pub(in crate::commands) landings: usize,
    pub(in crate::commands) verification_prepare: MetricDistribution,
    pub(in crate::commands) verification_run: MetricDistribution,
    pub(in crate::commands) gate_prepare: MetricDistribution,
    pub(in crate::commands) gate_run: MetricDistribution,
}

/// Cold (ordinary checkout) vs warm (leased pool slot) preparation and
/// execution distributions over deduplicated landings.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub(in crate::commands) struct ColdWarmSplit {
    pub(in crate::commands) cold: ColdWarmBucket,
    pub(in crate::commands) warm: ColdWarmBucket,
}

/// Deduplicated landing-stage timing distributions over `StageReceipt`s.
///
/// Multi-member atomic landings sharing a `landing_attempt` count once rather
/// than once per member. Legacy landings lacking `stage_timings` are counted
/// explicitly in `legacy_without_stage_timings` and in each stage's `unknown`
/// count rather than imputed as `0 ms`.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub(in crate::commands) struct StageDistributions {
    pub(in crate::commands) unique_landings: usize,
    pub(in crate::commands) landed_changes: usize,
    pub(in crate::commands) deduplicated_members: usize,
    pub(in crate::commands) excluded_by_period: usize,
    pub(in crate::commands) legacy_without_stage_timings: usize,
    pub(in crate::commands) verification_kinds: VerificationKindCounts,
    pub(in crate::commands) lock_wait: MetricDistribution,
    pub(in crate::commands) verification: MetricDistribution,
    pub(in crate::commands) verification_admission: MetricDistribution,
    pub(in crate::commands) verification_prepare: MetricDistribution,
    pub(in crate::commands) verification_run: MetricDistribution,
    pub(in crate::commands) ref_update: MetricDistribution,
    pub(in crate::commands) hooks: MetricDistribution,
    pub(in crate::commands) push: MetricDistribution,
    pub(in crate::commands) cold_vs_warm: ColdWarmSplit,
}

impl StageDistributions {
    pub(in crate::commands) fn from_receipts(
        receipts: &[StageReceipt],
        excluded_by_period: usize,
    ) -> Self {
        let unique_landings = receipts.len();
        let landed_changes: usize = receipts.iter().map(|r| r.members.len()).sum();
        let deduplicated_members = landed_changes.saturating_sub(unique_landings);
        let mut legacy_without_stage_timings = 0usize;
        let mut verification_kinds = VerificationKindCounts::default();

        let mut lock_wait = Vec::new();
        let mut verification = Vec::new();
        let mut verification_admission = Vec::new();
        let mut verification_prepare = Vec::new();
        let mut verification_run = Vec::new();
        let mut ref_update = Vec::new();
        let mut hooks = Vec::new();
        let mut push = Vec::new();

        let mut cold_landings = 0usize;
        let mut cold_vprep = Vec::new();
        let mut cold_vrun = Vec::new();
        let mut cold_gprep = Vec::new();
        let mut cold_grun = Vec::new();

        let mut warm_landings = 0usize;
        let mut warm_vprep = Vec::new();
        let mut warm_vrun = Vec::new();
        let mut warm_gprep = Vec::new();
        let mut warm_grun = Vec::new();

        for receipt in receipts {
            let is_warm = receipt.slot.is_some();
            if is_warm {
                warm_landings += 1;
                if let Some(ms) = receipt.gate_prepare_ms {
                    warm_gprep.push(ms);
                }
                if let Some(ms) = receipt.gate_run_ms {
                    warm_grun.push(ms);
                }
            } else {
                cold_landings += 1;
                if let Some(ms) = receipt.gate_prepare_ms {
                    cold_gprep.push(ms);
                }
                if let Some(ms) = receipt.gate_run_ms {
                    cold_grun.push(ms);
                }
            }

            let Some(stages) = &receipt.stage_timings else {
                legacy_without_stage_timings += 1;
                verification_kinds.unknown += 1;
                continue;
            };

            if let Some(ms) = stages.lock_wait_ms() {
                lock_wait.push(ms);
            }
            if let Some(v) = &stages.verification {
                match v.kind {
                    Some(VerificationStageKind::Executed) => verification_kinds.executed += 1,
                    Some(VerificationStageKind::Reused) => verification_kinds.reused += 1,
                    Some(VerificationStageKind::Mixed) => verification_kinds.mixed += 1,
                    Some(VerificationStageKind::NoneRequired) => {
                        verification_kinds.none_required += 1;
                    }
                    None => verification_kinds.unknown += 1,
                }
                if let Some(span) = v.span {
                    verification.push(span.elapsed_ms);
                }
                if let Some(ms) = v.admission_ms {
                    verification_admission.push(ms);
                }
                if let Some(ms) = v.prepare_ms {
                    verification_prepare.push(ms);
                    if is_warm {
                        warm_vprep.push(ms);
                    } else {
                        cold_vprep.push(ms);
                    }
                }
                if let Some(ms) = v.run_ms {
                    verification_run.push(ms);
                    if is_warm {
                        warm_vrun.push(ms);
                    } else {
                        cold_vrun.push(ms);
                    }
                }
            } else {
                verification_kinds.unknown += 1;
            }
            if let Some(ms) = stages.ref_update_ms() {
                ref_update.push(ms);
            }
            if let Some(ms) = stages.hooks_ms() {
                hooks.push(ms);
            }
            if let Some(ms) = stages.push_ms() {
                push.push(ms);
            }
        }

        Self {
            unique_landings,
            landed_changes,
            deduplicated_members,
            excluded_by_period,
            legacy_without_stage_timings,
            verification_kinds,
            lock_wait: MetricDistribution::from_values(lock_wait, unique_landings),
            verification: MetricDistribution::from_values(verification, unique_landings),
            verification_admission: MetricDistribution::from_values(
                verification_admission,
                unique_landings,
            ),
            verification_prepare: MetricDistribution::from_values(
                verification_prepare,
                unique_landings,
            ),
            verification_run: MetricDistribution::from_values(verification_run, unique_landings),
            ref_update: MetricDistribution::from_values(ref_update, unique_landings),
            hooks: MetricDistribution::from_values(hooks, unique_landings),
            push: MetricDistribution::from_values(push, unique_landings),
            cold_vs_warm: ColdWarmSplit {
                cold: ColdWarmBucket {
                    landings: cold_landings,
                    verification_prepare: MetricDistribution::from_values(
                        cold_vprep,
                        cold_landings,
                    ),
                    verification_run: MetricDistribution::from_values(cold_vrun, cold_landings),
                    gate_prepare: MetricDistribution::from_values(cold_gprep, cold_landings),
                    gate_run: MetricDistribution::from_values(cold_grun, cold_landings),
                },
                warm: ColdWarmBucket {
                    landings: warm_landings,
                    verification_prepare: MetricDistribution::from_values(
                        warm_vprep,
                        warm_landings,
                    ),
                    verification_run: MetricDistribution::from_values(warm_vrun, warm_landings),
                    gate_prepare: MetricDistribution::from_values(warm_gprep, warm_landings),
                    gate_run: MetricDistribution::from_values(warm_grun, warm_landings),
                },
            },
        }
    }

    pub(in crate::commands) fn render(&self, indent: &str) {
        let excluded_note = if self.excluded_by_period > 0 {
            format!("; {} excluded by period", self.excluded_by_period)
        } else {
            String::new()
        };
        println!(
            "{indent}landing stages: {} unique landings ({} landed changes, {} deduplicated stack members); {} legacy without stage timings{excluded_note}",
            self.unique_landings,
            self.landed_changes,
            self.deduplicated_members,
            self.legacy_without_stage_timings
        );
        if self.unique_landings == 0 {
            return;
        }
        let vk = &self.verification_kinds;
        println!(
            "{indent}  verification kinds: executed {}, reused {}, mixed {}, none-required {}, unknown {}",
            vk.executed, vk.reused, vk.mixed, vk.none_required, vk.unknown
        );
        for (name, dist) in [
            ("lock_wait", &self.lock_wait),
            ("verification", &self.verification),
            ("verification.admission", &self.verification_admission),
            ("verification.prepare", &self.verification_prepare),
            ("verification.run", &self.verification_run),
            ("ref_update", &self.ref_update),
            ("hooks", &self.hooks),
            ("push", &self.push),
        ] {
            println!("{indent}  {name}: {}", dist.summary_line());
        }
        println!(
            "{indent}  cold vs warm checkouts: cold ({} landings) stage-prepare [{}], stage-run [{}]; warm-slot ({} landings) stage-prepare [{}], stage-run [{}]",
            self.cold_vs_warm.cold.landings,
            self.cold_vs_warm.cold.verification_prepare.summary_line(),
            self.cold_vs_warm.cold.verification_run.summary_line(),
            self.cold_vs_warm.warm.landings,
            self.cold_vs_warm.warm.verification_prepare.summary_line(),
            self.cold_vs_warm.warm.verification_run.summary_line()
        );
    }
}

/// Counts of non-executed, copied, or out-of-window events excluded from
/// executed timing distributions.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub(in crate::commands) struct ExcludedCounts {
    pub(in crate::commands) reused: usize,
    pub(in crate::commands) selected_out: usize,
    pub(in crate::commands) base_passes: usize,
    pub(in crate::commands) attested: usize,
    pub(in crate::commands) not_admitted: usize,
    pub(in crate::commands) copied_receipts: usize,
    pub(in crate::commands) outside_period: usize,
}

impl ExcludedCounts {
    pub(in crate::commands) fn total(&self) -> usize {
        self.reused
            + self.selected_out
            + self.base_passes
            + self.attested
            + self.not_admitted
            + self.copied_receipts
            + self.outside_period
    }
}

/// Stable comparable grouping key separating incompatible commands and
/// measurement conditions (command, timeout, environment, host/CPU topology,
/// serial vs concurrent execution, cold vs warm-slot checkout, confinement).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub(in crate::commands) struct ComparableGateKey {
    pub(in crate::commands) command: String,
    pub(in crate::commands) timeout_seconds: Option<u64>,
    pub(in crate::commands) environment: Option<String>,
    pub(in crate::commands) hostname: String,
    pub(in crate::commands) cpu_model: Option<String>,
    pub(in crate::commands) logical_cpus: Option<u64>,
    pub(in crate::commands) execution_mode: &'static str,
    pub(in crate::commands) checkout: &'static str,
    pub(in crate::commands) confined: Option<bool>,
}

impl ComparableGateKey {
    pub(in crate::commands) fn from_run(
        command: &str,
        timeout_seconds: Option<u64>,
        environment: Option<&str>,
        hostname: &str,
        timing: &VerificationTiming,
        warm_slot: bool,
    ) -> Self {
        Self {
            command: command.to_string(),
            timeout_seconds,
            environment: environment.map(str::to_string),
            hostname: hostname.to_string(),
            cpu_model: timing.host_cpu.as_deref().map(|h| h.cpu_model.clone()),
            logical_cpus: timing
                .host_cpu
                .as_deref()
                .map(|h| h.logical_cpus)
                .or(timing.core_count),
            execution_mode: if timing.concurrent_batch.is_some() {
                "concurrent"
            } else {
                "serial"
            },
            checkout: if warm_slot { "warm-slot" } else { "cold" },
            confined: timing.confinement.as_ref().map(|c| c.confined),
        }
    }
}

/// Per-group timing distributions under one comparable command and measurement
/// condition. Command wall (`run_ms`), CPU (`observed_tree_cpu_ms`),
/// preparation (`prepare_ms`), wait (`wait_ms`), and admission (`admission_ms`)
/// stay strictly separate; legacy `duration_ms` never enters `wall`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub(in crate::commands) struct ComparableGateGroup {
    pub(in crate::commands) key: ComparableGateKey,
    pub(in crate::commands) matches_current_declaration: bool,
    pub(in crate::commands) runs: usize,
    pub(in crate::commands) failed_runs: usize,
    pub(in crate::commands) timed_out_runs: usize,
    pub(in crate::commands) legacy_duration_samples: usize,
    pub(in crate::commands) wall: MetricDistribution,
    pub(in crate::commands) cpu: MetricDistribution,
    pub(in crate::commands) prepare: MetricDistribution,
    pub(in crate::commands) wait: MetricDistribution,
    pub(in crate::commands) admission: MetricDistribution,
}

#[derive(Default)]
pub(in crate::commands) struct ComparableGroupAccumulator {
    pub(in crate::commands) runs: usize,
    pub(in crate::commands) failed_runs: usize,
    pub(in crate::commands) timed_out_runs: usize,
    pub(in crate::commands) legacy_duration_samples: usize,
    pub(in crate::commands) wall: Vec<u64>,
    pub(in crate::commands) cpu: Vec<u64>,
    pub(in crate::commands) prepare: Vec<u64>,
    pub(in crate::commands) wait: Vec<u64>,
    pub(in crate::commands) admission: Vec<u64>,
}

impl ComparableGroupAccumulator {
    pub(in crate::commands) fn record(
        &mut self,
        failed: bool,
        timed_out: bool,
        duration_ms: Option<u64>,
        timing: &VerificationTiming,
    ) {
        self.runs += 1;
        self.failed_runs += usize::from(failed);
        self.timed_out_runs += usize::from(timed_out);
        match timing.run_ms {
            Some(ms) => self.wall.push(ms),
            None if duration_ms.is_some() => self.legacy_duration_samples += 1,
            None => {}
        }
        if let Some(cpu_ms) = crate::gate_work::observed_tree_cpu_ms(timing) {
            self.cpu.push(cpu_ms);
        }
        if let Some(prep_ms) = timing.prepare_ms {
            self.prepare.push(prep_ms);
        }
        if let Some(wait_ms) = timing.wait_ms {
            self.wait.push(wait_ms);
        }
        if let Some(adm_ms) = timing.admission_ms {
            self.admission.push(adm_ms);
        }
    }

    pub(in crate::commands) fn finish(
        self,
        key: ComparableGateKey,
        matches_current_declaration: bool,
    ) -> ComparableGateGroup {
        let runs = self.runs;
        ComparableGateGroup {
            key,
            matches_current_declaration,
            runs,
            failed_runs: self.failed_runs,
            timed_out_runs: self.timed_out_runs,
            legacy_duration_samples: self.legacy_duration_samples,
            wall: MetricDistribution::from_values(self.wall, runs),
            cpu: MetricDistribution::from_values(self.cpu, runs),
            prepare: MetricDistribution::from_values(self.prepare, runs),
            wait: MetricDistribution::from_values(self.wait, runs),
            admission: MetricDistribution::from_values(self.admission, runs),
        }
    }
}

/// Overall wall and CPU coverage across one gate's executed runs in the
/// reporting period, alongside explicit excluded event counts.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub(in crate::commands) struct GateCoverage {
    pub(in crate::commands) runs: usize,
    pub(in crate::commands) legacy_duration_samples: usize,
    pub(in crate::commands) wall: MetricDistribution,
    pub(in crate::commands) cpu: MetricDistribution,
    pub(in crate::commands) excluded: ExcludedCounts,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verification_timing::{LandingStageTimings, StageSpan, VerificationStageTimings};

    /// Claim: `lower_median` and `nearest_rank_p90` compute exact lower-middle
    /// medians and `ceil(0.9 * n)` 1-indexed nearest-rank p90 on small known
    /// distributions (`n = 0, 1, 2, 4, 10, 11`).
    /// Rejects upper-middle median, interpolated quantiles, or off-by-one ranks.
    #[test]
    fn exact_lower_median_and_nearest_rank_p90_on_known_distributions() {
        assert_eq!(lower_median(&[]), None);
        assert_eq!(nearest_rank_p90(&[]), None);

        // n = 1
        let d1 = MetricDistribution::from_values(vec![42], 1);
        assert_eq!(d1.median_ms, Some(42));
        assert_eq!(d1.p90_ms, Some(42));
        assert_eq!(d1.worst_ms, Some(42));
        assert!(!d1.uncertain);

        // n = 2: lower median is v[0]=10, p90 is ceil(1.8)=2 -> v[1]=20
        let d2 = MetricDistribution::from_values(vec![20, 10], 2);
        assert_eq!(d2.median_ms, Some(10));
        assert_eq!(d2.p90_ms, Some(20));
        assert_eq!(d2.worst_ms, Some(20));

        // n = 4: lower median is (4-1)/2 = 1 -> v[1]=20; p90 is ceil(3.6)=4 -> v[3]=40
        let d4 = MetricDistribution::from_values(vec![40, 10, 30, 20], 4);
        assert_eq!(d4.median_ms, Some(20));
        assert_eq!(d4.p90_ms, Some(40));
        assert_eq!(d4.worst_ms, Some(40));

        // n = 10: [10..=100] -> lower median v[4]=50; p90 ceil(9.0)=9 -> v[8]=90
        let d10 =
            MetricDistribution::from_values(vec![100, 90, 80, 70, 60, 50, 40, 30, 20, 10], 10);
        assert_eq!(d10.median_ms, Some(50));
        assert_eq!(d10.p90_ms, Some(90));
        assert_eq!(d10.worst_ms, Some(100));
        assert_eq!(d10.determined_median_ms, Some(50));
        assert_eq!(d10.determined_p90_ms, Some(90));

        // n = 11: [10..=110] -> lower median v[5]=60; p90 ceil(9.9)=10 -> v[9]=100
        let d11 =
            MetricDistribution::from_values(vec![10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110], 11);
        assert_eq!(d11.median_ms, Some(60));
        assert_eq!(d11.p90_ms, Some(100));
    }

    /// Claim: incomplete samples never impute `0 ms`, report explicit `unknown`
    /// and `coverage`, set `uncertain = true`, and omit `determined_*` when
    /// unknown values could shift the population rank.
    #[test]
    fn incomplete_samples_surface_uncertainty_without_zero_imputation() {
        // 3 observed [100, 200, 300], 2 unknown -> population 5
        let dist = MetricDistribution::from_values(vec![300, 100, 200], 5);
        assert_eq!(dist.population, 5);
        assert_eq!(dist.samples, 3);
        assert_eq!(dist.unknown, 2);
        assert_eq!(dist.coverage, Some(0.6));
        assert!(dist.uncertain);
        // Observed median is 200 (never shifted to 100 by imputing two 0s).
        assert_eq!(dist.median_ms, Some(200));
        assert_eq!(dist.p90_ms, Some(300));
        assert_eq!(dist.determined_median_ms, None);
        assert_eq!(dist.determined_p90_ms, None);

        // All unknown -> no median/p90, coverage 0.0, uncertain true.
        let empty = MetricDistribution::from_values(vec![], 4);
        assert_eq!(empty.samples, 0);
        assert_eq!(empty.unknown, 4);
        assert_eq!(empty.coverage, Some(0.0));
        assert!(empty.uncertain);
        assert_eq!(empty.median_ms, None);
        assert_eq!(empty.p90_ms, None);
    }

    /// Claim: `StageDistributions::from_receipts` counts each deduplicated
    /// multi-member landing once, tracks `deduplicated_members` and legacy
    /// gaps, and separates cold vs warm-slot preparation and execution costs.
    #[test]
    fn stage_distributions_count_unique_landings_and_split_cold_vs_warm() {
        let now = Utc::now();
        let receipts = vec![
            StageReceipt {
                landing_attempt: Some("attempt-stack".into()),
                integrated_at: now,
                members: vec!["chg-1".into(), "chg-2".into(), "chg-3".into()],
                slot: None,
                gate_run_ms: Some(120),
                gate_prepare_ms: Some(400),
                stage_timings: Some(LandingStageTimings {
                    lock_wait: Some(StageSpan {
                        start_offset_ms: 0,
                        elapsed_ms: 15,
                    }),
                    verification: Some(VerificationStageTimings {
                        kind: Some(VerificationStageKind::Executed),
                        span: Some(StageSpan {
                            start_offset_ms: 15,
                            elapsed_ms: 520,
                        }),
                        admission_ms: Some(5),
                        prepare_ms: Some(400),
                        run_ms: Some(115),
                        executed_gates: Some(1),
                        reused_gates: Some(0),
                    }),
                    ref_update: Some(StageSpan {
                        start_offset_ms: 535,
                        elapsed_ms: 10,
                    }),
                    hooks: None,
                    push: None,
                }),
            },
            StageReceipt {
                landing_attempt: None,
                integrated_at: now - Duration::seconds(10),
                members: vec!["chg-warm".into()],
                slot: Some("slot-01".into()),
                gate_run_ms: Some(110),
                gate_prepare_ms: Some(25),
                stage_timings: Some(LandingStageTimings {
                    lock_wait: Some(StageSpan {
                        start_offset_ms: 0,
                        elapsed_ms: 5,
                    }),
                    verification: Some(VerificationStageTimings {
                        kind: Some(VerificationStageKind::Reused),
                        span: Some(StageSpan {
                            start_offset_ms: 5,
                            elapsed_ms: 30,
                        }),
                        admission_ms: Some(0),
                        prepare_ms: Some(25),
                        run_ms: Some(0),
                        executed_gates: Some(0),
                        reused_gates: Some(1),
                    }),
                    ref_update: Some(StageSpan {
                        start_offset_ms: 35,
                        elapsed_ms: 6,
                    }),
                    hooks: Some(StageSpan {
                        start_offset_ms: 41,
                        elapsed_ms: 18,
                    }),
                    push: None,
                }),
            },
            StageReceipt {
                landing_attempt: None,
                integrated_at: now - Duration::seconds(20),
                members: vec!["chg-legacy".into()],
                slot: None,
                gate_run_ms: None,
                gate_prepare_ms: None,
                stage_timings: None,
            },
        ];

        let dist = StageDistributions::from_receipts(&receipts, 2);
        assert_eq!(dist.unique_landings, 3);
        assert_eq!(dist.landed_changes, 5);
        assert_eq!(dist.deduplicated_members, 2);
        assert_eq!(dist.excluded_by_period, 2);
        assert_eq!(dist.legacy_without_stage_timings, 1);
        assert_eq!(dist.verification_kinds.executed, 1);
        assert_eq!(dist.verification_kinds.reused, 1);
        assert_eq!(dist.verification_kinds.unknown, 1);

        // lock_wait observed on 2 of 3 unique landings: [5, 15] -> lower median 5, p90 15
        assert_eq!(dist.lock_wait.samples, 2);
        assert_eq!(dist.lock_wait.unknown, 1);
        assert!(dist.lock_wait.uncertain);
        assert_eq!(dist.lock_wait.median_ms, Some(5));
        assert_eq!(dist.lock_wait.p90_ms, Some(15));

        // hooks observed on 1 of 3; push observed on 0 of 3
        assert_eq!(dist.hooks.samples, 1);
        assert_eq!(dist.hooks.unknown, 2);
        assert_eq!(dist.hooks.median_ms, Some(18));
        assert_eq!(dist.push.samples, 0);
        assert_eq!(dist.push.unknown, 3);
        assert_eq!(dist.push.median_ms, None);

        // Cold vs warm separation: cold has 2 landings (1 measured prepare 400, 1 legacy unknown);
        // warm has 1 landing (prepare 25, run 0).
        assert_eq!(dist.cold_vs_warm.cold.landings, 2);
        assert_eq!(dist.cold_vs_warm.cold.verification_prepare.samples, 1);
        assert_eq!(dist.cold_vs_warm.cold.verification_prepare.unknown, 1);
        assert_eq!(
            dist.cold_vs_warm.cold.verification_prepare.median_ms,
            Some(400)
        );
        assert_eq!(dist.cold_vs_warm.warm.landings, 1);
        assert_eq!(dist.cold_vs_warm.warm.verification_prepare.samples, 1);
        assert_eq!(
            dist.cold_vs_warm.warm.verification_prepare.median_ms,
            Some(25)
        );
        assert_eq!(dist.cold_vs_warm.warm.verification_run.median_ms, Some(0));
    }

    #[test]
    fn parse_period_since_accepts_durations_and_timestamps() {
        let now = DateTime::parse_from_rfc3339("2026-12-13T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(
            parse_period_since("7d", now).unwrap(),
            now - Duration::days(7)
        );
        assert_eq!(
            parse_period_since("24h", now).unwrap(),
            now - Duration::hours(24)
        );
        assert_eq!(
            parse_period_since("30m", now).unwrap(),
            now - Duration::minutes(30)
        );
        assert_eq!(
            parse_period_since("2026-12-01", now).unwrap(),
            DateTime::parse_from_rfc3339("2026-12-01T00:00:00Z")
                .unwrap()
                .with_timezone(&Utc)
        );
        assert!(parse_period_since("0d", now).is_err());
        assert!(parse_period_since("nonsense", now).is_err());
    }
}
