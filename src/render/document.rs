use super::*;

pub fn markdown(
    state: &ChangeState,
    report: &StatusReport,
    alternatives: &[ArcAlternative],
) -> String {
    let mut out = String::new();
    let w = &mut out;

    let _ = writeln!(w, "# {} (`{}`)", state.title, state.change_id);
    let _ = writeln!(w);
    let _ = writeln!(w, "- State: {}", report.state);
    if let Some(context) = &state.review_context {
        for (event, judgment) in &context.judgments {
            let _ = writeln!(
                w,
                "- Ladder read `{event}`: {}; basis {} ({}, version {})",
                judgment.kind,
                judgment.basis_time.to_rfc3339(),
                judgment.basis_source,
                judgment
                    .basis_version
                    .as_deref()
                    .unwrap_or("not-established")
            );
            for detail in judgment.details.iter().chain(&judgment.conservative_bounds) {
                let _ = writeln!(w, "  - {detail}");
            }
        }
    }

    for transition in &report.unfinished_provisional_integrations {
        let _ = writeln!(w, "- {}", transition.describe());
    }
    for row in &report.provisional_integrations {
        let _ = writeln!(w, "- Provisional integration `{}`: {}; recipient {:?}; source replica {}; local merge `{}` at `{}`; {}", row.event_id, row.disposition, row.recipient, row.source_replica, row.provisional_commit, row.staging_branch, row.reason.as_deref().unwrap_or("publication acceptance owed"));
    }
    let _ = writeln!(w, "- Profile: {}", state.profile);
    if state.iterating {
        let _ = writeln!(
            w,
            "- Iterating: integration is not the goal until this is cleared"
        );
    }
    let _ = writeln!(
        w,
        "- Branch: `{}` → `{}`",
        state.branch, state.target_branch
    );
    let _ = writeln!(w, "- Base: `{}`", state.base);
    if let Some(wt) = &state.worktree {
        let _ = writeln!(w, "- Worktree: `{wt}`");
    }
    if let Some(slot) = &state.slot {
        let _ = writeln!(
            w,
            "- Slot: {} of the pool at `{}` ({})",
            slot.slot,
            slot.root,
            if slot.held() { "leased" } else { "released" }
        );
    }
    if let Some(file) = &state.journal_ref {
        let digest = state
            .journal_ref_digest
            .as_deref()
            .map(|digest| format!(" ({digest})"))
            .unwrap_or_default();
        let _ = writeln!(w, "- Opened from: `{file}`{digest}");
    }
    for hold in state.holds.values() {
        let _ = writeln!(
            w,
            "- **Hold active** (`{}`, {}): {}",
            hold.hold_event_id, hold.held_by, hold.reason
        );
    }
    if let Some(attempt) = &report.pending_landing {
        let _ = writeln!(
            w,
            "- **Pending landing** `{attempt}`: finish it with `arc land --recover {attempt}`"
        );
    }
    if let Some(lands_with) = &report.lands_with {
        let mut entries: Vec<String> = lands_with
            .members
            .iter()
            .map(|member| {
                format!(
                    "{} (`{}`, {})",
                    member.slug, member.change_id, member.status
                )
            })
            .collect();
        for member in &lands_with.cross_repo_members {
            let detail = match &member.diagnostic {
                Some(diag) => format!("{}: {diag}", member.status),
                None => member.status.clone(),
            };
            entries.push(format!(
                "{}::{} ({detail})",
                member.partner_project, member.partner_change_id
            ));
        }
        let _ = writeln!(w, "- Lands with: {}", entries.join(", "));
    }
    if let Some(c) = &state.closure {
        // How an integration happened is the distinction the ledger exists to
        // hold; a human view that renders all three identically hides it from
        // the reader most likely to care.
        let how = match c.integration {
            Some(crate::state::IntegrationKind::Guarded) => " (guarded by arc)",
            Some(crate::state::IntegrationKind::Asserted) => " (asserted; arc did not guard it)",
            Some(crate::state::IntegrationKind::LegacyUnclassified) => {
                " (recorded before arc distinguished guarded from asserted)"
            }
            None => "",
        };
        let _ = writeln!(
            w,
            "- Closed: {:?}{}{how}",
            c.outcome,
            c.integrated_commit
                .as_deref()
                .map(|s| format!(" at `{s}`"))
                .unwrap_or_default()
        );
        if let (Some(branch), Some(before)) = (&c.target_branch, &c.target_before) {
            let _ = writeln!(
                w,
                "  - into `{branch}`, which stood at `{}`",
                &before[..before.len().min(8)]
            );
        }
        if let Some(landing) = &c.landing {
            let _ = writeln!(
                w,
                "  - via landing `{}` (completion `{}`); its own range starts at `{}`",
                landing.attempt,
                landing.completion_event_id,
                c.range_base().map(short_sha).unwrap_or_default()
            );
        }
        if !c.correspondence.is_empty() {
            let _ = writeln!(
                w,
                "  - asserted correspondence, source commit to landed commit:"
            );
            for pair in &c.correspondence {
                let _ = writeln!(
                    w,
                    "    - `{}` -> `{}`",
                    short_sha(&pair.source),
                    short_sha(&pair.landed)
                );
            }
        }
        if let Some(reference) = &c.external_reference {
            let _ = writeln!(w, "  - external outcome reference: `{reference}`");
        }
        if let Some(stages) = &c.stage_timings {
            let _ = writeln!(w, "  - landing stages: {}", format_stage_timings(stages));
        } else if c.outcome == crate::model::Closure::Integrated {
            let _ = writeln!(w, "  - landing stages: unrecorded");
        }
    }
    if !state.tags.is_empty() {
        let _ = writeln!(w, "- Tags: {}", state.tags.join(", "));
    }
    if let Some(assigned) = &state.assigned_to {
        let _ = writeln!(w, "- Assigned to: {assigned}");
    }
    let _ = writeln!(w, "- Priority: {}", state.priority);
    let _ = writeln!(
        w,
        "- Worktree state: head {}; uncommitted edits {}",
        match (
            report.comparison_patchset.as_deref(),
            report.head_matches_comparison_patchset,
        ) {
            (Some(id), matches)
                if report.closure.as_ref().is_some_and(|closure| {
                    closure.source_patchset_id.as_deref() == Some(id)
                }) =>
            {
                if matches {
                    format!("matches shipped patchset {id}")
                } else {
                    format!("differs from shipped patchset {id}")
                }
            }
            (None, _) => "has no recorded patchset".to_string(),
            (Some(id), true) => format!("matches newest patchset {id}"),
            (Some(_), false) => "has moved past newest patchset".to_string(),
        },
        match report.worktree_dirty {
            Some(true) => "present",
            Some(false) => "absent",
            None => "unknown",
        }
    );

    if let Some(line) = merged_tree_line(report) {
        let _ = writeln!(w, "- {line}");
    }
    if report.danger.range_note().is_some() {
        let _ = writeln!(
            w,
            "- Danger scope: {} ({})",
            if report.danger.dangerous {
                "dangerous"
            } else {
                "not dangerous"
            },
            report.danger.explain()
        );
    }
    let _ = writeln!(w, "- Next step: {}", next_step(report));
    if let Some(t3) = &report.t3_delegates {
        let _ = writeln!(
            w,
            "- Advisory ({}): {} running T3 delegate{} on thread `{}` (`authoritative: false`; see T3 Delegates below)",
            t3.basis,
            t3.running_count,
            if t3.running_count == 1 { "" } else { "s" },
            t3.thread_id
        );
    }

    if !report.blocker_status.blockers_ready.is_empty() {
        let _ = writeln!(w, "\n## Blocked by\n");
        for blocker in &report.blocker_status.blockers_ready {
            let _ = writeln!(
                w,
                "- {} (`{}`): {}{}{}",
                blocker.slug,
                blocker.change_id,
                blocker.status,
                if blocker.integrated { " ✓" } else { "" },
                blocker
                    .recovery
                    .as_deref()
                    .map(|recovery| format!(" — {recovery}"))
                    .unwrap_or_default()
            );
        }
    }

    if !alternatives.is_empty() {
        let _ = writeln!(w, "\n## Suggested alternatives (ready now)\n");
        for alternative in alternatives {
            let _ = writeln!(
                w,
                "- {} (`{}`): {}",
                alternative.slug, alternative.change_id, alternative.reason
            );
        }
    }

    if let Some(claim) = &report.claim {
        let _ = writeln!(w, "\n## Claim / Progress\n");
        let condition = if claim.expired {
            "EXPIRED"
        } else if claim.stale {
            "STALE"
        } else if claim.stage == "blocked-on" {
            "BLOCKED"
        } else {
            "active"
        };
        let _ = writeln!(
            w,
            "- Owner: {} via {}/{} — **{}**",
            claim.owner.actor, claim.owner.harness, claim.owner.session, condition
        );
        let _ = writeln!(
            w,
            "- Stage: `{}`{} — age {}s{}",
            claim.stage,
            claim
                .note
                .as_deref()
                .map(|note| format!(" — {note}"))
                .unwrap_or_default(),
            claim.age_seconds,
            claim
                .budget_seconds
                .map(|budget| format!(" / budget {budget}s"))
                .unwrap_or_default()
        );
        if let Some(blocker) = &claim.blocker {
            let blocker = match blocker {
                crate::model::BlockerRef::Brief { brief_event_id } => {
                    format!("brief `{brief_event_id}`")
                }
                crate::model::BlockerRef::Finding { finding_id } => {
                    format!("finding `{finding_id}`")
                }
                crate::model::BlockerRef::Change { change_id } => {
                    format!("change `{change_id}`")
                }
                crate::model::BlockerRef::External => "external".to_string(),
            };
            let _ = writeln!(w, "- Blocker: {blocker}");
        }
        let _ = writeln!(
            w,
            "- Activity: claimed {}, last {}, expires {} (TTL {}s)",
            claim.claimed_at, claim.last_activity_at, claim.expires_at, claim.ttl_seconds
        );
        if let Some(reason) = &claim.displaced_reason {
            let _ = writeln!(w, "- displaced before its budget: {reason}");
        }
    }

    if let Some(t3) = &report.t3_delegates {
        let _ = writeln!(w, "\n## T3 Delegates (advisory, {})\n", t3.basis);
        let _ = writeln!(
            w,
            "- Non-authoritative host projection (`authoritative: false`; never alters readiness, `next_action`, or ownership)"
        );
        let _ = writeln!(
            w,
            "- Thread: `{}` ({} running)",
            t3.thread_id, t3.running_count
        );
        for delegate in &t3.matched {
            let _ = writeln!(
                w,
                "- Matched: {} [{}]",
                delegate.compact_label(),
                delegate.matched_by
            );
        }
        for delegate in &t3.thread_running {
            let _ = writeln!(w, "- Other running on thread: {}", delegate.compact_label());
        }
        let _ = writeln!(w, "- Inspect: `{}`", t3.drill_down_command);
    }

    if !state.contribution_roles.is_empty() || !state.role_corrections.is_empty() {
        let _ = writeln!(w, "\n## Contribution roles\n");
        let heading = if state.role_corrections.is_empty() {
            "Assertions"
        } else {
            "Original pre-integration assertions (immutable)"
        };
        if state.contribution_roles.is_empty() {
            let _ = writeln!(w, "- {heading}: (none)");
        } else {
            let _ = writeln!(w, "- {heading}:");
            for (role, values) in &state.contribution_roles {
                for value in values {
                    let _ = writeln!(w, "  - {role}: {value}");
                }
            }
        }
        if !state.role_corrections.is_empty() {
            let effective = crate::trailers::effective_roles_for_change(state, None);
            if !effective.commit_exceptions.is_empty() {
                let _ = writeln!(w, "- Active commit-scoped exceptions:");
                for exception in &effective.commit_exceptions {
                    let summary: Vec<String> = exception
                        .roles
                        .iter()
                        .map(|(role, values)| {
                            if values.is_empty() {
                                format!("{role}: (none)")
                            } else {
                                format!("{role}: {}", values.join(", "))
                            }
                        })
                        .collect();
                    let _ = writeln!(
                        w,
                        "  - `{}` ({}): {}",
                        exception.correction_event_id,
                        exception.scope.describe(),
                        summary.join("; ")
                    );
                }
            }
            for conflict in &effective.conflicts {
                let _ = writeln!(w, "- **Role correction conflict**: {}", conflict.detail);
            }
            let _ = writeln!(w, "- Post-integration ledger-only corrections:");
            for entry in &state.role_corrections {
                let status = if entry.is_active() {
                    "active"
                } else {
                    "withdrawn"
                };
                let mut changes = Vec::new();
                for (role, values) in &entry.asserted {
                    for value in values {
                        changes.push(format!("{role}: {value}"));
                    }
                }
                for (role, values) in &entry.withdrawn {
                    for value in values {
                        changes.push(format!("withdraw {role}: {value}"));
                    }
                }
                let reason = entry
                    .reason
                    .as_deref()
                    .map(|r| format!(" — {r}"))
                    .unwrap_or_default();
                let _ = writeln!(
                    w,
                    "  - `{}` [{status}] by {} on {}: {}{reason}",
                    entry.event_id,
                    entry.actor,
                    entry.scope.describe(),
                    changes.join(", ")
                );
                if let Some(withdrawal) = &entry.withdrawal {
                    let w_reason = withdrawal
                        .reason
                        .as_deref()
                        .map(|r| format!(" — {r}"))
                        .unwrap_or_default();
                    let _ = writeln!(
                        w,
                        "    - withdrawn by {} (`{}`){w_reason}",
                        withdrawal.actor, withdrawal.event_id
                    );
                }
            }
        }
    }

    if !state.patchsets.is_empty() {
        let _ = writeln!(w, "\n## Patchsets\n");
        for p in &state.patchsets {
            let _ = writeln!(w, "- `{}`: `{}` → `{}`", p.id, p.base, p.head);
            if let (Some(brief_ref), Some(version)) = (&p.brief_ref, p.brief_version) {
                let _ = writeln!(w, "  - brief: v{version} (`{}`)", brief_ref.event_id);
            }
            if p.contributors.is_empty() {
                let _ = writeln!(
                    w,
                    "  - contributors: {} (declared-by-invoker)",
                    p.effective_author()
                );
            } else {
                let _ = writeln!(w, "  - contributors: {}", p.contributors.join(", "));
            }
            if let Some(subject) = &p.on_behalf_of {
                let _ = writeln!(w, "  - snapshot by: {} (for {subject})", p.actor);
            }
            if let Some(author) = &p.author {
                let _ = writeln!(
                    w,
                    "  - author: {}{}",
                    author.name,
                    author
                        .email
                        .as_deref()
                        .map(|email| format!(" <{email}>"))
                        .unwrap_or_default()
                );
            }
            if let Some(committer) = &p.committer {
                let _ = writeln!(
                    w,
                    "  - committer: {}{}",
                    committer.name,
                    committer
                        .email
                        .as_deref()
                        .map(|email| format!(" <{email}>"))
                        .unwrap_or_default()
                );
            }
            for link in &p.journal_refs {
                let via = link
                    .via
                    .map(|via| format!(", via {}", via.as_str()))
                    .unwrap_or_default();
                let _ = writeln!(w, "  - framed by: `{}` ({}){via}", link.file, link.digest);
            }
            if let Some(thread) = &p.thread {
                let _ = writeln!(w, "  - thread: {}:{}", thread.scheme, thread.id);
            }
            if let Some(actor) = &p.claim_actor {
                let provenance_warning = if report.provenance_check_enabled
                    && p.provenance_mismatch == Some(true)
                {
                    format!(
                        " — **PROVENANCE MISMATCH**; use `--on-behalf-of` for a delegated snapshot or set `[provenance] git_identity = \"shared\"` when the project uses one committing identity (declared by {})",
                        source_list_for_rule(
                            &report.policy_sources,
                            "provenance.git_identity=per-actor"
                        )
                    )
                } else {
                    String::new()
                };
                let _ = writeln!(
                    w,
                    "  - claim actor at snapshot: {}{}",
                    actor, provenance_warning
                );
            }
        }
    }

    if let Some(brief) = state.latest_brief() {
        let version = state.briefs.len();
        let _ = writeln!(w, "\n## Brief (v{version})\n");
        if let Some(title) = &brief.title {
            let _ = writeln!(w, "### {title}\n");
        }
        if let Some(base_revision) = &brief.base_revision {
            let drift = report
                .brief
                .as_ref()
                .and_then(|brief| brief.base_drift.as_ref())
                .and_then(BriefBaseDrift::annotation)
                .unwrap_or_default();
            let _ = writeln!(w, "- Base revision: `{base_revision}`{drift}");
        }
        if let (Some(plan_ref), Some(plan_slice)) = (&brief.plan_ref, &brief.plan_slice) {
            let _ = writeln!(w, "- Plan: `{plan_ref}`");
            let _ = writeln!(w, "- Slice: `{plan_slice}`\n");
        }
        if !brief.acceptance_probes.is_empty() {
            let _ = writeln!(w, "- Acceptance probes:");
            for probe in &brief.acceptance_probes {
                let _ = writeln!(
                    w,
                    "  - `{}`: `{}`{}",
                    probe.name,
                    probe.command,
                    probe.display_suffix()
                );
            }
            let _ = writeln!(w);
        }
        let _ = write!(w, "{}", brief.body);
        if !brief.body.ends_with('\n') {
            let _ = writeln!(w);
        }
    }

    if let Some(v) = &report.verdict {
        let _ = writeln!(w, "\n## Verdict\n");
        let by = match &v.on_behalf_of {
            Some(subject) => format!("{} (for {subject})", v.actor),
            None => v.actor.clone(),
        };
        let _ = writeln!(
            w,
            "- {:?} on `{}` by {} — {}",
            v.verdict,
            v.patchset_id,
            by,
            verdict_head_label(v.verdict, v.valid_for_current_head, v.matches_current_head)
        );
        if let Some(reason) = &report.approval_rejection_reason {
            let _ = writeln!(w, "- {reason}");
        }
        if report.approval_rejection_reason.is_some() {
            if let Some(line) = review_subject_line(report) {
                let _ = writeln!(w, "- {line}");
            }
        }
        if let Some(entry) = state
            .verdicts
            .iter()
            .find(|entry| entry.event_id == v.event_id)
            .and_then(|verdict| state.verdict_tiebreak(verdict))
        {
            let _ = writeln!(w, "- {}", entry.label());
        }
        let receipt = state
            .verdicts
            .iter()
            .find(|entry| entry.event_id == v.event_id)
            .and_then(|entry| entry.receipt.as_ref());
        if let Some(receipt) = receipt {
            let _ = writeln!(w, "- {}", receipt_label(receipt));
        }
        for (finding_id, disposition) in inline_dispositions(&state.findings, &v.event_id) {
            let _ = writeln!(
                w,
                "- disposes `{finding_id}` {}{}",
                disposition.status.as_str(),
                disposition
                    .evidence
                    .as_deref()
                    .map(|evidence| format!(" — {evidence}"))
                    .unwrap_or_default()
            );
        }
        if let Some(body) = &v.body {
            let _ = writeln!(w, "\n{body}");
        }
    }

    if !report.external_verdicts.is_empty() {
        let _ = writeln!(w, "\n## External verdicts\n");
        for external in &report.external_verdicts {
            let _ = writeln!(
                w,
                "- [external] {:?} at `{}` by {} — {} (reference `{}`)",
                external.verdict,
                external.revision,
                external.decided_by,
                if external.gates_current_head {
                    "valid for current head"
                } else if external.matches_current_patchset {
                    "applies to current patchset but does not satisfy local review policy"
                } else {
                    "stale for current head"
                },
                external.reference
            );
            for finding in &external.findings {
                let _ = writeln!(
                    w,
                    "  - external finding `{}` [{}{:?}] {}",
                    finding.finding_id,
                    if finding.blocking { "blocking/" } else { "" },
                    finding.severity,
                    finding.summary
                );
                if let Some(body) = &finding.body {
                    let _ = writeln!(w, "    {body}");
                }
            }
        }
    }

    if !state.findings.is_empty() {
        let _ = writeln!(w, "\n## Findings\n");
        for f in state.findings.values() {
            let resolution = report
                .findings
                .iter()
                .find(|item| item.id == f.id)
                .and_then(|item| item.resolution_commit_status.as_ref());
            let shipped =
                if resolution.is_some_and(crate::status::ResolutionCommitStatus::leaves_open) {
                    "open".into()
                } else {
                    f.effective_status()
                        .map(|s| format!("{s:?}").to_lowercase())
                        .unwrap_or_else(|| {
                            if f.contested() {
                                "CONTESTED".into()
                            } else {
                                "open".into()
                            }
                        })
                };
            let status = match f.after_integration_status() {
                Some(after) => format!("{shipped} at ship; {after} after integration"),
                None => shipped,
            };
            let reopened_note = resolution
                .filter(|r| r.leaves_open())
                .and_then(crate::status::ResolutionCommitStatus::reason_summary)
                .map(|reason| format!(" ({reason})"))
                .unwrap_or_default();
            let _ = writeln!(
                w,
                "- `{}` [{}{:?}] {} — {}{}",
                f.id,
                if f.blocking { "blocking/" } else { "" },
                f.severity,
                f.summary,
                status,
                reopened_note
            );
            if let Some(reason) = resolution
                .filter(|r| !r.leaves_open())
                .and_then(crate::status::ResolutionCommitStatus::reason_summary)
            {
                let _ = writeln!(w, "  - resolution: {reason}");
            }
            if let Some(a) = &f.anchor {
                let _ = writeln!(
                    w,
                    "  - `{}` ({:?}{})",
                    a.path,
                    a.side,
                    a.line_start
                        .map(|s| format!(", lines {}-{}", s, a.line_end.unwrap_or(s)))
                        .unwrap_or_default()
                );
            }
            for d in &f.dispositions {
                let _ = writeln!(
                    w,
                    "  - disposition: {:?} by {}{}{}",
                    d.status,
                    d.actor,
                    d.commit
                        .as_deref()
                        .map(|c| format!(" (commit `{c}`)"))
                        .unwrap_or_default(),
                    d.evidence_event_id
                        .as_deref()
                        .map(|id| format!(" (evidence event `{id}`)"))
                        .unwrap_or_default()
                );
            }
            for d in &f.after_integration {
                let _ = writeln!(
                    w,
                    "  - after integration: {:?} by {}{}",
                    d.status,
                    d.actor,
                    d.commit
                        .as_deref()
                        .map(|c| format!(" (commit `{c}`)"))
                        .unwrap_or_default()
                );
            }
            for reply in &f.replies {
                let _ = writeln!(w, "  - {}: {}", reply.actor, reply.body);
            }
        }
    }

    if !report.gates.is_empty() {
        let _ = writeln!(w, "\n## Gates\n");
        for g in &report.gates {
            let scope = gate_scope(g);
            let _ = writeln!(
                w,
                "- {}: `{}` — {} at {scope}{}{}{}",
                g.name,
                g.command,
                if g.green_at_head {
                    "green"
                } else {
                    "NOT green"
                },
                if g.attested {
                    " (attested)"
                } else if g.timed_out {
                    " (timed out)"
                } else if g.result == crate::model::VerifyResult::NotAdmitted.as_str() {
                    " (not admitted)"
                } else if g.evidence_event_id.is_some() && g.bypass.is_none() {
                    " (executed)"
                } else {
                    ""
                },
                discrimination_suffix(g),
                gate_declaration_suffix(g)
            );
            if !g.green_at_head {
                if let Some(head_ev) = g.branch_head_evidence.as_ref().filter(|ev| ev.green) {
                    if let Some(merged) = g.evaluated_tree.as_deref() {
                        let _ = writeln!(
                            w,
                            "  - passed at branch-head tree {} ({} at {}); prospective merged tree {} requires verification",
                            short_revision(&head_ev.tree),
                            head_ev.event_id,
                            short_revision(&head_ev.revision),
                            short_revision(merged),
                        );
                    }
                }
            }
            if let Some(batch) = &g.timing.concurrent_batch {
                let _ = writeln!(
                    w,
                    "  - concurrent batch {}; measurement {}",
                    batch.batch_id, batch.acceptance.id
                );
                if g.batch_acceptance_missing {
                    if let Some(reason) = g.not_green_reason() {
                        let _ = writeln!(w, "  - {reason}");
                    }
                }
            }
            if let Some(bypass) = &g.bypass {
                let _ = writeln!(
                    w,
                    "  - historical bypass by {}: {} (the gate declared: {}); satisfies no requirement",
                    bypass.actor, bypass.reason, bypass.qualification
                );
            }
            if g.attested {
                let _ = writeln!(
                    w,
                    "  - attested by {} on {}",
                    g.runner.as_deref().unwrap_or("unknown runner"),
                    g.hostname.as_deref().unwrap_or("unknown host")
                );
            }
            if let Some(output) = &g.output_artifact {
                let completeness = if output.capture_error.is_some() {
                    "capture failed"
                } else if output.truncated {
                    "truncated"
                } else {
                    "complete"
                };
                let _ = writeln!(
                    w,
                    "  - diagnostics: {completeness}, {} of {} bytes; {} (store {})",
                    output.byte_length,
                    output.observed_bytes,
                    output.path.as_deref().unwrap_or("no artifact"),
                    output.producing_store
                );
            }
            if let Some(output_tail) = &g.output_tail {
                let marker = if output_tail.len() >= 4096 {
                    "[output truncated to final 4096 bytes]"
                } else {
                    "[output tail]"
                };
                let _ = writeln!(w, "  {marker}");
                for line in output_tail.lines() {
                    let _ = writeln!(w, "    {line}");
                }
            }
        }
    } else {
        let _ = writeln!(w, "\n## Gates\n");
        let _ = writeln!(w, "- none declared for profile {}", report.profile);
    }

    if !report.declaration_notes.is_empty() {
        let _ = writeln!(w, "\n## Declarations differ\n");
        for note in &report.declaration_notes {
            let _ = writeln!(w, "- {note}");
        }
    }

    if !report.policy_sources.is_empty() {
        let _ = writeln!(w, "\n## Policy declarations\n");
        for (rule, sources) in &report.policy_sources {
            let _ = writeln!(w, "- {rule}: declared by {}", sources.join(", "));
        }
    }

    if !report.probes.is_empty() {
        let _ = writeln!(w, "\n## Acceptance probes\n");
        for probe in &report.probes {
            let bounds = probe_bounds_suffix(probe.budget_ms, probe.timeout_seconds);
            let items = if probe.items.is_empty() {
                String::new()
            } else {
                let formatted = probe
                    .items
                    .iter()
                    .map(|item| crate::model::short_probe_item_ref(item))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!(" (for {formatted})")
            };
            let baseline = probe_phase_detail(
                &probe.baseline_result,
                probe.baseline_run_ms,
                probe.baseline_timeout_failure,
                probe.baseline_budget.as_ref(),
                probe.baseline_inconclusive_reason.as_deref(),
                &probe.baseline_overlaid_paths,
            );
            let final_detail = probe_phase_detail(
                &probe.final_result,
                probe.final_run_ms,
                probe.final_timeout_failure,
                probe.final_budget.as_ref(),
                None,
                &[],
            );
            let _ = writeln!(
                w,
                "- `{}` (brief v{}){bounds}{items}: baseline {} at `{}`; final {} at `{}` — {}",
                probe.name,
                probe.brief_version,
                baseline,
                probe.baseline_revision,
                final_detail,
                probe.final_revision,
                if probe.discriminating_at_head {
                    "discriminating at head"
                } else {
                    "NOT discriminating at head"
                }
            );
            if !probe.discriminating_at_head
                && !probe.undischargeable
                && ((probe.baseline_result == "pass"
                    && !matches!(
                        probe.baseline_timeout_failure,
                        Some(crate::status::ProbeTimeoutFailure::TimedOut)
                    ))
                    || probe.baseline_inconclusive_reason.is_some())
            {
                let _ = writeln!(
                    w,
                    "  - {}",
                    probe_blocker_line(&state.change_id, probe, false)
                );
            }
        }
        let _ = writeln!(
            w,
            "\nBase-fail/head-pass proves behavioral discrimination, not semantic relevance; \
             the reviewer must inspect the baseline output and confirm it failed for the intended reason."
        );
    }

    if let Some(siblings) = &report.siblings {
        let mode = if siblings.enforced {
            "enforced"
        } else {
            "advisory"
        };
        let _ = writeln!(w, "\n## Siblings ({mode})\n");
        if let Some(error) = &siblings.error {
            let _ = writeln!(w, "- Siblings check failed (blocking): {error}");
        } else if siblings.missing_changed.is_empty() {
            let _ = writeln!(
                w,
                "- All declared `changed` siblings touched in the patchset's own diff."
            );
        } else {
            let label = if siblings.enforces_missing_changed() {
                "Missing `changed` siblings (blocking)"
            } else {
                "Missing `changed` siblings (advisory)"
            };
            let _ = writeln!(w, "- {label}:");
            for path in &siblings.missing_changed {
                let _ = writeln!(w, "  - `{path}`");
            }
        }
        if !siblings.excluded_touched.is_empty() {
            let label = if siblings.enforces_excluded() {
                "Excluded scope touched (blocking)"
            } else {
                "Excluded scope touched (advisory)"
            };
            let _ = writeln!(w, "- {label}:");
            for entry in &siblings.excluded_touched {
                let _ = writeln!(w, "  - {}", entry.format_markdown());
            }
        }
        if !siblings.undeclared_scope.is_empty() {
            let _ = writeln!(w, "- Undeclared scope (advisory):");
            for path in &siblings.undeclared_scope {
                let _ = writeln!(w, "  - `{path}`");
            }
        }
        if !siblings.conflicts.is_empty() {
            let _ = writeln!(
                w,
                "- Conflicting declarations on recorded brief (advisory, resolved as `changed`):"
            );
            for conflict in &siblings.conflicts {
                let _ = writeln!(w, "  - {conflict}");
            }
        }
    }

    for correction in &report.operator_corrections {
        let _ = writeln!(w, "\n## Operator correction\n\n{}", correction.summary());
    }
    if let Some(guards) = &report.review_guards {
        let summary = guards.summary();
        if !summary.is_empty() {
            let _ = writeln!(w, "\n## Review guards\n\n{summary}");
        }
    }

    if let Some(drift) = &report.scope_drift {
        let _ = writeln!(w, "\n## Scope drift\n");
        let brief_note = drift
            .brief_version
            .map(|version| format!("v{version}"))
            .unwrap_or_else(|| "none".to_string());
        let _ = writeln!(
            w,
            "- Current (`{}`): {}; brief {brief_note}, {} patchset(s) since brief",
            drift.current.patchset_id,
            crate::scope_drift::format_footprint(&drift.current),
            drift.patchsets_since_brief
        );
        if drift.scope_expanded {
            let _ = writeln!(w, "- Scope expanded: yes");
        }
        for (label, anchor) in [
            ("Change anchor", drift.change_anchor.as_ref()),
            ("Brief anchor", drift.brief_anchor.as_ref()),
        ] {
            if let Some(anchor) = anchor {
                let _ = writeln!(
                    w,
                    "- {}",
                    crate::scope_drift::format_anchor_drift(label, anchor)
                );
                if !anchor.new_paths.is_empty() {
                    let _ = writeln!(w, "  - New paths: {}", anchor.new_paths.join(", "));
                }
                if !anchor.new_danger_paths.is_empty() {
                    let _ = writeln!(
                        w,
                        "  - New `[danger]` paths: {}",
                        anchor.new_danger_paths.join(", ")
                    );
                }
            }
        }
        for trigger in &drift.advisory_triggers {
            let _ = writeln!(w, "- Advisory (`scope-growth`): {trigger}");
        }
    }

    if !report.unproved_items.is_empty() || report.proof_check_error.is_some() {
        let _ = writeln!(w, "\n## Unproved items\n");
        if let Some(error) = &report.proof_check_error {
            let _ = writeln!(
                w,
                "- local journal unreadable — proof-required items could not be verified: {error}"
            );
        }
        for item in &report.unproved_items {
            let _ = writeln!(
                w,
                "- `{}:{}` ({}) — bind and discharge a probe with `arc brief {} --probe <name>=<command> --for {}:{}`",
                item.topic, item.item, item.title, state.change_id, item.topic, item.item
            );
        }
    }

    if !state.verification_runs.is_empty() {
        let _ = writeln!(w, "\n## Verification runs\n");
        for run in &state.verification_runs {
            let _ = writeln!(
                w,
                "### Verification run `{}` — {}\n",
                run.run_id,
                if run.complete {
                    "complete"
                } else {
                    "incomplete"
                }
            );
            let _ = writeln!(
                w,
                "- Revision: `{}`; mode: {:?}; skip green: {}",
                run.revision, run.mode, run.skip_green
            );
            for terminal in &run.terminals {
                match terminal {
                    crate::state::VerificationRunTerminal::Recorded {
                        gate,
                        evidence_event_id,
                        result,
                    } => {
                        let _ =
                            writeln!(w, "- {gate}: observed {:?} (`{evidence_event_id}`)", result);
                    }
                    crate::state::VerificationRunTerminal::Reused {
                        gate,
                        evidence_event_id,
                        reuse_event_id,
                    } => {
                        let _ = writeln!(
                            w,
                            "- {gate}: reused `{evidence_event_id}` (`{reuse_event_id}`)"
                        );
                    }
                }
            }
            if !run.missing_gates.is_empty() {
                let _ = writeln!(w, "- Missing: {}", run.missing_gates.join(", "));
            }
        }
    }

    if !state.verifications.is_empty() {
        let _ = writeln!(w, "\n## Verifications\n");
        for v in &state.verifications {
            let label = match (&v.probe, &v.gate) {
                (Some(probe), _) => format!(
                    "probe {} {:?} (brief {})",
                    probe.name, probe.phase, probe.brief_event_id
                ),
                (None, Some(gate)) => gate.clone(),
                (None, None) => "(ad hoc)".into(),
            };
            if let Some(bypass) = &v.bypass {
                let _ = writeln!(
                    w,
                    "- {label} at `{}` → Bypassed by {}: {} (nothing ran)",
                    v.revision, bypass.actor, bypass.reason
                );
                continue;
            }
            let _ = writeln!(
                w,
                "- {} `{}` at `{}` → {:?}{} (on {})",
                label,
                v.command,
                v.revision,
                v.result,
                if v.attested {
                    " (attested)"
                } else if v.timed_out {
                    " (timed out)"
                } else if v.result == crate::model::VerifyResult::NotAdmitted {
                    " (not admitted)"
                } else {
                    " (executed)"
                },
                v.hostname
            );
            if let Some(batch) = &v.timing.concurrent_batch {
                let _ = writeln!(
                    w,
                    "  - concurrent batch {}; measurement {}",
                    batch.batch_id, batch.acceptance.id
                );
            }
            if let Some(base) = &v.base_pass {
                let _ = writeln!(w, "  - base pass from {} at {}; execution {} at {}; changed paths {:?}; coverage {}", base.baseline_event_id, base.revision, base.execution_event_id, base.executed_at, base.changed_paths, base.declaration);
            }
            if v.attested {
                let _ = writeln!(
                    w,
                    "  - attested by {} on {}",
                    v.runner.as_deref().unwrap_or("unknown runner"),
                    v.hostname
                );
            } else if v.result != crate::model::VerifyResult::NotAdmitted {
                let _ = writeln!(w, "  - timing: {}", format_verification_timing(v));
            }
            // A passing run that cannot be reused reads as `Pass` above, next
            // to a gate summary that says the same gate is not green. Saying
            // why here is what keeps the two from contradicting each other.
            if let Some(gate) = report
                .gates
                .iter()
                .find(|g| g.evidence_event_id.as_deref() == Some(v.event_id.as_str()))
            {
                if let Some(reason) = gate.budget.reason(&v.timing, &v.hostname) {
                    let _ = writeln!(w, "  - current budget applicability: {reason}");
                } else if let Some(line) = crate::gate_budget::acceptance_line(&gate.budget) {
                    let _ = writeln!(w, "  - current budget applicability: {line}");
                }
            }
            if let Some(reason) =
                unusable_gate_evidence_reason(v, state.eligible_dirty_tree_waiver())
            {
                let _ = writeln!(w, "  - not reusable as evidence: {reason}");
            }
        }
    }

    post_integration_verifications(w, &state.post_integration_verifications);
    set_aside(w, &state.set_aside);

    if !state.messages.is_empty() {
        let _ = writeln!(w, "\n## Messages\n");
        for m in &state.messages {
            let _ = writeln!(
                w,
                "- [{}/{}] {} ({})",
                m.message_type.as_str(),
                m.severity.as_str(),
                m.summary,
                m.actor
            );
            if let Some(detail) = &m.detail {
                let _ = writeln!(w, "  - {detail}");
            }
        }
    }

    if !state.comments.is_empty() {
        let _ = writeln!(w, "\n## Comments\n");
        for c in &state.comments {
            let _ = writeln!(w, "- {} (`{}`): {}", c.actor, c.event_id, c.body);
            for (_, actor, body) in &c.replies {
                let _ = writeln!(w, "  - {actor}: {body}");
            }
        }
    }

    if crate::forge_round_trip::applies(state) {
        let _ = writeln!(w, "\n## Forge round trip\n");
        let _ = writeln!(
            w,
            "- Local integration: {}",
            state
                .round_trip
                .local_integration_revision
                .as_deref()
                .unwrap_or("not recorded")
        );
        let _ = writeln!(
            w,
            "- Provider lifecycle: {}; observed merge: {}",
            state
                .round_trip
                .provider_lifecycle
                .as_deref()
                .unwrap_or("not recorded"),
            state
                .round_trip
                .observed_merge_sha
                .as_deref()
                .unwrap_or("not observed")
        );
        for availability in &state.round_trip.disclosure_availability {
            let _ = writeln!(
                w,
                "- Disclosure {} outgoing/readback bytes: {}",
                availability.disclosure_id, availability.outgoing_bytes
            );
            if let Some(line) = &availability.compact_provenance {
                let _ = writeln!(w, "  {line}");
            }
        }
        for origin in &state.round_trip.origins {
            let _ = writeln!(
                w,
                "- Preparation origin: {}:{}:{} (declared context)",
                origin.change_id, origin.observation, origin.generation
            );
        }
    }
    if let Some(view) = &report.forge_view {
        let _ = writeln!(w, "\n{}", crate::forge_view::render(view).trim_end());
    }
    if let Some(forge) = &report.forge {
        let _ = writeln!(w, "\n## Forge\n");
        let _ = writeln!(w, "- Projection: {}", forge.projection);
        for diagnostic in &forge.diagnostics {
            let _ = writeln!(
                w,
                "- Forge diagnostic `{}` at `{}`: {}",
                diagnostic.kind, diagnostic.event_id, diagnostic.message
            );
        }
        for observation in &forge.observations {
            let d = &observation.document;
            let _ = writeln!(w, "- Observation `{}`: read `{}` at {}; coverage {:?}; {} generations; {} content references", observation.event_id, d.read_id, d.read_at, d.coverage.overall.state, d.generations.len(), d.contents().count());
            for g in &d.generations {
                let _ = writeln!(
                    w,
                    "  - Generation `{}`: {} `{}`, sha256 `{}`, predecessor `{}`",
                    g.generation_id,
                    g.kind,
                    g.node_id,
                    g.sha256,
                    g.predecessor.as_deref().unwrap_or("none")
                );
            }
        }
        if let Some(declared) = &forge.declared {
            let _ = writeln!(
                w,
                "- Declared: {} — base `{}`@`{}` ← head `{}`@`{}` (policy {})",
                declared.host,
                declared.base_repo,
                declared.base_ref,
                declared.head_repo,
                declared.head_ref,
                declared.policy
            );
        }
        if let Some(link) = &forge.link {
            let _ = writeln!(
                w,
                "- Link source: {}; acquisition: {}",
                link.acquisition,
                link.read_at
                    .map(|t| t.to_rfc3339())
                    .unwrap_or_else(|| "unknown".into())
            );
            let _ = writeln!(
                w,
                "- PR #{}: {} (observed head `{}`, resolved head `{}`)",
                link.pr_number,
                link.url,
                link.observed_head_sha,
                link.resolved_head_sha.as_deref().unwrap_or("null")
            );
            let _ = writeln!(w, "- Observed head match: {}", forge.observed_head_match);
            let _ = writeln!(w, "- Resolved head match: {}", forge.resolved_head_match);
        }
        if let Some(checks) = &forge.checks_record {
            let _ = writeln!(
                w,
                "- Checks source: {}; acquisition: {}",
                checks.acquisition,
                checks
                    .read_at
                    .map(|t| t.to_rfc3339())
                    .unwrap_or_else(|| "unknown".into())
            );
            let _ = writeln!(
                w,
                "- Check head: observed `{}`, resolved `{}`; applicable: {}",
                checks.observed_pr_head,
                checks.resolved_pr_head.as_deref().unwrap_or("null"),
                forge.checks_applicable
            );
        }
        let _ = writeln!(
            w,
            "- Checks: {}{}",
            forge.checks,
            forge
                .checks_detail
                .as_deref()
                .map(|detail| format!(" — {detail}"))
                .unwrap_or_default()
        );
        if let Some(pr_state) = &forge.pr_state {
            let _ = writeln!(
                w,
                "- Lifecycle source: {}; acquisition: {}",
                pr_state.acquisition,
                pr_state
                    .read_at
                    .map(|t| t.to_rfc3339())
                    .unwrap_or_else(|| "unknown".into())
            );
            let _ = writeln!(
                w,
                "- PR state: {} (observed head `{}`, resolved head `{}`)",
                pr_state.state,
                pr_state.observed_pr_head.as_deref().unwrap_or("null"),
                pr_state.resolved_pr_head.as_deref().unwrap_or("null")
            );
            if let Some(merge) = &pr_state.observed_merge_sha {
                let _ = writeln!(
                    w,
                    "- Merge: observed `{merge}`, resolved `{}`",
                    pr_state.resolved_merge_sha.as_deref().unwrap_or("null")
                );
            }
        }
        let _ = writeln!(
            w,
            "- Forge ready: {}",
            if forge.forge_ready { "yes" } else { "no" }
        );
        for caveat in &forge.caveats {
            let _ = writeln!(w, "  - caveat: {caveat}");
        }
        if let Some(awaiting) = &forge.awaiting_user {
            let _ = writeln!(
                w,
                "- **Awaiting user:** open PR {} at observed head `{}`, resolved head `{}`",
                awaiting.pr_url,
                awaiting.observed_head_sha,
                awaiting.resolved_head_sha.as_deref().unwrap_or("null")
            );
        }
    }

    if !report.review_map.is_empty() {
        let _ = writeln!(w, "\n## Review coverage\n");
        for row in &report.review_map {
            let attribution = if let Some(contributor) = &row.matched_contributor {
                format!(
                    " — non-independent: matches contributor {contributor} ({})",
                    row.contributors_source
                )
            } else if row.attribution_unknown {
                " — attribution unknown: nobody declared this identity".to_string()
            } else if row.is_author {
                " — non-independent".to_string()
            } else {
                String::new()
            };
            let _ = writeln!(
                w,
                "- {} last saw `{}`{}{}{}",
                row.reviewer,
                row.last_patchset,
                if row.covers_final {
                    " (covers the final patchset)"
                } else {
                    " (**stale**)"
                },
                attribution,
                format_args!(" [{} verdicts, {} findings]", row.verdicts, row.findings),
            );
        }
        for advisory in &report.advisories {
            let _ = writeln!(w, "- advisory ({}): {}", advisory.code, advisory.detail);
        }
    }

    if report.debt.is_some() || !report.audit_verdicts.is_empty() {
        let standing = report.debt.as_ref().map(|debt| debt.standing);
        let _ = writeln!(
            w,
            "\n## {}\n",
            if standing == Some(DebtStanding::Declared) && report.audit_verdicts.is_empty() {
                "Review debt"
            } else {
                "Post-integration audit"
            }
        );
        if let Some(debt) = &report.debt {
            let lead = match debt.standing {
                DebtStanding::Declared => "Declared, not yet integrated",
                DebtStanding::Owed => "Owed",
                DebtStanding::Discharged => "Owed (discharged)",
            };
            let _ = writeln!(w, "- {lead}: {} (declared by {})", debt.reason, debt.actor);
            if let Some(missing) = debt.missing {
                let _ = writeln!(w, "  - Missing: {}", missing.as_str());
            } else {
                let _ = writeln!(w, "  - Record: legacy");
            }
            let _ = writeln!(
                w,
                "  - Importance: {}",
                debt.importance.label(Some(&debt.event_id))
            );
            if let Some(production) = &debt.production {
                let _ = writeln!(w, "  - Produced: {}", debt_production_label(production));
            }
            if let Some(coverage) = &debt.coverage {
                if coverage.is_empty() {
                    let _ = writeln!(w, "  - Coverage: none");
                } else {
                    let _ = writeln!(w, "  - Coverage:");
                    for reviewer in coverage {
                        let _ = writeln!(w, "    - {}", debt_coverage_detail(reviewer));
                    }
                }
            }
            if let Some(read) = &debt.ineligible {
                let _ = writeln!(w, "  - Read: `{}`; {}", read.record.read, read.label());
                for later in &read.later_reads {
                    let _ = writeln!(w, "    - Later read: {}", later_read_label(later));
                }
            }
            let _ = writeln!(w, "  - Extent: {}", extent_label(debt.extent.as_ref()));
            for read in &debt.findings_reads {
                let _ = writeln!(w, "  - {}", read.label());
            }
            for read in &debt.partial_coverage {
                let _ = writeln!(w, "  - {}", read.label());
            }
            if let Some(discharged_by) = debt
                .discharged_by
                .as_ref()
                .filter(|_| debt.standing == DebtStanding::Discharged)
            {
                let _ = writeln!(
                    w,
                    "  - Discharged by: {}{}",
                    debt_coverage_detail(discharged_by),
                    match debt.discharge_extent {
                        Some("not-established") => "; extent: not established",
                        _ => "",
                    }
                );
            }
        }
        for audit in &report.audit_verdicts {
            if let Some(entry) = state.audit_tiebreak(audit) {
                let _ = writeln!(w, "- {}", entry.label());
            }
            let disposed: Vec<String> = inline_dispositions(&state.audit_findings, &audit.event_id)
                .map(|(finding_id, disposition)| {
                    format!("`{finding_id}` {}", disposition.status.as_str())
                })
                .collect();
            let _ = writeln!(
                w,
                "- {:?} at `{}` by {} ({}){}{}{}{}",
                audit.verdict,
                &audit.revision[..audit.revision.len().min(8)],
                audit.effective_author(),
                crate::coordinate::display_model(
                    None,
                    audit.model.as_deref(),
                    audit.session.as_deref(),
                    crate::coordinate::ModelStyle::Coordinate
                ),
                audit
                    .extent
                    .as_ref()
                    .map(|extent| format!("; extent: {}", extent.label()))
                    .unwrap_or_default(),
                audit
                    .receipt
                    .as_ref()
                    .map(|receipt| format!("; {}", receipt_label(receipt)))
                    .unwrap_or_default(),
                if disposed.is_empty() {
                    String::new()
                } else {
                    format!("; disposes {}", disposed.join(", "))
                },
                audit
                    .body
                    .as_deref()
                    .map(|body| format!(" — {}", body.lines().next().unwrap_or_default()))
                    .unwrap_or_default()
            );
        }
    }

    let _ = writeln!(w, "\n## Integration\n");
    if report.integrate_ready() {
        let _ = writeln!(w, "- ready to integrate");
    } else {
        for b in report.blockers() {
            let _ = writeln!(w, "- blocker: {b:?}");
        }
    }

    out
}
