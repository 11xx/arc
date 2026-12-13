//! Patchsets and reviews can be recorded separately or composed safely.
//! A composed review snapshots only a clean, checked-out change worktree so
//! the verdict binds to the exact committed head the reviewer inspected.

use super::*;
use crate::operation_println as println;
use crate::state::{FindingState, VerdictEntry};
use crate::status::{FindingSummary, StatusReport};
use serde::Serialize;
use std::collections::BTreeSet;

#[derive(Serialize)]
struct ReviewView<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    review_context: Option<&'a crate::review_context::ReviewContext>,
    #[serde(skip_serializing_if = "Option::is_none")]
    review_rounds: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    final_round_max_lines: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reviewed_with_findings: Option<&'a crate::model::ReviewedWithFindings>,
    #[serde(skip_serializing_if = "Option::is_none")]
    replayed_approval: Option<&'a crate::model::ReplayedIdentical>,
    schema: &'static str,
    verdict_assessments: &'a [crate::status::VerdictAssessment],
    change_id: &'a str,
    verdicts: Vec<ReviewVerdict<'a>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    external_verdicts: Vec<&'a crate::status::ExternalVerdictStatus>,
    open_findings: Vec<ReviewOpenFinding<'a>>,
    has_valid_approval: bool,
    /// The current status guidance, carried here so a review reader sees the
    /// same available actions as `status` and `inbox`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    review_options: Vec<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    scope_drift: Option<&'a crate::scope_drift::ScopeDrift>,
    #[serde(skip_serializing_if = "is_false")]
    verdict_contested: bool,
    next_action: &'a str,
    #[serde(skip)]
    next_step: String,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// A finding its own dispositions leave unresolved, as the review view
/// reports it: its status summary, which on an integrated change is how it
/// shipped, and the dispositions recorded after integration.
#[derive(Serialize)]
struct ReviewOpenFinding<'a> {
    forge_sources: &'a [crate::forge_observation::ForgeSource],
    #[serde(flatten)]
    summary: &'a FindingSummary,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    after_integration: Vec<&'a crate::state::DispositionEntry>,
}

#[derive(Serialize)]
struct ReviewVerdict<'a> {
    forge_sources: &'a [crate::forge_observation::ForgeSource],
    forge_frontier: &'a Option<Vec<String>>,
    forge_drift: Option<Vec<String>>,
    verdict: Verdict,
    causes: &'a [ReviewCause],
    patchset_id: &'a str,
    actor: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    on_behalf_of: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    relation: Option<&'a VerdictRelation>,
    created_at: chrono::DateTime<chrono::Utc>,
    matches_current_head: bool,
    valid_for_current_head: bool,
    /// Why this approval was recorded as owed corroboration, when it was.
    /// An approval that gates while owing a second judgment is not the same
    /// object as an unqualified one, and a reader deciding whether the change
    /// is reviewed cannot tell them apart from the rest of this entry.
    #[serde(skip_serializing_if = "Option::is_none")]
    provisional: Option<&'a str>,
    /// Whether this is the provisional approval whose corroboration is still
    /// outstanding. Read from the one derivation of that fact rather than
    /// recomputed, so this view cannot disagree with `arc query --provisional`
    /// or the `check` advisory about the same obligation.
    #[serde(skip_serializing_if = "is_false")]
    provisional_outstanding: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    body: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    brief_ref: Option<&'a BriefRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    brief_version: Option<usize>,
    findings: Vec<&'a FindingState>,
}

fn format_verdict_relation(relation: &VerdictRelation) -> String {
    if relation.observed().is_empty() {
        "initial (no prior verdicts observed)".to_string()
    } else {
        relation.description()
    }
}

pub fn read_review(ctx: &Ctx, reference: &str, json: bool) -> Result<()> {
    let store = ctx.store()?;
    let (_, state) = ctx.load_state(&store, reference)?;
    let report = ctx.report(&store, &state)?;
    let view = ReviewView {
        review_rounds: report.review_rounds,
        final_round_max_lines: report.final_round_max_lines,
        reviewed_with_findings: report.reviewed_with_findings.as_ref(),
        replayed_approval: report.replayed_approval.as_ref(),
        review_context: report.review_context.as_ref(),
        schema: "arc-review/5",
        verdict_assessments: &report.verdict_assessments,
        change_id: &state.change_id,
        verdicts: state
            .verdicts
            .iter()
            .rev()
            .map(|verdict| review_verdict(verdict, &state, &report))
            .collect(),
        external_verdicts: report.external_verdicts.iter().collect(),
        open_findings: report
            .findings
            .iter()
            .filter_map(|summary| {
                let finding = state.findings.get(&summary.id)?;
                let reopened = summary
                    .resolution_commit_status
                    .as_ref()
                    .is_some_and(crate::status::ResolutionCommitStatus::leaves_open);
                (!finding.released() || reopened).then(|| ReviewOpenFinding {
                    forge_sources: &finding.forge_sources,
                    summary,
                    after_integration: finding.after_integration.iter().collect(),
                })
            })
            .collect(),
        has_valid_approval: report.has_valid_approval,
        review_options: report.review_options.clone(),
        scope_drift: report.scope_drift.as_ref(),
        verdict_contested: state.verdict_contested(),
        next_action: &report.next_action,
        next_step: crate::render::next_step(&report),
    };

    if json {
        println!("{}", serde_json::to_string_pretty(&view)?);
        return Ok(());
    }

    println!("# Review: {}", state.change_id);
    crate::render::advisories(&report);
    crate::render::verdict_assessments(&report.verdict_assessments);
    println!("\n## Verdict history\n");
    if view.verdicts.is_empty() {
        println!("No verdicts recorded.");
    }
    for verdict in &view.verdicts {
        let reviewer = verdict
            .on_behalf_of
            .map(|subject| format!("{} (for {subject})", verdict.actor))
            .unwrap_or_else(|| verdict.actor.to_string());
        println!(
            "- {:?} on `{}` by {} at {} — {}",
            verdict.verdict,
            verdict.patchset_id,
            reviewer,
            verdict.created_at.to_rfc3339(),
            // Head validity and what a verdict does to its neighbours are
            // independent facts. Reporting the relation here instead would
            // let a stale corroboration read as though it still covered the
            // head; the relation gets its own line below, and a contested
            // change says so once, about the change.
            crate::render::verdict_head_label(
                verdict.verdict,
                verdict.valid_for_current_head,
                verdict.matches_current_head,
            )
        );
        if !verdict.forge_sources.is_empty() || verdict.forge_frontier.is_some() {
            println!(
                "  - forge sources: {}",
                serde_json::to_string(&verdict.forge_sources)?
            );
            println!(
                "  - recorded forge frontier: {}",
                serde_json::to_string(&verdict.forge_frontier)?
            );
            println!(
                "  - later forge observations: {}",
                serde_json::to_string(&verdict.forge_drift)?
            );
        }
        if let Some(reason) = verdict.provisional {
            println!(
                "  - provisional{}: {}",
                if verdict.provisional_outstanding {
                    ", corroboration outstanding"
                } else {
                    ""
                },
                crate::render::one_line(reason)
            );
        }
        if let Some(relation) = verdict.relation {
            println!("  - relation: {}", format_verdict_relation(relation));
        }
        if let Some(body) = verdict.body {
            println!("  {body}");
        }
        if let (Some(brief_ref), Some(version)) = (verdict.brief_ref, verdict.brief_version) {
            println!("  - brief: v{version} (`{}`)", brief_ref.event_id);
        }
        for finding in &verdict.findings {
            println!(
                "  - `{}` [{}{:?}] {}",
                finding.id,
                if finding.blocking { "blocking/" } else { "" },
                finding.severity,
                finding.summary
            );
        }
    }

    println!("\n## External verdicts\n");
    if view.external_verdicts.is_empty() {
        println!("No external verdicts recorded.");
    }
    for external in &view.external_verdicts {
        println!(
            "- [external] {:?} at `{}` by {} — {} (reference {})",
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
            println!(
                "  - external finding `{}` [{}{:?}] {}",
                finding.finding_id,
                if finding.blocking { "blocking/" } else { "" },
                finding.severity,
                finding.summary
            );
            if let Some(body) = &finding.body {
                println!("    {body}");
            }
        }
    }

    if view.verdict_contested {
        println!("\nVerdict state: CONTESTED");
    }
    println!("\n## Open findings\n");
    if view.open_findings.is_empty() {
        println!("No open findings.");
    } else {
        for open in &view.open_findings {
            let finding = open.summary;
            let after = state
                .findings
                .get(&finding.id)
                .and_then(FindingState::after_integration_status);
            let standing = match (after, finding.status.as_str()) {
                (Some(after), shipped) => {
                    format!(" — {shipped} at ship; {after} after integration")
                }
                (None, "open") => String::new(),
                (None, status) => format!(" — {status}"),
            };
            let reopened_note = finding
                .resolution_commit_status
                .as_ref()
                .filter(|status| status.leaves_open())
                .and_then(crate::status::ResolutionCommitStatus::reason_summary)
                .map(|reason| format!(" ({reason})"))
                .unwrap_or_default();
            println!(
                "- `{}` [{}{:?}] {}{standing}{reopened_note}",
                finding.id,
                if finding.blocking { "blocking/" } else { "" },
                finding.severity,
                finding.summary
            );
        }
    }
    println!("\n## Review needed\n");
    if let Some(drift) = view.scope_drift {
        let brief_note = drift
            .brief_version
            .map(|version| format!("v{version}"))
            .unwrap_or_else(|| "none".to_string());
        println!(
            "Scope drift: {} (`{}`); brief {brief_note}, {} patchset(s) since brief{}",
            crate::scope_drift::format_footprint(&drift.current),
            drift.current.patchset_id,
            drift.patchsets_since_brief,
            if drift.scope_expanded {
                " [scope-expanded]"
            } else {
                ""
            }
        );
        if let Some(change) = &drift.change_anchor {
            println!(
                "  {}",
                crate::scope_drift::format_anchor_drift("change anchor", change)
            );
            if !change.new_danger_paths.is_empty() {
                println!(
                    "  new [danger] paths: {}",
                    change.new_danger_paths.join(", ")
                );
            }
        }
        if let Some(brief) = &drift.brief_anchor {
            println!(
                "  {}",
                crate::scope_drift::format_anchor_drift("brief anchor", brief)
            );
            if !brief.new_danger_paths.is_empty() {
                println!(
                    "  new [danger] paths since brief anchor: {}",
                    brief.new_danger_paths.join(", ")
                );
            }
        }
    }
    println!(
        "Valid approval for current head: {}",
        if view.has_valid_approval { "yes" } else { "no" }
    );
    println!(
        "Review options: {}",
        if view.review_options.is_empty() {
            "none".to_string()
        } else {
            view.review_options.join(", ")
        }
    );
    println!("Next step: {}", view.next_step);
    Ok(())
}

fn review_verdict<'a>(
    verdict: &'a VerdictEntry,
    state: &'a ChangeState,
    report: &StatusReport,
) -> ReviewVerdict<'a> {
    let is_authoritative = state
        .latest_verdict()
        .is_some_and(|latest| latest.event_id == verdict.event_id);
    let matches_current_head = is_authoritative
        && report
            .verdict
            .as_ref()
            .is_some_and(|current| current.matches_current_head);
    let valid_for_current_head = is_authoritative
        && report
            .verdict
            .as_ref()
            .is_some_and(|current| current.valid_for_current_head);
    let patchset = state
        .patchsets
        .iter()
        .find(|patchset| patchset.id == verdict.patchset_id);
    ReviewVerdict {
        forge_sources: &verdict.forge_sources,
        forge_frontier: &verdict.forge_frontier,
        forge_drift: crate::forge_view::drift(state, verdict),
        verdict: verdict.verdict,
        causes: &verdict.causes,
        patchset_id: &verdict.patchset_id,
        actor: &verdict.actor,
        on_behalf_of: verdict.on_behalf_of.as_deref(),
        relation: verdict.relation.as_ref(),
        created_at: verdict.created_at,
        matches_current_head,
        valid_for_current_head,
        provisional: verdict.provisional.as_deref(),
        provisional_outstanding: state
            .outstanding_provisional_approval()
            .is_some_and(|outstanding| outstanding.event_id == verdict.event_id),
        body: verdict.body.as_deref(),
        brief_ref: patchset.and_then(|patchset| patchset.brief_ref.as_ref()),
        brief_version: patchset.and_then(|patchset| patchset.brief_version),
        findings: state
            .findings
            .values()
            .filter(|finding| finding.origin_event == verdict.event_id)
            .collect(),
    }
}

/// The contributors a patchset write declares. A session-form actor needs a
/// nonempty session. A placeholder, or a `harness:model` form carrying one,
/// names nobody and refuses.
pub(crate) fn contributor_declaration(
    ctx: &Ctx,
    contributors: Option<Vec<String>>,
    solo: bool,
) -> Result<Option<Vec<String>>> {
    if solo && contributors.is_some() {
        bail!("--solo cannot be combined with --contributors");
    }
    if solo {
        let actor = ctx.actor.trim();
        if actor.is_empty() {
            bail!("--solo requires a nonempty invoking actor");
        }
        if let Some(defect) = crate::coordinate::actor_defect(actor) {
            bail!(
                "--solo records the invoking actor {actor:?} as the contributor: {}; \
                 pass --actor or set ARC_ACTOR",
                defect.reason()
            );
        }
        return Ok(Some(vec![actor.to_string()]));
    }
    let Some(contributors) = contributors else {
        return Ok(None);
    };
    let mut normalized = BTreeSet::new();
    for contributor in contributors {
        let contributor = contributor.trim();
        if contributor.is_empty() {
            bail!("--contributors must name nonempty actors");
        }
        if let Some(defect) = crate::coordinate::actor_defect(contributor) {
            bail!(
                "contributor {contributor:?}: {}; name the actor who wrote the work",
                defect.reason()
            );
        }
        normalized.insert(contributor.to_string());
    }
    if normalized.is_empty() {
        bail!("--contributors must name at least one actor");
    }
    Ok(Some(normalized.into_iter().collect()))
}

/// Refuse a patchset recorded over another actor's live claim unless it
/// declares its contributors: the head carries the claim holder's work, so
/// whoever records it says whose work it is.
pub(crate) fn ensure_attribution_over_claim(
    ctx: &Ctx,
    st: &ChangeState,
    declared: bool,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<()> {
    let Some(claim) = st.claim.as_ref().filter(|claim| {
        state::claim_timing_at(claim, now).active && claim.owner.actor != ctx.actor.trim()
    }) else {
        return Ok(());
    };
    if !declared {
        bail!(
            "active claim {} is owned by {}; recording a patchset over it requires --contributors or --solo, which `arc snapshot`, `arc done`, `arc review --snapshot`, `arc squash`, and `arc rebase` accept",
            claim.claim_id,
            claim.owner.actor
        );
    }
    Ok(())
}

/// Say when the commits carry more distinct hands than the declaration does.
///
/// Names are not comparable across the two: a contributor is a declared actor
/// and a Git author is whatever a checkout's config holds, so `codex-luna` and
/// `Ada Lovelace` are the same hand under two namings and no equality test can
/// know it. Comparing them by name warns on every honest snapshot, which is
/// the same as not warning at all.
///
/// Cardinality survives the mismatch. Three Git authors behind one declared
/// contributor means somebody who touched this patchset is not in the set that
/// decides who may review it, and that is worth saying whatever the names are.
fn warn_fewer_contributors_than_hands(ctx: &Ctx, base: &str, head: &str, contributors: &[String]) {
    let range = format!("{base}..{head}");
    let Ok(output) = gitio::git(&ctx.cwd, &["log", "--format=%an <%ae>", &range]) else {
        return;
    };
    let git_authors = output
        .lines()
        .map(str::trim)
        .filter(|author| !author.is_empty())
        .map(str::to_string)
        .collect::<BTreeSet<_>>();
    if git_authors.len() > contributors.len() {
        eprintln!(
            "warning: {} distinct Git authors wrote {range} and {} contributor(s) were declared ({}); \
             somebody who touched this patchset is not in the set that decides who may review it",
            git_authors.len(),
            contributors.len(),
            contributors.join(", ")
        );
    }
}

#[allow(clippy::too_many_arguments)]
pub fn snapshot(
    ctx: &Ctx,
    reference: &str,
    base: Option<String>,
    brief_version: Option<usize>,
    contributors: Option<Vec<String>>,
    solo: bool,
    journal_refs: Vec<String>,
    thread: Option<String>,
) -> Result<()> {
    let store = ctx.store()?;
    let change_id = store.resolve_change(reference)?;
    let request = SnapshotRequest::validate(
        ctx,
        &store,
        &change_id,
        contributors,
        solo,
        &journal_refs,
        thread,
    )?;
    record_snapshot(ctx, &store, &change_id, base, brief_version, request).map(drop)
}

/// What a snapshot records beside the head: its attribution, the journal
/// links it was asked for, and an external thread. Every part is checked
/// when the request is built, so a command can refuse a bad input before it
/// writes anything of its own.
pub(super) struct SnapshotRequest {
    /// A normalized declaration, as `contributor_declaration` returns it.
    contributors: Option<Vec<String>>,
    /// The replay `arc rebase` performed from an attributed head, and the
    /// tip its isolated replay wrote. Only `arc rebase` can set it, and only
    /// from the replay it ran itself, so no snapshot can claim an inherited
    /// author by asking for one and nothing read back from the project's refs
    /// can invent one.
    replay: Option<Replay>,
    /// When the `arc rebase` recording this snapshot started.
    rebase_started_at: Option<chrono::DateTime<chrono::Utc>>,
    pin_brief: bool,
    journal_refs: Vec<JournalArtifactRef>,
    thread: Option<ExternalThreadRef>,
}

/// A replay `arc rebase` performed, its author evidence, and the tip written to its
/// isolated ref. A snapshot whose head is any other commit records ordinary
/// work, whatever the request says.
pub(super) struct Replay {
    source: ReplaySource,
    /// The tip `git replay` wrote to the ref of its isolated repository.
    tip: String,
    carry_approval: bool,
}

enum ReplaySource {
    Patchset(String),
    Runs(super::snapshot_attribution::Attribution),
}

impl SnapshotRequest {
    /// A request for a normalized attribution and no links, so the snapshot
    /// records its default links or keeps an unchanged patchset's.
    pub(super) fn attributed(contributors: Option<Vec<String>>) -> Self {
        Self {
            contributors,
            replay: None,
            rebase_started_at: None,
            pin_brief: false,
            journal_refs: Vec::new(),
            thread: None,
        }
    }

    /// A snapshot of a head arc itself replayed from `patchset` without a
    /// stop, at the tip that replay wrote to its isolated ref. It carries the
    /// replayed patchset's author coordinates instead of the recorder's, and
    /// honours an explicit contributor declaration as the set the replay
    /// belongs to.
    pub(super) fn replayed(
        patchset: String,
        tip: String,
        contributors: Option<Vec<String>>,
        carry_approval: bool,
    ) -> Self {
        Self {
            contributors,
            replay: Some(Replay {
                source: ReplaySource::Patchset(patchset),
                tip,
                carry_approval,
            }),
            rebase_started_at: None,
            pin_brief: false,
            journal_refs: Vec::new(),
            thread: None,
        }
    }

    /// Carry run evidence established at the original head through the exact
    /// tip Arc's isolated mechanical replay produced.
    pub(super) fn replayed_runs(
        attribution: super::snapshot_attribution::Attribution,
        tip: String,
    ) -> Self {
        Self {
            replay: Some(Replay {
                source: ReplaySource::Runs(attribution),
                tip,
                carry_approval: false,
            }),
            ..Self::attributed(None)
        }
    }

    /// Preserve a delivery's explicit attribution and brief binding, including
    /// a patchset whose contract has no brief.
    pub(super) fn delivered(contributors: Vec<String>) -> Self {
        Self {
            contributors: Some(contributors),
            replay: None,
            rebase_started_at: None,
            pin_brief: true,
            journal_refs: Vec::new(),
            thread: None,
        }
    }

    /// Check a snapshot's inputs for `change_id`: the attribution, `--thread`
    /// as `SCHEME:ID`, and each `--journal-ref` resolved to an artifact with
    /// the digest read now. The change worktree's spool is filed before the
    /// links resolve, so a link may name an artifact its executor spooled.
    pub(super) fn validate(
        ctx: &Ctx,
        store: &Store,
        change_id: &str,
        contributors: Option<Vec<String>>,
        solo: bool,
        journal_refs: &[String],
        thread: Option<String>,
    ) -> Result<Self> {
        let contributors = contributor_declaration(ctx, contributors, solo)?;
        let thread = thread
            .map(|thread| parse_thread_reference(&thread))
            .transpose()?;
        if !journal_refs.is_empty() {
            promote_change_spool(ctx, &store.state(change_id)?);
        }
        Ok(Self {
            contributors,
            replay: None,
            rebase_started_at: None,
            pin_brief: false,
            journal_refs: resolve_journal_refs(ctx, journal_refs)?,
            thread,
        })
    }

    /// The same request, recorded by an `arc rebase` that started at
    /// `started_at`.
    pub(super) fn rebased_at(self, started_at: chrono::DateTime<chrono::Utc>) -> Self {
        Self {
            rebase_started_at: Some(started_at),
            ..self
        }
    }

    fn links_supplied(&self) -> bool {
        !self.journal_refs.is_empty() || self.thread.is_some()
    }
}

/// Snapshotting is the lead's first read of the change's worktree, and an
/// executor confined to that worktree spools its journal writes there.
/// Filing them here puts them in the journal while the worktree still exists
/// to hold them.
fn promote_change_spool(ctx: &Ctx, st: &ChangeState) {
    if let Some(worktree) = st.worktree.as_deref() {
        crate::journal::promote_worktree_spool(ctx, std::path::Path::new(worktree));
    }
}

/// Take the change transition lock and record the snapshot `request`
/// describes, returning its patchset as `snapshot_holding` does.
pub(super) fn record_snapshot(
    ctx: &Ctx,
    store: &Store,
    change_id: &str,
    base: Option<String>,
    brief_version: Option<usize>,
    request: SnapshotRequest,
) -> Result<String> {
    let transition = store.lock_transition(change_id)?;
    snapshot_holding(
        ctx,
        store,
        change_id,
        &transition,
        base,
        brief_version,
        request,
    )
}

/// Record the change branch's head as a patchset under the change transition
/// lock the caller holds, and return the patchset that holds it: the one
/// recorded, or the unchanged one already there.
pub(super) fn snapshot_holding(
    ctx: &Ctx,
    store: &Store,
    change_id: &str,
    _transition: &crate::store::TransitionLock,
    base: Option<String>,
    brief_version: Option<usize>,
    request: SnapshotRequest,
) -> Result<String> {
    let events = store.load_events(change_id)?;
    let mut st = store.project_state(&events, &store.rewrites()?)?;
    crate::replica::localize_change(&store.repository_id, &events, &mut st);
    promote_change_spool(ctx, &st);
    let links_supplied = request.links_supplied();
    let SnapshotRequest {
        contributors: requested_contributors,
        replay,
        rebase_started_at,
        pin_brief,
        journal_refs: flagged_refs,
        thread,
    } = request;
    let head = gitio::branch_head(&ctx.cwd, &st.branch)?;
    let (default_base, merge_base) = patchset_base(ctx, &st, &head)?;
    crate::git_health::guard_patchset(&ctx.cwd, &st.target_branch, &head)?;
    let base_rev = match base {
        Some(b) => gitio::rev_parse(&ctx.cwd, &b)?,
        None => default_base,
    };
    // A clean replay is produced by `arc rebase` itself, never inferred later
    // from a comparison of diffs. The request names the tip that replay
    // wrote; a head that moved past it is ordinary work.
    let carried = replay
        .as_ref()
        .filter(|replay| replay.tip == head)
        .and_then(|replay| match &replay.source {
            ReplaySource::Patchset(patchset) => st
                .patchsets
                .iter()
                .find(|previous| &previous.id == patchset),
            ReplaySource::Runs(_) => None,
        })
        .filter(|previous| previous.head != head);
    // Every contributor the replayed patchset carries keeps the coordinate the
    // ledger recorded for it, so a later record for the same actor is never
    // mistaken for the one the work was authored at.
    let carried_coordinates = carried
        .map(|previous| st.authoring_coordinates(previous))
        .unwrap_or_default();
    let mut inherited_subject = carried
        .and_then(|previous| {
            previous.on_behalf_of.clone().or_else(|| {
                let author = previous.effective_author();
                (author != ctx.actor).then(|| author.to_string())
            })
        })
        .filter(|subject| {
            requested_contributors
                .as_ref()
                .is_none_or(|declared| declared.iter().any(|contributor| contributor == subject))
        });
    let (mut contributors, mut inherited_authors) = match carried {
        Some(previous) => {
            let inherited = carried_coordinates
                .into_iter()
                .filter(|identity| {
                    requested_contributors.as_ref().is_none_or(|declared| {
                        declared.iter().any(|contributor| {
                            contributor == &identity.actor
                                || contributor == identity.effective_actor()
                        })
                    })
                })
                .collect();
            let contributors = requested_contributors
                .clone()
                .unwrap_or_else(|| previous.contributors.clone());
            (contributors, inherited)
        }
        None => (
            requested_contributors.clone().unwrap_or_default(),
            Vec::new(),
        ),
    };
    let brief = match brief_version {
        Some(0) => bail!("brief version 0 not found"),
        Some(version) => Some(
            st.briefs
                .get(version - 1)
                .with_context(|| format!("brief version {version} not found"))?,
        ),
        None if pin_brief => None,
        None => st.latest_brief(),
    };
    let brief_ref = brief.map(|brief| BriefRef {
        event_id: brief.event_id.clone(),
    });
    let (journal_refs, skipped_defaults) = if flagged_refs.is_empty() {
        default_journal_refs(ctx, st.journal_ref.as_deref(), brief)
    } else {
        (flagged_refs, Vec::new())
    };
    let unchanged_patchset = st
        .latest_patchset()
        .filter(|p| {
            p.head == head
                && p.budget_raise_ids == st.budget_raises.iter().map(|r|r.event_id.clone()).collect::<Vec<_>>()
                && p.approved_head == head
                && p.base == base_rev
                && p.brief_ref == brief_ref
                && ctx
                    .on_behalf_of
                    .as_deref()
                    .is_none_or(|subject| subject == p.effective_author())
                // Links supplied now are part of what the patchset records: a
                // rerun that adds or changes them is a new patchset. A rerun
                // that supplies none leaves an existing patchset's links in
                // place, defaulted ones included, which is what makes a bare
                // snapshot idempotent.
                && (!links_supplied
                    || (same_journal_refs(&p.journal_refs, &journal_refs)
                        && p.thread == thread))
        })
        .map(|p| p.id.clone());
    let combined = unchanged_patchset
        .is_none()
        .then(|| gitio::single_commit_snapshot(&ctx.cwd, &base_rev, &head))
        .flatten();
    let (identity, tip_footprint) = match combined {
        Some((identity, footprint)) => (identity, Some(footprint)),
        None => (gitio::commit_identity(&ctx.cwd, &head)?, None),
    };
    let now = chrono::Utc::now();
    let snapshot_claim = st
        .claim
        .as_ref()
        .filter(|claim| state::claim_timing_at(claim, now).active);
    let attributed = requested_contributors.is_some() || inherited_subject.is_some();
    ensure_attribution_over_claim(ctx, &st, attributed, now)?;
    let patchset_id = format!("ps-{:02}", st.patchsets.len() + 1);
    let unchanged_patchset = unchanged_patchset.filter(|patchset_id| {
        requested_contributors.as_ref().is_none_or(|requested| {
            st.patchsets
                .iter()
                .find(|patchset| patchset.id == *patchset_id)
                .is_some_and(|patchset| patchset.contributors == *requested)
        })
    });
    let derived = if unchanged_patchset.is_none()
        && requested_contributors.is_none()
        && ctx.on_behalf_of.is_none()
    {
        match replay
            .as_ref()
            .filter(|replay| replay.tip == head)
            .map(|replay| &replay.source)
        {
            Some(ReplaySource::Runs(attribution)) => Some(attribution.clone()),
            _ if replay.is_none() => {
                super::snapshot_attribution::derive(ctx, store, &st, &events, &base_rev, &head)
            }
            _ => None,
        }
    } else {
        None
    };
    if let Some(derived) = &derived {
        contributors = derived
            .authors
            .iter()
            .map(|author| author.actor.clone())
            .collect();
        if derived.includes_invoker && !contributors.contains(&ctx.actor) {
            contributors.push(ctx.actor.clone());
        }
        inherited_subject = derived
            .authors
            .first()
            .map(|author| author.effective_actor().to_string());
        inherited_authors = derived.authors.clone();
    }
    if let Some(contributors) = requested_contributors.as_deref() {
        warn_fewer_contributors_than_hands(ctx, &base_rev, &head, contributors);
    }
    // Adopting or recording an external contributor's patchset with
    // `--contributors` (when the invoking actor is absent from that set and
    // `--on-behalf-of` was not specified) represents the first declared
    // contributor so the recording session does not stamp itself as `subject`.
    let contributors_represent_other = !pin_brief
        && ctx.on_behalf_of.is_none()
        && inherited_subject.is_none()
        && requested_contributors.as_deref().is_some_and(|declared| {
            !declared.is_empty() && !declared.iter().any(|contributor| contributor == &ctx.actor)
        });
    if contributors_represent_other {
        inherited_subject = requested_contributors
            .as_deref()
            .and_then(|declared| declared.first().cloned());
    }
    let replayed_identical_from = carried
        .filter(|_| replay.as_ref().is_some_and(|replay| replay.carry_approval))
        .filter(|previous| {
            requested_contributors.is_none()
                && ctx.on_behalf_of.is_none()
                && previous.approved_head == previous.head
                && previous.brief_ref == brief_ref
                && gitio::identical_change_diff(
                    &ctx.cwd,
                    &previous.base,
                    &previous.head,
                    &base_rev,
                    &head,
                )
                .unwrap_or(false)
        })
        .map(|previous| previous.id.clone());
    let footprint = if unchanged_patchset.is_none() {
        tip_footprint.or_else(|| gitio::patchset_footprint(&ctx.cwd, &base_rev, &head).ok())
    } else {
        None
    };
    let payload = Payload::PatchsetAdded {
        budget_raise_ids: st
            .budget_raises
            .iter()
            .map(|r| r.event_id.clone())
            .collect(),
        patchset_id: patchset_id.clone(),
        base: base_rev,
        head: head.clone(),
        merge_base,
        replayed_identical_from,
        brief_ref,
        author_name: Some(identity.author_name),
        author_email: Some(identity.author_email),
        committer_name: Some(identity.committer_name),
        committer_email: Some(identity.committer_email),
        contributors,
        inherited_authors,
        claim_id: snapshot_claim.map(|claim| claim.claim_id.clone()),
        claim_actor: snapshot_claim.map(|claim| claim.owner.actor.clone()),
        journal_refs,
        thread,
        candidate: None,
        rebase_started_at,
        footprint,
    };
    ensure_append_allowed(&st, &payload)?;
    if let Some(patchset_id) = unchanged_patchset {
        let subject = st.latest_patchset().unwrap().effective_author();
        println!("patchset: {patchset_id} (unchanged) subject: {subject}");
        return Ok(patchset_id);
    }
    for skipped in &skipped_defaults {
        eprintln!("{skipped}");
    }
    let represented_ctx = if contributors_represent_other {
        inherited_subject
            .as_ref()
            .map(|subject| ctx.with_on_behalf_of(subject.clone()))
    } else {
        None
    };
    if let Some(represented) = &represented_ctx {
        represented
            .ensure_fresh_identity()
            .context("invalid subject from --contributors")?;
    }
    let mut ev = represented_ctx
        .as_ref()
        .unwrap_or(ctx)
        .event_at(store, change_id, now, payload)?;
    if let Some(subject) = inherited_subject {
        ev.on_behalf_of = Some(subject);
    }
    store.append_local_event(&mut ev)?;
    if let Some(derived) = derived {
        println!(
            "attribution: {} via completed bound dispatches {} (source committer times, worktree, Implemented-by){}{}",
            derived.authors.iter().map(|author| format!("{} ({})", author.actor, author.effective_actor())).collect::<Vec<_>>().join(", "),
            derived.dispatches.join(", "),
            if replay.is_some() { "; mechanical replay" } else { "" },
            if derived.includes_invoker { "; invoker also contributed" } else { "" }
        );
    }
    // Pin this head with its own ref: reviewed heads must stay reachable
    // individually, even if the branch is rewound or deleted later.
    gitio::update_ref(
        &ctx.cwd,
        &gitio::retention_ref(change_id, &patchset_id),
        &head,
    )?;
    println!("patchset: {patchset_id}");
    println!("head: {head}");
    println!(
        "subject: {}",
        ev.on_behalf_of.as_deref().unwrap_or(&ev.actor)
    );
    if !payload_contributors(&ev.payload).is_empty() {
        println!(
            "contributors: {}",
            payload_contributors(&ev.payload).join(",")
        );
    }
    println!("event: {}", ev.event_id);
    if let Ok(updated) = store.state(change_id) {
        let policy = ctx
            .declarations(&updated)
            .map(|decl| decl.policy)
            .unwrap_or_default();
        if let Some(drift) = crate::scope_drift::derive(
            &updated,
            &policy,
            crate::scope_drift::FootprintLookup::RecordedOrGit(&ctx.cwd),
        ) {
            print_snapshot_drift(&drift);
        }
    }
    Ok(patchset_id)
}

fn print_snapshot_drift(drift: &crate::scope_drift::ScopeDrift) {
    println!(
        "footprint: {}",
        crate::scope_drift::format_footprint(&drift.current)
    );
    if let Some(change) = &drift.change_anchor {
        println!(
            "drift ({})",
            crate::scope_drift::format_anchor_drift("change anchor", change)
        );
        if !change.new_danger_paths.is_empty() {
            println!(
                "  new [danger] paths: {}",
                change.new_danger_paths.join(", ")
            );
        }
    }
    if let Some(brief) = &drift.brief_anchor {
        println!(
            "drift ({})",
            crate::scope_drift::format_anchor_drift("brief anchor", brief)
        );
        if !brief.new_danger_paths.is_empty() {
            println!(
                "  new [danger] paths since brief anchor: {}",
                brief.new_danger_paths.join(", ")
            );
        }
    }
    if drift.scope_expanded {
        println!("scope-expanded: yes");
    }
    for trigger in &drift.advisory_triggers {
        println!("advisory (scope-growth): {trigger}");
    }
}

fn print_changes_requested_drift(report: &StatusReport) {
    if let Some(drift) = &report.scope_drift {
        let brief_note = drift
            .brief_version
            .map(|version| format!("v{version}"))
            .unwrap_or_else(|| "none".to_string());
        println!(
            "scope drift: {}; brief {brief_note}, {} patchset(s) since brief",
            crate::scope_drift::format_footprint(&drift.current),
            drift.patchsets_since_brief
        );
        if let Some(change) = &drift.change_anchor {
            println!(
                "  {}",
                crate::scope_drift::format_anchor_drift("change anchor", change)
            );
            if !change.new_paths.is_empty() {
                println!(
                    "  new paths ({}): {}",
                    change.new_paths.len(),
                    change.new_paths.join(", ")
                );
            }
            if !change.new_danger_paths.is_empty() {
                println!(
                    "  new [danger] paths: {}",
                    change.new_danger_paths.join(", ")
                );
            }
        }
        if let Some(brief) = &drift.brief_anchor {
            println!(
                "  {}",
                crate::scope_drift::format_anchor_drift("brief anchor", brief)
            );
            if !brief.new_paths.is_empty() {
                println!(
                    "  new paths since brief anchor ({}): {}",
                    brief.new_paths.len(),
                    brief.new_paths.join(", ")
                );
            }
            if !brief.new_danger_paths.is_empty() {
                println!(
                    "  new [danger] paths since brief anchor: {}",
                    brief.new_danger_paths.join(", ")
                );
            }
        }
        if drift.scope_expanded {
            println!("  scope-expanded: yes");
        }
        for trigger in &drift.advisory_triggers {
            println!("  advisory (scope-growth): {trigger}");
        }
    }
    if let Some(siblings) = &report.siblings {
        if !siblings.excluded_touched.is_empty() {
            let items = siblings
                .excluded_touched
                .iter()
                .map(crate::siblings::ExcludedTouched::format_detail)
                .collect::<Vec<_>>()
                .join(", ");
            println!("  excluded scope touched: {items}");
        }
    }
}

/// The base a patchset at `head` is recorded against when none is named,
/// and the merge base with the target it was read from.
pub(super) fn patchset_base(
    ctx: &Ctx,
    st: &ChangeState,
    head: &str,
) -> Result<(String, Option<String>)> {
    let merge_base = gitio::branch_head(&ctx.cwd, &st.target_branch)
        .ok()
        .and_then(|target_head| gitio::merge_base(&ctx.cwd, &target_head, head).ok());
    let base = match merge_base.as_ref() {
        Some(merge_base) => {
            // A stacked change's opening base is a floor: use it only while it lies
            // between the target merge base and the branch head.
            let opening_base_is_floor = merge_base != &st.base
                && gitio::is_ancestor(&ctx.cwd, merge_base, &st.base)?
                && gitio::is_ancestor(&ctx.cwd, &st.base, head)?;
            if opening_base_is_floor {
                st.base.clone()
            } else {
                merge_base.clone()
            }
        }
        None => st.base.clone(),
    };
    Ok((base, merge_base))
}

/// Turn `--journal-ref` filenames into the references a patchset records,
/// reading each body for the digest.
///
/// A filename is resolved against the hot journal and its cold archive before
/// anything is written; a name that resolves to no artifact is refused. One
/// filename given twice is refused rather than recorded twice, because the
/// second would say nothing the first did not.
fn resolve_journal_refs(ctx: &Ctx, files: &[String]) -> Result<Vec<JournalArtifactRef>> {
    let mut seen = BTreeSet::new();
    let mut refs = Vec::new();
    for file in files {
        if !seen.insert(file.as_str()) {
            bail!("--journal-ref {file:?} was given more than once");
        }
        refs.push(crate::journal::artifact_reference(
            ctx,
            file,
            JournalRefVia::Flag,
        )?);
    }
    Ok(refs)
}

/// The journal links a snapshot records when none is flagged: the artifact
/// the change was opened from, then the plan the brief names, one link per
/// file and each with the digest read now.
///
/// A file named by both is the change's opening framing, so it is recorded
/// once as `begin`. A default that no longer resolves is not recorded; the
/// second value holds one warning line per such file, naming its source.
pub(super) fn default_journal_refs(
    ctx: &Ctx,
    opened_from: Option<&str>,
    brief: Option<&state::Brief>,
) -> (Vec<JournalArtifactRef>, Vec<String>) {
    let candidates = [
        (opened_from, JournalRefVia::Begin, "begin --from-journal"),
        (
            brief.and_then(|brief| brief.plan_ref.as_deref()),
            JournalRefVia::Brief,
            "the brief's plan reference",
        ),
    ];
    let mut refs: Vec<JournalArtifactRef> = Vec::new();
    let mut skipped = Vec::new();
    for (file, via, source) in candidates {
        let Some(file) = file else { continue };
        if refs.iter().any(|link| link.file == file) {
            continue;
        }
        match crate::journal::artifact_reference(ctx, file, via) {
            Ok(link) => refs.push(link),
            Err(err) => skipped.push(format!(
                "warning: journal link {file} from {source} not recorded: {err:#}"
            )),
        }
    }
    (refs, skipped)
}

/// Whether two link sets name the same artifacts at the same digests. Where a
/// link came from is not part of what it names.
fn same_journal_refs(a: &[JournalArtifactRef], b: &[JournalArtifactRef]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(a, b)| a.file == b.file && a.digest == b.digest)
}

/// Parse `SCHEME:ID` into the identifiers a patchset records.
///
/// The pair is opaque: arc validates its shape and stores it, and never
/// fetches, resolves, or reads anything behind it. An empty half is refused
/// because a scheme without an id names no thread, and an id without a scheme
/// does not say where to look.
fn parse_thread_reference(value: &str) -> Result<ExternalThreadRef> {
    let Some((scheme, id)) = value.split_once(':') else {
        bail!("--thread must be SCHEME:ID, e.g. t3:thread-123");
    };
    let scheme = scheme.trim();
    let id = id.trim();
    if scheme.is_empty() || id.is_empty() {
        bail!("--thread must name both a scheme and an id, e.g. t3:thread-123");
    }
    let valid_scheme = scheme
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    if !valid_scheme {
        bail!(
            "--thread scheme {scheme:?} is not a scheme name (a letter followed by letters, \
             digits, +, -, or .)"
        );
    }
    if id.chars().any(|c| c.is_whitespace() || c.is_control()) {
        bail!("--thread id must not contain whitespace or control characters");
    }
    Ok(ExternalThreadRef {
        scheme: scheme.to_string(),
        id: id.to_string(),
    })
}

fn payload_contributors(payload: &Payload) -> &[String] {
    match payload {
        Payload::PatchsetAdded { contributors, .. } => contributors,
        _ => &[],
    }
}

pub fn amend_attribution(
    ctx: &Ctx,
    reference: &str,
    patchset: String,
    contributors: Option<Vec<String>>,
    solo: bool,
) -> Result<()> {
    let contributors = contributor_declaration(ctx, contributors, solo)?
        .context("--amend requires --contributors or --solo")?;
    let store = ctx.store()?;
    let change_id = store.resolve_change(reference)?;
    let _transition = store.lock_transition(&change_id)?;
    let events = store.load_events(&change_id)?;
    let mut st = store.project_state(&events, &store.rewrites()?)?;
    crate::replica::localize_change(&store.repository_id, &events, &mut st);
    let patchset_id = resolve_patchset_id(&st, Some(patchset))?
        .context("no patchset to amend; run `arc snapshot` first")?;
    let patchset = st
        .patchsets
        .iter()
        .find(|patchset| patchset.id == patchset_id)
        .with_context(|| format!("unknown patchset {patchset_id}"))?;
    // The refusal names the concrete blocker from loaded state — the first
    // verdict on this patchset, or the terminal closure — rather than
    // attempting a mutation that the append policy will refuse anyway.
    if let Some(verdict) = st
        .verdicts
        .iter()
        .find(|verdict| verdict.patchset_id == patchset_id)
    {
        bail!(
            "patchset {patchset_id} attribution cannot be amended after verdict {} by {}; \
             attribution is repairable only before any verdict, because a verdict binds to \
             the authorship it judged",
            verdict.event_id,
            verdict.effective_author(),
        );
    }
    if st.closure.is_some() {
        let outcome = match st.closure.as_ref().map(|closure| closure.outcome) {
            Some(Closure::Integrated) => "integrated",
            Some(Closure::Abandoned) => "abandoned",
            Some(Closure::Superseded) => "superseded",
            None => "closed",
        };
        bail!(
            "patchset {patchset_id} attribution cannot be amended after the change is {outcome}; \
             the shipped revision keeps the authorship that authorized it, and the unresolved \
             identities stay recorded as debt with the exact patchset"
        );
    }
    warn_fewer_contributors_than_hands(ctx, &patchset.base, &patchset.head, &contributors);
    let payload = Payload::PatchsetAttributionAmended {
        patchset_id: patchset_id.clone(),
        contributors: contributors.clone(),
    };
    ensure_append_allowed(&st, &payload)?;
    let mut event = ctx.event(&store, &change_id, payload)?;
    store.append_local_event(&mut event)?;
    println!("patchset: {patchset_id}");
    println!("contributors: {}", contributors.join(","));
    println!("event: {}", event.event_id);
    Ok(())
}

/// Keep one fact the work discovered, so `resume` hands it back.
///
/// Deliberately cheap: one line, no artifact, no ceremony. Selectivity has to
/// be cheaper than completeness, or this becomes a second transcript and
/// reproduces the problem it exists to solve at higher cost.
pub fn keep(
    ctx: &Ctx,
    reference: &str,
    kind: crate::model::KeptKind,
    body: String,
    evidence: Option<String>,
    cites: Vec<String>,
) -> Result<()> {
    let store = ctx.store()?;
    let (change_id, _st) = ctx.load_state(&store, reference)?;
    let cites = validate_citations(&store, &change_id, cites)?;
    let mut ev = ctx.event(
        &store,
        &change_id,
        Payload::ContextKept {
            kind,
            body,
            evidence,
            cites,
        },
    )?;
    store.append_local_event(&mut ev)?;
    println!("kept: {} {}", kind.as_str(), ev.event_id);
    Ok(())
}

/// The cited ids in order, each once. Every id must name an event on this
/// change that a kept fact can rest on: a verification, a verdict (local,
/// external, or audit), a finding, a disposition, or an earlier kept fact.
fn validate_citations(store: &Store, change_id: &str, cites: Vec<String>) -> Result<Vec<String>> {
    if cites.is_empty() {
        return Ok(cites);
    }
    let events = store.load_events(change_id)?;
    let mut recorded = Vec::new();
    for requested in cites {
        crate::ids::validate_id_component(&requested)?;
        let event = events
            .iter()
            .find(|event| event.event_id == requested)
            .with_context(|| {
                format!(
                    "no event {requested:?} on change {change_id:?}; --cites must name an event on this change"
                )
            })?;
        if !matches!(
            &event.payload,
            Payload::VerificationRecorded { .. }
                | Payload::VerificationReused { .. }
                | Payload::VerdictRecorded { .. }
                | Payload::ExternalVerdictRecorded { .. }
                | Payload::AuditVerdictRecorded { .. }
                | Payload::FindingAdded { .. }
                | Payload::AuditFindingAdded { .. }
                | Payload::DispositionRecorded { .. }
                | Payload::AuditDispositionRecorded { .. }
                | Payload::PostIntegrationDispositionRecorded { .. }
                | Payload::ContextKept { .. }
        ) {
            let actual = crate::render::event_kind_summary(&event.payload).0;
            bail!(
                "event {requested} is a {actual}, which a kept fact cannot cite; cite a \
                 verification, verdict, finding, disposition, or kept fact"
            );
        }
        if !recorded.contains(&requested) {
            recorded.push(requested);
        }
    }
    Ok(recorded)
}

/// Record that this session began reviewing a change, on the patchset it
/// reads: the start of its span on the change in a cost view.
pub fn review_start(ctx: &Ctx, reference: &str, patchset: Option<String>) -> Result<()> {
    let store = ctx.store()?;
    let (change_id, st) = ctx.load_state(&store, reference)?;
    let patchset_id = resolve_patchset_id(&st, patchset)?;
    let mut ev = ctx.event(&store, &change_id, Payload::ReviewStarted { patchset_id })?;
    store.append_local_event(&mut ev)?;
    println!("review started: {change_id}");
    println!("event: {}", ev.event_id);
    Ok(())
}

pub fn comment(
    ctx: &Ctx,
    reference: &str,
    body: String,
    patchset: Option<String>,
    anchor_args: &AnchorArgs,
) -> Result<()> {
    let store = ctx.store()?;
    let (change_id, st) = ctx.load_state(&store, reference)?;
    let patchset_id = resolve_patchset_id(&st, patchset)?;
    let anchor = build_anchor(ctx, &st, patchset_id.as_deref(), anchor_args)?;
    let mut ev = ctx.event(
        &store,
        &change_id,
        Payload::CommentAdded {
            body,
            patchset_id,
            anchor,
        },
    )?;
    store.append_local_event(&mut ev)?;
    println!("event: {}", ev.event_id);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn finding(
    ctx: &Ctx,
    reference: &str,
    summary: String,
    body: Option<String>,
    blocking: bool,
    tags: Vec<crate::model::FindingTag>,
    severity: Severity,
    patchset: Option<String>,
    anchor_args: &AnchorArgs,
    forge_source: &[String],
) -> Result<()> {
    let store = ctx.store()?;
    let (change_id, _transition, st) = locked_state(&store, reference)?;
    let patchset_id = resolve_patchset_id(&st, patchset)?;
    let anchor = build_anchor(ctx, &st, patchset_id.as_deref(), anchor_args)?;
    let finding_id = ids::new_finding_id();
    let payload = Payload::FindingAdded {
        forge_sources: crate::forge_observation::resolve_sources(&st.forge, forge_source)?,
        finding_id: finding_id.clone(),
        blocking,
        tags,
        severity,
        summary,
        body,
        patchset_id,
        anchor,
    };
    ensure_append_allowed(&st, &payload)?;
    let mut ev = ctx.event(&store, &change_id, payload)?;
    store.append_local_event(&mut ev)?;
    println!("finding: {finding_id}");
    println!("event: {}", ev.event_id);
    Ok(())
}

pub fn reply(ctx: &Ctx, reference: &str, parent_event_id: String, body: String) -> Result<()> {
    let store = ctx.store()?;
    let (change_id, _) = ctx.load_state(&store, reference)?;
    let parent_event_id = store
        .resolve_discussion_event(&change_id, &parent_event_id)?
        .event_id;
    let mut ev = ctx.event(
        &store,
        &change_id,
        Payload::ReplyAdded {
            parent_event_id,
            body,
        },
    )?;
    store.append_local_event(&mut ev)?;
    println!("event: {}", ev.event_id);
    Ok(())
}

fn validate_evidence_event_id(
    events: &[Event],
    change_id: &str,
    requested: &str,
) -> Result<String> {
    crate::ids::validate_id_component(requested)?;
    let event = events.iter().find(|event| event.event_id == requested)
        .with_context(|| {
            format!(
                "no event {requested:?} on change {change_id:?}; --evidence-event must name an event on this change"
            )
        })?;
    if !matches!(
        &event.payload,
        Payload::VerificationRecorded { .. } | Payload::VerificationReused { .. }
    ) {
        let actual = crate::render::event_kind_summary(&event.payload).0;
        bail!("event {requested} is a {actual}, not a verification");
    }
    Ok(event.event_id.clone())
}

pub(crate) fn finding_home(
    ctx: &Ctx,
    store: &Store,
    source: &str,
    reference: &str,
) -> Result<crate::model::FindingHome> {
    use crate::model::FindingHome;
    if reference
        .rsplit_once("::")
        .map_or(reference, |(_, file)| file)
        .ends_with(".md")
    {
        return Ok(FindingHome::JournalArtifact(
            crate::journal::open_finding_home(ctx, reference)?,
        ));
    }
    if reference
        .rsplit_once("::")
        .map_or(reference, |(_, target)| target)
        .contains(':')
    {
        return Ok(FindingHome::SeriesItem(
            crate::siblings::resolve_finding_home(ctx, store, source, reference)?,
        ));
    }
    let id = store.resolve_change(reference)?;
    require_open_finding_home(store, source, &id)?;
    Ok(FindingHome::Change(id))
}

pub(crate) fn require_open_finding_home(store: &Store, source: &str, target: &str) -> Result<()> {
    anyhow::ensure!(
        source != target,
        "a finding cannot be deferred to its own change"
    );
    anyhow::ensure!(
        store.state(target)?.closure.is_none(),
        "deferral home {target} is closed"
    );
    Ok(())
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Resolution {
    pub finding: String,
    pub status: DispositionStatus,
    #[serde(rename = "reason")]
    pub evidence: Option<String>,
    pub evidence_event: Option<String>,
    pub commit: Option<String>,
    pub to: Option<String>,
    pub override_data_safety: Option<String>,
}

pub fn read_resolutions(source: &str) -> Result<Vec<Resolution>> {
    let text = read_body_file_verbatim(source)?;
    let raw: Vec<&serde_json::value::RawValue> = serde_json::from_str(&text)
        .context("--batch-json requires a JSON array of dispositions")?;
    anyhow::ensure!(
        !raw.is_empty(),
        "--batch-json requires at least one disposition"
    );
    raw.into_iter()
        .enumerate()
        .map(|(index, raw)| {
            let number = index + 1;
            anyhow::ensure!(
                raw.get().starts_with('{'),
                "disposition {number} must be an object"
            );
            let item: Resolution = serde_json::from_str(raw.get())
                .with_context(|| format!("invalid disposition {number}"))?;
            anyhow::ensure!(
                item.evidence
                    .as_deref()
                    .is_some_and(|text| !text.trim().is_empty()),
                "disposition {number} requires a nonblank reason"
            );
            Ok(item)
        })
        .collect()
}

pub fn resolve(ctx: &Ctx, reference: &str, items: Vec<Resolution>) -> Result<()> {
    let store = ctx.store()?;
    let (change_id, _transition, st) = locked_state(&store, reference)?;
    let history = store.load_events(&change_id)?;
    let mut seen = BTreeSet::new();
    let mut events = Vec::with_capacity(items.len());
    let mut reports = Vec::with_capacity(items.len());
    for item in items {
        let status = item.status;
        let (finding_id, payload) = disposition_payload(ctx, &store, &st, &history, item)?;
        anyhow::ensure!(
            seen.insert(finding_id.clone()),
            "duplicate finding {finding_id}"
        );
        ensure_append_allowed(&st, &payload)?;
        events.push(ctx.event(&store, &change_id, payload)?);
        reports.push((finding_id, status));
    }
    store.append_local_events(&mut events)?;
    for ((finding_id, status), event) in reports.into_iter().zip(events) {
        println!("finding: {finding_id} → {status:?}");
        println!("event: {}", event.event_id);
    }
    Ok(())
}

fn disposition_payload(
    ctx: &Ctx,
    store: &Store,
    st: &ChangeState,
    history: &[Event],
    item: Resolution,
) -> Result<(String, Payload)> {
    let change_id = &st.change_id;
    let Resolution {
        finding,
        status: disposition,
        commit,
        evidence,
        evidence_event,
        to,
        override_data_safety,
    } = item;
    let (finding_id, audit) = match Store::resolve_discussion_event_in(history, &finding) {
        Ok(event) => match event.payload {
            Payload::FindingAdded { finding_id, .. } => (finding_id, false),
            Payload::AuditFindingAdded { finding_id, .. } => (finding_id, true),
            Payload::CommentAdded { .. } => {
                bail!("discussion event {finding:?} is a comment, not a finding")
            }
            _ => unreachable!("discussion event resolution filters payloads"),
        },
        Err(_error) if st.findings.contains_key(&finding) => {
            (st.resolve_finding_id(&finding)?, false)
        }
        Err(_error) if st.audit_findings.contains_key(&finding) => (
            crate::state::resolve_unique_id(
                st.audit_findings.keys().map(String::as_str),
                &finding,
                "audit finding",
            )?,
            true,
        ),
        Err(error) => return Err(error),
    };
    let evidence_event_id = evidence_event
        .as_deref()
        .map(|requested| validate_evidence_event_id(history, change_id, requested))
        .transpose()?;
    let commit = match commit {
        Some(c) => Some(gitio::rev_parse(&ctx.cwd, &c)?),
        None => None,
    };
    let selected = if audit {
        &st.audit_findings[&finding_id]
    } else {
        &st.findings[&finding_id]
    };
    let deferral = match (disposition, to) {
        (DispositionStatus::Deferred, Some(to)) => {
            let override_reason = override_data_safety;
            if override_reason
                .as_deref()
                .is_some_and(|reason| reason.trim().is_empty())
            {
                bail!("--override-data-safety requires a reason");
            }
            if selected
                .tags
                .contains(&crate::model::FindingTag::DataSafety)
                && override_reason.is_none()
            {
                bail!("data-safety finding {finding_id} requires --override-data-safety <REASON> to defer");
            }
            if commit.is_some() {
                bail!("a deferred disposition cannot cite a fixing commit");
            }
            Some(crate::model::FindingDeferral {
                home: finding_home(ctx, store, change_id, &to)?,
                data_safety_override: override_reason,
            })
        }
        (DispositionStatus::Deferred, None) => bail!("deferred requires --to <HOME>"),
        (_, None) if override_data_safety.is_none() => None,
        _ => bail!("--to and --override-data-safety require --status deferred"),
    };
    let integrated = st
        .closure
        .as_ref()
        .is_some_and(|closure| closure.outcome == Closure::Integrated);
    let shipped_finding = integrated && !audit;
    if let Some(status) = selected.effective_status().filter(|status| {
        shipped_finding && status.releases_block() && *status != DispositionStatus::Deferred
    }) {
        bail!(
            "finding {finding_id} was {} when change {change_id} shipped; only a finding left open at integration takes a disposition after it",
            status.as_str()
        );
    }
    let tips = if shipped_finding {
        selected.after_integration_tips()
    } else {
        selected.tips()
    };
    let supersedes: Vec<String> = tips.iter().map(|t| t.event_id.clone()).collect();
    let payload = if audit {
        Payload::AuditDispositionRecorded {
            finding_id: finding_id.clone(),
            status: disposition,
            deferral,
            commit,
            evidence,
            evidence_event_id,
            supersedes,
        }
    } else if shipped_finding {
        Payload::PostIntegrationDispositionRecorded {
            finding_id: finding_id.clone(),
            status: disposition,
            deferral,
            commit,
            evidence,
            evidence_event_id,
            supersedes,
        }
    } else {
        Payload::DispositionRecorded {
            finding_id: finding_id.clone(),
            status: disposition,
            deferral,
            commit,
            evidence,
            evidence_event_id,
            supersedes,
        }
    };
    Ok((finding_id, payload))
}

pub struct ReviewArgs {
    pub forge_source: Vec<String>,
    pub verdict: Verdict,
    pub relation: VerdictRelationKind,
    pub body: Option<String>,
    pub provisional: Option<String>,
    pub patchset: Option<String>,
    pub causes: Vec<ReviewCause>,
    pub findings_json: Option<String>,
    pub snapshot_first: bool,
    /// Attribution of the patchset `snapshot_first` records.
    pub contributors: Option<Vec<String>>,
    pub solo: bool,
    /// The routing version that selected the reviewer, as the caller declared
    /// it. `None` records an unrouted review.
    pub route_version: Option<String>,
    /// An `agent-routing assess --json` file for the reviewer, bound as
    /// `arc audit --assessment` binds one.
    pub assessment: Option<PathBuf>,
    /// An assessment already read, bound as `assessment` would be.
    pub assessed: Option<crate::assessment::Assessment>,
    /// Findings already read, recorded when `findings_json` names none.
    pub findings: Vec<FindingInput>,
}

/// A read a command recorded, or found already recorded.
pub(super) struct Recorded {
    pub event_id: String,
    /// The read was published earlier, and nothing was written now.
    pub existing: bool,
}

pub fn review(ctx: &Ctx, reference: &str, args: ReviewArgs) -> Result<()> {
    record_verdict(ctx, reference, args, None).map(drop)
}

/// Record a verdict. A receipt item's verdict passes its guard, which is
/// asked under the same locks, once the change's state is read: it returns
/// the event an identical item already published, refuses a stale or
/// mismatched item, or supplies the item's dispositions and receipt
/// reference for the one event written.
pub(super) fn record_verdict(
    ctx: &Ctx,
    reference: &str,
    args: ReviewArgs,
    receipt: Option<&super::receipt::ItemGuard>,
) -> Result<Recorded> {
    let ReviewArgs {
        forge_source,
        verdict,
        relation,
        body,
        provisional,
        patchset,
        mut causes,
        findings_json,
        snapshot_first,
        contributors,
        solo,
        route_version,
        assessment,
        assessed,
        findings,
    } = args;
    causes.sort_unstable();
    causes.dedup();
    if provisional.is_some() && verdict != Verdict::Approved {
        // Only an approval discharges the review gate, so only an approval
        // can owe corroboration for having done so. Recording the marker on
        // a verdict that gates nothing would leave it in the ledger with no
        // advisory, no query, and no discharge — tracked and invisible, which
        // is the state this flag exists to end.
        bail!("--provisional is only valid with --verdict approved");
    }
    let provisional = match provisional {
        Some(reason) if reason.trim().is_empty() => bail!(
            "--provisional must say why this verdict is owed corroboration; an empty \
             reason records an obligation nobody can discharge knowingly"
        ),
        other => other.map(|reason| reason.trim().to_string()),
    };
    let salvaged_causes = receipt.is_some_and(super::receipt::ItemGuard::has_dropped_causes);
    match verdict {
        Verdict::ChangesRequested if causes.is_empty() && !salvaged_causes => {
            bail!("--cause is required with --verdict changes-requested")
        }
        Verdict::Approved | Verdict::CommentOnly if !causes.is_empty() => {
            bail!("--cause is only valid with --verdict changes-requested")
        }
        _ => {}
    }
    // The batch and the verdict it rides on are settled before `--snapshot`
    // records a patchset, so a review that refuses has written nothing.
    let finding_inputs = match findings_json {
        None => findings,
        Some(src) => read_finding_inputs(&src)?,
    };
    if verdict == Verdict::Approved && finding_inputs.iter().any(|f| f.blocking) {
        bail!("cannot approve while recording blocking findings in the same review");
    }
    if snapshot_first && patchset.is_some() {
        bail!("--snapshot cannot be combined with --patchset");
    }
    let assessed = match assessment.as_deref() {
        Some(path) => Some(crate::assessment::read(path)?),
        None => assessed,
    };
    let requested_contributors = if snapshot_first {
        contributor_declaration(ctx, contributors, solo)?
    } else {
        None
    };
    let store = ctx.store()?;
    let change_id = store.resolve_change(reference)?;
    // One lock covers the patchset `--snapshot` records and the verdict on
    // it, so nothing lands between them that would refuse the verdict after
    // the patchset is written.
    // Authority remains fixed through the judgment's recorded observation.
    let _authority = crate::replica::lock(&store)?;
    let transition = store.lock_transition(&change_id)?;
    let source_state = store.state(&change_id)?;
    let forge_sources =
        crate::forge_observation::resolve_sources(&source_state.forge, &forge_source)?;
    let inline_sources = finding_inputs
        .iter()
        .map(|f| crate::forge_observation::resolve_sources(&source_state.forge, &f.forge_sources))
        .collect::<Result<Vec<_>>>()?;
    if snapshot_first {
        crate::review_clearance::enforce_coordinate(ctx, &source_state, false, chrono::Utc::now())?;
    }
    if relation == VerdictRelationKind::Corroborates {
        let pre_events = store.load_events(&change_id)?;
        let mut pre_state = store.project_state(&pre_events, &store.rewrites()?)?;
        crate::replica::localize_change(&store.repository_id, &pre_events, &mut pre_state);
        if pre_state.eligible_verdict_tips().is_empty() {
            bail!("--relation corroborates requires a standing eligible verdict to corroborate");
        }
    }
    let snapshot_patchset = if snapshot_first {
        let st = store.state(&change_id)?;
        if gitio::fresh_read(|| gitio::current_branch(&ctx.cwd))?.as_deref()
            != Some(st.branch.as_str())
            || !gitio::is_clean(&ctx.cwd)?
        {
            bail!("review --snapshot requires the change branch checked out in a clean worktree");
        }
        Some(snapshot_holding(
            ctx,
            &store,
            &change_id,
            &transition,
            None,
            None,
            SnapshotRequest::attributed(requested_contributors),
        )?)
    } else {
        None
    };
    // The test suite holds the review here, between the snapshot and the verdict.
    super::pause_until_released("ARC_REVIEW_PAUSE")?;
    let events = store.load_events(&change_id)?;
    let mut st = store.project_state(&events, &store.rewrites()?)?;
    crate::replica::localize_change(&store.repository_id, &events, &mut st);
    let admitted = match receipt {
        None => {
            super::audit::warn_model_disagreement(ctx, "the verdict");
            None
        }
        Some(guard) => match guard.admit(ctx, &store, &events, &st)? {
            super::receipt::Admission::Published(event_id) => {
                println!("event: {event_id} (already recorded from this item)");
                return Ok(Recorded {
                    event_id,
                    existing: true,
                });
            }
            super::receipt::Admission::Fresh(admitted) => Some(admitted),
        },
    };
    if snapshot_patchset.is_none()
        && patchset.is_none()
        && st
            .latest_patchset()
            .is_some_and(|p| p.head != p.approved_head)
    {
        bail!(
            "the latest patchset's review head was rewritten; run `arc snapshot {change_id}` \
             before recording a verdict, or use `arc review --snapshot {change_id}` \
             with the work's contributor attribution"
        );
    }
    let patchset_id = match snapshot_patchset {
        Some(patchset_id) => patchset_id,
        None => resolve_patchset_id(&st, patchset)?
            .context("no patchset to review; run `arc snapshot` first")?,
    };
    let observed: Vec<String> = st
        .eligible_verdict_tips()
        .into_iter()
        .map(|verdict| verdict.event_id.clone())
        .collect();
    if relation == VerdictRelationKind::Corroborates && observed.is_empty() {
        bail!("--relation corroborates requires a standing eligible verdict to corroborate");
    }
    let relation = Some(relation.with_observed(observed));

    let inline: Vec<InlineFinding> = finding_inputs
        .into_iter()
        .zip(inline_sources)
        .map(|(f, mut sources)| {
            sources.extend(forge_sources.clone());
            sources.sort();
            sources.dedup();
            let anchor = f.anchor.map(|a| {
                let anchor_args = AnchorArgs {
                    path: Some(a.path),
                    side: a.side,
                    line_start: a.line_start,
                    line_end: a.line_end,
                    context: a.context,
                };
                build_anchor(ctx, &st, Some(&patchset_id), &anchor_args)
                    .ok()
                    .flatten()
            });
            InlineFinding {
                forge_sources: sources,
                finding_id: ids::new_finding_id(),
                blocking: f.blocking,
                tags: f.tags,
                severity: f.severity,
                summary: f.summary,
                body: f.body,
                anchor: anchor.flatten(),
            }
        })
        .collect();

    let finding_ids: Vec<String> = inline.iter().map(|f| f.finding_id.clone()).collect();
    let assessment = assessed.map(|assessed| {
        let implementers = st
            .patchsets
            .iter()
            .find(|candidate| candidate.id == patchset_id)
            .and_then(|reviewed| super::audit::range_implementers(ctx, reviewed));
        super::audit::bind_assessment(ctx, assessed, implementers.as_deref())
    });
    let unbound = assessment.as_ref().and_then(|assessed| {
        assessed
            .binding
            .and_then(|binding| binding.failure_note(&assessed.uncovered_authors))
    });
    if let Some(relation) = relation.as_ref() {
        println!("relation: {}", format_verdict_relation(relation));
    }
    let recorded_at = chrono::Utc::now();
    let tiebreak_lookup = st
        .patchsets
        .iter()
        .find(|subject| subject.id == patchset_id)
        .map_or(Ok(None), |subject| {
            ctx.tiebreak_reviewer(&st, subject, recorded_at)
        });
    let tiebreak_error = tiebreak_lookup
        .as_ref()
        .err()
        .map(|error| format!("{error:#}"));
    let tiebreak_reviewer = tiebreak_lookup.unwrap_or_default();
    let basis = crate::review_clearance::record_basis(ctx, &st, false, recorded_at, receipt)?;
    let payload = Payload::VerdictRecorded {
        basis,
        tiebreak_reviewer: tiebreak_reviewer.clone(),
        tiebreak_target: tiebreak_reviewer
            .as_ref()
            .map(|_| crate::declarations::accepted_target(&st).to_string()),
        forge_sources,
        forge_frontier: Some(
            st.forge
                .observations
                .iter()
                .map(|r| r.event_id.clone())
                .collect(),
        ),
        patchset_id: patchset_id.clone(),
        verdict,
        authority_observed: crate::replica::observed_authority(&store)?,
        causes,
        body,
        findings: inline,
        relation,
        provisional: provisional.clone(),
        route_version,
        assessment,
        dispositions: admitted
            .as_ref()
            .map(|admitted| admitted.dispositions.clone())
            .unwrap_or_default(),
        receipt: admitted.map(|admitted| admitted.reference),
    };
    ensure_append_allowed(&st, &payload)?;
    crate::review_clearance::enforce_coordinate(ctx, &st, false, recorded_at)?;
    let mut ev = ctx.event_at(&store, &change_id, recorded_at, payload)?;
    store.append_local_event(&mut ev)?;
    println!("verdict: {verdict:?} on {patchset_id}");
    if let Some(reason) = &provisional {
        println!("provisional: {reason}");
    }
    for id in finding_ids {
        println!("finding: {id}");
    }
    println!("event: {}", ev.event_id);
    if let Some(error) = tiebreak_error {
        eprintln!("warning: verdict {} is recorded; tie-break election unavailable, so no exception applies: {error}", ev.event_id);
    }
    if let Some(note) = unbound {
        println!("assessment {note}");
    }
    // Everything below is advice about a verdict that already stands, so a
    // failure to evaluate it is a warning and never the review's result.
    //
    // The inert-approval note already names the reviewer's relation to the
    // work when the gate rejects it. Where the gate lets the approval stand —
    // a repository that permits self-approval, or a change outside the
    // dangerous surfaces — or where the gate could not be evaluated, the same
    // relation is still what a reader needs to judge the verdict, so it is
    // said rather than left to be inferred.
    let post_record_report = store
        .state(&change_id)
        .and_then(|updated| ctx.report(&store, &updated));
    let rejection_named = match &post_record_report {
        Ok(report) => report_inert_approval_from_report(&change_id, report),
        Err(error) => {
            eprintln!(
                "warning: verdict {} is recorded; whether it gates could not be evaluated: {error:#}",
                ev.event_id
            );
            false
        }
    };
    if verdict == Verdict::ChangesRequested {
        if let Ok(report) = &post_record_report {
            print_changes_requested_drift(report);
        }
    }
    if !rejection_named {
        if let Some(patchset) = st.patchsets.iter().find(|p| p.id == patchset_id) {
            ctx.warn_verdict_not_independent(patchset, verdict);
        }
    }
    // The reviewer's model is a second identity, so it is said even where the
    // gate already named the reviewer: the gate's reason is one fact, this is
    // another.
    if let Some(patchset) = st.patchsets.iter().find(|p| p.id == patchset_id) {
        let production = st.debt.as_ref().and_then(|debt| debt.production.as_ref());
        let implementers = st.authoring_model_values(patchset, production);
        ctx.warn_model_not_independent(&implementers, verdict, tiebreak_reviewer.is_some());
    }
    Ok(Recorded {
        event_id: ev.event_id.clone(),
        existing: false,
    })
}

/// Say so when the approval just recorded cannot gate.
///
/// Appending it is correct — a verdict is a fact about what someone concluded,
/// not a request for permission. Reporting success for an act with no effect
/// is what teaches an operator the guard is absent, so the write path
/// evaluates the same policy `check` does and names the outcome on the spot.
///
/// Reports whether it said anything, so a caller can tell an approval the gate
/// rejected from one it let stand.
fn report_inert_approval_from_report(change_id: &str, report: &StatusReport) -> bool {
    let Some(reason) = report.approval_rejection_reason.as_deref() else {
        return false;
    };
    println!("note: this approval does not gate — {reason}.");
    println!(
        "      integration will still refuse. Record the review this change owes with \
`arc integrate {change_id} --debt <reason>`, or obtain a verdict from a \
different actor."
    );
    true
}

fn build_anchor(
    ctx: &Ctx,
    st: &ChangeState,
    patchset_id: Option<&str>,
    args: &AnchorArgs,
) -> Result<Option<Anchor>> {
    let Some(path) = &args.path else {
        if args.line_start.is_some() {
            bail!("--line requires --path");
        }
        return Ok(None);
    };
    let patchset = match patchset_id {
        Some(id) => st.patchsets.iter().find(|p| p.id == id),
        None => st.latest_patchset(),
    };
    let blob = patchset.and_then(|p| {
        let rev = match args.side {
            Side::Base => &p.base,
            Side::Head => &p.head,
        };
        gitio::blob_oid(&ctx.cwd, rev, path)
    });
    Ok(Some(Anchor {
        path: path.clone(),
        side: args.side,
        blob,
        line_start: args.line_start,
        line_end: args.line_end.or(args.line_start),
        context: args.context.clone(),
    }))
}

/// A patchset named by its own id, or by the revision it recorded.
///
/// A reviewer reports on a revision — it read `8c839c1`, not `ps-06`. Making
/// the lead translate that by hand is where a verdict gets attached to the
/// wrong patchset, so accept either. A revision may be abbreviated, and must
/// identify exactly one patchset: two patchsets can share a head when a brief
/// was renegotiated without new commits, and guessing between them would
/// reintroduce the error this exists to prevent.
fn resolve_patchset_id(st: &ChangeState, patchset: Option<String>) -> Result<Option<String>> {
    let Some(reference) = patchset else {
        return Ok(st.latest_patchset().map(|p| p.id.clone()));
    };
    if st.patchsets.iter().any(|p| p.id == reference) {
        return Ok(Some(reference));
    }
    let matches: Vec<&str> = st
        .patchsets
        .iter()
        .filter(|p| p.head.starts_with(&reference))
        .map(|p| p.id.as_str())
        .collect();
    match matches.as_slice() {
        [single] => Ok(Some((*single).to_string())),
        [] => bail!("unknown patchset {reference:?}: no patchset has that id or revision"),
        many => bail!(
            "revision {reference:?} matches {}; name the patchset instead",
            many.join(", ")
        ),
    }
}

/// The fields one level of a findings batch reads, the folded names taken
/// for them beyond a one-edit typo, and the unknown fields accepted without a
/// warning.
struct InputFields {
    /// The level as messages name it: "a finding reads …".
    reads: &'static str,
    /// In the order `--help` names them.
    fields: &'static [&'static str],
    /// An alias may repeat to stand for several fields.
    aliases: &'static [(&'static str, &'static str)],
    silent: &'static [&'static str],
}

/// `FindingInput`. A supplied `id` is silent: arc assigns finding IDs and
/// ignores one.
const FINDING_FIELDS: InputFields = InputFields {
    reads: "a finding",
    fields: &[
        "blocking",
        "severity",
        "summary",
        "body",
        "anchor",
        "tags",
        "forge_sources",
    ],
    aliases: &[
        ("block", "blocking"),
        ("blocked", "blocking"),
        ("blocker", "blocking"),
        ("blockers", "blocking"),
        ("blocks", "blocking"),
        ("isblocking", "blocking"),
        ("severitylevel", "severity"),
        ("title", "summary"),
        ("file", "anchor"),
        ("path", "anchor"),
    ],
    silent: &["id"],
};

/// `AnchorInput`.
const ANCHOR_FIELDS: InputFields = InputFields {
    reads: "an anchor",
    fields: &["path", "side", "line_start", "line_end", "context"],
    aliases: &[
        ("file", "path"),
        ("filename", "path"),
        ("filepath", "path"),
        ("line", "line_start"),
        ("start", "line_start"),
        ("from", "line_start"),
        ("begin", "line_start"),
        ("startline", "line_start"),
        ("firstline", "line_start"),
        ("end", "line_end"),
        ("to", "line_end"),
        ("endline", "line_end"),
        ("lastline", "line_end"),
        ("lines", "line_start"),
        ("lines", "line_end"),
    ],
    silent: &[],
};

/// Read a findings batch from a file or stdin.
pub(crate) fn read_finding_inputs(src: &str) -> Result<Vec<FindingInput>> {
    let text = if src == "-" {
        let mut buf = String::new();
        std::io::stdin().read_to_string(&mut buf)?;
        buf
    } else {
        std::fs::read_to_string(src).with_context(|| format!("cannot read findings file {src}"))?
    };
    for warning in unknown_finding_fields(&text)? {
        eprintln!("warning: {warning}");
    }
    serde_json::from_str(&text)
        .context("malformed findings JSON; `arc review --help` states the shape")
}

/// The unknown-field warnings for each finding and its anchor, or the
/// refusal `unknown_fields` gives.
fn unknown_finding_fields(text: &str) -> Result<Vec<String>> {
    let Ok(serde_json::Value::Array(findings)) = serde_json::from_str(text) else {
        return Ok(Vec::new());
    };
    let mut warnings = Vec::new();
    for (position, finding) in (1..).zip(&findings) {
        let Some(finding) = finding.as_object() else {
            continue;
        };
        warnings.extend(unknown_fields(
            finding,
            &FINDING_FIELDS,
            &format!("finding {position}"),
        )?);
        if let Some(anchor) = finding.get("anchor").and_then(|anchor| anchor.as_object()) {
            warnings.extend(unknown_fields(
                anchor,
                &ANCHOR_FIELDS,
                &format!("the anchor of finding {position}"),
            )?);
        }
    }
    Ok(warnings)
}

/// Refuses `object` when an unknown field looks like a misspelling of a field
/// it omits, because the omitted field would be recorded at its default — a
/// misspelled `blocking` records a non-blocking finding, a misspelled
/// `line_start` an anchor without a line. Returns a warning naming any other
/// unknown fields.
fn unknown_fields(
    object: &serde_json::Map<String, serde_json::Value>,
    level: &InputFields,
    label: &str,
) -> Result<Option<String>> {
    let accepted = level.fields.join(", ");
    let reads = level.reads;
    let mut unknown = Vec::new();
    for key in object.keys() {
        if level.fields.contains(&key.as_str()) || level.silent.contains(&key.as_str()) {
            continue;
        }
        let omitted: Vec<String> = misspelled_fields(key, level)
            .into_iter()
            .filter(|field| !object.contains_key(*field))
            .map(|field| format!("`{field}`"))
            .collect();
        if !omitted.is_empty() {
            bail!(
                "{label} has unknown field `{key}`, which looks like a misspelling of {}; rename or remove it ({reads} reads {accepted})",
                omitted.join(" and ")
            );
        }
        unknown.push(format!("`{key}`"));
    }
    if unknown.is_empty() {
        return Ok(None);
    }
    let noun = if unknown.len() == 1 {
        "field"
    } else {
        "fields"
    };
    Ok(Some(format!(
        "{label} has unknown {noun} {}, which arc ignores ({reads} reads {accepted})",
        unknown.join(", ")
    )))
}

/// The fields of `level` that `key` names once case, `_`, and `-` are
/// disregarded: every one its alias stands for, or else the first within one
/// edit.
fn misspelled_fields(key: &str, level: &InputFields) -> Vec<&'static str> {
    let fold = |name: &str| -> String {
        name.chars()
            .filter(|c| !matches!(c, '_' | '-'))
            .map(|c| c.to_ascii_lowercase())
            .collect()
    };
    let folded = fold(key);
    let aliased: Vec<&'static str> = level
        .aliases
        .iter()
        .filter(|(alias, _)| *alias == folded)
        .map(|(_, field)| *field)
        .collect();
    if !aliased.is_empty() {
        return aliased;
    }
    level
        .fields
        .iter()
        .copied()
        .find(|field| within_one_edit(&folded, &fold(field)))
        .into_iter()
        .collect()
}

/// Whether `a` becomes `b` by at most one insertion, deletion, substitution,
/// or swap of adjacent characters.
fn within_one_edit(a: &str, b: &str) -> bool {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let common = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let (a, b) = (&a[common..], &b[common..]);
    let swapped =
        a.len() >= 2 && a.len() == b.len() && a[0] == b[1] && a[1] == b[0] && a[2..] == b[2..];
    a == b
        || a.get(1..) == Some(b)
        || b.get(1..) == Some(a)
        || a.get(1..).is_some_and(|rest| b.get(1..) == Some(rest))
        || swapped
}

/// The findings batch for an event that has no patchset to anchor against.
/// Audits review an integrated revision, so line anchors — which resolve
/// through a patchset diff — are not offered rather than silently dropped.
pub(crate) fn parse_inline_findings(src: Option<&str>) -> Result<Vec<InlineFinding>> {
    let Some(src) = src else {
        return Ok(Vec::new());
    };
    read_finding_inputs(src)?
        .into_iter()
        .map(|f| {
            if !f.forge_sources.is_empty() {
                bail!("audit findings do not accept forge_sources; use a local review binding");
            }
            if f.anchor.is_some() {
                bail!("audit findings cannot carry a line anchor; anchors resolve through a patchset diff");
            }
            Ok(InlineFinding {
                forge_sources: Vec::new(),
                finding_id: ids::new_finding_id(),
                blocking: f.blocking,
                tags: f.tags,
                severity: f.severity,
                summary: f.summary,
                body: f.body,
                anchor: None,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{misspelled_fields, ANCHOR_FIELDS, FINDING_FIELDS};

    #[test]
    fn a_misspelled_finding_field_is_named_and_an_unrelated_one_is_not() {
        for (key, field) in [
            ("blocker", "blocking"),
            ("Blocking", "blocking"),
            ("is_blocking", "blocking"),
            ("bolcking", "blocking"),
            ("severity_level", "severity"),
            ("sevrity", "severity"),
            ("title", "summary"),
            ("summery", "summary"),
            ("bdoy", "body"),
            ("path", "anchor"),
            ("anchors", "anchor"),
            ("tag", "tags"),
        ] {
            assert_eq!(misspelled_fields(key, &FINDING_FIELDS), [field], "{key}");
        }
        for key in ["tool", "code", "author", "rule", "finding_id", "url"] {
            assert!(misspelled_fields(key, &FINDING_FIELDS).is_empty(), "{key}");
        }
    }

    #[test]
    fn a_misspelled_anchor_field_is_named_and_an_unrelated_one_is_not() {
        for (key, fields) in [
            ("line", &["line_start"][..]),
            ("start", &["line_start"]),
            ("from", &["line_start"]),
            ("lineStart", &["line_start"]),
            ("start_line", &["line_start"]),
            ("end", &["line_end"]),
            ("to", &["line_end"]),
            ("line-end", &["line_end"]),
            ("lines", &["line_start", "line_end"]),
            ("file", &["path"]),
            ("paths", &["path"]),
            ("sides", &["side"]),
            ("contxt", &["context"]),
        ] {
            assert_eq!(misspelled_fields(key, &ANCHOR_FIELDS), fields, "{key}");
        }
        for key in ["note", "commit", "url", "column", "rule"] {
            assert!(misspelled_fields(key, &ANCHOR_FIELDS).is_empty(), "{key}");
        }
    }
}
