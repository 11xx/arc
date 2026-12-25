use super::*;

#[derive(Default)]
pub(super) struct ReviewMetricsAccum {
    pre_integration: usize,
    audits: usize,
    approved: usize,
    changes_requested: usize,
    comment_only: usize,
    rounds_opened: usize,
    rounds_per_change: Vec<u64>,
    inline_findings: usize,
    standalone_findings: usize,
    blocking_findings: usize,
    severity: BTreeMap<&'static str, usize>,
    causes: BTreeMap<&'static str, usize>,
    resolved: usize,
    obsolete: usize,
    accepted_risk: usize,
    deferred: usize,
    disputed: usize,
    contested: usize,
    undisposed: usize,
    growth_n: usize,
    growth_unavailable: usize,
    growth_factors: Vec<f64>,
    growth_added_lines: Vec<i64>,
}

#[derive(Clone, Copy)]
pub(super) enum FindingDispositionBucket {
    Resolved,
    Obsolete,
    AcceptedRisk,
    Deferred,
    Disputed,
    Contested,
    Undisposed,
}

impl ReviewMetricsAccum {
    fn tally_verdict(&mut self, verdict: Verdict, causes: &[ReviewCause], is_audit: bool) {
        if is_audit {
            self.audits += 1;
        } else {
            self.pre_integration += 1;
        }
        match verdict {
            Verdict::Approved => self.approved += 1,
            Verdict::ChangesRequested => {
                self.changes_requested += 1;
                if causes.is_empty() {
                    *self.causes.entry("unspecified").or_default() += 1;
                } else {
                    for cause in causes {
                        *self.causes.entry(review_cause_name(*cause)).or_default() += 1;
                    }
                }
            }
            Verdict::CommentOnly => self.comment_only += 1,
        }
    }

    fn tally_finding(
        &mut self,
        inline: bool,
        blocking: bool,
        severity: Severity,
        disposition: FindingDispositionBucket,
    ) {
        if inline {
            self.inline_findings += 1;
        } else {
            self.standalone_findings += 1;
        }
        if blocking {
            self.blocking_findings += 1;
        }
        *self.severity.entry(severity_name(severity)).or_default() += 1;
        match disposition {
            FindingDispositionBucket::Resolved => self.resolved += 1,
            FindingDispositionBucket::Obsolete => self.obsolete += 1,
            FindingDispositionBucket::AcceptedRisk => self.accepted_risk += 1,
            FindingDispositionBucket::Deferred => self.deferred += 1,
            FindingDispositionBucket::Disputed => self.disputed += 1,
            FindingDispositionBucket::Contested => self.contested += 1,
            FindingDispositionBucket::Undisposed => self.undisposed += 1,
        }
    }

    fn tally_change_rounds(&mut self, distinct_cr_patchsets: usize) {
        if distinct_cr_patchsets > 0 {
            self.rounds_opened += distinct_cr_patchsets;
            self.rounds_per_change.push(distinct_cr_patchsets as u64);
        }
    }

    fn build_verdicts(&self) -> VerdictCounts {
        let total = self.approved + self.changes_requested + self.comment_only;
        VerdictCounts {
            total,
            pre_integration: self.pre_integration,
            audits: self.audits,
            approved: self.approved,
            changes_requested: self.changes_requested,
            comment_only: self.comment_only,
            changes_requested_rate: Rate::new(self.changes_requested, total),
        }
    }

    fn build_findings(&self, total_verdicts: usize) -> ReviewFindingsCounts {
        let total = self.inline_findings + self.standalone_findings;
        let inline_findings_per_verdict =
            (total_verdicts > 0).then(|| self.inline_findings as f64 / total_verdicts as f64);
        let attributed_findings_to_verdicts_ratio =
            (total_verdicts > 0).then(|| total as f64 / total_verdicts as f64);
        ReviewFindingsCounts {
            inline: self.inline_findings,
            standalone: self.standalone_findings,
            total,
            blocking: self.blocking_findings,
            by_severity: self.severity.clone(),
            verdict_causes: self.causes.clone(),
            inline_findings_per_verdict,
            attributed_findings_to_verdicts_ratio,
        }
    }

    fn build_dispositions(&self) -> ReviewDispositionCounts {
        let disposed =
            self.resolved + self.obsolete + self.accepted_risk + self.deferred + self.disputed;
        let pushback = self.obsolete + self.accepted_risk + self.disputed;
        ReviewDispositionCounts {
            resolved: self.resolved,
            obsolete: self.obsolete,
            accepted_risk: self.accepted_risk,
            deferred: self.deferred,
            disputed: self.disputed,
            contested: self.contested,
            undisposed: self.undisposed,
            still_open: self.undisposed + self.disputed + self.contested,
            recorded_pushback_share: Rate::new(pushback, disposed),
        }
    }

    fn build_rounds_percentiles(&self) -> Option<CountPercentiles> {
        if self.rounds_per_change.is_empty() {
            return None;
        }
        let mut sorted = self.rounds_per_change.clone();
        sorted.sort_unstable();
        Some(CountPercentiles {
            n: sorted.len(),
            median: nearest_rank(&sorted, 0.5),
            p90: nearest_rank(&sorted, 0.9),
        })
    }

    fn build_growth(&self) -> PostFirstCrGrowth {
        let (median_factor, p90_factor) = if self.growth_factors.is_empty() {
            (None, None)
        } else {
            let mut sorted = self.growth_factors.clone();
            sorted.sort_by(f64::total_cmp);
            (
                Some(nearest_rank_f64(&sorted, 0.5)),
                Some(nearest_rank_f64(&sorted, 0.9)),
            )
        };
        let (median_added_lines, p90_added_lines) = if self.growth_added_lines.is_empty() {
            (None, None)
        } else {
            let mut sorted = self.growth_added_lines.clone();
            sorted.sort_unstable();
            (
                Some(nearest_rank_i64(&sorted, 0.5)),
                Some(nearest_rank_i64(&sorted, 0.9)),
            )
        };
        PostFirstCrGrowth {
            n: self.growth_n,
            growth_unavailable: self.growth_unavailable,
            median_factor,
            p90_factor,
            median_added_lines,
            p90_added_lines,
        }
    }
}

pub(super) fn nearest_rank_f64(sorted: &[f64], quantile: f64) -> f64 {
    debug_assert!(!sorted.is_empty());
    let index = ((quantile * sorted.len() as f64).ceil() as usize)
        .saturating_sub(1)
        .min(sorted.len() - 1);
    sorted[index]
}

pub(super) fn nearest_rank_i64(sorted: &[i64], quantile: f64) -> i64 {
    debug_assert!(!sorted.is_empty());
    let index = ((quantile * sorted.len() as f64).ceil() as usize)
        .saturating_sub(1)
        .min(sorted.len() - 1);
    sorted[index]
}

pub(super) fn disposition_bucket_in_window(
    finding: Option<&crate::state::FindingState>,
    event_ts: &BTreeMap<&str, DateTime<Utc>>,
    window: &StatsWindow,
) -> FindingDispositionBucket {
    let Some(finding) = finding else {
        return FindingDispositionBucket::Undisposed;
    };
    let pick_tips = |entries: &[crate::state::DispositionEntry]| -> Vec<DispositionStatus> {
        let filtered: Vec<&crate::state::DispositionEntry> = entries
            .iter()
            .filter(|entry| {
                entry.gating_eligible
                    && event_ts
                        .get(entry.event_id.as_str())
                        .is_some_and(|ts| window.contains(*ts))
            })
            .collect();
        if filtered.is_empty() {
            return Vec::new();
        }
        let superseded: BTreeSet<&str> = filtered
            .iter()
            .flat_map(|entry| entry.supersedes.iter().map(String::as_str))
            .collect();
        let has_relations = filtered.iter().any(|entry| !entry.supersedes.is_empty());
        if !has_relations {
            return filtered
                .last()
                .map(|entry| entry.status)
                .into_iter()
                .collect();
        }
        filtered
            .into_iter()
            .filter(|entry| !superseded.contains(entry.event_id.as_str()))
            .map(|entry| entry.status)
            .collect()
    };
    let tips = {
        let after = pick_tips(&finding.after_integration);
        if after.is_empty() {
            pick_tips(&finding.dispositions)
        } else {
            after
        }
    };
    match tips.as_slice() {
        [] => FindingDispositionBucket::Undisposed,
        [DispositionStatus::Resolved] => FindingDispositionBucket::Resolved,
        [DispositionStatus::Obsolete] => FindingDispositionBucket::Obsolete,
        [DispositionStatus::AcceptedRisk] => FindingDispositionBucket::AcceptedRisk,
        [DispositionStatus::Deferred] => FindingDispositionBucket::Deferred,
        [DispositionStatus::Disputed] => FindingDispositionBucket::Disputed,
        _ => FindingDispositionBucket::Contested,
    }
}

pub(super) fn summarize_reviews(
    changes: &[(String, ChangeState, Vec<Event>)],
    window: &StatsWindow,
) -> (Vec<ReviewPairStats>, Vec<ReviewerSubtotalStats>) {
    let mut pair_rows: BTreeMap<(IdentityKey, IdentityKey), ReviewMetricsAccum> = BTreeMap::new();
    let mut reviewer_rows: BTreeMap<IdentityKey, ReviewMetricsAccum> = BTreeMap::new();

    for (_, state, events) in changes {
        let event_ts: BTreeMap<&str, DateTime<Utc>> = events
            .iter()
            .map(|event| (event.event_id.as_str(), event.created_at))
            .collect();

        // Chronological author attribution across all patchsets of the change.
        let mut patchset_subjects: BTreeMap<&str, Vec<IdentityKey>> = BTreeMap::new();
        let mut author_history = ChangeAuthorHistory::default();
        for event in events {
            if let Payload::PatchsetAdded { patchset_id, .. } = &event.payload {
                let identities =
                    patchset_identities(event, state, &mut author_history, patchset_id);
                patchset_subjects.insert(patchset_id.as_str(), identities);
            }
        }
        let default_authors: Vec<IdentityKey> = state
            .latest_patchset()
            .and_then(|ps| patchset_subjects.get(ps.id.as_str()))
            .cloned()
            .unwrap_or_else(|| vec![IdentityKey::unattributed()]);
        let shipped_authors: Vec<IdentityKey> = state
            .closure
            .as_ref()
            .and_then(|closure| closure.source_patchset_id.as_deref())
            .and_then(|ps_id| patchset_subjects.get(ps_id))
            .cloned()
            .unwrap_or_else(|| default_authors.clone());
        let authors_for_revision = |revision: &str| -> Vec<IdentityKey> {
            state
                .patchsets
                .iter()
                .rev()
                .find(|ps| ps.head == revision)
                .and_then(|ps| patchset_subjects.get(ps.id.as_str()))
                .cloned()
                .unwrap_or_else(|| shipped_authors.clone())
        };

        // 1. Event-level verdicts, inline findings, and standalone findings
        //    (filtered by each event's own timestamp).
        for event in events {
            if !window.contains(event.created_at) {
                continue;
            }
            match &event.payload {
                Payload::VerdictRecorded {
                    patchset_id,
                    verdict,
                    causes,
                    findings,
                    ..
                } => {
                    let reviewer = event_identity(event);
                    let authors = patchset_subjects
                        .get(patchset_id.as_str())
                        .cloned()
                        .unwrap_or_else(|| vec![IdentityKey::unattributed()]);
                    let sub = reviewer_rows.entry(reviewer.clone()).or_default();
                    sub.tally_verdict(*verdict, causes, false);
                    for inline in findings {
                        let disp = disposition_bucket_in_window(
                            state.findings.get(&inline.finding_id),
                            &event_ts,
                            window,
                        );
                        sub.tally_finding(true, inline.blocking, inline.severity, disp);
                    }
                    for author in authors {
                        let pair = pair_rows.entry((reviewer.clone(), author)).or_default();
                        pair.tally_verdict(*verdict, causes, false);
                        for inline in findings {
                            let disp = disposition_bucket_in_window(
                                state.findings.get(&inline.finding_id),
                                &event_ts,
                                window,
                            );
                            pair.tally_finding(true, inline.blocking, inline.severity, disp);
                        }
                    }
                }
                Payload::AuditVerdictRecorded {
                    revision,
                    verdict,
                    findings,
                    ..
                } => {
                    let reviewer = event_identity(event);
                    let authors = authors_for_revision(revision);
                    let sub = reviewer_rows.entry(reviewer.clone()).or_default();
                    sub.tally_verdict(*verdict, &[], true);
                    for inline in findings {
                        let disp = disposition_bucket_in_window(
                            state.audit_findings.get(&inline.finding_id),
                            &event_ts,
                            window,
                        );
                        sub.tally_finding(true, inline.blocking, inline.severity, disp);
                    }
                    for author in authors {
                        let pair = pair_rows.entry((reviewer.clone(), author)).or_default();
                        pair.tally_verdict(*verdict, &[], true);
                        for inline in findings {
                            let disp = disposition_bucket_in_window(
                                state.audit_findings.get(&inline.finding_id),
                                &event_ts,
                                window,
                            );
                            pair.tally_finding(true, inline.blocking, inline.severity, disp);
                        }
                    }
                }
                Payload::FindingAdded {
                    finding_id,
                    blocking,
                    severity,
                    patchset_id,
                    ..
                } => {
                    // Standalone findings have no verdict link and credit their
                    // own event actor (never heuristically joined to a verdict).
                    let subject = event_identity(event);
                    let authors = patchset_id
                        .as_deref()
                        .and_then(|id| patchset_subjects.get(id))
                        .cloned()
                        .unwrap_or_else(|| default_authors.clone());
                    let disp = disposition_bucket_in_window(
                        state.findings.get(finding_id),
                        &event_ts,
                        window,
                    );
                    reviewer_rows
                        .entry(subject.clone())
                        .or_default()
                        .tally_finding(false, *blocking, *severity, disp);
                    for author in authors {
                        pair_rows
                            .entry((subject.clone(), author))
                            .or_default()
                            .tally_finding(false, *blocking, *severity, disp);
                    }
                }
                Payload::AuditFindingAdded {
                    finding_id,
                    blocking,
                    severity,
                    ..
                } => {
                    let subject = event_identity(event);
                    let disp = disposition_bucket_in_window(
                        state.audit_findings.get(finding_id),
                        &event_ts,
                        window,
                    );
                    reviewer_rows
                        .entry(subject.clone())
                        .or_default()
                        .tally_finding(false, *blocking, *severity, disp);
                    for author in &shipped_authors {
                        pair_rows
                            .entry((subject.clone(), author.clone()))
                            .or_default()
                            .tally_finding(false, *blocking, *severity, disp);
                    }
                }
                _ => {}
            }
        }

        // 2. Change-level rounds opened and post-first-CR growth, filtered by
        //    the change's earliest eligible `changes-requested` verdict time.
        let first_cr_event = events.iter().find(|event| {
            matches!(
                &event.payload,
                Payload::VerdictRecorded {
                    verdict: Verdict::ChangesRequested,
                    ..
                }
            ) && state.review_eligible(&event.event_id, &event.repository_id)
        });
        if let Some(first_cr) = first_cr_event.filter(|event| window.contains(event.created_at)) {
            let mut reviewer_cr_ps: BTreeMap<IdentityKey, BTreeSet<&str>> = BTreeMap::new();
            let mut pair_cr_ps: BTreeMap<(IdentityKey, IdentityKey), BTreeSet<&str>> =
                BTreeMap::new();
            for event in events {
                if let Payload::VerdictRecorded {
                    patchset_id,
                    verdict: Verdict::ChangesRequested,
                    ..
                } = &event.payload
                {
                    if !state.review_eligible(&event.event_id, &event.repository_id) {
                        continue;
                    }
                    let reviewer = event_identity(event);
                    reviewer_cr_ps
                        .entry(reviewer.clone())
                        .or_default()
                        .insert(patchset_id.as_str());
                    let authors = patchset_subjects
                        .get(patchset_id.as_str())
                        .cloned()
                        .unwrap_or_else(|| vec![IdentityKey::unattributed()]);
                    for author in authors {
                        pair_cr_ps
                            .entry((reviewer.clone(), author))
                            .or_default()
                            .insert(patchset_id.as_str());
                    }
                }
            }
            for (reviewer, ps_set) in reviewer_cr_ps {
                reviewer_rows
                    .entry(reviewer)
                    .or_default()
                    .tally_change_rounds(ps_set.len());
            }
            for (pair_key, ps_set) in pair_cr_ps {
                pair_rows
                    .entry(pair_key)
                    .or_default()
                    .tally_change_rounds(ps_set.len());
            }

            // Post-first-CR growth: strictly `FootprintLookup::RecordedOnly`
            // (zero Git forks); legacy changes without recorded footprints
            // count in `growth_unavailable`.
            if let Payload::VerdictRecorded { patchset_id, .. } = &first_cr.payload {
                let first_reviewer = event_identity(first_cr);
                let first_authors = patchset_subjects
                    .get(patchset_id.as_str())
                    .cloned()
                    .unwrap_or_else(|| vec![IdentityKey::unattributed()]);
                let lookup = crate::scope_drift::FootprintLookup::RecordedOnly;
                let base_fp = state
                    .patchsets
                    .iter()
                    .find(|ps| ps.id == *patchset_id)
                    .and_then(|ps| crate::scope_drift::resolve_footprint(ps, lookup));
                let latest_fp = state
                    .latest_patchset()
                    .and_then(|ps| crate::scope_drift::resolve_footprint(ps, lookup));
                for author in first_authors {
                    let pair = pair_rows
                        .entry((first_reviewer.clone(), author))
                        .or_default();
                    match (base_fp.as_ref(), latest_fp.as_ref()) {
                        (Some(base), Some(latest)) => {
                            let base_lines = base.total_lines();
                            let latest_lines = latest.total_lines();
                            let added = (latest_lines as i128 - base_lines as i128)
                                .clamp(i64::MIN as i128, i64::MAX as i128)
                                as i64;
                            pair.growth_n += 1;
                            pair.growth_added_lines.push(added);
                            if base_lines > 0 {
                                pair.growth_factors
                                    .push(latest_lines as f64 / base_lines as f64);
                            }
                        }
                        _ => {
                            pair.growth_unavailable += 1;
                        }
                    }
                }
            }
        }
    }

    let mut pairs: Vec<ReviewPairStats> = pair_rows
        .into_iter()
        .map(|((reviewer, author), acc)| {
            let verdicts = acc.build_verdicts();
            let findings = acc.build_findings(verdicts.total);
            let dispositions = acc.build_dispositions();
            let rounds_per_change = acc.build_rounds_percentiles();
            let post_first_cr_growth = acc.build_growth();
            ReviewPairStats {
                reviewer: reviewer.identity,
                reviewer_kind: reviewer.kind.as_str(),
                author: author.identity,
                author_kind: author.kind.as_str(),
                verdicts,
                rounds_opened: acc.rounds_opened,
                changes_with_cr: acc.rounds_per_change.len(),
                rounds_per_change,
                findings,
                dispositions,
                post_first_cr_growth,
            }
        })
        .collect();
    // Strict lexical ordering by `(reviewer, author)`: never sort by a metric.
    pairs.sort_by(|a, b| (&a.reviewer, &a.author).cmp(&(&b.reviewer, &b.author)));

    let mut reviewers: Vec<ReviewerSubtotalStats> = reviewer_rows
        .into_iter()
        .map(|(reviewer, acc)| {
            let verdicts = acc.build_verdicts();
            let findings = acc.build_findings(verdicts.total);
            let dispositions = acc.build_dispositions();
            let rounds_per_change = acc.build_rounds_percentiles();
            ReviewerSubtotalStats {
                reviewer: reviewer.identity,
                reviewer_kind: reviewer.kind.as_str(),
                verdicts,
                rounds_opened: acc.rounds_opened,
                changes_with_cr: acc.rounds_per_change.len(),
                rounds_per_change,
                findings,
                dispositions,
            }
        })
        .collect();
    reviewers.sort_by(|a, b| a.reviewer.cmp(&b.reviewer));

    (pairs, reviewers)
}

pub(super) fn format_growth(g: &PostFirstCrGrowth) -> String {
    let core = match (g.median_factor, g.p90_factor, g.median_added_lines) {
        (Some(med), Some(p90), Some(add)) => {
            format!("{med:.2}x/{p90:.2}x ({add:+}L, n={})", g.n)
        }
        (_, _, Some(add)) => format!("n/a ({add:+}L, n={})", g.n),
        _ => format!("n/a (n={})", g.n),
    };
    if g.growth_unavailable > 0 {
        format!("{core}, unavail={}", g.growth_unavailable)
    } else {
        core
    }
}

pub(super) fn reviews_stats(
    store: &Store,
    change_ids: &[String],
    json: bool,
    window: &StatsWindow,
) -> Result<()> {
    let read = store.read()?;
    read.rewrites()?;
    let mut loaded = Vec::with_capacity(change_ids.len());
    for change_id in change_ids {
        let events = read.events(change_id)?;
        let mut state = read.project(&events)?;
        crate::replica::localize_change(&store.repository_id, &events, &mut state);
        loaded.push((change_id.clone(), state, events));
    }

    let (pairs, reviewers) = summarize_reviews(&loaded, window);
    let window_echo = window.echo("event-timestamp", "first-eligible-cr-timestamp");

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&ReviewsOutput {
                schema: REVIEWS_SCHEMA,
                note: REVIEWS_HONESTY_NOTE,
                window: window_echo,
                pairs,
                reviewers,
            })?
        );
        return Ok(());
    }

    if window.is_active() {
        let since = window
            .since
            .map(|t| t.to_rfc3339())
            .unwrap_or_else(|| "start".into());
        let until = window
            .until
            .map(|t| t.to_rfc3339())
            .unwrap_or_else(|| "now".into());
        println!(
            "window: {since} .. {until} (events: event-timestamp; change rounds/growth: first-eligible-cr-timestamp)"
        );
    }
    println!("Reviewers (lexical order; subtotals omit pair-level growth):");
    println!(
        "{:<34} {:>5} {:>16} {:>6} {:>11} {:>4} {:>16} {:>4} {:>4}",
        "reviewer", "verd", "cr-rate", "rounds", "find(i+s)", "blk", "pushback", "def", "open"
    );
    for row in &reviewers {
        println!(
            "{:<34} {:>5} {:>16} {:>6} {:>11} {:>4} {:>16} {:>4} {:>4}",
            truncate(&row.reviewer, 34),
            row.verdicts.total,
            format_rate(&row.verdicts.changes_requested_rate),
            row.rounds_opened,
            format!("{}+{}", row.findings.inline, row.findings.standalone),
            row.findings.blocking,
            format_rate(&row.dispositions.recorded_pushback_share),
            row.dispositions.deferred,
            row.dispositions.still_open,
        );
    }

    println!("\nPairs (reviewer × author, lexical order):");
    println!(
        "{:<30} {:<30} {:>5} {:>16} {:>6} {:>9} {:>16} {:>4} post-cr-growth(med/p90)",
        "reviewer", "author", "verd", "cr-rate", "rounds", "find(i+s)", "pushback", "def",
    );
    for row in &pairs {
        println!(
            "{:<30} {:<30} {:>5} {:>16} {:>6} {:>9} {:>16} {:>4} {}",
            truncate(&row.reviewer, 30),
            truncate(&row.author, 30),
            row.verdicts.total,
            format_rate(&row.verdicts.changes_requested_rate),
            row.rounds_opened,
            format!("{}+{}", row.findings.inline, row.findings.standalone),
            format_rate(&row.dispositions.recorded_pushback_share),
            row.dispositions.deferred,
            format_growth(&row.post_first_cr_growth),
        );
    }
    println!("\nNote: {REVIEWS_HONESTY_NOTE}");
    Ok(())
}
