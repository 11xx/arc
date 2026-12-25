use super::*;

/// One advisory: something a lead should know before integrating, which is
/// deliberately not a blocker. An orchestrator's review is a valid review
/// unless a project's policy says otherwise, so arc reports the shape of the
/// review and lets the project judge it.
#[derive(Debug, Clone, Serialize)]
pub struct Advisory {
    /// Stable machine-readable kind, so a consumer can act on one advisory
    /// without parsing prose.
    pub code: &'static str,
    pub detail: String,
}

/// Advise a changelog record unless the change has one or the invoking
/// checkout declares that the repository keeps no changelog. An unreadable
/// declaration retains the advice and warns; advice never blocks integration.
pub fn missing_changelog_advisory(state: &ChangeState, cwd: Option<&Path>) -> Option<Advisory> {
    if state.changelog.is_some() {
        return None;
    }
    if cwd.is_some_and(|cwd| crate::commands::advisory_changelog_none(cwd).is_some()) {
        return None;
    }
    Some(Advisory {
        code: "no-changelog-entry",
        detail: format!(
            "no changelog entry on {id}; record one with `arc changelog {slug} --category CATEGORY --body-file FILE`, or that it needs none with `arc changelog {slug} --none --reason TEXT`",
            id = state.change_id,
            slug = state.slug
        ),
    })
}

/// The authoring model coordinates the ledger records for each patchset a
/// verdict names, where policy asks for an independent reviewer. Commit text
/// is not consulted: a range whose ledger records no model names nobody here,
/// and the read is judged by the identities the ledger does hold.
pub(super) fn reviewed_patchset_implementers(
    state: &ChangeState,
    policy: &PolicyFile,
) -> BTreeMap<String, Vec<String>> {
    if !policy.policy.forbid_self_approval {
        return BTreeMap::new();
    }
    let mut read = BTreeMap::new();
    for patchset in state.patchsets.iter().filter(|patchset| {
        state
            .verdicts
            .iter()
            .any(|verdict| verdict.patchset_id == patchset.id)
    }) {
        let production = state
            .debt
            .as_ref()
            .and_then(|debt| debt.production.as_ref());
        let ledger = state.authoring_model_values(patchset, production);
        if !ledger.is_empty() {
            read.insert(patchset.id.clone(), ledger);
        }
    }
    read
}

/// The brief's author, when every verdict on `final_patchset` came from it.
///
/// Verdicts on the patchset that is shipping — not the review map, whose rows
/// count a reviewer's whole history. A reviewer who approved an earlier
/// patchset and only filed a finding on this one has approved nothing here,
/// and one who filed only findings has approved nothing at all; counting
/// either would answer a question about the wrong window.
pub(super) fn reviewed_only_by_brief_author<'a>(
    state: &'a ChangeState,
    final_patchset: &state::Patchset,
) -> Option<&'a str> {
    let covering_reviewers = state
        .verdicts
        .iter()
        .filter(|verdict| {
            verdict.patchset_id == final_patchset.id
                && state.review_eligible(&verdict.event_id, &verdict.origin_replica_id)
        })
        .map(|verdict| {
            verdict
                .on_behalf_of
                .as_deref()
                .unwrap_or(verdict.actor.as_str())
        });
    match (
        state.brief_author_for(final_patchset),
        state.reviewed_only_by_brief_author(final_patchset, covering_reviewers),
    ) {
        (Some(author), Some(true)) => Some(author),
        _ => None,
    }
}

/// Advice on the contribution trailers of the commits in `target..head`:
/// projected lines a commit lacks, and role lines whose value is no fresh
/// coordinate. Advice only; neither alters integration authorization, `ready`
/// or the exit code.
pub(crate) fn role_trailer_advisories(
    state: &ChangeState,
    cwd: &Path,
    target: Option<&str>,
    head: Option<&str>,
    policy: &PolicyFile,
    danger: &DangerScope,
) -> Vec<Advisory> {
    let (Some(target), Some(head)) = (target, head) else {
        return Vec::new();
    };
    let unreadable = |detail: String| {
        vec![Advisory {
            code: "contribution-trailers-unreadable",
            detail,
        }]
    };
    let messages = match gitio::range_messages(cwd, target, head) {
        Ok(messages) => messages,
        Err(error) => {
            return unreadable(format!(
                "could not inspect contribution trailers: {error:#}"
            ))
        }
    };
    missing_role_trailers_advisory(state, cwd, head, policy, danger, &messages)
        .into_iter()
        .chain(placeholder_role_trailers_advisory(&messages))
        .chain(single_participant_role_trailers_advisory(
            &messages,
            |value| crate::trailers::contributors_at(state, value),
        ))
        .collect()
}

/// Projected contribution lines a commit lacks. Only fresh coordinates from
/// `trailers::for_change` (`Planned-by`, `Implemented-by`, `Reviewed-by`,
/// `Orchestrated-by`) scoped to each commit's patchset and orchestration phase
/// are advised: unresolved or placeholder values are notes in `arc trailers`,
/// and no remedy appends a line that names nobody or credits unrelated earlier
/// commits.
pub(super) fn missing_role_trailers_advisory(
    state: &ChangeState,
    cwd: &Path,
    head: &str,
    policy: &PolicyFile,
    danger: &DangerScope,
    messages: &[(String, Vec<u8>)],
) -> Option<Advisory> {
    let review = crate::trailers::ReviewProjection {
        current_head: Some(head),
        policy,
        danger,
    };
    let raw_commits = if crate::trailers::needs_commit_graph(state, messages, head) {
        let revisions: Vec<&str> = messages.iter().map(|(sha, _)| sha.as_str()).collect();
        gitio::read_commits(cwd, &revisions).ok()
    } else {
        None
    };
    let range_commits: Vec<crate::trailers::RangeCommit<'_>> = match &raw_commits {
        Some(raw) if raw.len() == messages.len() => messages
            .iter()
            .zip(raw)
            .map(|((sha, msg), commit)| crate::trailers::RangeCommit {
                sha: sha.as_str(),
                message: msg.as_slice(),
                parents: Some(commit.parents.as_slice()),
            })
            .collect(),
        _ => messages
            .iter()
            .map(|(sha, msg)| crate::trailers::RangeCommit {
                sha: sha.as_str(),
                message: msg.as_slice(),
                parents: None,
            })
            .collect(),
    };
    let scoped = crate::trailers::scoped_for_commits(state, &review, &range_commits, &[]);
    let missing = crate::trailers::missing_scoped_in_range(&scoped, &range_commits);
    if missing.is_empty() {
        return None;
    }
    let first = messages
        .iter()
        .find(|(commit, _)| missing.iter().any(|(_, commits)| commits.contains(commit)))
        .map(|(commit, _)| commit.as_str())?;
    let details = missing
        .iter()
        .map(|(line, commits)| format!("{line} (missing on {})", commits.join(", ")))
        .collect::<Vec<_>>()
        .join("; ");
    // A bulk `arc rewrite trailers --from <first> --append ...` rewrites every
    // commit returned by `gitio::commits_from(cwd, first, head)` — which on a
    // merge DAG can include sibling commits outside `first`'s ancestry. Offer
    // that alternative only when the exact rewrite set is readable, stays
    // inside `target..head`, and accepts every missing line under commit
    // scoping without violating the single-participant rule.
    let by_commit: BTreeMap<&str, (&[u8], &[String])> = messages
        .iter()
        .zip(&scoped.per_commit)
        .map(|((commit, message), applicable)| {
            (commit.as_str(), (message.as_slice(), applicable.as_slice()))
        })
        .collect();
    let missing_lines: Vec<String> = missing.iter().map(|(line, _)| line.clone()).collect();
    let bulk_safe = gitio::commits_from(cwd, first, head)
        .ok()
        .filter(|range| !range.is_empty())
        .is_some_and(|range| {
            range.iter().all(|commit| {
                by_commit
                    .get(commit.as_str())
                    .is_some_and(|(message, applicable)| {
                        let rewritten = crate::trailers::edit(message, &[], &missing_lines);
                        missing_lines.iter().all(|line| applicable.contains(line))
                            && !crate::trailers::introduces_single_participant_issue(
                                message, &rewritten,
                            )
                    })
            })
        });
    let remedy = if bulk_safe {
        let append = missing
            .iter()
            .map(|(line, _)| format!(" --append {}", crate::context::shell_quote(line)))
            .collect::<String>();
        format!("`arc history rewrite trailers --sync` (or `arc history rewrite trailers --from {first}{append}`)")
    } else {
        "`arc history rewrite trailers --sync`".to_string()
    };
    let detail = if policy.contribution.is_none() && policy.trailers.auto {
        format!(
            "projected contribution trailers missing: {details}; `arc land` and `arc land --together` \
             auto-stamp them by default (or run {remedy} before integration for PRs or with \
             `--no-trailers`); appending complete role trailers preserves approvals, debt waivers, \
             and gates"
        )
    } else {
        format!(
            "projected contribution trailers missing: {details}; before integration run \
             {remedy}; appending complete role trailers preserves approvals, debt waivers, \
             and gates"
        )
    };
    Some(Advisory {
        code: "missing-contribution-trailers",
        detail,
    })
}

/// Commit role lines whose value carries a placeholder or a session id, or
/// is a person without an email: what `arc instructions git --check` reports
/// as `placeholder`.
pub(super) fn placeholder_role_trailers_advisory(
    messages: &[(String, Vec<u8>)],
) -> Option<Advisory> {
    let mut found = Vec::new();
    let mut first = None;
    for (commit, message) in messages {
        for issue in crate::trailers::check_contribution(message) {
            if issue.kind != "placeholder" {
                continue;
            }
            first.get_or_insert(commit.as_str());
            found.push(format!(
                "{commit}: {}: {} ({})",
                issue.key, issue.value, issue.detail
            ));
        }
    }
    let first = first?;
    Some(Advisory {
        code: "placeholder-contribution-trailers",
        detail: format!(
            "commit role trailers carry values that are no coordinate: {}; an unestablished \
             value is omitted, never written: before integration run `arc history rewrite trailers \
             --from {first} --edits <file>`, where <file> opens with `# arc-trailer-edits/1` \
             and holds, for each line named above, one line of tab-separated fields: the \
             commit, `drop` and the exact line to omit it, or the commit, `replace`, the \
             exact line and the real coordinate that is known; the other lines under the \
             same key stay; JSON-quote a field to encode an internal tab as \\t; \
             replacing or dropping trailers with --edits requires a fresh snapshot and \
             approval or declared debt",
            found.join("; ")
        ),
    })
}

/// Commit `Planned-by` or `Orchestrated-by` lines that violate the
/// single-participant rule: what `arc instructions git --check` reports as
/// `single-participant`. A coordinate names a model, not a session, so a line
/// whose coordinate `contributors_at` finds on several recorded contributors
/// may credit another of them: it is reported as ambiguous, with no remedy.
pub(super) fn single_participant_role_trailers_advisory(
    messages: &[(String, Vec<u8>)],
    contributors_at: impl Fn(&str) -> usize,
) -> Option<Advisory> {
    let mut found = Vec::new();
    let mut ambiguous = Vec::new();
    let mut first = None;
    for (commit, message) in messages {
        for issue in crate::trailers::check_contribution(message) {
            if issue.kind != "single-participant" {
                continue;
            }
            let sharing = contributors_at(&issue.value);
            if sharing > 1 {
                ambiguous.push(format!(
                    "{commit}: {}: {} ({sharing} recorded contributors share this coordinate)",
                    issue.key, issue.value
                ));
                continue;
            }
            first.get_or_insert(commit.as_str());
            found.push(format!(
                "{commit}: {}: {} ({})",
                issue.key, issue.value, issue.detail
            ));
        }
    }
    let ambiguity = (!ambiguous.is_empty()).then(|| {
        format!(
            "ambiguous role trailers: {}; the message alone cannot tell a team from one \
             participant, so keep a line when another of them did that work, which the ledger \
             records per session",
            ambiguous.join("; ")
        )
    });
    let Some(first) = first else {
        return ambiguity.map(|detail| Advisory {
            code: "single-participant-contribution-trailers",
            detail,
        });
    };
    let ambiguity = ambiguity
        .map(|text| format!("; {text}"))
        .unwrap_or_default();
    Some(Advisory {
        code: "single-participant-contribution-trailers",
        detail: format!(
            "commit role trailers credit planning or orchestration without another implementer: \
             {}; `Planned-by` and `Orchestrated-by` credit work done for another participant: \
             before integration run `arc history rewrite trailers --from {first} --edits <file>`, \
             where <file> opens with `# arc-trailer-edits/1` and holds, for each line named \
             above, `<commit>\\tdrop\\t<exact line>` to omit it; dropping trailers with \
             --edits requires a fresh snapshot and approval or declared debt{ambiguity}",
            found.join("; ")
        ),
    })
}
