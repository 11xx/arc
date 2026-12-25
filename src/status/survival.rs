use super::*;

/// Structured survival judgment for a commit-bound `resolved` disposition
/// against the change's current head. Additive in `arc-status/27` and
/// `arc-findings/3`.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ResolutionSurvival {
    /// One of `"contained"`, `"carried_by_patch_id"`, `"not_in_head"`,
    /// `"reverted"`, or `"unverified"`.
    pub outcome: &'static str,
    /// Whether the commit-bound resolution survives at the current head.
    pub survives: bool,
    /// The commit recorded on the disposition (after following recorded rewrites).
    pub recorded_commit: String,
    /// The commit in the current head carrying the fix (same as `recorded_commit`
    /// when contained, or the matching patch-id commit when carried across rebase).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effective_commit: Option<String>,
    /// The commit in history that reverted or ambiguously rewrote the fix, when
    /// the resolution did not survive and a culprit commit was identified.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invalidated_by: Option<String>,
    /// Human-readable explanation when the resolution did not survive or was
    /// carried across rebase by patch-id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// How a finding's cited resolution commit relates to the change's current head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolutionCommitStatus {
    /// No commit was cited on the disposition, or the finding is not resolved.
    Unbound,
    /// The cited commit (after following recorded rewrites) is an ancestor of
    /// `head` and its fix survives at `head`.
    Contained(String),
    /// The cited commit is not an ancestor of `head`, but a commit in
    /// `base..head` carries the exact same Git patch-id and its fix survives
    /// at `head`.
    CarriedByPatchId { recorded: String, carried: String },
    /// The cited commit (or its patch-id-carried successor) appears in history
    /// but was reverted before `head`.
    RevertedInHead {
        recorded: String,
        commit: String,
        reverted_by: Option<String>,
    },
    /// The original change cannot be verified at `head` (for example, a later
    /// commit rewrote the fixing site ambiguously or history could not be
    /// projected).
    UnverifiedAtHead {
        recorded: String,
        commit: String,
        invalidated_by: Option<String>,
    },
    /// The cited commit is neither an ancestor of `head` nor carried by patch-id
    /// in `base..head`.
    NotInHead(String),
}

pub(super) fn short_commit_sha(sha: &str) -> &str {
    &sha[..sha.len().min(12)]
}

impl ResolutionCommitStatus {
    /// Whether this status leaves the finding open at `head`.
    pub fn leaves_open(&self) -> bool {
        matches!(
            self,
            Self::NotInHead(_) | Self::RevertedInHead { .. } | Self::UnverifiedAtHead { .. }
        )
    }

    /// Canonical human-readable explanation for non-surviving resolutions and
    /// patch-id-carried rebase matches, shared across `status`, `check`,
    /// `show`, `findings`, `review`, and `diff`.
    pub fn reason_summary(&self) -> Option<String> {
        match self {
            Self::Unbound | Self::Contained(_) => None,
            Self::CarriedByPatchId { recorded, carried } => Some(format!(
                "resolution commit {} carried to {} by patch-id",
                short_commit_sha(recorded),
                short_commit_sha(carried),
            )),
            Self::NotInHead(commit) => Some(format!(
                "resolution commit {} not in head (dropped or patch altered)",
                short_commit_sha(commit),
            )),
            Self::RevertedInHead {
                recorded,
                commit,
                reverted_by,
            } => {
                let target = if recorded != commit {
                    format!(
                        "{} (carried from {})",
                        short_commit_sha(commit),
                        short_commit_sha(recorded),
                    )
                } else {
                    short_commit_sha(commit).to_string()
                };
                match reverted_by.as_deref() {
                    Some(by) => Some(format!(
                        "resolution commit {target} was reverted before head at {}",
                        short_commit_sha(by),
                    )),
                    None => Some(format!(
                        "resolution commit {target} was reverted before head"
                    )),
                }
            }
            Self::UnverifiedAtHead {
                recorded,
                commit,
                invalidated_by,
            } => {
                let target = if recorded != commit {
                    format!(
                        "{} (carried from {})",
                        short_commit_sha(commit),
                        short_commit_sha(recorded),
                    )
                } else {
                    short_commit_sha(commit).to_string()
                };
                match invalidated_by.as_deref() {
                    Some(by) => Some(format!(
                        "cannot verify resolution commit {target} at head; rewritten at {}",
                        short_commit_sha(by),
                    )),
                    None => Some(format!("cannot verify resolution commit {target} at head")),
                }
            }
        }
    }

    /// Structured JSON survival projection for commit-bound `resolved`
    /// dispositions. Returns `None` for unbound resolutions.
    pub fn to_survival(&self) -> Option<ResolutionSurvival> {
        match self {
            Self::Unbound => None,
            Self::Contained(commit) => Some(ResolutionSurvival {
                outcome: "contained",
                survives: true,
                recorded_commit: commit.clone(),
                effective_commit: Some(commit.clone()),
                invalidated_by: None,
                reason: None,
            }),
            Self::CarriedByPatchId { recorded, carried } => Some(ResolutionSurvival {
                outcome: "carried_by_patch_id",
                survives: true,
                recorded_commit: recorded.clone(),
                effective_commit: Some(carried.clone()),
                invalidated_by: None,
                reason: self.reason_summary(),
            }),
            Self::NotInHead(commit) => Some(ResolutionSurvival {
                outcome: "not_in_head",
                survives: false,
                recorded_commit: commit.clone(),
                effective_commit: None,
                invalidated_by: None,
                reason: self.reason_summary(),
            }),
            Self::RevertedInHead {
                recorded,
                commit,
                reverted_by,
            } => Some(ResolutionSurvival {
                outcome: "reverted",
                survives: false,
                recorded_commit: recorded.clone(),
                effective_commit: Some(commit.clone()),
                invalidated_by: reverted_by.clone(),
                reason: self.reason_summary(),
            }),
            Self::UnverifiedAtHead {
                recorded,
                commit,
                invalidated_by,
            } => Some(ResolutionSurvival {
                outcome: "unverified",
                survives: false,
                recorded_commit: recorded.clone(),
                effective_commit: Some(commit.clone()),
                invalidated_by: invalidated_by.clone(),
                reason: self.reason_summary(),
            }),
        }
    }
}

/// The current head revision used to evaluate commit-bound finding resolutions
/// for `state`. Matches `build_at_with_shape` so `status`, `check`, `show`,
/// `findings`, and `review` always judge against the exact same revision.
pub(crate) fn current_head_for_finding_survival(cwd: &Path, state: &ChangeState) -> Option<String> {
    if state.is_closed() {
        None
    } else {
        gitio::branch_head(cwd, &state.branch).ok()
    }
}

/// Authoritative finding status combining ledger dispositions with Git
/// resolution-commit survival at the current head.
pub(crate) fn effective_finding_status(
    finding: &crate::state::FindingState,
    resolution: Option<&ResolutionCommitStatus>,
) -> String {
    if resolution.is_some_and(ResolutionCommitStatus::leaves_open) {
        return "open".into();
    }
    finding
        .effective_status()
        .map(|s| format!("{s:?}").to_lowercase())
        .unwrap_or_else(|| {
            if finding.contested() {
                "contested".into()
            } else {
                "open".into()
            }
        })
}

/// Authoritative openness check for views that filter to unresolved findings
/// (such as SARIF and `arc diff`), agreeing with `effective_finding_status`.
pub(crate) fn finding_currently_open(
    finding: &crate::state::FindingState,
    resolution: Option<&ResolutionCommitStatus>,
) -> bool {
    !finding.currently_released()
        || (finding.after_integration_tips().is_empty()
            && resolution.is_some_and(ResolutionCommitStatus::leaves_open))
}

#[derive(Debug, Serialize)]
pub struct FindingSummary {
    pub id: String,
    pub blocking: bool,
    pub severity: crate::model::Severity,
    pub summary: String,
    pub status: String,
    pub contested: bool,
    /// What the finding actually says, and where. A one-line summary is enough
    /// to count findings and not enough to act on one, which is the position a
    /// reader inheriting a change is in. Additive in `arc-status/6`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anchor: Option<crate::model::Anchor>,
    /// The patchset the finding was filed against. A finding predating the
    /// patchset under review is a different kind of fact from one filed
    /// against it, and the count alone cannot tell them apart.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub patchset_id: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<crate::model::FindingTag>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deferral: Option<crate::model::FindingDeferral>,
    pub reported_by: String,
    /// Structured survival judgment for a commit-bound `Resolved` disposition
    /// against the current head and `base..head` patch-ids. Additive in
    /// `arc-status/27`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolution_survival: Option<ResolutionSurvival>,
    /// Internal Git-time verification status retained for rendering helpers.
    #[serde(skip)]
    pub resolution_commit_status: Option<ResolutionCommitStatus>,
}

impl FindingSummary {
    pub fn unresolved(&self) -> bool {
        !matches!(
            self.status.as_str(),
            "resolved" | "acceptedrisk" | "obsolete" | "deferred"
        )
    }
}

/// Verify each open finding's cited resolution commit against `current_head`
/// and the change's own commit range (`base..head`).
///
/// A `Resolved` disposition citing commit `C1` stands when:
/// - `C1` (already advanced through recorded rewrites) is an ancestor of
///   `current_head`, or
/// - `C1` is a non-merge commit with a non-empty Git patch-id and some
///   non-merge commit `C2` in `base..head` carries that exact patch-id.
///
/// When neither holds, the disposition's cited commit is missing from the
/// change's head (`ResolutionCommitStatus::NotInHead`), leaving the finding
/// open. Range patch-ids are computed lazily only when a cited commit is not
/// already an ancestor of `current_head`.
pub(crate) fn evaluate_finding_resolutions(
    cwd: Option<&Path>,
    state: &ChangeState,
    current_head: Option<&str>,
) -> BTreeMap<String, ResolutionCommitStatus> {
    let mut statuses = BTreeMap::new();
    let (Some(cwd), Some(head)) = (cwd, current_head) else {
        return statuses;
    };
    if state.is_closed() {
        return statuses;
    }
    let mut range_patch_ids: Option<Vec<(String, String)>> = None;
    for finding in state.findings.values() {
        let tips = finding.tips();
        let [tip] = tips.as_slice() else {
            continue;
        };
        if tip.status != crate::model::DispositionStatus::Resolved {
            continue;
        }
        let Some(recorded) = tip.commit.as_deref() else {
            statuses.insert(finding.id.clone(), ResolutionCommitStatus::Unbound);
            continue;
        };
        if gitio::is_ancestor(cwd, recorded, head).unwrap_or(false) {
            statuses.insert(
                finding.id.clone(),
                resolution_at_head(cwd, recorded, recorded, head),
            );
            continue;
        }
        let entries = range_patch_ids
            .get_or_insert_with(|| change_range_patch_ids(cwd, state, head).unwrap_or_default());
        let carried = gitio::commit_exists(cwd, recorded)
            .unwrap_or(false)
            .then(|| {
                let parents = gitio::commit_parents(cwd, recorded).ok()?;
                if parents.len() > 1 {
                    return None;
                }
                let expected_pid = gitio::patch_id(cwd, recorded).ok().flatten()?;
                entries
                    .iter()
                    .rfind(|(_, pid)| pid == &expected_pid)
                    .map(|(commit, _)| commit.clone())
            })
            .flatten();
        match carried {
            Some(carried) => {
                statuses.insert(
                    finding.id.clone(),
                    resolution_at_head(cwd, recorded, &carried, head),
                );
            }
            None => {
                statuses.insert(
                    finding.id.clone(),
                    ResolutionCommitStatus::NotInHead(recorded.to_string()),
                );
            }
        }
    }
    statuses
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum FixSurvival {
    Survives,
    Reverted { by: Option<String> },
    Unverified { by: Option<String> },
}

pub(super) fn resolution_at_head(
    cwd: &Path,
    recorded: &str,
    actual: &str,
    head: &str,
) -> ResolutionCommitStatus {
    match fix_survives_in_head(cwd, actual, head) {
        FixSurvival::Survives if recorded == actual => {
            ResolutionCommitStatus::Contained(actual.to_string())
        }
        FixSurvival::Survives => ResolutionCommitStatus::CarriedByPatchId {
            recorded: recorded.to_string(),
            carried: actual.to_string(),
        },
        FixSurvival::Reverted { by } => ResolutionCommitStatus::RevertedInHead {
            recorded: recorded.to_string(),
            commit: actual.to_string(),
            reverted_by: by,
        },
        FixSurvival::Unverified { by } => ResolutionCommitStatus::UnverifiedAtHead {
            recorded: recorded.to_string(),
            commit: actual.to_string(),
            invalidated_by: by,
        },
    }
}

/// Whether `fix_commit` (already known to be an ancestor of `head`) still
/// survives in `head` rather than having been reverted or partially rolled back
/// by subsequent commits, and which commit in `fix_commit..head` invalidated
/// it when it does not.
///
/// Compares the final tree at `head` directly against `fix_commit` and its
/// pre-fix parent using raw path bytes and zero-context blob-OID diffs:
/// - Any path unchanged between `fix_commit` and `head` survives immediately.
/// - Any path whose `(mode, oid)` returned to its pre-fix state (including
///   deleted additions, restored deletions, mode rollbacks, or single-file
///   rollbacks in a multi-file fix) fails closed as reverted.
/// - For regular text blobs modified again after `fix_commit`, each hunk of
///   `diff -U0 (pre_oid, fix_oid)` is tracked to its aligned region in `head`
///   via `diff -U0 (fix_oid, head_oid)` with left-tightening minimum-displacement
///   anchor relaxation so nearby context edits, unrelated copies of old text
///   elsewhere in the file, and reverts followed by reapplication with adjacent
///   edits are all judged accurately at the affected region.
pub(super) fn fix_survives_in_head(cwd: &Path, fix_commit: &str, head: &str) -> FixSurvival {
    if fix_commit == head {
        return FixSurvival::Survives;
    }
    let Ok(fix_entries) = gitio::commit_raw_tree_diff(cwd, fix_commit) else {
        return FixSurvival::Unverified { by: None };
    };
    if fix_entries.is_empty() {
        return FixSurvival::Survives;
    }
    let Ok(head_diff_entries) = gitio::raw_tree_diff_between(cwd, fix_commit, head) else {
        return FixSurvival::Unverified { by: None };
    };
    if head_diff_entries.is_empty() {
        return FixSurvival::Survives;
    }
    let head_by_path: std::collections::HashMap<&[u8], (&str, &str)> = head_diff_entries
        .iter()
        .map(|entry| {
            (
                entry.path.as_slice(),
                (entry.new_mode.as_str(), entry.new_oid.as_str()),
            )
        })
        .collect();

    let mut modified_text_entries = Vec::new();
    let mut first_unverified: Option<FixSurvival> = None;
    for entry in &fix_entries {
        let Some(&(head_mode, head_oid)) = head_by_path.get(entry.path.as_slice()) else {
            // Tree entry at `head` is identical to `fix_commit`.
            continue;
        };
        if head_mode == entry.old_mode && head_oid == entry.old_oid {
            let by = find_entry_rollback_commit(cwd, fix_commit, head, entry, false);
            return FixSurvival::Reverted { by };
        }
        if entry.old_mode != "000000"
            && entry.new_mode != "000000"
            && entry.old_mode != entry.new_mode
            && head_mode == entry.old_mode
        {
            let by = find_entry_rollback_commit(cwd, fix_commit, head, entry, true);
            return FixSurvival::Reverted { by };
        }
        // A regular file modified or added by the fix cannot be verified to
        // survive if a later commit deleted it or replaced it with a non-regular
        // entry (for example a symlink or gitlink). Note that deleting a newly
        // added file already returned `Reverted` via the exact rollback check.
        if is_regular_blob_mode(&entry.new_mode) && !is_regular_blob_mode(head_mode) {
            if first_unverified.is_none() {
                let by = find_entry_predicate_commit(cwd, fix_commit, head, entry, |mode, _| {
                    !is_regular_blob_mode(mode)
                });
                first_unverified = Some(FixSurvival::Unverified { by });
            }
            continue;
        }
        // A file deleted by the fix cannot be verified to survive if a later
        // commit restored a path entry there with modified content.
        if entry.old_mode != "000000" && entry.new_mode == "000000" && head_mode != "000000" {
            if first_unverified.is_none() {
                let by = find_entry_predicate_commit(cwd, fix_commit, head, entry, |mode, _| {
                    mode != "000000"
                });
                first_unverified = Some(FixSurvival::Unverified { by });
            }
            continue;
        }
        // A regular file the fix added, wrote in place of a symlink, or gave
        // another mode, and later emptied (or reduced to whitespace-only when
        // the fix left non-whitespace content) fails closed as reverted rather
        // than silently surviving. No changed lines exist to track in it.
        if (!is_regular_blob_mode(&entry.old_mode) || entry.old_oid == entry.new_oid)
            && is_regular_blob_mode(&entry.new_mode)
            && is_regular_blob_mode(head_mode)
            && head_oid != entry.new_oid
        {
            let (Ok(fix_bytes), Ok(head_bytes)) = (
                gitio::read_blob(cwd, &entry.new_oid),
                gitio::read_blob(cwd, head_oid),
            ) else {
                if first_unverified.is_none() {
                    first_unverified = Some(FixSurvival::Unverified { by: None });
                }
                continue;
            };
            if blob_emptied(&fix_bytes, &head_bytes) {
                let by = find_entry_predicate_commit(cwd, fix_commit, head, entry, |mode, oid| {
                    is_regular_blob_mode(mode)
                        && gitio::read_blob(cwd, oid)
                            .map(|bytes| blob_emptied(&fix_bytes, &bytes))
                            .unwrap_or(false)
                });
                return FixSurvival::Reverted { by };
            }
            continue;
        }
        if is_regular_blob_mode(&entry.old_mode)
            && is_regular_blob_mode(&entry.new_mode)
            && is_regular_blob_mode(head_mode)
            && entry.old_oid != entry.new_oid
            && head_oid != entry.new_oid
        {
            modified_text_entries.push((entry, head_oid));
        }
    }
    if modified_text_entries.is_empty() {
        return first_unverified.unwrap_or(FixSurvival::Survives);
    }

    let Ok(commits) = gitio::range_commits_with_parents(cwd, fix_commit, head) else {
        return FixSurvival::Unverified { by: None };
    };
    let mut edge_diffs: std::collections::HashMap<(String, String), Vec<gitio::RawTreeDiffEntry>> =
        std::collections::HashMap::new();
    for (entry, head_oid) in modified_text_entries {
        match text_blob_survives_along_history(
            cwd,
            fix_commit,
            head,
            entry,
            head_oid,
            &commits,
            &mut edge_diffs,
        ) {
            FixSurvival::Survives => {}
            reverted @ FixSurvival::Reverted { .. } => return reverted,
            unverified @ FixSurvival::Unverified { .. } => {
                if first_unverified.is_none() {
                    first_unverified = Some(unverified);
                }
            }
        }
    }
    first_unverified.unwrap_or(FixSurvival::Survives)
}

pub(super) fn blob_emptied(fix_bytes: &[u8], head_bytes: &[u8]) -> bool {
    if fix_bytes.is_empty() {
        return false;
    }
    if head_bytes.is_empty() {
        return true;
    }
    !fix_bytes.contains(&0)
        && !head_bytes.contains(&0)
        && !fix_bytes.iter().all(|b| b.is_ascii_whitespace())
        && head_bytes.iter().all(|b| b.is_ascii_whitespace())
}

pub(super) fn find_entry_rollback_commit(
    cwd: &Path,
    fix_commit: &str,
    head: &str,
    entry: &gitio::RawTreeDiffEntry,
    mode_only: bool,
) -> Option<String> {
    find_entry_predicate_commit(cwd, fix_commit, head, entry, |mode, oid| {
        if mode_only {
            mode == entry.old_mode
        } else {
            mode == entry.old_mode && oid == entry.old_oid
        }
    })
}

pub(super) fn find_entry_predicate_commit(
    cwd: &Path,
    fix_commit: &str,
    head: &str,
    entry: &gitio::RawTreeDiffEntry,
    predicate: impl Fn(&str, &str) -> bool,
) -> Option<String> {
    let commits = gitio::range_commits_with_parents(cwd, fix_commit, head).ok()?;
    let mut states: std::collections::HashMap<&str, (String, String)> =
        std::collections::HashMap::new();
    let mut culprits: std::collections::HashMap<&str, Option<String>> =
        std::collections::HashMap::new();
    states.insert(fix_commit, (entry.new_mode.clone(), entry.new_oid.clone()));
    culprits.insert(fix_commit, None);

    for (commit, parents) in &commits {
        let reachable: Vec<&str> = parents
            .iter()
            .map(String::as_str)
            .filter(|parent| states.contains_key(parent))
            .collect();
        if reachable.is_empty() {
            continue;
        }
        let Some(&parent) = reachable.first() else {
            continue;
        };
        let diff = gitio::raw_tree_diff_between(cwd, parent, commit).ok()?;
        let (mode, oid) = match diff.iter().find(|e| e.path == entry.path) {
            Some(changed) => (changed.new_mode.clone(), changed.new_oid.clone()),
            None => states[parent].clone(),
        };
        let culprit = if predicate(&mode, &oid) {
            reachable
                .iter()
                .filter_map(|parent| culprits.get(parent).and_then(|c| c.as_ref()))
                .min()
                .cloned()
                .or_else(|| Some(commit.clone()))
        } else {
            None
        };
        states.insert(commit.as_str(), (mode, oid));
        culprits.insert(commit.as_str(), culprit);
    }
    culprits.get(head).cloned().flatten()
}

pub(super) fn is_regular_blob_mode(mode: &str) -> bool {
    matches!(mode, "100644" | "100755")
}

/// Zero-context diff hunk with 0-based half-open line ranges in `old` and `new`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct U0Hunk {
    old_start: usize,
    old_end: usize,
    new_start: usize,
    new_end: usize,
}

pub(super) fn parse_u0_hunks(diff: &[u8]) -> Option<Vec<U0Hunk>> {
    let mut hunks = Vec::new();
    for line in split_lines(diff) {
        if line.starts_with(b"Binary files ") {
            return None;
        }
        let Some(rest) = line.strip_prefix(b"@@ -") else {
            continue;
        };
        let rest = std::str::from_utf8(rest).ok()?;
        let header = rest.split(" @@").next()?;
        let (old_part, new_part) = header.split_once(" +")?;
        let (old_start, old_end) = parse_u0_range(old_part)?;
        let (new_start, new_end) = parse_u0_range(new_part)?;
        hunks.push(U0Hunk {
            old_start,
            old_end,
            new_start,
            new_end,
        });
    }
    Some(hunks)
}

pub(super) fn parse_u0_range(part: &str) -> Option<(usize, usize)> {
    let (start_s, count) = match part.split_once(',') {
        Some((s, c)) => (s, c.parse::<usize>().ok()?),
        None => (part, 1usize),
    };
    let start = start_s.parse::<usize>().ok()?;
    if count == 0 {
        // In `git diff -U0`, `start,0` names the insertion/deletion boundary
        // immediately after 1-based line `start`, which is 0-based index `start`.
        Some((start, start))
    } else {
        let zero_start = start.checked_sub(1)?;
        Some((zero_start, zero_start + count))
    }
}

/// Reconstruct 0-based matched line pairs `(old_i, new_i)` from `old_len`,
/// `new_len`, and the sorted non-overlapping zero-context hunks between them.
pub(super) fn matched_pairs_from_u0(
    old_len: usize,
    new_len: usize,
    hunks: &[U0Hunk],
) -> Vec<(usize, usize)> {
    let mut pairs = Vec::new();
    let mut oi = 0usize;
    let mut ni = 0usize;
    for hunk in hunks {
        while oi < hunk.old_start && ni < hunk.new_start {
            pairs.push((oi, ni));
            oi += 1;
            ni += 1;
        }
        oi = hunk.old_end;
        ni = hunk.new_end;
    }
    while oi < old_len && ni < new_len {
        pairs.push((oi, ni));
        oi += 1;
        ni += 1;
    }
    pairs
}

/// Relax matched pairs leftwards to undo `git diff`'s hunk compaction toward
/// EOF when an identical line exists closer to the expected local position.
pub(super) fn tighten_matches_left(
    old_lines: &[&[u8]],
    new_lines: &[&[u8]],
    matches: &mut [(usize, usize)],
) {
    for idx in 0..matches.len() {
        let (oi, ni) = matches[idx];
        let lo = if idx == 0 { 0 } else { matches[idx - 1].1 + 1 };
        let expected = if idx == 0 {
            oi
        } else {
            matches[idx - 1].1 + oi.saturating_sub(matches[idx - 1].0)
        };
        let mut best_ni = ni;
        let mut best_key = (ni.abs_diff(expected), ni);
        for (cand, line) in new_lines.iter().enumerate().take(ni + 1).skip(lo) {
            if *line == old_lines[oi] {
                let key = (cand.abs_diff(expected), cand);
                if key < best_key {
                    best_key = key;
                    best_ni = cand;
                }
            }
        }
        matches[idx].1 = best_ni;
    }
}

/// Convert sorted matched line pairs `(old_i, new_i)` back into sorted
/// non-overlapping zero-context hunks.
pub(super) fn u0_hunks_from_matches(
    old_len: usize,
    new_len: usize,
    matches: &[(usize, usize)],
) -> Vec<U0Hunk> {
    let mut hunks = Vec::new();
    let mut oi = 0usize;
    let mut ni = 0usize;
    for &(mo, mn) in matches {
        if oi < mo || ni < mn {
            hunks.push(U0Hunk {
                old_start: oi,
                old_end: mo,
                new_start: ni,
                new_end: mn,
            });
        }
        oi = mo + 1;
        ni = mn + 1;
    }
    if oi < old_len || ni < new_len {
        hunks.push(U0Hunk {
            old_start: oi,
            old_end: old_len,
            new_start: ni,
            new_end: new_len,
        });
    }
    hunks
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TrackedHunk {
    start: usize,
    end: usize,
    removed_lines: Vec<Vec<u8>>,
    removed_baseline: Vec<usize>,
    inserted_lines: Vec<Vec<u8>>,
    inserted_target: Vec<usize>,
    is_insertion: bool,
    single_removed_line: bool,
    absorbed_neighbor_count: usize,
}

/// Bound the number of distinct tracked-hunk configurations retained per commit
/// so normal merges stay exact and order-invariant while pathological diamond
/// DAGs remain bounded.
pub(super) const MAX_TRACKED_CONFIGS: usize = 64;

#[derive(Debug, Clone)]
pub(super) enum CommitBlobState {
    Tracked {
        oid: String,
        configs: Vec<Vec<TrackedHunk>>,
    },
    /// Opaque (binary or non-regular) intermediate state preserving every
    /// reachable parent's last usable `(oid, hunks)` text snapshot so text
    /// restoration at a merge or later commit evaluates all saved text
    /// ancestors symmetrically regardless of parent ordering.
    Unprojectable {
        saved: Vec<(String, Vec<TrackedHunk>)>,
    },
    /// Tracked configuration set exceeded `MAX_TRACKED_CONFIGS`; fails closed
    /// when needed to prove survival so parent order cannot hide a rollback.
    Overflowed,
}

#[derive(Debug)]
pub(super) enum ResolvedConfigs {
    Tracked(Vec<Vec<TrackedHunk>>),
    Unprojectable,
    Overflowed,
}

pub(super) fn push_unique_config(
    dest: &mut Vec<Vec<TrackedHunk>>,
    hunks: Vec<TrackedHunk>,
) -> bool {
    if dest.contains(&hunks) {
        return true;
    }
    if dest.len() >= MAX_TRACKED_CONFIGS {
        return false;
    }
    dest.push(hunks);
    true
}

pub(super) fn push_unique_saved(
    dest: &mut Vec<(String, Vec<TrackedHunk>)>,
    oid: String,
    hunks: Vec<TrackedHunk>,
) -> bool {
    if dest.iter().any(|(o, h)| o == &oid && h == &hunks) {
        return true;
    }
    if dest.len() >= MAX_TRACKED_CONFIGS {
        return false;
    }
    dest.push((oid, hunks));
    true
}

pub(super) fn collect_saved_from_state(
    state: &CommitBlobState,
    dest: &mut Vec<(String, Vec<TrackedHunk>)>,
) -> bool {
    match state {
        CommitBlobState::Tracked { oid, configs } => {
            for hunks in configs {
                if !push_unique_saved(dest, oid.clone(), hunks.clone()) {
                    return false;
                }
            }
            true
        }
        CommitBlobState::Unprojectable { saved } => {
            for (oid, hunks) in saved {
                if !push_unique_saved(dest, oid.clone(), hunks.clone()) {
                    return false;
                }
            }
            true
        }
        CommitBlobState::Overflowed => false,
    }
}

/// Resolve all distinct tracked-hunk configurations for `target_oid` from
/// `candidates` symmetrically (parent-order invariant):
/// - If any candidate has `src_oid == target_oid`, retain all distinct exact
///   matches.
/// - Otherwise project every candidate `src_oid -> target_oid` and retain all
///   distinct projected configurations so downstream commits check survival
///   against every eligible parent's tracked spans regardless of parent order.
/// - Exceeding `MAX_TRACKED_CONFIGS` returns `Overflowed` rather than silently
///   truncating candidates.
pub(super) fn resolve_all_configs(
    cwd: &Path,
    target_oid: &str,
    candidates: &[(String, Vec<TrackedHunk>)],
) -> ResolvedConfigs {
    let Ok(target_bytes) = gitio::read_blob(cwd, target_oid) else {
        return ResolvedConfigs::Unprojectable;
    };
    if target_bytes.contains(&0) {
        return ResolvedConfigs::Unprojectable;
    }

    let mut exact = Vec::new();
    for (src_oid, src_hunks) in candidates {
        if src_oid == target_oid && !push_unique_config(&mut exact, src_hunks.clone()) {
            return ResolvedConfigs::Overflowed;
        }
    }
    if !exact.is_empty() {
        return ResolvedConfigs::Tracked(exact);
    }

    let mut projected_all = Vec::new();
    for (src_oid, src_hunks) in candidates {
        let mut projected = src_hunks.clone();
        if project_hunks_between_blobs(cwd, src_oid, target_oid, &mut projected).is_some()
            && !push_unique_config(&mut projected_all, projected)
        {
            return ResolvedConfigs::Overflowed;
        }
    }
    if projected_all.is_empty() {
        ResolvedConfigs::Unprojectable
    } else {
        ResolvedConfigs::Tracked(projected_all)
    }
}

pub(super) fn init_tracked_hunks(
    pre_lines: &[&[u8]],
    fix_lines: &[&[u8]],
    fix_hunks: &[U0Hunk],
) -> Vec<TrackedHunk> {
    let mut tracked = Vec::with_capacity(fix_hunks.len());
    for hunk in fix_hunks {
        let old_lines = &pre_lines[hunk.old_start..hunk.old_end];
        let new_lines = &fix_lines[hunk.new_start..hunk.new_end];
        let is_insertion = old_lines.is_empty() && !new_lines.is_empty();

        let mut removed_lines = Vec::new();
        let mut removed_baseline = Vec::new();
        if !old_lines.is_empty() {
            let mut new_counts: std::collections::HashMap<&[u8], usize> =
                std::collections::HashMap::new();
            for &line in new_lines {
                *new_counts.entry(line).or_insert(0) += 1;
            }
            let mut seen = std::collections::HashSet::new();
            for &line in old_lines {
                if let Some(count) = new_counts.get_mut(line) {
                    if *count > 0 {
                        *count -= 1;
                        continue;
                    }
                }
                if seen.insert(line) {
                    let baseline = new_lines.iter().filter(|&&l| l == line).count();
                    removed_lines.push(line.to_vec());
                    removed_baseline.push(baseline);
                }
            }
        }

        // When a multi-line hunk removed at least one substantive line (containing
        // alphanumeric tokens), ignore pure whitespace/delimiter lines (such as
        // blank lines or closing braces) so later refactors of the fixed block do
        // not falsely read as a rollback of the original defect.
        if removed_lines.iter().any(|line| is_substantive_line(line)) {
            let mut filtered_lines = Vec::with_capacity(removed_lines.len());
            let mut filtered_baseline = Vec::with_capacity(removed_baseline.len());
            for (line, base) in removed_lines.into_iter().zip(removed_baseline) {
                if is_substantive_line(&line) {
                    filtered_lines.push(line);
                    filtered_baseline.push(base);
                }
            }
            removed_lines = filtered_lines;
            removed_baseline = filtered_baseline;
        }

        let mut inserted_lines = Vec::new();
        let mut inserted_target = Vec::new();
        if is_insertion {
            let mut seen = std::collections::HashSet::new();
            for &line in new_lines {
                if seen.insert(line) {
                    let target = new_lines.iter().filter(|&&l| l == line).count();
                    inserted_lines.push(line.to_vec());
                    inserted_target.push(target);
                }
            }
        }

        tracked.push(TrackedHunk {
            start: hunk.new_start,
            end: hunk.new_end,
            removed_lines,
            removed_baseline,
            inserted_lines,
            inserted_target,
            is_insertion,
            single_removed_line: old_lines.len() == 1 && !new_lines.is_empty(),
            absorbed_neighbor_count: 0,
        });
    }
    tracked
}

pub(super) fn project_tracked_hunk(
    tracked: &mut TrackedHunk,
    p_lines: &[&[u8]],
    c_lines: &[&[u8]],
    hunks: &[U0Hunk],
) {
    let s = tracked.start;
    let e = tracked.end;

    // When separate diff hunks touch both boundaries of `span` and shift it
    // across inserted/deleted lines (or insert right at `s` or `e`), include
    // both boundary hunks so relocating a copy of fixed text across edited
    // neighbors cannot detach `span` from a rollback at the original site.
    let left_touch = hunks.iter().find(|d| d.old_end == s);
    let right_touch = hunks.iter().find(|d| d.old_start == e);
    let boundary_relocation = if s < e {
        if let (Some(dl), Some(dr)) = (left_touch, right_touch) {
            let dl_delta =
                (dl.new_end - dl.new_start) as isize - (dl.old_end - dl.old_start) as isize;
            let dr_delta =
                (dr.new_end - dr.new_start) as isize - (dr.old_end - dr.old_start) as isize;
            dl.old_start == s
                || dr.old_end == e
                || (dl_delta > 0 && dr_delta < 0)
                || (dl_delta < 0 && dr_delta > 0)
        } else {
            false
        }
    } else {
        false
    };

    let mut delta_before: isize = 0;
    let mut first_overlap: Option<usize> = None;
    let mut last_overlap: Option<usize> = None;

    for (idx, d) in hunks.iter().enumerate() {
        let overlaps = if s == e {
            d.old_start <= s && d.old_end >= e
        } else if (d.old_start < e && d.old_end > s)
            || (boundary_relocation && (d.old_end == s || d.old_start == e))
        {
            true
        } else {
            tracked.is_insertion
                && tracked.absorbed_neighbor_count > 0
                && (e - s) <= tracked.absorbed_neighbor_count
                && d.old_start == d.old_end
                && (d.old_start == s || d.old_start == e)
        };

        if overlaps {
            if first_overlap.is_none() {
                first_overlap = Some(idx);
            }
            last_overlap = Some(idx);
        } else if d.old_end <= s && first_overlap.is_none() {
            delta_before += (d.new_end - d.new_start) as isize - (d.old_end - d.old_start) as isize;
        }
    }

    let (Some(first_idx), Some(last_idx)) = (first_overlap, last_overlap) else {
        tracked.start = (s as isize + delta_before) as usize;
        tracked.end = (e as isize + delta_before) as usize;
        return;
    };

    let first = hunks[first_idx];
    let last = hunks[last_idx];

    let (new_start, left_absorbed) = if first.old_start <= s {
        (first.new_start, &p_lines[first.old_start..s])
    } else {
        ((s as isize + delta_before) as usize, &p_lines[0..0])
    };
    let (new_end, right_absorbed) = if last.old_end >= e {
        (last.new_end, &p_lines[e..last.old_end])
    } else {
        (last.new_end + (e - last.old_end), &p_lines[0..0])
    };

    for &line in left_absorbed.iter().chain(right_absorbed.iter()) {
        tracked.absorbed_neighbor_count += 1;
        for (i, rem) in tracked.removed_lines.iter().enumerate() {
            if rem.as_slice() == line {
                tracked.removed_baseline[i] += 1;
            }
        }
        for (i, ins) in tracked.inserted_lines.iter().enumerate() {
            if ins.as_slice() == line {
                tracked.inserted_target[i] += 1;
            }
        }
    }

    // Clamp `removed_baseline` to the count still present in `c_lines[new_start..new_end]`
    // so an absorbed neighboring duplicate that disappears in this commit cannot
    // offset a later commit restoring the defective line at the fixed site.
    for (rem, base) in tracked
        .removed_lines
        .iter()
        .zip(&mut tracked.removed_baseline)
    {
        let present_in_new = c_lines[new_start..new_end]
            .iter()
            .filter(|&&line| line == rem.as_slice())
            .count();
        *base = (*base).min(present_in_new);
    }

    tracked.start = new_start;
    tracked.end = new_end;
}

pub(super) fn tracked_hunk_survives(tracked: &TrackedHunk, head_lines: &[&[u8]]) -> Option<bool> {
    let end = tracked.end.min(head_lines.len());
    let start = tracked.start.min(end);
    let head_win = &head_lines[start..end];
    if !tracked.is_insertion {
        for (removed, &baseline) in tracked.removed_lines.iter().zip(&tracked.removed_baseline) {
            let count = head_win
                .iter()
                .filter(|&&line| line == removed.as_slice())
                .count();
            if count <= baseline {
                continue;
            }
            // Restoration at the projected site demonstrates a rollback.
            // Reappearance elsewhere in an expanded region can also be a
            // rewrite that reuses the original line under a different guard.
            if tracked.single_removed_line && head_win.first() != Some(&removed.as_slice()) {
                return None;
            }
            return Some(false);
        }
        Some(true)
    } else {
        let intact = tracked
            .inserted_lines
            .iter()
            .zip(&tracked.inserted_target)
            .all(|(inserted, &target)| {
                head_win
                    .iter()
                    .filter(|&&line| line == inserted.as_slice())
                    .count()
                    >= target
            });
        Some(intact || head_win.len() > tracked.absorbed_neighbor_count)
    }
}

/// Project `initial` tracked hunks across a single blob transition `from_oid -> to_oid`.
pub(super) fn project_hunks_between_blobs(
    cwd: &Path,
    from_oid: &str,
    to_oid: &str,
    hunks: &mut [TrackedHunk],
) -> Option<()> {
    let from_bytes = gitio::read_blob(cwd, from_oid).ok()?;
    let to_bytes = gitio::read_blob(cwd, to_oid).ok()?;
    if from_bytes.contains(&0) || to_bytes.contains(&0) {
        return None;
    }
    let from_lines = split_lines(&from_bytes);
    let to_lines = split_lines(&to_bytes);
    let diff = gitio::diff_blobs_u0(cwd, from_oid, to_oid).ok()?;
    let raw_hunks = parse_u0_hunks(&diff)?;
    let mut matches = matched_pairs_from_u0(from_lines.len(), to_lines.len(), &raw_hunks);
    tighten_matches_left(&from_lines, &to_lines, &mut matches);
    let tight_hunks = u0_hunks_from_matches(from_lines.len(), to_lines.len(), &matches);
    for tracked in hunks {
        project_tracked_hunk(tracked, &from_lines, &to_lines, &tight_hunks);
    }
    Some(())
}

pub(super) fn is_substantive_line(line: &[u8]) -> bool {
    line.iter().any(|b| b.is_ascii_alphanumeric())
}

pub(super) fn eval_configs_at_lines(configs: &[Vec<TrackedHunk>], lines: &[&[u8]]) -> Option<bool> {
    let mut unknown = false;
    for tracked in configs.iter().flatten() {
        match tracked_hunk_survives(tracked, lines) {
            Some(false) => return Some(false),
            None => unknown = true,
            Some(true) => {}
        }
    }
    (!unknown).then_some(true)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum FailureKind {
    Reverted,
    Unverified,
}

pub(super) fn find_eof_rollback_commit(
    cwd: &Path,
    fix_commit: &str,
    head: &str,
    entry: &gitio::RawTreeDiffEntry,
    pre_nl: bool,
    commits: &[(String, Vec<String>)],
    edge_diffs: &mut std::collections::HashMap<(String, String), Vec<gitio::RawTreeDiffEntry>>,
) -> Option<String> {
    let mut nl_states: std::collections::HashMap<&str, Option<bool>> =
        std::collections::HashMap::new();
    let mut culprits: std::collections::HashMap<&str, Option<String>> =
        std::collections::HashMap::new();
    nl_states.insert(fix_commit, Some(!pre_nl));
    culprits.insert(fix_commit, None);

    for (commit, parents) in commits {
        let reachable: Vec<&str> = parents
            .iter()
            .map(String::as_str)
            .filter(|parent| nl_states.contains_key(parent))
            .collect();
        let Some(&parent) = reachable.first() else {
            continue;
        };
        let key = (parent.to_string(), commit.clone());
        let entries = match edge_diffs.entry(key) {
            std::collections::hash_map::Entry::Occupied(occ) => occ.into_mut(),
            std::collections::hash_map::Entry::Vacant(vac) => {
                let diff = gitio::raw_tree_diff_between(cwd, parent, commit).ok()?;
                vac.insert(diff)
            }
        };
        let nl = match entries.iter().find(|e| e.path == entry.path) {
            Some(changed) => {
                if is_regular_blob_mode(&changed.new_mode) {
                    gitio::read_blob(cwd, &changed.new_oid)
                        .ok()
                        .filter(|bytes| !bytes.contains(&0))
                        .map(|bytes| bytes.ends_with(b"\n"))
                } else {
                    None
                }
            }
            None => nl_states[parent],
        };
        let culprit = if nl == Some(pre_nl) {
            reachable
                .iter()
                .filter_map(|parent| culprits.get(parent).and_then(|c| c.as_ref()))
                .min()
                .cloned()
                .or_else(|| Some(commit.clone()))
        } else {
            None
        };
        nl_states.insert(commit.as_str(), nl);
        culprits.insert(commit.as_str(), culprit);
    }
    culprits.get(head).cloned().flatten()
}

pub(super) fn find_state_culprit(
    cwd: &Path,
    fix_commit: &str,
    head: &str,
    commits: &[(String, Vec<String>)],
    states: &std::collections::HashMap<&str, CommitBlobState>,
    target: FailureKind,
) -> Option<String> {
    let mut blob_cache: std::collections::HashMap<String, Option<Vec<u8>>> =
        std::collections::HashMap::new();
    let mut culprits: std::collections::HashMap<&str, Option<String>> =
        std::collections::HashMap::new();
    culprits.insert(fix_commit, None);

    for (commit, parents) in commits {
        let Some(state) = states.get(commit.as_str()) else {
            continue;
        };
        let reachable: Vec<&str> = parents
            .iter()
            .map(String::as_str)
            .filter(|parent| culprits.contains_key(parent))
            .collect();
        if reachable.is_empty() {
            continue;
        }
        let matches_target = if commit == head {
            true
        } else {
            match state {
                CommitBlobState::Tracked { oid, configs } => {
                    let bytes = blob_cache
                        .entry(oid.clone())
                        .or_insert_with(|| gitio::read_blob(cwd, oid).ok());
                    match bytes.as_deref() {
                        Some(raw) if !raw.contains(&0) => {
                            let lines = split_lines(raw);
                            matches!(
                                (target, eval_configs_at_lines(configs, &lines)),
                                (FailureKind::Reverted, Some(false))
                                    | (FailureKind::Unverified, None)
                            )
                        }
                        _ => target == FailureKind::Unverified,
                    }
                }
                CommitBlobState::Unprojectable { .. } | CommitBlobState::Overflowed => {
                    target == FailureKind::Unverified
                }
            }
        };
        let culprit = if matches_target {
            reachable
                .iter()
                .filter_map(|parent| culprits.get(parent).and_then(|c| c.as_ref()))
                .min()
                .cloned()
                .or_else(|| Some(commit.clone()))
        } else {
            None
        };
        culprits.insert(commit.as_str(), culprit);
    }
    culprits.get(head).cloned().flatten()
}

/// Track each `fix_commit` hunk's line span commit-by-commit along
/// `fix_commit..head` so edits to neighboring lines in intermediate commits do
/// not widen the tracked span before a later rollback or refactor.
pub(super) fn text_blob_survives_along_history(
    cwd: &Path,
    fix_commit: &str,
    head: &str,
    entry: &gitio::RawTreeDiffEntry,
    head_oid: &str,
    commits: &[(String, Vec<String>)],
    edge_diffs: &mut std::collections::HashMap<(String, String), Vec<gitio::RawTreeDiffEntry>>,
) -> FixSurvival {
    let (Ok(pre_bytes), Ok(fix_bytes), Ok(head_bytes)) = (
        gitio::read_blob(cwd, &entry.old_oid),
        gitio::read_blob(cwd, &entry.new_oid),
        gitio::read_blob(cwd, head_oid),
    ) else {
        return FixSurvival::Unverified { by: None };
    };
    if pre_bytes.contains(&0) || fix_bytes.contains(&0) || head_bytes.contains(&0) {
        if blob_emptied(&fix_bytes, &head_bytes) {
            let by = find_entry_predicate_commit(cwd, fix_commit, head, entry, |mode, oid| {
                is_regular_blob_mode(mode)
                    && gitio::read_blob(cwd, oid)
                        .map(|bytes| blob_emptied(&fix_bytes, &bytes))
                        .unwrap_or(false)
            });
            return FixSurvival::Unverified { by };
        }
        return FixSurvival::Survives;
    }
    if blob_emptied(&fix_bytes, &head_bytes) {
        let by = find_entry_predicate_commit(cwd, fix_commit, head, entry, |mode, oid| {
            is_regular_blob_mode(mode)
                && gitio::read_blob(cwd, oid)
                    .map(|bytes| blob_emptied(&fix_bytes, &bytes))
                    .unwrap_or(false)
        });
        return FixSurvival::Unverified { by };
    }
    // Check EOF newline termination independently on every text fix, including
    // mixed fixes that change both text and trailing newline.
    let pre_nl = pre_bytes.ends_with(b"\n");
    let fix_nl = fix_bytes.ends_with(b"\n");
    let head_nl = head_bytes.ends_with(b"\n");
    if pre_nl != fix_nl && head_nl == pre_nl {
        let by =
            find_eof_rollback_commit(cwd, fix_commit, head, entry, pre_nl, commits, edge_diffs);
        return FixSurvival::Reverted { by };
    }

    let pre_lines = split_lines(&pre_bytes);
    let fix_lines = split_lines(&fix_bytes);
    let head_lines = split_lines(&head_bytes);
    if pre_lines == fix_lines {
        return FixSurvival::Survives;
    }

    let Ok(pf_diff) = gitio::diff_blobs_u0(cwd, &entry.old_oid, &entry.new_oid) else {
        return FixSurvival::Unverified { by: None };
    };
    let Some(fix_hunks) = parse_u0_hunks(&pf_diff) else {
        return FixSurvival::Survives;
    };
    if fix_hunks.is_empty() {
        return FixSurvival::Survives;
    }

    let initial_hunks = init_tracked_hunks(&pre_lines, &fix_lines, &fix_hunks);
    let mut states: std::collections::HashMap<&str, CommitBlobState> =
        std::collections::HashMap::new();
    states.insert(
        fix_commit,
        CommitBlobState::Tracked {
            oid: entry.new_oid.clone(),
            configs: vec![initial_hunks.clone()],
        },
    );

    for (commit, parents) in commits {
        let reachable: Vec<&str> = parents
            .iter()
            .map(String::as_str)
            .filter(|parent| states.contains_key(parent))
            .collect();
        if reachable.is_empty() {
            continue;
        }

        // Prefer unchanged `Tracked` parents (retaining every distinct config
        // across all unchanged tracked parents so `-s ours` inherits only the
        // unchanged branch while tied unchanged parents remain order-invariant).
        // When `commit` changes the entry relative to every reachable parent
        // (including mixed text + opaque merges), project EVERY reachable
        // parent's saved text states symmetrically and retain all distinct
        // resulting configs so downstream commits remain parent-order invariant.
        let mut inherited_tracked_oid: Option<String> = None;
        let mut inherited_tracked_configs: Vec<Vec<TrackedHunk>> = Vec::new();
        let mut inherited_overflowed = false;
        let mut has_inherited_unprojectable = false;
        let mut changed_entry: Option<(String, String)> = None;
        let mut all_saved: Vec<(String, Vec<TrackedHunk>)> = Vec::new();
        let mut all_saved_overflowed = false;
        for &parent in &reachable {
            let key = (parent.to_string(), commit.clone());
            let entries = match edge_diffs.entry(key) {
                std::collections::hash_map::Entry::Occupied(occ) => occ.into_mut(),
                std::collections::hash_map::Entry::Vacant(vac) => {
                    let Ok(diff) = gitio::raw_tree_diff_between(cwd, parent, commit) else {
                        return FixSurvival::Unverified { by: None };
                    };
                    vac.insert(diff)
                }
            };
            if !all_saved_overflowed && !collect_saved_from_state(&states[parent], &mut all_saved) {
                all_saved_overflowed = true;
            }
            match entries.iter().find(|e| e.path == entry.path) {
                None => match &states[parent] {
                    CommitBlobState::Tracked { oid, configs } => {
                        if inherited_tracked_oid.is_none() {
                            inherited_tracked_oid = Some(oid.clone());
                        }
                        for cfg in configs {
                            if !inherited_overflowed
                                && !push_unique_config(&mut inherited_tracked_configs, cfg.clone())
                            {
                                inherited_overflowed = true;
                            }
                        }
                    }
                    CommitBlobState::Unprojectable { .. } => {
                        has_inherited_unprojectable = true;
                    }
                    CommitBlobState::Overflowed => {
                        inherited_overflowed = true;
                    }
                },
                Some(changed) => {
                    if changed_entry.is_none() {
                        changed_entry = Some((changed.new_mode.clone(), changed.new_oid.clone()));
                    }
                }
            }
        }

        let next_state = if inherited_overflowed {
            CommitBlobState::Overflowed
        } else if let Some(oid) = inherited_tracked_oid {
            CommitBlobState::Tracked {
                oid,
                configs: inherited_tracked_configs,
            }
        } else if has_inherited_unprojectable {
            if all_saved_overflowed {
                CommitBlobState::Overflowed
            } else {
                CommitBlobState::Unprojectable { saved: all_saved }
            }
        } else if let Some((c_mode, c_oid)) = changed_entry {
            if all_saved_overflowed {
                CommitBlobState::Overflowed
            } else if !is_regular_blob_mode(&c_mode) {
                CommitBlobState::Unprojectable { saved: all_saved }
            } else {
                match resolve_all_configs(cwd, &c_oid, &all_saved) {
                    ResolvedConfigs::Tracked(configs) => CommitBlobState::Tracked {
                        oid: c_oid,
                        configs,
                    },
                    ResolvedConfigs::Unprojectable => {
                        CommitBlobState::Unprojectable { saved: all_saved }
                    }
                    ResolvedConfigs::Overflowed => CommitBlobState::Overflowed,
                }
            }
        } else {
            continue;
        };
        states.insert(commit.as_str(), next_state);
    }

    let final_configs = match states.get(head) {
        Some(CommitBlobState::Tracked { configs, .. }) => configs.clone(),
        Some(CommitBlobState::Unprojectable { saved }) => {
            match resolve_all_configs(cwd, head_oid, saved) {
                ResolvedConfigs::Tracked(configs) => configs,
                ResolvedConfigs::Unprojectable | ResolvedConfigs::Overflowed => {
                    let by = find_state_culprit(
                        cwd,
                        fix_commit,
                        head,
                        commits,
                        &states,
                        FailureKind::Unverified,
                    );
                    return FixSurvival::Unverified { by };
                }
            }
        }
        Some(CommitBlobState::Overflowed) => {
            let by = find_state_culprit(
                cwd,
                fix_commit,
                head,
                commits,
                &states,
                FailureKind::Unverified,
            );
            return FixSurvival::Unverified { by };
        }
        None => {
            let mut projected = initial_hunks;
            if project_hunks_between_blobs(cwd, &entry.new_oid, head_oid, &mut projected).is_none()
            {
                return FixSurvival::Unverified { by: None };
            }
            vec![projected]
        }
    };

    match eval_configs_at_lines(&final_configs, &head_lines) {
        Some(true) => FixSurvival::Survives,
        Some(false) => {
            let by = find_state_culprit(
                cwd,
                fix_commit,
                head,
                commits,
                &states,
                FailureKind::Reverted,
            );
            FixSurvival::Reverted { by }
        }
        None => {
            let by = find_state_culprit(
                cwd,
                fix_commit,
                head,
                commits,
                &states,
                FailureKind::Unverified,
            );
            FixSurvival::Unverified { by }
        }
    }
}

pub(super) fn split_lines(bytes: &[u8]) -> Vec<&[u8]> {
    if bytes.is_empty() {
        return Vec::new();
    }
    let trimmed = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    trimmed.split(|&b| b == b'\n').collect()
}
