use super::*;

/// Advisory review-coverage lines, printed after the ready/blocked verdict.
///
/// These are advisories by design. Blocking on thin coverage would refuse the
/// single-reviewer changes that make up most of the work, and an
/// orchestrator's review is a valid review unless a project's policy says
/// otherwise; the point is that nobody integrates without having been told.
/// An extent as a reader sees it, or that none was established.
pub(super) fn extent_label(extent: Option<&crate::extent::Extent>) -> String {
    extent
        .map(crate::extent::Extent::label)
        .unwrap_or_else(|| "not established".into())
}

/// One line naming the identities the independence check compares on the
/// current review subject. Shown beside approval rejection and in check
/// output so a lead reading the refusal sees the exact sets that were compared,
/// without re-deriving them from snapshot events.
pub fn review_subject_line(report: &StatusReport) -> Option<String> {
    let subject = report.review_subject.as_ref()?;
    Some(review_subject_detail(subject))
}

/// One identity-comparison line for a review subject carried outside a full
/// status report, such as an integrated debt row in `catchup`.
pub fn review_subject_detail(subject: &crate::status::ReviewSubject) -> String {
    let contributors = subject.contributors.join(", ");
    format!(
        "review subject: `{}` compares reviewer against contributors [{}] ({})",
        subject.patchset_id, contributors, subject.basis,
    )
}

pub fn advisories(report: &StatusReport) {
    if report.advisories.is_empty() {
        return;
    }
    println!("\nAdvisories (never blocking):");
    for advisory in &report.advisories {
        println!("  {}: {}", advisory.code, advisory.detail);
    }
}

/// Detailed refusal text for `check` and `integrate`. Exit codes remain the
/// machine contract; this text tells a human or executor how to recover.
/// The headline names every blocker, and each blocker's detail precedes the
/// next step, so a reader who keeps any one line of it still learns why.
pub fn blocker_explanation(state: &ChangeState, report: &StatusReport) -> String {
    let mut out = String::new();
    if !report.obsolete_provisional_ancestry.is_empty() {
        let _ = writeln!(out, "publication head {:?} contains provisional merges {}; replay onto accepted authority history with arc rebase {} --verify, then record a new patchset and fresh review or debt", report.current_head, report.obsolete_provisional_ancestry.join(", "), state.change_id);
    }
    if report.replay_snapshot_required {
        let _ = writeln!(out, "a provisional ancestry substitution requires a new patchset: arc snapshot {} --verify, then fresh review or explicit debt", state.change_id);
    }
    let titles = report
        .blockers()
        .iter()
        .map(|blocker| blocker_title(*blocker))
        .collect::<Vec<_>>();
    if titles.is_empty() {
        let _ = writeln!(out, "Cannot integrate {}", state.change_id);
    } else {
        let _ = writeln!(
            out,
            "Cannot integrate {}: {}",
            state.change_id,
            titles.join("; ")
        );
    }
    let _ = writeln!(out);

    for (index, blocker) in report.blockers().iter().enumerate() {
        let _ = writeln!(out, "Blocker {}: {}", index + 1, blocker_title(*blocker));
        match blocker {
            Blocker::IntegrationMode => {
                let _ = writeln!(
                    out,
                    "  - {}",
                    report
                        .integration_mode_refusal
                        .as_deref()
                        .unwrap_or("integration mode refused")
                );
            }
            Blocker::Closed => {
                let _ = writeln!(out, "  - Change is already closed");
            }
            Blocker::LandingPending => {
                let attempt = report.pending_landing.as_deref().unwrap_or("?");
                let _ = writeln!(
                    out,
                    "  - landing {attempt} holds this change; finish it with `arc land --recover \
                     {attempt}`"
                );
            }
            Blocker::LandsWith => {
                if let Some(lands_with) = &report.lands_with {
                    let _ = writeln!(
                        out,
                        "  - {}",
                        crate::commands::land::describe_block(&state.change_id, lands_with)
                    );
                }
            }
            Blocker::BranchMissing => {
                let _ = writeln!(out, "  - Branch `{}` is missing", state.branch);
            }
            Blocker::TargetUnreadable => {
                let _ = writeln!(
                    out,
                    "  - Target branch `{}` cannot be resolved, so the gate and policy \
                     declarations the change is judged by could not be read",
                    state.target_branch
                );
            }
            Blocker::ForkBranch => {
                // The refusal names the change's branch, not the directory the
                // caller stands in. The report carries the fork; the branch
                // stands in as the slug only if a report somehow reached here
                // without it.
                let slug = report.fork.as_deref().unwrap_or(state.branch.as_str());
                let _ = writeln!(
                    out,
                    "  - {}",
                    crate::commands::fork::integrate_refusal(&state.branch, slug)
                );
            }
            Blocker::Iterating => {
                let _ = writeln!(
                    out,
                    "  - change declares it is iterating; clear it with `arc iterating {} --off`",
                    state.change_id
                );
            }
            Blocker::BlockedByChanges => {
                for dependency in report
                    .blocker_status
                    .blockers_ready
                    .iter()
                    .filter(|dependency| {
                        !dependency.integrated
                            && !report
                                .provisional_prerequisites
                                .iter()
                                .any(|reference| reference.change_id == dependency.change_id)
                    })
                {
                    let _ = writeln!(
                        out,
                        "  - {} (`{}`): {}{}",
                        dependency.slug,
                        dependency.change_id,
                        dependency.status,
                        dependency
                            .recovery
                            .as_deref()
                            .map(|recovery| format!(" — {recovery}"))
                            .unwrap_or_default()
                    );
                }
            }
            Blocker::ReservedIdentity => {
                if let Some(refusal) = &report.reserved_identity {
                    let _ = writeln!(out, "  - {refusal}");
                }
            }
            Blocker::NeedsRebase => {
                let _ = writeln!(
                    out,
                    "  - needs rebase: target {} conflicts or is not an ancestor of the approved head. {}",
                    state.target_branch, crate::integration::divergence_guidance(state, &state.target_branch)
                );
            }
            Blocker::MergedTreeUnevaluated => {
                let merged_short = report
                    .merged_tree
                    .as_deref()
                    .map(short_revision)
                    .unwrap_or("unknown");
                let _ = writeln!(
                    out,
                    "  - merging into {} would ship prospective merged tree {merged_short}, which \
                     no required gate has run against",
                    state.target_branch
                );
                if let Some(head_tree) = report.head_tree.as_deref() {
                    let passed_at_head: Vec<&str> = report
                        .gates
                        .iter()
                        .filter(|gate| {
                            gate.branch_head_evidence
                                .as_ref()
                                .is_some_and(|ev| ev.green)
                        })
                        .map(|gate| gate.name.as_str())
                        .collect();
                    if !passed_at_head.is_empty() {
                        let _ = writeln!(
                            out,
                            "  - branch-head tree {} passed ({}), but {} moved so prospective \
                             merged tree {merged_short} still needs verification",
                            short_revision(head_tree),
                            passed_at_head.join(", "),
                            state.target_branch
                        );
                    }
                }
                let _ = writeln!(
                    out,
                    "  - evaluate that merge with `arc verify --against {}`",
                    state.target_branch
                );
                let _ = writeln!(
                    out,
                    "  - the result is spent as soon as {} moves again, exactly as a verdict is",
                    state.target_branch
                );
            }
            Blocker::BlockingFindings => {
                for finding in report
                    .findings
                    .iter()
                    .filter(|finding| report.open_blocking_findings.contains(&finding.id))
                {
                    let missing_commit = finding
                        .resolution_commit_status
                        .as_ref()
                        .filter(|status| status.leaves_open())
                        .and_then(crate::status::ResolutionCommitStatus::reason_summary)
                        .map(|reason| format!(" ({reason})"))
                        .unwrap_or_default();
                    let _ = writeln!(
                        out,
                        "  - `{}` [{:?}] {}{}{missing_commit}",
                        finding.id,
                        finding.severity,
                        finding.summary,
                        finding_era(finding, report)
                    );
                }
            }
            Blocker::NoValidApproval => {
                let source = report
                    .policy_sources
                    .get("policy.forbid_self_approval=true")
                    .map(|items| format!(" (declared by {})", items.join(", ")))
                    .unwrap_or_default();
                let _ = writeln!(
                    out,
                    "  - {}{source}",
                    report
                        .approval_rejection_reason
                        .as_deref()
                        .unwrap_or("Current head has no valid approval")
                );
                if let Some(line) = review_subject_line(report) {
                    let _ = writeln!(out, "  - {line}");
                }
            }
            Blocker::GatesNotGreen => {
                for error in &report.budget_errors {
                    let _ = writeln!(out, "  {error}");
                }
                for error in &report.gate_declaration_errors {
                    let _ = writeln!(out, "  {error}");
                }
                for gate in report.gates.iter().filter(|gate| !gate.green_at_head) {
                    let head_note = gate
                        .branch_head_evidence
                        .as_ref()
                        .filter(|ev| ev.green)
                        .map(|ev| {
                            format!(
                                " (passed at branch-head tree {}, {})",
                                short_revision(&ev.tree),
                                ev.event_id
                            )
                        })
                        .unwrap_or_default();
                    let _ = writeln!(
                        out,
                        "  - Gate `{}` is not green at {}: {}{head_note}{}",
                        gate.name,
                        gate_scope(gate),
                        gate.not_green_reason().unwrap_or_default(),
                        gate_declaration_suffix(gate)
                    );
                }
                let _ = writeln!(
                    out,
                    "  Gates evaluated: those {}'s .arc/gates.toml declares, plus any {}'s adds",
                    state.target_branch, state.branch
                );
            }
            Blocker::AcceptanceProbesNotGreen => {
                for probe in report
                    .probes
                    .iter()
                    .filter(|probe| !probe.discriminating_at_head)
                {
                    if probe.undischargeable {
                        let _ = writeln!(
                            out,
                            "  - Probe `{}` cannot discharge: {}. Record a brief based on the \
                             revision the work started from",
                            probe.name,
                            undischargeable_reason(probe)
                        );
                        continue;
                    }
                    let _ = writeln!(
                        out,
                        "  - {}",
                        probe_blocker_line(&state.change_id, probe, true)
                    );
                }
            }
            Blocker::SiblingsUnchanged => {
                if let Some(siblings) = &report.siblings {
                    if let Some(error) = &siblings.error {
                        let _ = writeln!(
                            out,
                            "  - enforced `siblings` contract could not be evaluated: {error}; \
                             repair the git repository or update the brief's `siblings` block with a cause"
                        );
                    }
                    for path in &siblings.missing_changed {
                        let _ = writeln!(
                            out,
                            "  - declared `changed` sibling `{path}` was not touched in the \
                             current patchset's own diff; touch `{path}` and \
                             snapshot, or update the brief's `siblings` block with a cause"
                        );
                    }
                }
            }
            Blocker::SiblingsExcluded => {
                if let Some(siblings) = &report.siblings {
                    if let Some(error) = &siblings.error {
                        let _ = writeln!(
                            out,
                            "  - enforced `siblings` exclusions could not be evaluated: {error}; \
                             repair the git repository or revise the brief (`arc brief {}`)",
                            state.change_id
                        );
                    }
                    for entry in &siblings.excluded_touched {
                        let _ = writeln!(
                            out,
                            "  - excluded sibling {} was touched in the current patchset's own diff; \
                             revert the out-of-scope edit and snapshot, or revise the brief (`arc brief {}`)",
                            entry.format_markdown(),
                            state.change_id
                        );
                    }
                }
            }
            Blocker::ItemsUnproved => {
                if let Some(error) = &report.proof_check_error {
                    let _ = writeln!(
                        out,
                        "  - local journal could not be resolved or read, so proof-required \
                         progress items cannot be verified: {error}; repair or restore read \
                         access (try `arc journal doctor`)"
                    );
                }
                for item in &report.unproved_items {
                    let _ = writeln!(
                        out,
                        "  - `{}:{}` ({}) requires a covering, discriminating acceptance probe; \
                         declare one with `arc brief {} --probe <name>=<command> --for {}:{}` \
                         and discharge it at base and head",
                        item.topic, item.item, item.title, state.change_id, item.topic, item.item
                    );
                }
            }
            Blocker::HoldActive => {
                for hold in &report.holds {
                    let _ = writeln!(
                        out,
                        "  - hold `{}` by {}: {}",
                        hold.hold_event_id, hold.held_by, hold.reason
                    );
                }
            }
        }
        let _ = writeln!(out);
    }
    let notes = declaration_notes(report);
    if !notes.is_empty() {
        let _ = writeln!(out, "{notes}");
    }
    let _ = writeln!(out, "Next step: {}", next_step(report));
    out.push_str(&crate::guide::blocker_pointers(report.blockers()));
    out
}

/// `next_action` as its reader acts on it: a command with the change filled
/// in, or an instruction where no single command does it, followed by the
/// code in parentheses. Every human `Next step:` line is this; JSON carries
/// the code alone. A code without a rendering prints as itself.
pub fn next_step(report: &StatusReport) -> String {
    let code = report.next_action.as_str();
    let change = report.change_id.as_str();
    let review = format!("arc review {change} --verdict <verdict>");
    // An approval rejection is its own code: the policy's reason, which
    // already says what is wrong, so only the command follows it.
    if report.approval_rejection_reason.as_deref() == Some(code) {
        if report.verdict_contested {
            return format!("{code}: {review}");
        }
        return format!("{code}; ask a reviewer independent of the contributors to run: {review}");
    }
    let external = format!(
        "arc rounds external verdict {change} --verdict <verdict> --decided-by <who> --reference <ref> --revision <revision>"
    );
    let step = match code.split_once(':').unwrap_or((code, "")) {
        ("snapshot_replayed_head", _) => format!("arc snapshot {change} --verify; obtain fresh review or declare debt for the recorded patchset"),
        ("replay_provisional_ancestry", _) => format!("in the change checkout: git rebase {}; arc snapshot {change} --verify; obtain fresh review or debt", crate::context::shell_quote(&report.target_branch)),
        ("check_provisional", _) => format!("arc check {change} --provisional; acquire authority only through the replica offer protocol"),
        ("repair_gate_budgets", _) => "repair the declared gate budgets and total; arc guide gates".into(),
        ("inspect_gate_budget", gate) => format!("arc gates over {change} --gate {gate}; fix the cost, then arc verify {change} --gate {gate} --rerun"),
        ("none", "closed") => "nothing; the change is closed".to_string(),
        ("restore_branch", _) => match &report.latest_patchset {
            Some(patchset) => format!(
                "recreate branch {branch} at its newest patchset: git branch {branch} {}",
                patchset.head,
                branch = report.branch
            ),
            None => format!("recreate branch {}", report.branch),
        },
        ("restore_target", target) => format!(
            "restore target branch {target}; the change is judged by the declarations on it"
        ),
        ("recover_landing", attempt) => format!("arc land --recover {attempt}"),
        ("land_together", _) | ("withdraw_lands_with", _) => report
            .lands_with
            .as_ref()
            .map(|lands_with| lands_with.remedy(change))
            .unwrap_or_else(|| format!("arc land --together {change}")),
        ("repair_blockers", _) => {
            let withdrawals: String = dependencies_with_status(report, "wedged")
                .map(|dependency| format!(" --remove-blocked-by {dependency}"))
                .collect();
            format!(
                "withdraw the prerequisite closed without integrating, or name its replacement with --blocked-by: arc metadata {change}{withdrawals}"
            )
        }
        ("wait_for", _) => {
            let open = dependencies_with_status(report, "open").collect::<Vec<_>>();
            let waiting = if open.is_empty() {
                "the prerequisites".to_string()
            } else {
                open.join(", ")
            };
            format!("wait for {waiting} to integrate; arc is-blocked {change} --json reports them")
        }
        ("reauthor", commit) => format!(
            "commit {commit}: {}, then: arc snapshot {change}",
            crate::git_health::REAUTHOR
        ),
        ("rebase", _) => format!("arc rebase {change}"),
        ("snapshot", _) => format!("arc snapshot {change}"),
        ("triage_round_limit", _) => {
            let growth = if report.scope_growth_tripped() { " and scope growth threshold" } else { "" };
            format!("review round limit{growth} reached. The lead should run arc findings {change} and decide whether to narrow the repair, defer findings or extend the limit with arc rounds limit {change} <N|unlimited>")
        }
        ("triage_scope_growth", _) => format!(
            "scope growth threshold reached. The lead should run arc findings {change}, inspect the diff and decide whether to narrow the repair or revise the brief and run arc snapshot {change}"
        ),
        ("resolve_findings", _) => {
            let finding = report
                .open_blocking_findings
                .first()
                .map_or("<finding>", String::as_str);
            format!(
                "address blocking finding {finding}, then: arc resolve {change} {finding} --status resolved"
            )
        }
        ("release_hold", hold) => format!("arc hold {change} --release {hold}"),
        ("run_gate", gate) => format!("arc verify {change} --gate {gate}"),
        ("clean_worktree", gate) => format!(
            "commit or discard the worktree's uncommitted edits, then: arc verify {change} --gate {gate}"
        ),
        ("verify_against", target) => format!("arc verify {change} --against {target}"),
        ("run_probe", name) => match report.probes.iter().find(|probe| probe.name == name) {
            Some(probe) if probe.undischargeable => undischargeable_probe_step(report, probe),
            Some(probe) if probe.baseline_inconclusive_reason.is_some() => {
                match probe.baseline_inconclusive_reason.as_deref() {
                    Some("zero-tests") => format!(
                        "probe `{name}` baseline was inconclusive (zero-tests) at {}: overlay its \
                         test file with `arc brief {change} --probe-overlay {name}=<test-path> \
                         --cause-note <reason>` (or use a behavioral probe that runs against base), \
                         then rerun `arc verify {change} --probe {name} --probe-phase baseline`",
                        probe.baseline_revision
                    ),
                    Some("base-compile-error") => format!(
                        "probe `{name}` baseline was inconclusive (base-compile-error) at {}: \
                         overlaid test did not compile/import against base; update the probe to a \
                         behavioral check that compiles and runs against base",
                        probe.baseline_revision
                    ),
                    Some(reason) => format!(
                        "probe `{name}` baseline was inconclusive ({reason}) at {}: rerun \
                         `arc verify {change} --probe {name} --probe-phase baseline`",
                        probe.baseline_revision
                    ),
                    None => unreachable!(),
                }
            }
            Some(probe)
                if probe.baseline_result == "pass" && probe.baseline_timeout_failure.is_none() =>
            {
                format!(
                    "probe `{name}` passed at base {} (cannot discriminate; standing regression \
                     suites belong in `arc verify --command` or `.arc/gates.toml`): \
                     arc brief {change} --withdraw-probe {name} --cause-note <reason>",
                    probe.baseline_revision
                )
            }
            Some(probe)
                if probe.baseline_result != "fail"
                    || probe.baseline_timeout_failure.is_some()
                    || probe
                        .baseline_budget
                        .as_ref()
                        .is_some_and(|budget| !budget.accepted()) =>
            {
                format!(
                    "with {} checked out in the change's worktree: arc verify {change} --probe {name} --probe-phase baseline",
                    probe.baseline_revision
                )
            }
            _ => format!("arc verify {change} --probe {name}"),
        },
        ("repair_siblings", _) => format!(
            "repair the git diff or update the brief's `siblings` block with a cause: \
             arc brief {change} --cause-note \"...\" --body-file <file>"
        ),
        ("touch_sibling", path) => format!(
            "touch declared `changed` sibling `{path}` and run arc snapshot {change}, \
             or update the brief's `siblings` block with a cause"
        ),
        ("revert_excluded_sibling", path) => format!(
            "revert out-of-scope edit to excluded sibling `{path}` and run arc snapshot {change}, \
             or revise the brief with a cause: arc brief {change} --cause-note \"...\" --body-file <file>"
        ),
        ("repair_journal", _) => {
            "repair or restore read access to this project's journal so proof-required items can be checked (try `arc journal doctor`)".into()
        }
        ("prove_item", target) => format!(
            "bind and discharge a discriminating probe for `{target}`: \
             arc brief {change} --probe <name>=<command> --for {target}"
        ),
        ("declare_debt", _) => {
            format!("arc debt {change} --reason \"<what was read and what review is owed>\"")
        }
        ("iterating", "clear") => format!("arc iterating {change} --off"),
        ("external_changes_requested", _) => format!(
            "address the external reviewer's requested changes, then record their next decision: {external}"
        ),
        ("external_rejected", _) => format!(
            "revise what the external reviewer rejected, then record their next decision: {external}"
        ),
        ("comment-only", _) => format!(
            "address the comment-only verdict, record any new commits with arc snapshot {change}, then ask for a fresh verdict: {review}"
        ),
        ("changes-requested", _) => format!(
            "address the requested changes, record them with arc snapshot {change}, then ask for a fresh verdict: {review}"
        ),
        ("await_receiver", _) => {
            format!("send the change to its receiver, then record their decision: {external}")
        }
        ("integrate", _) if report.integration_mode == crate::integration::Mode::Provisional => format!("arc land {change} --provisional{}", report.provisional_staging_destination.as_ref().map(|branch| format!(" --into {}", crate::context::shell_quote(branch))).unwrap_or_default()),
        ("integrate", _) => format!("arc land {change}"),
        ("request_review", _) => {
            format!("ask a reviewer independent of the contributors to run: {review}")
        }
        _ => return code.to_string(),
    };
    format!("{step} ({code})")
}

/// The recovery for a probe its patchset's brief cannot discharge. A patchset
/// binds the brief that is latest when it is recorded, so the brief version a
/// probe can fail at comes first and the snapshot that binds it second. Once
/// a later version exists, that snapshot is all that remains, so a recovery
/// stopped between the two resumes rather than recording another version.
pub(super) fn undischargeable_probe_step(
    report: &StatusReport,
    probe: &crate::status::ProbeStatus,
) -> String {
    let change = report.change_id.as_str();
    let bound = probe.brief_version;
    let (contributors, note) = match contributor_arguments(report) {
        Ok(arguments) => (arguments, String::new()),
        Err(identity) => (
            "--contributors=<contributors>".to_string(),
            format!(
                ", with <contributors> chosen by hand: {identity:?} has no exact --contributors spelling, since the flag splits on commas and trims each name"
            ),
        ),
    };
    let snapshot = format!("arc snapshot {change} {contributors}");
    // Binding a later brief discharges nothing unless that brief is one the
    // probe can fail at.
    let later = report
        .brief
        .as_ref()
        .filter(|brief| {
            brief.version > bound
                && crate::status::probe_base_dischargeable(
                    brief.base_revision.as_deref(),
                    &probe.final_revision,
                )
        })
        .map(|brief| brief.version);
    if let Some(latest) = later {
        return format!("snapshot to bind the patchset to brief v{latest}{note}: {snapshot}");
    }
    format!(
        "as lead, record a brief based on the revision the work started from, redeclaring v{bound}'s probes, and snapshot to bind the patchset to it{note}: arc brief {change} --body-file <file> --base <revision the work started from> --cause-note \"<why v{bound} could not discharge its probes>\" --probes-json {} && {snapshot}",
        redeclared_probes(report)
    )
}

/// The latest patchset's effective contributors as `--contributors=`
/// arguments: its recorded set when nonempty, otherwise its effective author.
/// A snapshot that rebinds the same head to a later brief records the same
/// work, so it declares the same hands, which is also what a live claim held
/// by another actor requires of it.
///
/// Each identity is its own `--contributors=` argument, so one that begins
/// with `-` stays a value. The flag splits on commas and trims each name, so
/// an identity holding a comma or edge whitespace has no exact spelling; the
/// error is that identity.
pub(super) fn contributor_arguments(report: &StatusReport) -> Result<String, String> {
    let Some(patchset) = &report.latest_patchset else {
        return Ok("--contributors=<contributors>".to_string());
    };
    let identities = if patchset.contributors.is_empty() {
        vec![patchset.effective_author()]
    } else {
        patchset.contributors.iter().map(String::as_str).collect()
    };
    identities
        .into_iter()
        .map(|identity| {
            if identity.is_empty() || identity.contains(',') || identity.trim() != identity {
                Err(identity.to_string())
            } else {
                Ok(format!("--contributors={}", shell_word(identity)))
            }
        })
        .collect::<Result<Vec<_>, _>>()
        .map(|arguments| arguments.join(" "))
}

/// `value` as one shell word: bare when it holds nothing a shell interprets.
pub(super) fn shell_word(value: &str) -> String {
    let plain = !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.:@/+=,%".contains(c));
    if plain {
        value.to_string()
    } else {
        crate::context::shell_quote(value)
    }
}

/// The patchset's brief's probes as a shell-quoted `--probes-json` argument.
/// A brief version declares only the probes it is given, so a version that
/// replaces an undischargeable one restates every probe or drops it.
pub(super) fn redeclared_probes(report: &StatusReport) -> String {
    let probes: Vec<crate::model::AcceptanceProbe> = report
        .probes
        .iter()
        .map(|probe| crate::model::AcceptanceProbe {
            name: probe.name.clone(),
            command: probe.command.clone(),
            budget_ms: probe.declared_budget_ms,
            timeout_seconds: probe.declared_timeout_seconds,
            items: probe.items.clone(),
            overlay_paths: probe.overlay_paths.clone(),
        })
        .collect();
    let json = serde_json::to_string(&probes).unwrap_or_default();
    crate::context::shell_quote(&json)
}

pub(super) fn dependencies_with_status<'a>(
    report: &'a StatusReport,
    status: &'a str,
) -> impl Iterator<Item = &'a str> {
    report
        .blocker_status
        .blockers_ready
        .iter()
        .filter(move |dependency| dependency.status == status)
        .map(|dependency| dependency.change_id.as_str())
}

/// The required gates that do not answer for the head, and why each does not.
///
/// It reads the same gate statuses readiness is decided from, so what it lists
/// is what `check` refuses for rather than a second opinion about the same
/// evidence.
pub fn gates_owed(report: &StatusReport) -> String {
    let mut out = String::new();
    if report.gates.is_empty() {
        let _ = writeln!(
            out,
            "gates: no gates declared for profile {}; nothing was evaluated",
            report.profile
        );
        return out;
    }
    let owed: Vec<&GateStatus> = report
        .gates
        .iter()
        .filter(|gate| !gate.green_at_head)
        .collect();
    if owed.is_empty() {
        if let Some(tree) = report
            .gates
            .first()
            .and_then(|gate| gate.evaluated_tree.as_deref())
        {
            let _ = writeln!(
                out,
                "gates: every required gate is green at merged tree {}",
                short_revision(tree)
            );
        } else {
            let _ = writeln!(out, "gates: every required gate is green at head");
        }
        return out;
    }
    let _ = writeln!(out, "gates owed:");
    for gate in owed {
        let head_note = gate
            .branch_head_evidence
            .as_ref()
            .filter(|ev| ev.green)
            .map(|ev| {
                format!(
                    " (passed at branch-head tree {}, {})",
                    short_revision(&ev.tree),
                    ev.event_id
                )
            })
            .unwrap_or_default();
        let _ = writeln!(
            out,
            "  - `{}` at {}: {}{head_note}{}",
            gate.name,
            gate_scope(gate),
            gate.not_green_reason().unwrap_or_default(),
            gate_declaration_suffix(gate)
        );
    }
    out
}

pub(super) fn blocker_title(blocker: Blocker) -> &'static str {
    match blocker {
        Blocker::IntegrationMode => "integration mode refused",
        Blocker::Closed => "change closed",
        Blocker::BranchMissing => "branch missing",
        Blocker::TargetUnreadable => "target declarations unreadable",
        Blocker::ForkBranch => "change sits on fork work",
        Blocker::Iterating => "change is iterating",
        Blocker::BlockedByChanges => "prerequisite changes unresolved",
        Blocker::LandingPending => "a landing attempt is pending",
        Blocker::LandsWith => "must land together",
        Blocker::ReservedIdentity => "commit with a reserved-domain address",
        Blocker::NeedsRebase => {
            "target branch requires rebase under the selected integration shape"
        }
        Blocker::MergedTreeUnevaluated => "merged tree has no gate evidence",
        Blocker::BlockingFindings => "open blocking findings",
        Blocker::NoValidApproval => "missing or stale approval",
        Blocker::GatesNotGreen => "required gates not green",
        Blocker::AcceptanceProbesNotGreen => "acceptance probes not discriminating",
        Blocker::SiblingsUnchanged => "declared changed siblings untouched",
        Blocker::SiblingsExcluded => "excluded siblings touched",
        Blocker::ItemsUnproved => "proof-required progress items unproved",
        Blocker::HoldActive => "hold active",
    }
}

pub(super) fn check_condition_entry(
    blocker: Blocker,
    state: &ChangeState,
    report: &StatusReport,
) -> (String, String) {
    match blocker {
        Blocker::IntegrationMode => (
            "integration mode allowed".to_string(),
            report
                .integration_mode_refusal
                .clone()
                .unwrap_or_else(|| "integration mode refused".to_string()),
        ),
        Blocker::Closed => (
            "change is open".to_string(),
            "change is already closed".to_string(),
        ),
        Blocker::BranchMissing => (
            "branch present".to_string(),
            format!("branch `{}` is missing", state.branch),
        ),
        Blocker::TargetUnreadable => (
            "target declarations readable".to_string(),
            format!(
                "target `{}` cannot be resolved, so the declarations the change is judged by \
                 could not be read",
                state.target_branch
            ),
        ),
        Blocker::LandingPending => {
            let attempt = report.pending_landing.as_deref().unwrap_or("?");
            (
                "no landing attempt in progress".to_string(),
                format!(
                    "landing {attempt} holds this change; finish it with `arc land --recover \
                     {attempt}`"
                ),
            )
        }
        Blocker::ForkBranch => {
            let slug = report.fork.as_deref().unwrap_or(state.branch.as_str());
            (
                "not an unintegrated fork branch".to_string(),
                crate::commands::fork::integrate_refusal(&state.branch, slug),
            )
        }
        Blocker::Iterating => (
            "integration scope is cleared".to_string(),
            format!(
                "change declares it is iterating; clear it with `arc iterating {} --off`",
                state.change_id
            ),
        ),
        Blocker::BlockedByChanges => (
            "prerequisites satisfy selected mode".to_string(),
            report
                .blocker_status
                .blockers_ready
                .iter()
                .filter(|dependency| {
                    !dependency.integrated
                        && !report
                            .provisional_prerequisites
                            .iter()
                            .any(|reference| reference.change_id == dependency.change_id)
                })
                .map(|dependency| {
                    format!(
                        "{} (`{}`): {}",
                        dependency.slug, dependency.change_id, dependency.status
                    )
                })
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        Blocker::LandsWith => (
            "no unfulfilled lands-with constraint".to_string(),
            report
                .lands_with
                .as_ref()
                .map(|lands_with| {
                    crate::commands::land::describe_block(&state.change_id, lands_with)
                })
                .unwrap_or_else(|| {
                    "change must land together with its declared partner(s)".to_string()
                }),
        ),
        Blocker::ReservedIdentity => (
            "commit identities name people".to_string(),
            report.reserved_identity.clone().unwrap_or_default(),
        ),
        Blocker::NeedsRebase => (
            "rebased on target".to_string(),
            format!(
                "target `{}` moved with conflicting changes",
                state.target_branch
            ),
        ),
        Blocker::MergedTreeUnevaluated => {
            let merged_short = report
                .merged_tree
                .as_deref()
                .map(short_revision)
                .unwrap_or("unknown");
            let mut detail = format!(
                "no required gate has run against prospective merged tree {merged_short} (merging \
                 into `{}`); run `arc verify --against {}`",
                state.target_branch, state.target_branch
            );
            if let Some(head_tree) = report.head_tree.as_deref() {
                let passed_at_head: Vec<&str> = report
                    .gates
                    .iter()
                    .filter(|gate| {
                        gate.branch_head_evidence
                            .as_ref()
                            .is_some_and(|ev| ev.green)
                    })
                    .map(|gate| gate.name.as_str())
                    .collect();
                if !passed_at_head.is_empty() {
                    detail.push_str(&format!(
                        "\nbranch-head tree {} passed ({}), but `{}` moved so prospective \
                         merged tree {merged_short} still needs verification",
                        short_revision(head_tree),
                        passed_at_head.join(", "),
                        state.target_branch
                    ));
                }
            }
            ("merged tree evaluated".to_string(), detail)
        }
        Blocker::BlockingFindings => (
            "no open blocking findings".to_string(),
            report
                .findings
                .iter()
                .filter(|finding| report.open_blocking_findings.contains(&finding.id))
                .map(|finding| {
                    let missing_commit = finding
                        .resolution_commit_status
                        .as_ref()
                        .filter(|status| status.leaves_open())
                        .and_then(crate::status::ResolutionCommitStatus::reason_summary)
                        .map(|reason| format!(" ({reason})"))
                        .unwrap_or_default();
                    format!(
                        "`{}` [{:?}] {}{}{missing_commit}",
                        finding.id,
                        finding.severity,
                        finding.summary,
                        finding_era(finding, report)
                    )
                })
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        Blocker::NoValidApproval => (
            "valid approval at head".to_string(),
            report
                .approval_rejection_reason
                .clone()
                .unwrap_or_else(|| "current head has no valid approval".into()),
        ),
        Blocker::GatesNotGreen => {
            // No declared gate is a satisfied condition nothing was checked
            // against, and a reader must not take the tick for a pass.
            let label = if report.gates.is_empty() {
                format!("no gates declared for profile {}", state.profile)
            } else {
                "required gates green".to_string()
            };
            let detail = report
                .gates
                .iter()
                .filter(|gate| !gate.green_at_head)
                .map(|gate| {
                    let head_note = gate
                        .branch_head_evidence
                        .as_ref()
                        .filter(|ev| ev.green)
                        .map(|ev| {
                            format!(
                                " (passed at branch-head tree {}, {})",
                                short_revision(&ev.tree),
                                ev.event_id
                            )
                        })
                        .unwrap_or_default();
                    format!(
                        "gate `{}` is not green at {}: {}{head_note}{}",
                        gate.name,
                        gate_scope(gate),
                        gate.not_green_reason().unwrap_or_default(),
                        gate_declaration_suffix(gate)
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            (label, detail)
        }
        Blocker::AcceptanceProbesNotGreen => (
            "declared acceptance probes discriminate".to_string(),
            report
                .probes
                .iter()
                .filter(|probe| !probe.discriminating_at_head)
                .map(|probe| {
                    if probe.undischargeable {
                        return format!(
                            "probe `{}` cannot discharge: {}",
                            probe.name,
                            undischargeable_reason(probe)
                        );
                    }
                    probe_blocker_line(&state.change_id, probe, false)
                })
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        Blocker::SiblingsUnchanged => (
            "declared changed siblings touched".to_string(),
            report
                .siblings
                .as_ref()
                .filter(|siblings| siblings.enforces_missing_changed())
                .map(|siblings| {
                    let mut lines = Vec::new();
                    if let Some(error) = &siblings.error {
                        lines.push(error.clone());
                    }
                    lines.extend(siblings.missing_changed.iter().map(|path| {
                        format!(
                            "declared `changed` sibling `{path}` was not touched in the \
                             patchset's own diff"
                        )
                    }));
                    lines.join("\n")
                })
                .unwrap_or_default(),
        ),
        Blocker::SiblingsExcluded => (
            "excluded siblings untouched".to_string(),
            report
                .siblings
                .as_ref()
                .filter(|siblings| siblings.enforces_excluded())
                .map(|siblings| {
                    let mut lines = Vec::new();
                    if !siblings.enforces_missing_changed() {
                        if let Some(error) = &siblings.error {
                            lines.push(error.clone());
                        }
                    }
                    lines.extend(siblings.excluded_touched.iter().map(|entry| {
                        format!(
                            "excluded sibling {} was touched in the patchset's own diff",
                            entry.format_markdown()
                        )
                    }));
                    lines.join("\n")
                })
                .unwrap_or_default(),
        ),
        Blocker::ItemsUnproved => {
            let mut details = Vec::new();
            if let Some(error) = &report.proof_check_error {
                details.push(format!(
                    "local journal unreadable: cannot verify proof-required items: {error}"
                ));
            }
            details.extend(report.unproved_items.iter().map(|item| {
                format!(
                    "`{}:{}` ({}) lacks a covering discriminating probe; run \
                     `arc brief {} --probe <name>=<command> --for {}:{}`",
                    item.topic, item.item, item.title, state.change_id, item.topic, item.item
                )
            }));
            (
                "proof-required progress items covered by discriminating probes".to_string(),
                details.join("\n"),
            )
        }
        Blocker::HoldActive => (
            "no active hold".to_string(),
            report
                .holds
                .iter()
                .map(|hold| format!("hold `{}`: {}", hold.hold_event_id, hold.reason))
                .collect::<Vec<_>>()
                .join("\n"),
        ),
    }
}

/// Full integration-readiness checklist: every gate condition, passing or
/// failing, in exit-code precedence order. Unlike `blocker_explanation`
/// (which lists only blockers), this renders the complete evaluation so a
/// reviewer sees what already passes alongside what does not.
pub fn check_explanation(state: &ChangeState, report: &StatusReport) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "Integration readiness for {}", state.change_id);
    if let Some(line) = merged_tree_line(report) {
        let _ = writeln!(out, "{line}");
    }
    if report.danger.range_note().is_some() {
        let _ = writeln!(
            out,
            "danger scope: {} ({})",
            if report.danger.dangerous {
                "dangerous"
            } else {
                "not dangerous"
            },
            report.danger.explain()
        );
    }
    let _ = writeln!(out);

    let blocked = |blocker: Blocker| report.blockers().contains(&blocker);
    for blocker in crate::blockers::PRIORITY {
        let (label, detail) = check_condition_entry(blocker, state, report);
        if blocked(blocker) {
            let _ = writeln!(out, "  [ ] {label}");
            if !detail.is_empty() {
                for line in detail.lines() {
                    let _ = writeln!(out, "        {line}");
                }
            }
        } else {
            let _ = writeln!(out, "  [x] {label}");
        }
        match blocker {
            Blocker::GatesNotGreen => {
                // A green gate answers whether it passes, not whether it could have
                // failed, nor which run said so. Neither question has a blocker or an
                // exit code, so the checklist is the only place a reader meets them.
                for gate in &report.gates {
                    let suffix = format!(
                        "{}{}",
                        inheritance_suffix(gate),
                        discrimination_suffix(gate)
                    );
                    if !suffix.is_empty() {
                        let _ = writeln!(out, "        gate `{}`:{suffix}", gate.name);
                    }
                }
            }
            Blocker::SiblingsExcluded => {
                if let Some(siblings) = &report.siblings {
                    if !siblings.enforces_missing_changed() && !siblings.missing_changed.is_empty()
                    {
                        let _ = writeln!(
                            out,
                            "        advisory: missing declared `changed` sibling(s): {}",
                            siblings.missing_changed.join(", ")
                        );
                    }
                    if !siblings.enforces_excluded() && !siblings.excluded_touched.is_empty() {
                        let items = siblings
                            .excluded_touched
                            .iter()
                            .map(crate::siblings::ExcludedTouched::format_detail)
                            .collect::<Vec<_>>()
                            .join(", ");
                        let _ = writeln!(out, "        advisory: excluded scope touched: {items}");
                    }
                    if !siblings.undeclared_scope.is_empty() {
                        let _ = writeln!(
                            out,
                            "        advisory: undeclared scope: {}",
                            siblings.undeclared_scope.join(", ")
                        );
                    }
                    if !siblings.conflicts.is_empty() {
                        let _ = writeln!(
                            out,
                            "        advisory: siblings conflict (resolved as `changed`): {}",
                            siblings.conflicts.join(", ")
                        );
                    }
                }
            }
            _ => {}
        }
    }

    let notes = declaration_notes(report);
    if !notes.is_empty() {
        let _ = writeln!(out);
        out.push_str(&notes);
    }
    let _ = writeln!(out);
    if report.integrate_ready() {
        let _ = writeln!(out, "Ready to integrate (exit 0)");
    } else {
        let code = crate::status::check_exit_code(report);
        let first = report
            .blockers()
            .first()
            .map(|blocker| blocker.as_str())
            .unwrap_or("blocked");
        let _ = writeln!(out, "Exit code: {code} ({first})");
    }
    out.push_str(&crate::guide::blocker_pointers(report.blockers()));
    out
}
