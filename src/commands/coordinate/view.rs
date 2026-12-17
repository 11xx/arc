use super::{Claim, Coordination, RunOutcome, RunSubject, TrackRole};
use crate::model::Closure;
use std::collections::{BTreeMap, BTreeSet};

fn show_claim(claim: &Claim) {
    let status = if claim.expired {
        "expired"
    } else if claim.stale {
        "stale"
    } else {
        "active"
    };
    println!(
        "    claim {}  {} via {} {}  {}  {}  ttl={}s expires={}",
        claim.claim_id,
        claim.owner.actor,
        claim.owner.harness,
        claim.owner.session,
        claim.stage,
        status,
        claim.ttl_seconds,
        claim.expires_at
    );
}

pub(super) fn print_report(report: &Coordination, all: bool) {
    let active_only = report.scope.kind == "series" && !all;
    let delegates_by_change: BTreeMap<(&str, &str), &[crate::t3_advisory::ActiveT3Delegate]> =
        report
            .changes
            .iter()
            .filter(|c| !c.t3_delegates.is_empty())
            .map(|c| {
                (
                    (c.repository_id.as_str(), c.change_id.as_str()),
                    c.t3_delegates.as_slice(),
                )
            })
            .collect();
    println!(
        "{} {}  observed {}  (non-atomic, process liveness unknown)",
        report.scope.kind, report.scope.reference, report.observed_at
    );
    for wave in &report.milestone_waves {
        println!(
            "  milestone wave {}  gated={}",
            wave.id, wave.effective_gated
        );
        if let Some(question) = &wave.after_question {
            println!(
                "    after {}:{} answered={}",
                question.file,
                question.question,
                wave.question_answered.unwrap_or(false)
            );
        }
    }
    for track in &report.series {
        println!(
            "series {}::{}  {}",
            track.project_slug.as_deref().unwrap_or("local"),
            track.file,
            track.role.map_or("", TrackRole::as_str)
        );
        if let Some(reason) = &track.unavailable {
            println!("  unknown  {reason}");
        }
        for wave in &track.waves {
            println!("  series wave {}  gated={}", wave.id, wave.gated);
        }
        for item in &track.items {
            println!(
                "  {}  {}  series={} effective={}  {}",
                item.id, item.stage, item.series_readiness, item.readiness, item.title
            );
            if let Some(wave) = &item.wave {
                println!("    wave {wave}");
            }
            if let Some(id) = &item.change {
                println!(
                    "    change {}::{id}",
                    item.repository_id
                        .as_deref()
                        .or(item.project_slug.as_deref())
                        .unwrap_or("unknown")
                );
                if let Some(repo_id) = item.repository_id.as_deref() {
                    if let Some(delegates) = delegates_by_change.get(&(repo_id, id.as_str())) {
                        for delegate in *delegates {
                            println!(
                                "    t3 delegate (advisory, t3-projection): {} [{}]",
                                delegate.compact_label(),
                                delegate.matched_by
                            );
                        }
                    }
                }
            }
            if let Some(source) = &item.source {
                println!(
                    "    source {}::{}  {}",
                    source.project_slug.as_deref().unwrap_or("here"),
                    source.file,
                    source.status
                );
            }
            for dep in &item.depends_on {
                println!("    depends on {dep}");
            }
            if let Some(wait) = &item.waiting {
                println!("    waiting on {}:{}", wait.file, wait.question);
            }
            for part in &item.split_into {
                println!("    split into {part}");
            }
            if let Some(from) = &item.transferred_from {
                println!("    transferred from {from}");
            }
            if let Some(to) = &item.transferred_to {
                println!("    transferred to {to}");
            }
            for blocker in &item.series_blockers {
                println!("    series {}  {}", blocker.kind, blocker.display_short());
            }
            for barrier in &item.milestone_barriers {
                println!("    milestone barrier  {}", barrier.display_short());
            }
        }
    }
    for project in &report.projects {
        println!(
            "journal {}  repository {}",
            project.journal_dir.display(),
            project.repository_id.as_deref().unwrap_or("unavailable")
        );
        if let Some(revision) = &project.journal_revision {
            println!("  journal revision {revision}");
        }
        for (file, claims) in &project.artifact_claims {
            if !claims.is_empty() {
                println!("  {file}");
            }
            for claim in claims {
                show_claim(claim);
            }
        }
        for lane in &project.lanes {
            println!(
                "  lane {}  {}  {}  {}  ttl={}s expires={}",
                lane.topic, lane.item, lane.owner, lane.state, lane.ttl_seconds, lane.expires_at
            );
        }
    }
    let mut collapsed_changes: BTreeSet<(&str, &str)> = BTreeSet::new();
    let mut collapsed_integrated = 0usize;
    let mut collapsed_other = 0usize;
    for change in &report.changes {
        if active_only {
            if let Some(closure) = &change.closure {
                collapsed_changes
                    .insert((change.repository_id.as_str(), change.change_id.as_str()));
                if *closure == Closure::Integrated {
                    collapsed_integrated += 1;
                } else {
                    collapsed_other += 1;
                }
                continue;
            }
        }
        println!(
            "change {}::{}  {}  base={}",
            change.repository_id, change.change_id, change.branch, change.base
        );
        if let Some(closure) = &change.closure {
            println!("  closure {closure:?}");
        }
        if let Some(path) = &change.worktree {
            println!("  worktree {path}");
        }
        if let Some(head) = &change.head {
            println!("  head {head}");
        }
        if let Some(revision) = &change.integrated_revision {
            println!("  integrated as {revision}");
        }
        if let Some(owner) = &change.assigned_to {
            println!("  assigned to {owner}");
        }
        if let Some(claim) = &change.claim {
            show_claim(claim);
        }
        for dep in &change.blocked_by {
            println!("  blocked by {dep}");
        }
        for peer in &change.lands_with {
            println!("  lands with {peer}");
        }
        for peer in &change.cross_repo_lands_with {
            println!(
                "  lands with {}::{}",
                peer.partner_repository_id, peer.partner_change_id
            );
        }
        for delegate in &change.t3_delegates {
            println!(
                "  t3 delegate (advisory, t3-projection): {} [{}]",
                delegate.compact_label(),
                delegate.matched_by
            );
        }
    }
    match (collapsed_integrated, collapsed_other) {
        (0, 0) => {}
        (integrated, 0) => println!("{integrated} integrated — pass --all to show"),
        (0, closed) => println!("{closed} closed — pass --all to show"),
        (integrated, closed) => {
            println!("{integrated} integrated, {closed} closed — pass --all to show")
        }
    }
    for span in &report.dispatches {
        if active_only
            && span.outcome.is_some()
            && matches!(
                &span.subject,
                Some(RunSubject::Change { id })
                    if collapsed_changes.contains(&(span.repository_id.as_str(), id.as_str()))
            )
        {
            continue;
        }
        println!(
            "dispatch {}::{}  {}  round {}  {}  {}",
            span.repository_id,
            span.dispatch_event_id,
            span.subject
                .as_ref()
                .map_or_else(|| "unattributed".into(), RunSubject::label),
            span.round.map_or_else(|| "?".into(), |n| n.to_string()),
            span.assignment,
            span.outcome.map_or("no recorded end", RunOutcome::as_str)
        );
        println!(
            "  {}  caller {} via {} {}  route={} worktree={}",
            span.dispatched_at,
            span.caller.actor,
            span.caller.harness.as_deref().unwrap_or("?"),
            span.caller.session.as_deref().unwrap_or("?"),
            span.route,
            span.worktree
        );
        for correction in &span.operator_corrections {
            println!("  {}", correction.summary());
        }
        if let Some(actor) = &span.caller.on_behalf_of {
            println!("  on behalf of {actor}");
        }
        if let Some(brief) = &span.brief_event_id {
            println!("  brief {brief}");
        }
        if let Some(digest) = &span.journal_digest {
            println!("  digest {digest}");
        }
        if let Some(lineage) = &span.journal_lineage {
            println!("  lineage {}", lineage.join(" -> "));
        }
        for binding in &span.bindings {
            println!(
                "  binding {}  {} {}  role={}  {}",
                binding.event_id,
                binding.executor_harness,
                binding.executor_session,
                binding.role,
                binding.bound_at
            );
            if let Some(parent) = &binding.parent_session {
                println!("    parent {parent}");
            }
            if let Some(origin) = &binding.forked_from {
                println!("    forked from {origin}");
            }
            if let Some(handle) = &binding.handle {
                println!("    handle {handle}");
            }
        }
        if let (Some(end), Some(at)) = (&span.ending_event_id, span.ended_at) {
            println!("  ending {end}  {at}");
        }
        if let Some(head) = &span.reviewed_head {
            println!("  reviewed head {head}");
        }
    }
    for thread in &report.t3_delegates {
        println!(
            "t3 delegates (advisory, {}): {} running on thread {} — {}",
            thread.basis, thread.running_count, thread.thread_id, thread.drill_down_command
        );
        for delegate in &thread.unmatched {
            println!("  {} [unmatched]", delegate.compact_label());
        }
    }
    for gap in &report.unknown {
        println!("unknown {}  {}", gap.subject, gap.reason);
    }
}

pub(super) fn print_comparison(comparison: &super::Comparison, report: &Coordination) {
    use super::Source;
    println!("overlap  {} candidate pairs  {} reasons  {} undeclared  (live use and compatibility unknown)", comparison.candidate_pairs, comparison.pairs.len(),comparison.undeclared);
    for (i, row) in comparison.rows.iter().enumerate() {
        let label = match &row.source {
            Source::Lane {
                project,
                lane,
                opening,
            } => {
                let entry = &report.projects[*project].lanes[*lane];
                format!(
                    "lane {} {} {} opening {opening}",
                    entry.topic, entry.item, entry.owner
                )
            }
            Source::Dispatch { span, drift } => {
                format!(
                    "dispatch {} drift={drift}",
                    report.dispatches[*span].dispatch_event_id
                )
            }
            Source::Proposal { number } => format!("proposal {number}"),
            Source::Footprint {
                change,
                patchset,
                head,
                base,
                brief,
                current_brief,
                ..
            } => format!(
                "footprint {change} {} {}..{} brief={} current={}",
                patchset.as_deref().unwrap_or("?"),
                base.as_deref().unwrap_or("?"),
                head.as_deref().unwrap_or("?"),
                brief.as_deref().unwrap_or("?"),
                current_brief.as_deref().unwrap_or("?")
            ),
            Source::Gate { name } => format!("gate {name}"),
        };
        println!(
            "  [{i}] {}  {label}  {}",
            row.repository_id.as_deref().unwrap_or("?"),
            row.status
        );
        for (entry, access) in row.entries.iter().enumerate() {
            println!(
                "    [{i}.{entry}] {:?} {} {:?}",
                access.kind, access.name, access.mode
            );
        }
    }
    for pair in &comparison.pairs {
        let reference = |e: super::Evidence| {
            e.entry
                .map_or_else(|| e.row.to_string(), |i| format!("{}.{i}", e.row))
        };
        println!(
            "  {} [{}, {}]",
            pair.reason,
            reference(pair.left),
            reference(pair.right)
        );
    }
    for reading in &comparison.pressure {
        println!(
            "  {}  gate locks {}  pool {} capacity={}",
            reading.repository_id,
            reading.gate_locks,
            reading.pool.status,
            reading
                .pool
                .capacity
                .map_or_else(|| "?".to_owned(), |n| n.to_string())
        );
        for slot in &reading.pool.slots {
            println!(
                "    {} {} ({}) holder={} age={}s",
                slot.name,
                slot.phase,
                slot.reason,
                slot.holder_change.as_deref().unwrap_or("?"),
                slot.age_seconds
                    .map_or_else(|| "?".to_owned(), |n| n.to_string())
            );
        }
    }
    for timing in &comparison.history {
        let ms = |x: Option<u64>| x.map_or_else(|| "?".to_owned(), |n| n.to_string());
        println!(
            "  historical {}::{} {} {} {} admission={}ms wait={}ms prepare={}ms run={}ms",
            timing.repository_id,
            timing.change,
            timing.revision,
            timing.event,
            timing.gate,
            ms(timing.admission_ms),
            ms(timing.wait_ms),
            ms(timing.prepare_ms),
            ms(timing.run_ms)
        );
    }
}
