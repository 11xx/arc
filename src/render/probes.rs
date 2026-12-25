/// Why a declared probe has no revision pair that could discharge it.
pub(super) fn undischargeable_reason(probe: &crate::status::ProbeStatus) -> &'static str {
    if probe.baseline_revision.is_empty() {
        "its brief records no base revision, so there is nothing for it to fail at"
    } else {
        "its brief's base is the head under review, so no run produces both a Fail and a Pass"
    }
}

pub(super) fn probe_bounds_suffix(budget_ms: Option<u64>, timeout_seconds: Option<u64>) -> String {
    let mut parts = Vec::new();
    if let Some(ms) = budget_ms {
        parts.push(format!("budget {}", crate::gate_budget::duration(ms)));
    }
    if let Some(seconds) = timeout_seconds {
        parts.push(format!(
            "timeout {}",
            crate::commands::format_duration(seconds)
        ));
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!(" [{}]", parts.join(", "))
    }
}

pub(super) fn probe_phase_detail(
    result: &str,
    run_ms: Option<u64>,
    timeout_failure: Option<crate::status::ProbeTimeoutFailure>,
    budget: Option<&crate::gate_budget::BudgetJudgement>,
    inconclusive_reason: Option<&str>,
    overlaid_paths: &[String],
) -> String {
    let overlay_suffix = if overlaid_paths.is_empty() {
        String::new()
    } else {
        format!(" [overlay: {}]", overlaid_paths.join(", "))
    };
    if let Some(reason) = inconclusive_reason {
        let base = match run_ms {
            Some(ms) => format!("{result} ({reason}, {})", crate::gate_budget::duration(ms)),
            None => format!("{result} ({reason})"),
        };
        return format!("{base}{overlay_suffix}");
    }
    if let Some(failure) = timeout_failure {
        let base = match failure {
            crate::status::ProbeTimeoutFailure::TimedOut => match run_ms {
                Some(ms) => format!(
                    "{result} (timed out, ran {})",
                    crate::gate_budget::duration(ms)
                ),
                None => format!("{result} (timed out)"),
            },
            crate::status::ProbeTimeoutFailure::ExceededLiveTimeout {
                run_ms,
                timeout_seconds,
            } => format!(
                "{result} (exceeded timeout, ran {} of {})",
                crate::gate_budget::duration(run_ms),
                crate::commands::format_duration(timeout_seconds)
            ),
            crate::status::ProbeTimeoutFailure::UnmeasuredForTimeout { timeout_seconds } => {
                format!(
                    "{result} (unmeasured for timeout {})",
                    crate::commands::format_duration(timeout_seconds)
                )
            }
        };
        return format!("{base}{overlay_suffix}");
    }
    let base = match budget {
        Some(judgement) => match judgement.verdict {
            crate::gate_budget::BudgetVerdict::OverBudget => {
                let ran = judgement
                    .run_ms
                    .or(run_ms)
                    .map(crate::gate_budget::duration)
                    .unwrap_or_else(|| "?".into());
                let limit = judgement
                    .budget_ms
                    .map(crate::gate_budget::duration)
                    .unwrap_or_else(|| "?".into());
                format!("{result} (over budget, ran {ran} of {limit})")
            }
            crate::gate_budget::BudgetVerdict::Unmeasured => {
                let limit = judgement
                    .budget_ms
                    .map(crate::gate_budget::duration)
                    .unwrap_or_else(|| "?".into());
                format!("{result} (unmeasured for budget {limit})")
            }
            crate::gate_budget::BudgetVerdict::Excused => {
                let ran = judgement
                    .run_ms
                    .or(run_ms)
                    .map(crate::gate_budget::duration)
                    .unwrap_or_else(|| "?".into());
                let note = crate::gate_budget::acceptance_line(judgement)
                    .unwrap_or_else(|| "accepted over budget".into());
                format!("{result} ({ran}; {note})")
            }
            _ => match run_ms {
                Some(ms) => format!("{result} ({})", crate::gate_budget::duration(ms)),
                None => result.to_string(),
            },
        },
        None => match run_ms {
            Some(ms) => format!("{result} ({})", crate::gate_budget::duration(ms)),
            None => result.to_string(),
        },
    };
    format!("{base}{overlay_suffix}")
}

pub(super) fn probe_budget_failure(
    phase: &str,
    judgement: Option<&crate::gate_budget::BudgetJudgement>,
) -> Option<String> {
    let judgement = judgement?;
    if judgement.accepted() {
        return None;
    }
    let limit = judgement
        .budget_ms
        .map(crate::gate_budget::duration)
        .unwrap_or_else(|| "?".into());
    Some(match judgement.verdict {
        crate::gate_budget::BudgetVerdict::OverBudget => {
            let ran = judgement
                .run_ms
                .map(crate::gate_budget::duration)
                .unwrap_or_else(|| "?".into());
            format!("{phase} over budget (ran {ran} of {limit})")
        }
        crate::gate_budget::BudgetVerdict::Unmeasured => {
            format!("{phase} unmeasured for budget {limit}")
        }
        _ => format!("{phase} budget refused"),
    })
}

pub(super) fn probe_timeout_blocker_reason(
    phase: &str,
    failure: crate::status::ProbeTimeoutFailure,
) -> Option<String> {
    match failure {
        crate::status::ProbeTimeoutFailure::TimedOut => None,
        crate::status::ProbeTimeoutFailure::ExceededLiveTimeout {
            run_ms,
            timeout_seconds,
        } => Some(format!(
            "{phase} exceeded timeout (ran {} of {})",
            crate::gate_budget::duration(run_ms),
            crate::commands::format_duration(timeout_seconds)
        )),
        crate::status::ProbeTimeoutFailure::UnmeasuredForTimeout { timeout_seconds } => {
            Some(format!(
                "{phase} unmeasured for timeout {}",
                crate::commands::format_duration(timeout_seconds)
            ))
        }
    }
}

pub(super) fn probe_blocker_line(
    change_id: &str,
    probe: &crate::status::ProbeStatus,
    capitalized: bool,
) -> String {
    let label = if capitalized { "Probe" } else { "probe" };
    let baseline_killed = matches!(
        probe.baseline_timeout_failure,
        Some(crate::status::ProbeTimeoutFailure::TimedOut)
    );
    let final_killed = matches!(
        probe.final_timeout_failure,
        Some(crate::status::ProbeTimeoutFailure::TimedOut)
    );
    let mut specific_issues = Vec::new();
    if baseline_killed {
        specific_issues.push(format!(
            "baseline timed out at `{}`",
            probe.baseline_revision
        ));
    } else if probe.baseline_result == "fail" {
        if let Some(reason) = probe
            .baseline_timeout_failure
            .and_then(|failure| probe_timeout_blocker_reason("baseline", failure))
            .or_else(|| probe_budget_failure("baseline", probe.baseline_budget.as_ref()))
        {
            specific_issues.push(reason);
        }
    }
    if final_killed {
        specific_issues.push(format!("final timed out at `{}`", probe.final_revision));
    } else if probe.final_result == "pass" {
        if let Some(reason) = probe
            .final_timeout_failure
            .and_then(|failure| probe_timeout_blocker_reason("final", failure))
            .or_else(|| probe_budget_failure("final", probe.final_budget.as_ref()))
        {
            specific_issues.push(reason);
        }
    }
    if let Some(reason) = probe.baseline_inconclusive_reason.as_deref() {
        let explanation = match reason {
            "zero-tests" => format!(
                "baseline inconclusive (zero-tests) at `{}` (no tests ran at base; overlay the \
                 test file with `arc brief {change_id} --probe-overlay {}=<test-path> \
                 --cause-note <reason>` or use a behavioral probe that runs against base)",
                probe.baseline_revision, probe.name
            ),
            "base-compile-error" => format!(
                "baseline inconclusive (base-compile-error) at `{}` (overlaid test failed to \
                 compile or import against base; use a behavioral probe that compiles and runs \
                 against base)",
                probe.baseline_revision
            ),
            other => format!(
                "baseline inconclusive ({other}) at `{}` (does not prove discrimination)",
                probe.baseline_revision
            ),
        };
        let mut parts = vec![explanation];
        if probe.final_result != "pass" && !final_killed {
            parts.push(format!(
                "needs {} at `{}`",
                if capitalized { "Pass" } else { "pass" },
                probe.final_revision
            ));
        }
        parts.extend(specific_issues);
        return format!("{label} `{}`: {}", probe.name, parts.join("; "));
    }
    if probe.baseline_result == "pass" && !baseline_killed {
        let mut parts = vec![format!(
            "baseline passed at `{}` (cannot discriminate this change; standing regression \
             suites belong in `arc verify --command` or `.arc/gates.toml`; withdraw with \
             `arc brief {change_id} --withdraw-probe {} --cause-note <reason>`)",
            probe.baseline_revision, probe.name
        )];
        if probe.final_result != "pass" && !final_killed {
            parts.push(format!(
                "needs {} at `{}`",
                if capitalized { "Pass" } else { "pass" },
                probe.final_revision
            ));
        }
        parts.extend(specific_issues);
        return format!("{label} `{}`: {}", probe.name, parts.join("; "));
    }
    if specific_issues.is_empty() {
        return format!(
            "{label} `{}` needs {} at `{}` and {} at `{}`",
            probe.name,
            if capitalized { "Fail" } else { "fail" },
            probe.baseline_revision,
            if capitalized { "Pass" } else { "pass" },
            probe.final_revision
        );
    }
    let mut parts = Vec::new();
    if probe.baseline_result != "fail" && !baseline_killed {
        parts.push(format!(
            "needs {} at `{}`",
            if capitalized { "Fail" } else { "fail" },
            probe.baseline_revision
        ));
    }
    if probe.final_result != "pass" && !final_killed {
        parts.push(format!(
            "needs {} at `{}`",
            if capitalized { "Pass" } else { "pass" },
            probe.final_revision
        ));
    }
    parts.extend(specific_issues);
    format!("{label} `{}`: {}", probe.name, parts.join("; "))
}

/// Flatten stored free text into one line, for surfaces whose structure a
/// stray newline would break: a log row, a Markdown bullet, a section list.
/// The ledger keeps the body verbatim; only the rendering is flattened.
pub(crate) fn one_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The events a kept fact cites, as a suffix; empty when it cites none.
pub(crate) fn kept_citations(cites: &[String]) -> String {
    if cites.is_empty() {
        String::new()
    } else {
        format!(" (cites {})", cites.join(", "))
    }
}
