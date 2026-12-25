use super::*;

/// Explicit stacked-floor authorization inputs for [`DangerScope::resolve`].
///
/// Raising `effective_base` from `merge_base(target, head)` to `state.base` is
/// permitted only when `state.base` is covered by an active open prerequisite
/// in `state.blocked_by` or equals the head of an earlier member in an atomic
/// `arc land --together` plan.
#[derive(Debug, Clone, Copy, Default)]
pub struct DangerFloor<'a> {
    /// Heads of active open prerequisites in `state.blocked_by`.
    /// Authorizes `state.base` when `state.base` is an ancestor of any entry.
    pub open_prerequisite_heads: &'a [String],
    /// Heads of earlier members in an atomic `arc land --together` plan.
    /// Authorizes `state.base` when `state.base` equals any entry.
    pub landing_earlier_heads: &'a [String],
}

/// Resolution inputs for [`DangerScope::resolve`].
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct DangerResolveContext<'a> {
    /// Observed target branch head for an open change. Must be `None` for
    /// closed changes and `--at` historical replay.
    pub target_head: Option<&'a str>,
    /// Clean prospective merged tree (`target_head` merged with `head`), when
    /// available.
    pub merged_tree: Option<&'a str>,
    /// Explicit stacked-floor authorization inputs.
    pub floor: DangerFloor<'a>,
}

/// Resolve active open prerequisite heads for `state.blocked_by`.
///
/// Only open prerequisites can authorize `state.base` as a stacked floor for
/// danger-scope resolution: closed prerequisites either already moved the
/// target past their commits or closed without integrating and must never
/// hide unintegrated danger commits.
pub(crate) fn open_prerequisite_heads(
    cwd: &Path,
    state: &ChangeState,
    states: &BTreeMap<String, ChangeState>,
) -> Vec<String> {
    if state.is_closed() || state.blocked_by.is_empty() {
        return Vec::new();
    }
    let mut heads = Vec::new();
    for prereq_id in &state.blocked_by {
        let Some(prereq) = states.get(prereq_id) else {
            continue;
        };
        if prereq.is_closed() {
            continue;
        }
        let head = gitio::branch_head(cwd, &prereq.branch)
            .ok()
            .or_else(|| prereq.latest_patchset().map(|ps| ps.head.clone()));
        if let Some(head) = head {
            heads.push(head);
        }
    }
    heads
}

pub(super) fn stacked_floor_authorized(
    cwd: &Path,
    state_base: &str,
    floor: DangerFloor<'_>,
) -> bool {
    floor
        .open_prerequisite_heads
        .iter()
        .any(|prereq_head| gitio::is_ancestor(cwd, state_base, prereq_head).unwrap_or(false))
        || floor
            .landing_earlier_heads
            .iter()
            .any(|earlier_head| earlier_head == state_base)
}

impl DangerScope {
    /// Independent review is owed when the repository forbids self-approval
    /// *and* this change is in scope for that rule.
    pub fn requires_independent_review(&self, policy: &PolicyFile) -> bool {
        policy.policy.forbid_self_approval && self.dangerous
    }

    /// Dual-range diagnostic clause when the effective danger range differs
    /// from the change's opening range.
    pub fn range_note(&self) -> Option<String> {
        match (
            self.opening_range.as_deref(),
            self.effective_range.as_deref(),
        ) {
            (Some(opening), Some(effective)) => Some(format!(
                "opening range {opening}, effective range {effective}"
            )),
            _ => None,
        }
    }

    /// One line naming why the gate landed where it did.
    pub fn explain(&self) -> String {
        let base = match self.rule {
            DangerRule::NotDeclared => {
                "the project declares no dangerous surfaces, so every change needs one".into()
            }
            DangerRule::Escalated => "the change was opened --dangerous".into(),
            DangerRule::DeclaredPath => {
                format!("it touches declared surfaces: {}", self.paths.join(", "))
            }
            DangerRule::Untouched => "it touches no declared dangerous surface".into(),
            DangerRule::Undetermined => {
                "the touched paths could not be established, so it is assumed dangerous".into()
            }
        };
        match self.range_note() {
            Some(note) => format!("{base} ({note})"),
            None => base,
        }
    }

    /// No working tree to diff, or the effective range could not be
    /// established. An unknown surface is the one case where guessing wrong
    /// must not lower the bar.
    pub fn undetermined(state: &ChangeState) -> Self {
        DangerScope {
            dangerous: true,
            rule: if state.dangerous {
                DangerRule::Escalated
            } else {
                DangerRule::Undetermined
            },
            paths: Vec::new(),
            opening_range: None,
            effective_range: None,
        }
    }

    pub(crate) fn resolve(
        state: &ChangeState,
        policy: &PolicyFile,
        cwd: &Path,
        head: Option<&str>,
        ctx: DangerResolveContext<'_>,
    ) -> Self {
        // Closed changes never consult live target_branch. Return the recorded
        // authorization danger scope when present; otherwise evaluate the
        // closure's own landed range base (when non-degenerate) or
        // state.base..head.
        if state.is_closed() {
            if let Some(recorded) = state
                .closure
                .as_ref()
                .and_then(|closure| closure.authorization.as_ref())
                .and_then(|auth| auth.danger.as_ref())
            {
                return recorded.clone();
            }
            if state.dangerous {
                return DangerScope {
                    dangerous: true,
                    rule: DangerRule::Escalated,
                    paths: Vec::new(),
                    opening_range: None,
                    effective_range: None,
                };
            }
            if !policy.danger.is_declared() {
                return DangerScope {
                    dangerous: true,
                    rule: DangerRule::NotDeclared,
                    paths: Vec::new(),
                    opening_range: None,
                    effective_range: None,
                };
            }
            let Some(head) = head else {
                return DangerScope::undetermined(state);
            };
            let effective_base = state
                .closure
                .as_ref()
                .and_then(|closure| closure.range_base.as_deref())
                .filter(|&rb| rb != head || head == state.base)
                .unwrap_or(state.base.as_str());
            let Ok(changed) = gitio::changed_paths_between(cwd, effective_base, head) else {
                return DangerScope::undetermined(state);
            };
            return Self::from_changed_paths(state, policy, effective_base, head, &changed);
        }

        if state.dangerous {
            return DangerScope {
                dangerous: true,
                rule: DangerRule::Escalated,
                paths: Vec::new(),
                opening_range: None,
                effective_range: None,
            };
        }
        // An undeclared list keeps the previous uniform behaviour, so
        // adopting the feature is opt-in rather than a silent loosening.
        if !policy.danger.is_declared() {
            return DangerScope {
                dangerous: true,
                rule: DangerRule::NotDeclared,
                paths: Vec::new(),
                opening_range: None,
                effective_range: None,
            };
        }
        let Some(head) = head else {
            return DangerScope::undetermined(state);
        };

        // Historical replay (`--at`) or unreadable target: evaluate
        // `state.base..head` without consulting live `target_branch`.
        let Some(target_head) = ctx.target_head else {
            let Ok(changed) = gitio::changed_paths_between(cwd, &state.base, head) else {
                return DangerScope::undetermined(state);
            };
            return Self::from_changed_paths(state, policy, &state.base, head, &changed);
        };

        let Ok(bases) = gitio::merge_bases(cwd, target_head, head) else {
            return DangerScope::undetermined(state);
        };
        if bases.len() != 1 {
            return DangerScope::undetermined(state);
        }
        let mb = bases[0].as_str();

        // Open `already-contained` change (`mb == head` while
        // `head != state.base`): never collapse to an empty `head..head` diff.
        let (effective_base, used_stacked_floor) = if mb == head && head != state.base {
            (state.base.as_str(), false)
        } else if mb != state.base
            && gitio::is_ancestor(cwd, mb, &state.base).unwrap_or(false)
            && gitio::is_ancestor(cwd, &state.base, head).unwrap_or(false)
            && stacked_floor_authorized(cwd, &state.base, ctx.floor)
        {
            (state.base.as_str(), true)
        } else {
            (mb, false)
        };

        let Ok(mut changed) = gitio::changed_paths_between(cwd, effective_base, head) else {
            return DangerScope::undetermined(state);
        };
        if let Some(merged_tree) = ctx.merged_tree {
            let Ok(merged_paths) = gitio::changed_paths_between(cwd, target_head, merged_tree)
            else {
                return DangerScope::undetermined(state);
            };
            if used_stacked_floor {
                let Ok(floor_paths) = gitio::changed_paths_between(cwd, mb, &state.base) else {
                    return DangerScope::undetermined(state);
                };
                let floor_set: std::collections::BTreeSet<Vec<u8>> =
                    floor_paths.into_iter().collect();
                for path in merged_paths {
                    if !floor_set.contains(&path) {
                        changed.push(path);
                    }
                }
            } else {
                changed.extend(merged_paths);
            }
        }
        Self::from_changed_paths(state, policy, effective_base, head, &changed)
    }

    fn from_changed_paths(
        state: &ChangeState,
        policy: &PolicyFile,
        effective_base: &str,
        head: &str,
        changed: &[Vec<u8>],
    ) -> Self {
        let paths = policy
            .danger
            .matching_bytes(changed.iter().map(Vec::as_slice));
        let (opening_range, effective_range) = if effective_base != state.base {
            (
                Some(format!("{}..{}", state.base, head)),
                Some(format!("{effective_base}..{head}")),
            )
        } else {
            (None, None)
        };
        DangerScope {
            dangerous: !paths.is_empty(),
            rule: if paths.is_empty() {
                DangerRule::Untouched
            } else {
                DangerRule::DeclaredPath
            },
            paths,
            opening_range,
            effective_range,
        }
    }
}

/// The tree each revision names, for evidence recorded before arc kept the
/// tree beside it.
///
/// Resolved once per distinct revision rather than per gate, and only where a
/// tree-keyed reading is what the report needs. A revision whose commit is
/// gone is absent here, and evidence naming it then matches no tree.
pub(crate) fn legacy_evidence_trees(state: &ChangeState, cwd: &Path) -> BTreeMap<String, String> {
    state
        .verifications
        .iter()
        .filter(|entry| entry.tree.is_none())
        .map(|entry| entry.revision.as_str())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .filter_map(|revision| {
            Some((
                revision.to_string(),
                gitio::commit_tree(cwd, revision).ok()?,
            ))
        })
        .collect()
}
