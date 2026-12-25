//! Must-land-together relations, and `arc land`: several changes installed on
//! their target by one guarded transition.

use crate::gitio;
use crate::landing::{self, CrossRepoLandsWithPartner, Landings};
use crate::model::{Closure, Payload};
use crate::state::ChangeState;
use crate::store::Store;
use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};

use super::Ctx;

mod preview;

/// Split a `<project>::<change>` cross-repository reference. Returns `Ok(None)`
/// for a bare same-repository reference, and `Err` for a malformed `::` form.
fn parse_cross_repo_ref(raw: &str) -> Result<Option<(&str, &str)>> {
    let Some((project, change)) = raw.split_once(crate::journal::REFERENCE_SEPARATOR) else {
        return Ok(None);
    };
    let project = project.trim();
    let change = change.trim();
    if project.is_empty()
        || change.is_empty()
        || change.contains(crate::journal::REFERENCE_SEPARATOR)
    {
        bail!("cross-repository reference {raw:?} must be <project>::<change>");
    }
    Ok(Some((project, change)))
}

/// Canonical display name for a registered project: its short label when
/// unambiguous across `projects`, otherwise its full slug.
fn canonical_project_name(
    projects: &[crate::registry::Project],
    project: &crate::registry::Project,
) -> String {
    let label = project.label();
    let unique = projects
        .iter()
        .filter(|candidate| candidate.slug == label || candidate.label() == label)
        .count()
        == 1;
    if unique {
        label
    } else {
        project.slug.clone()
    }
}

/// Canonical project name for the invoking repository (`cwd`), looked up in
/// the workspace registry when registered, falling back to its directory name.
fn local_project_name(projects: &[crate::registry::Project], cwd: &Path) -> String {
    let anchor = gitio::primary_worktree(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let anchor_norm = crate::config::resolved(&anchor);
    if let Some(project) = projects.iter().find(|project| {
        project
            .anchor
            .as_deref()
            .is_some_and(|candidate| crate::config::resolved(candidate) == anchor_norm)
    }) {
        return canonical_project_name(projects, project);
    }
    anchor
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| crate::config::path_slug(&anchor))
}

/// Resolve a registered partner project to its reachable anchor directory.
fn resolve_partner_project(
    projects: &[crate::registry::Project],
    prefix: &str,
) -> Result<(crate::registry::Project, PathBuf, String)> {
    let project = crate::journal::registered_project(prefix)?;
    if project.retired.is_some() {
        bail!("registered project {:?} is retired", project.slug);
    }
    let anchor = project
        .anchor
        .clone()
        .filter(|_| project.reachable)
        .with_context(|| {
            format!(
                "registered project {:?} has no reachable directory",
                project.slug
            )
        })?;
    let name = canonical_project_name(projects, &project);
    Ok((project, anchor, name))
}

/// A planned event appended to one of the stores locked for `lands_with`.
struct PlannedRelationWrite {
    repository_id: String,
    payload: Payload,
}

/// Declare or withdraw must-land-together relations between one change and
/// others (same-repository or `<project>::<change>` cross-repository).
///
/// Same-repository relations write one repository event under the graph and
/// repository-events locks. Cross-repository relations lock every involved
/// repository in deterministic `repository_id` order and append symmetric
/// events to both ledgers; withdrawing a cross-repository relation whose
/// partner repository is unreachable still withdraws the local side so a
/// change is never permanently wedged.
pub fn lands_with(
    ctx: &Ctx,
    reference: &str,
    declare: Vec<String>,
    withdraw: Vec<String>,
    reason: Option<String>,
) -> Result<()> {
    let reason = reason.map(|reason| reason.trim().to_string());
    if !withdraw.is_empty() && reason.as_deref().is_none_or(str::is_empty) {
        bail!("--remove-lands-with needs --reason: say why the changes may now land apart");
    }
    if withdraw.is_empty() && reason.is_some() {
        bail!("--reason explains a withdrawn relation; pass it with --remove-lands-with");
    }
    if declare.is_empty() && withdraw.is_empty() {
        bail!("provide --lands-with or --remove-lands-with");
    }

    let local_store = ctx.store()?;
    ctx.ensure_declared_actor(&local_store)?;
    let local_repo_id = local_store.repository_id.clone();
    let local_anchor = gitio::primary_worktree(&ctx.cwd).unwrap_or_else(|_| ctx.cwd.clone());

    let any_cross_repo = declare
        .iter()
        .chain(&withdraw)
        .any(|item| item.contains(crate::journal::REFERENCE_SEPARATOR));
    let projects = if any_cross_repo {
        let cfg = crate::config::load()?;
        crate::registry::journal_projects(&cfg)?
    } else {
        Vec::new()
    };
    let local_project_label = if any_cross_repo {
        local_project_name(&projects, &ctx.cwd)
    } else {
        String::new()
    };

    enum ParsedOp {
        LocalDeclare(String),
        LocalWithdraw(String),
        CrossDeclare {
            partner_repo_id: String,
            partner_project: String,
            partner_ref: String,
        },
        CrossWithdrawReachable {
            partner_repo_id: String,
            partner_project: String,
            partner_ref: String,
        },
        CrossWithdrawUnreachable {
            prefix: String,
            partner_ref: String,
            diagnostic: String,
        },
    }

    // Stores keyed by `repository_id` (BTreeMap guarantees deterministic lock
    // order across repositories, preventing deadlock).
    struct LockedTarget {
        anchor: PathBuf,
        is_local: bool,
        store: Store,
    }
    let mut targets: BTreeMap<String, LockedTarget> = BTreeMap::new();
    targets.insert(
        local_repo_id.clone(),
        LockedTarget {
            anchor: local_anchor,
            is_local: true,
            store: local_store,
        },
    );

    let mut ops = Vec::new();
    for raw in declare {
        match parse_cross_repo_ref(&raw)? {
            None => ops.push(ParsedOp::LocalDeclare(raw)),
            Some((prefix, partner_ref)) => {
                let (_project, anchor, partner_project) =
                    resolve_partner_project(&projects, prefix)?;
                let partner_store = Store::discover_for_partner(&anchor, false)?;
                if partner_store.repository_id == local_repo_id {
                    bail!(
                        "project {prefix:?} resolves to the current repository; pass bare \
                         {partner_ref:?} for a same-repository --lands-with relation"
                    );
                }
                let partner_ctx = ctx.with_partner_cwd(anchor.clone(), true);
                partner_ctx.ensure_declared_actor(&partner_store)?;
                let partner_repo_id = partner_store.repository_id.clone();
                targets
                    .entry(partner_repo_id.clone())
                    .or_insert(LockedTarget {
                        anchor,
                        is_local: false,
                        store: partner_store,
                    });
                ops.push(ParsedOp::CrossDeclare {
                    partner_repo_id,
                    partner_project,
                    partner_ref: partner_ref.to_string(),
                });
            }
        }
    }

    for raw in withdraw {
        match parse_cross_repo_ref(&raw)? {
            None => ops.push(ParsedOp::LocalWithdraw(raw)),
            Some((prefix, partner_ref)) => {
                match resolve_partner_project(&projects, prefix).and_then(
                    |(_project, anchor, partner_project)| {
                        let partner_store = Store::discover_for_partner(&anchor, false)?;
                        Ok((anchor, partner_project, partner_store))
                    },
                ) {
                    Ok((anchor, partner_project, partner_store)) => {
                        if partner_store.repository_id == local_repo_id {
                            bail!(
                                "project {prefix:?} resolves to the current repository; pass bare \
                                 {partner_ref:?} for a same-repository --remove-lands-with relation"
                            );
                        }
                        let partner_ctx = ctx.with_partner_cwd(anchor.clone(), true);
                        partner_ctx.ensure_declared_actor(&partner_store)?;
                        let partner_repo_id = partner_store.repository_id.clone();
                        targets
                            .entry(partner_repo_id.clone())
                            .or_insert(LockedTarget {
                                anchor,
                                is_local: false,
                                store: partner_store,
                            });
                        ops.push(ParsedOp::CrossWithdrawReachable {
                            partner_repo_id,
                            partner_project,
                            partner_ref: partner_ref.to_string(),
                        });
                    }
                    Err(error) => {
                        ops.push(ParsedOp::CrossWithdrawUnreachable {
                            prefix: prefix.to_string(),
                            partner_ref: partner_ref.to_string(),
                            diagnostic: format!("{error:#}"),
                        });
                    }
                }
            }
        }
    }

    // Acquire graph and repository-events locks across all involved stores in
    // deterministic `repository_id` order.
    let mut locks = Vec::with_capacity(targets.len() * 2);
    for target in targets.values() {
        locks.push(target.store.lock_graph()?);
        locks.push(target.store.lock_repository_events()?);
    }

    let local_store = &targets[&local_repo_id].store;
    let change_id = local_store.resolve_change(reference)?;
    let local_state = local_store.state(&change_id)?;

    let mut landings_by_repo: BTreeMap<String, Landings> = BTreeMap::new();
    for (repo_id, target) in &targets {
        landings_by_repo.insert(
            repo_id.clone(),
            Landings::from_events(target.store.repository_events()?.iter()),
        );
    }

    let mut writes: Vec<PlannedRelationWrite> = Vec::new();
    let mut pending_local_pairs: BTreeSet<(String, String)> = BTreeSet::new();
    let mut pending_cross_pairs: BTreeSet<(String, String)> = BTreeSet::new();
    let mut pending_cross_withdrawals: BTreeSet<(String, String)> = BTreeSet::new();
    let mut unreachable_notes: Vec<String> = Vec::new();

    for op in ops {
        match op {
            ParsedOp::LocalDeclare(other) => {
                let other = local_store.resolve_change(&other)?;
                if other == change_id {
                    bail!("a change cannot land with itself");
                }
                let pair = landing::pair(&change_id, &other);
                let key = (pair[0].clone(), pair[1].clone());
                if landings_by_repo[&local_repo_id].related(&change_id, &other)
                    || !pending_local_pairs.insert(key)
                {
                    bail!("{change_id} already lands with {other}");
                }
                landing::ensure_relatable(&local_state, &local_store.state(&other)?)?;
                writes.push(PlannedRelationWrite {
                    repository_id: local_repo_id.clone(),
                    payload: Payload::LandsWithDeclared { changes: pair },
                });
            }
            ParsedOp::LocalWithdraw(other) => {
                let other = local_store.resolve_change(&other)?;
                if !landings_by_repo[&local_repo_id].related(&change_id, &other) {
                    bail!("{change_id} does not land with {other}; nothing to withdraw");
                }
                writes.push(PlannedRelationWrite {
                    repository_id: local_repo_id.clone(),
                    payload: Payload::LandsWithWithdrawn {
                        changes: landing::pair(&change_id, &other),
                        reason: reason.clone().unwrap_or_default(),
                    },
                });
            }
            ParsedOp::CrossDeclare {
                partner_repo_id,
                partner_project,
                partner_ref,
            } => {
                let partner_store = &targets[&partner_repo_id].store;
                let partner_change_id = partner_store
                    .resolve_change(&partner_ref)
                    .with_context(|| {
                        format!(
                            "cannot resolve {partner_ref:?} in registered project {partner_project:?}"
                        )
                    })?;
                let partner_state = partner_store.state(&partner_change_id)?;
                landing::ensure_cross_repo_relatable(
                    &local_state,
                    &partner_project,
                    &partner_state,
                )?;
                let key = (partner_repo_id.clone(), partner_change_id.clone());
                if landings_by_repo[&local_repo_id].has_cross_repo_partner(
                    &change_id,
                    &partner_repo_id,
                    &partner_change_id,
                ) || landings_by_repo[&partner_repo_id].has_cross_repo_partner(
                    &partner_change_id,
                    &local_repo_id,
                    &change_id,
                ) || !pending_cross_pairs.insert(key)
                {
                    bail!("{change_id} already lands with {partner_project}::{partner_change_id}");
                }
                writes.push(PlannedRelationWrite {
                    repository_id: local_repo_id.clone(),
                    payload: Payload::CrossRepoLandsWithDeclared {
                        local_change: change_id.clone(),
                        partner_repository_id: partner_repo_id.clone(),
                        partner_project: partner_project.clone(),
                        partner_change_id: partner_change_id.clone(),
                    },
                });
                writes.push(PlannedRelationWrite {
                    repository_id: partner_repo_id,
                    payload: Payload::CrossRepoLandsWithDeclared {
                        local_change: partner_change_id,
                        partner_repository_id: local_repo_id.clone(),
                        partner_project: local_project_label.clone(),
                        partner_change_id: change_id.clone(),
                    },
                });
            }
            ParsedOp::CrossWithdrawReachable {
                partner_repo_id,
                partner_project,
                partner_ref,
            } => {
                let partner_store = &targets[&partner_repo_id].store;
                let local_partners =
                    landings_by_repo[&local_repo_id].cross_repo_partners(&change_id);
                let resolved = partner_store.resolve_change(&partner_ref).ok();
                let matched = match resolved {
                    Some(partner_change_id) => local_partners
                        .into_iter()
                        .find(|p| {
                            p.partner_repository_id == partner_repo_id
                                && p.partner_change_id == partner_change_id
                        })
                        .with_context(|| {
                            format!(
                                "{change_id} does not land with \
                                 {partner_project}::{partner_change_id}; nothing to withdraw"
                            )
                        })?,
                    None => {
                        let matches: Vec<CrossRepoLandsWithPartner> = local_partners
                            .into_iter()
                            .filter(|p| {
                                p.partner_repository_id == partner_repo_id
                                    && (p.partner_change_id == partner_ref
                                        || p.partner_change_id.starts_with(&partner_ref))
                            })
                            .collect();
                        match matches.len() {
                            0 => bail!(
                                "{change_id} does not land with \
                                 {partner_project}::{partner_ref}; nothing to withdraw"
                            ),
                            1 => matches.into_iter().next().expect("one match"),
                            _ => bail!(
                                "cross-repository partner {partner_project}::{partner_ref} is \
                                 ambiguous: {}",
                                matches
                                    .iter()
                                    .map(|p| format!(
                                        "{}::{}",
                                        p.partner_project, p.partner_change_id
                                    ))
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            ),
                        }
                    }
                };
                if !pending_cross_withdrawals.insert((
                    matched.partner_repository_id.clone(),
                    matched.partner_change_id.clone(),
                )) {
                    continue;
                }
                let withdrawal_reason = reason.clone().unwrap_or_default();
                writes.push(PlannedRelationWrite {
                    repository_id: local_repo_id.clone(),
                    payload: Payload::CrossRepoLandsWithWithdrawn {
                        local_change: change_id.clone(),
                        partner_repository_id: matched.partner_repository_id.clone(),
                        partner_project: matched.partner_project.clone(),
                        partner_change_id: matched.partner_change_id.clone(),
                        reason: withdrawal_reason.clone(),
                    },
                });
                if landings_by_repo[&partner_repo_id].has_cross_repo_partner(
                    &matched.partner_change_id,
                    &local_repo_id,
                    &change_id,
                ) {
                    let partner_recorded_project = landings_by_repo[&partner_repo_id]
                        .cross_repo_partners(&matched.partner_change_id)
                        .into_iter()
                        .find(|p| {
                            p.partner_repository_id == local_repo_id
                                && p.partner_change_id == change_id
                        })
                        .map(|p| p.partner_project)
                        .unwrap_or_else(|| local_project_label.clone());
                    writes.push(PlannedRelationWrite {
                        repository_id: partner_repo_id,
                        payload: Payload::CrossRepoLandsWithWithdrawn {
                            local_change: matched.partner_change_id,
                            partner_repository_id: local_repo_id.clone(),
                            partner_project: partner_recorded_project,
                            partner_change_id: change_id.clone(),
                            reason: withdrawal_reason,
                        },
                    });
                }
            }
            ParsedOp::CrossWithdrawUnreachable {
                prefix,
                partner_ref,
                diagnostic,
            } => {
                let matches: Vec<CrossRepoLandsWithPartner> = landings_by_repo[&local_repo_id]
                    .cross_repo_partners(&change_id)
                    .into_iter()
                    .filter(|p| {
                        (p.partner_project == prefix || p.partner_repository_id == prefix)
                            && (p.partner_change_id == partner_ref
                                || p.partner_change_id.starts_with(&partner_ref))
                    })
                    .collect();
                let matched = match matches.len() {
                    0 => bail!(
                        "{change_id} does not land with {prefix}::{partner_ref} (partner \
                         repository unreachable: {diagnostic}); nothing to withdraw"
                    ),
                    1 => matches.into_iter().next().expect("one match"),
                    _ => bail!(
                        "cross-repository partner {prefix}::{partner_ref} is ambiguous: {}",
                        matches
                            .iter()
                            .map(|p| format!("{}::{}", p.partner_project, p.partner_change_id))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                };
                if !pending_cross_withdrawals.insert((
                    matched.partner_repository_id.clone(),
                    matched.partner_change_id.clone(),
                )) {
                    continue;
                }
                writes.push(PlannedRelationWrite {
                    repository_id: local_repo_id.clone(),
                    payload: Payload::CrossRepoLandsWithWithdrawn {
                        local_change: change_id.clone(),
                        partner_repository_id: matched.partner_repository_id.clone(),
                        partner_project: matched.partner_project.clone(),
                        partner_change_id: matched.partner_change_id.clone(),
                        reason: reason.clone().unwrap_or_default(),
                    },
                });
                unreachable_notes.push(format!(
                    "note: partner repository {} ({}) is unreachable ({diagnostic}); withdrew \
                     local relation with {}::{} only",
                    matched.partner_project,
                    matched.partner_repository_id,
                    matched.partner_project,
                    matched.partner_change_id
                ));
            }
        }
    }

    for write in writes {
        let target = &targets[&write.repository_id];
        let write_ctx = if target.is_local {
            ctx.with_cwd(ctx.cwd.clone())
        } else {
            ctx.with_partner_cwd(target.anchor.clone(), true)
        };
        let mut event = write_ctx.event(&target.store, Store::REPOSITORY_SCOPE, write.payload)?;
        target.store.append_local_repository_event(&mut event)?;
        if target.is_local {
            println!("event: {}", event.event_id);
        } else {
            println!(
                "partner-event ({}): {}",
                write.repository_id, event.event_id
            );
        }
    }
    for note in unreachable_notes {
        eprintln!("{note}");
    }

    let local_landings = Landings::from_events(local_store.repository_events()?.iter());
    drop(locks);

    let mut summary = local_landings.partners(&change_id);
    for partner in local_landings.cross_repo_partners(&change_id) {
        summary.push(format!(
            "{}::{}",
            partner.partner_project, partner.partner_change_id
        ));
    }
    if summary.is_empty() {
        println!("{change_id} lands alone");
    } else {
        println!("{change_id} lands with: {}", summary.join(", "));
    }
    Ok(())
}

/// One member of a must-land-together component, as a report shows it.
#[derive(Debug, Clone, Serialize)]
pub struct ComponentMember {
    pub change_id: String,
    pub slug: String,
    /// `open`, `integrated`, `abandoned`, `superseded`, or `missing`.
    pub status: String,
}

/// One cross-repository must-land-together partner, evaluated against the
/// partner repository's ledger when reachable.
#[derive(Debug, Clone, Serialize)]
pub struct CrossRepoComponentMember {
    pub partner_repository_id: String,
    pub partner_project: String,
    pub partner_change_id: String,
    pub slug: String,
    /// `open`, `integrated`, `abandoned`, `superseded`, `missing`, or `unreachable`.
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diagnostic: Option<String>,
}

/// A change's must-land-together component and whether it lets the change
/// integrate alone.
#[derive(Debug, Clone, Serialize)]
pub struct LandsWithReport {
    /// The other same-repository members, sorted.
    pub members: Vec<ComponentMember>,
    /// Another same-repository member is still open: they integrate only together.
    pub open_members: Vec<String>,
    /// A same-repository member closed without integrating: the relation must be withdrawn.
    pub wedged_members: Vec<String>,
    /// Cross-repository partners, sorted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cross_repo_members: Vec<CrossRepoComponentMember>,
    /// Cross-repository partners still open, formatted as `<project>::<change_id>`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub open_cross_repo: Vec<String>,
    /// Cross-repository partners closed without integrating or missing, formatted as `<project>::<change_id>`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wedged_cross_repo: Vec<String>,
    /// Cross-repository partners whose repository is unregistered, retired, missing,
    /// or unreadable, formatted as `<project>::<change_id>`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unreachable_cross_repo: Vec<String>,
}

impl LandsWithReport {
    pub fn blocks(&self) -> bool {
        !self.open_members.is_empty()
            || !self.wedged_members.is_empty()
            || !self.open_cross_repo.is_empty()
            || !self.wedged_cross_repo.is_empty()
            || !self.unreachable_cross_repo.is_empty()
    }

    /// True when the block can only be cleared by withdrawing a wedged or
    /// unreachable relation rather than landing together.
    pub fn needs_withdrawal(&self) -> bool {
        !self.wedged_members.is_empty()
            || !self.wedged_cross_repo.is_empty()
            || !self.unreachable_cross_repo.is_empty()
    }

    /// The command that clears the block, with the change filled in.
    pub fn remedy(&self, change_id: &str) -> String {
        if let Some(wedged) = self.wedged_members.first() {
            return format!("arc metadata {change_id} --remove-lands-with {wedged} --reason <why>");
        }
        if let Some(wedged) = self
            .wedged_cross_repo
            .first()
            .or_else(|| self.unreachable_cross_repo.first())
        {
            return format!("arc metadata {change_id} --remove-lands-with {wedged} --reason <why>");
        }
        let mut all = vec![change_id.to_string()];
        all.extend(self.open_members.iter().cloned());
        all.sort();
        let mut cross = self.open_cross_repo.clone();
        cross.sort();
        all.extend(cross);
        format!("arc land --together {}", all.join(" "))
    }
}

/// Evaluate one cross-repository partner against the workspace registry.
/// Always fails closed as `"unreachable"` on any missing/retired/unreadable
/// partner repository or unreadable partner ledger.
fn evaluate_cross_repo_partner(
    partner: &CrossRepoLandsWithPartner,
    projects: std::result::Result<&[crate::registry::Project], &str>,
) -> CrossRepoComponentMember {
    let unreachable = |project: String, diagnostic: String| CrossRepoComponentMember {
        partner_repository_id: partner.partner_repository_id.clone(),
        partner_project: project,
        partner_change_id: partner.partner_change_id.clone(),
        slug: partner.partner_change_id.clone(),
        status: "unreachable".into(),
        diagnostic: Some(diagnostic),
    };
    let projects = match projects {
        Ok(projects) => projects,
        Err(error) => {
            return unreachable(
                partner.partner_project.clone(),
                format!("workspace registry unreadable: {error}"),
            );
        }
    };

    // Match by `partner_repository_id` across all live registered projects
    // first so moving/re-registering a partner repo still resolves cleanly.
    let mut matched_project: Option<(&crate::registry::Project, Store)> = None;
    let mut named_diagnostic: Option<String> = None;
    for project in projects {
        let is_named =
            project.slug == partner.partner_project || project.label() == partner.partner_project;
        if project.retired.is_some() {
            if is_named {
                named_diagnostic = Some(format!(
                    "partner project {:?} is retired",
                    partner.partner_project
                ));
            }
            continue;
        }
        if !project.reachable {
            if is_named {
                named_diagnostic = Some(format!(
                    "partner project {:?} directory is missing",
                    partner.partner_project
                ));
            }
            continue;
        }
        let Some(anchor) = project.anchor.as_deref() else {
            continue;
        };
        let ledger_root = project.ledger.as_deref().or(project.ledger_root.as_deref());
        let open_result = match ledger_root {
            Some(root) => Store::open_at_for(root, anchor),
            None => Ok(None),
        };
        match open_result {
            Ok(Some(mut store)) => {
                store.read_only = true;
                if store.repository_id == partner.partner_repository_id {
                    matched_project = Some((project, store));
                    break;
                } else if is_named {
                    named_diagnostic = Some(format!(
                        "registered project {:?} has repository_id {}, expected {}",
                        partner.partner_project, store.repository_id, partner.partner_repository_id
                    ));
                }
            }
            Ok(None) => {
                if is_named {
                    named_diagnostic = Some(format!(
                        "partner project {:?} has no arc ledger",
                        partner.partner_project
                    ));
                }
            }
            Err(error) => {
                if is_named {
                    named_diagnostic = Some(format!(
                        "partner project {:?} ledger cannot be read: {error:#}",
                        partner.partner_project
                    ));
                }
            }
        }
    }

    let Some((project, store)) = matched_project else {
        let diag = named_diagnostic.unwrap_or_else(|| {
            format!(
                "partner repository {} ({}) is not registered or unreachable",
                partner.partner_project, partner.partner_repository_id
            )
        });
        return unreachable(partner.partner_project.clone(), diag);
    };

    let display_project = canonical_project_name(projects, project);
    match store.holds_change(&partner.partner_change_id) {
        Ok(false) => {
            return CrossRepoComponentMember {
                partner_repository_id: partner.partner_repository_id.clone(),
                partner_project: display_project,
                partner_change_id: partner.partner_change_id.clone(),
                slug: partner.partner_change_id.clone(),
                status: "missing".into(),
                diagnostic: None,
            };
        }
        Err(error) => {
            return unreachable(
                display_project,
                format!(
                    "partner change {} cannot be examined: {error:#}",
                    partner.partner_change_id
                ),
            );
        }
        Ok(true) => {}
    }

    match store.state(&partner.partner_change_id) {
        Ok(other) => {
            let status = match other.closure.as_ref().map(|closure| closure.outcome) {
                None => "open",
                Some(Closure::Integrated) => "integrated",
                Some(Closure::Abandoned) => "abandoned",
                Some(Closure::Superseded) => "superseded",
            };
            CrossRepoComponentMember {
                partner_repository_id: partner.partner_repository_id.clone(),
                partner_project: display_project,
                partner_change_id: partner.partner_change_id.clone(),
                slug: other.slug,
                status: status.to_string(),
                diagnostic: None,
            }
        }
        Err(error) => unreachable(
            display_project,
            format!(
                "partner change {} cannot be read: {error:#}",
                partner.partner_change_id
            ),
        ),
    }
}

/// The component report for `state`, read against every change's state.
pub fn lands_with_report(
    state: &ChangeState,
    states: &BTreeMap<String, ChangeState>,
) -> Option<LandsWithReport> {
    lands_with_report_ignoring(state, states, &BTreeSet::new())
}

/// The component report for `state`, ignoring open cross-repository partners in
/// `ignored_cross_repo` (those being landed together in the current coordinated
/// multi-repo landing). Wedged or unreachable partners are never ignored.
pub fn lands_with_report_ignoring(
    state: &ChangeState,
    states: &BTreeMap<String, ChangeState>,
    ignored_cross_repo: &BTreeSet<(String, String)>,
) -> Option<LandsWithReport> {
    if state.lands_with.is_empty() && state.cross_repo_lands_with.is_empty() {
        return None;
    }
    let mut report = LandsWithReport {
        members: Vec::new(),
        open_members: Vec::new(),
        wedged_members: Vec::new(),
        cross_repo_members: Vec::new(),
        open_cross_repo: Vec::new(),
        wedged_cross_repo: Vec::new(),
        unreachable_cross_repo: Vec::new(),
    };
    for member in &state.lands_with {
        let (slug, status) = match states.get(member) {
            None => (member.clone(), "missing"),
            Some(other) => (
                other.slug.clone(),
                match other.closure.as_ref().map(|closure| closure.outcome) {
                    None => "open",
                    Some(Closure::Integrated) => "integrated",
                    Some(Closure::Abandoned) => "abandoned",
                    Some(Closure::Superseded) => "superseded",
                },
            ),
        };
        match status {
            "open" => report.open_members.push(member.clone()),
            "integrated" => {}
            _ => report.wedged_members.push(member.clone()),
        }
        report.members.push(ComponentMember {
            change_id: member.clone(),
            slug,
            status: status.to_string(),
        });
    }
    if !state.cross_repo_lands_with.is_empty() {
        let loaded_projects: std::result::Result<Vec<crate::registry::Project>, String> =
            crate::config::load()
                .and_then(|cfg| crate::registry::projects(&cfg))
                .map_err(|error| format!("{error:#}"));
        let projects_ref = loaded_projects.as_deref().map_err(String::as_str);
        for partner in &state.cross_repo_lands_with {
            let evaluated = evaluate_cross_repo_partner(partner, projects_ref);
            let qualified = format!(
                "{}::{}",
                evaluated.partner_project, evaluated.partner_change_id
            );
            let ignored = ignored_cross_repo.contains(&(
                evaluated.partner_repository_id.clone(),
                evaluated.partner_change_id.clone(),
            ));
            match evaluated.status.as_str() {
                "open" => {
                    if !ignored {
                        report.open_cross_repo.push(qualified);
                    }
                }
                "integrated" => {}
                "unreachable" => report.unreachable_cross_repo.push(qualified),
                _ => report.wedged_cross_repo.push(qualified),
            }
            report.cross_repo_members.push(evaluated);
        }
    }
    Some(report)
}

/// Refuse a terminal transition on a change a landing attempt holds.
pub fn refuse_pending(state: &ChangeState) -> Result<()> {
    if let Some(attempt) = &state.pending_landing {
        bail!(
            "{} is a member of pending landing {attempt}; finish it with `arc land --recover \
             {attempt}` before any other terminal transition",
            state.change_id
        );
    }
    Ok(())
}

/// Refuse integrating `state` alone while its component says otherwise.
pub fn refuse_alone(state: &ChangeState, states: &BTreeMap<String, ChangeState>) -> Result<()> {
    refuse_pending(state)?;
    if let Some(report) = lands_with_report(state, states).filter(LandsWithReport::blocks) {
        bail!("{}", describe_block(&state.change_id, &report));
    }
    Ok(())
}

/// One line naming why the component blocks and what clears it.
pub fn describe_block(change_id: &str, report: &LandsWithReport) -> String {
    if !report.wedged_members.is_empty() || !report.wedged_cross_repo.is_empty() {
        let mut wedged = report.wedged_members.clone();
        wedged.extend(report.wedged_cross_repo.iter().cloned());
        format!(
            "{change_id} must land with {}, which closed without integrating (or is missing); \
             withdraw the relation: {}",
            wedged.join(", "),
            report.remedy(change_id)
        )
    } else if !report.unreachable_cross_repo.is_empty() {
        let details: Vec<String> = report
            .cross_repo_members
            .iter()
            .filter(|m| m.status == "unreachable")
            .map(|m| match &m.diagnostic {
                Some(diag) => format!("{}::{} ({diag})", m.partner_project, m.partner_change_id),
                None => format!("{}::{}", m.partner_project, m.partner_change_id),
            })
            .collect();
        format!(
            "{change_id} must land with {}, which cannot be reached; restore the partner \
             repository or withdraw the relation: {}",
            details.join(", "),
            report.remedy(change_id)
        )
    } else {
        let mut open = report.open_members.clone();
        open.extend(report.open_cross_repo.iter().cloned());
        format!(
            "{change_id} must land with {}, still open; land them together: {}",
            open.join(", "),
            report.remedy(change_id)
        )
    }
}

/// Everything `arc land` was asked for.
pub struct LandArgs {
    pub changes: Vec<String>,
    pub target: Option<String>,
    pub debt: Option<String>,
    pub dry_run: bool,
    pub preview: bool,
    pub diagnose: Option<String>,
    pub max_comparisons: Option<u8>,
    pub evidence: Vec<String>,
    pub json: bool,
    pub recover: Option<String>,
    pub abandon: Option<String>,
    pub reason: Option<String>,
    /// How many attempts a landing may make, its first included.
    pub max_attempts: u32,
    /// Skip automatic contribution trailer stamping for every landed member.
    pub no_trailers: bool,
    /// Post-landing member cleanup override (`Some(true)` from `arc land --together --cleanup` or `--discard`).
    pub cleanup: Option<bool>,
    /// Discard scope override paired with `cleanup`.
    pub discard: Option<crate::style::Discard>,
}

pub const PLAN_SCHEMA: &str = "arc-landing-plan/1";
pub const MULTI_REPO_PLAN_SCHEMA: &str = "arc-multi-repo-landing-plan/1";

/// A refusal with the exit code of the blocker it answers to.
struct Refusal {
    code: i32,
    message: String,
}

fn refuse<T>(code: i32, message: impl Into<String>) -> Result<std::result::Result<T, Refusal>> {
    Ok(Err(Refusal {
        code,
        message: message.into(),
    }))
}

/// One member as the plan pins it. Commit compares a fresh reading of every
/// field with this one, and any difference refuses naming the field.
#[derive(Debug, Clone, Serialize)]
struct MemberPin {
    change_id: String,
    slug: String,
    patchset_id: String,
    base: String,
    head: String,
    /// Whether the landing replays the member onto a base other than the
    /// one its patchset records.
    replayed: bool,
    /// The approval of the exact patchset a replayed member carries, which
    /// read its edit and not the base it lands on.
    #[serde(skip_serializing_if = "Option::is_none")]
    replayed_approval: Option<String>,
    /// Where the change's branch stands now.
    branch_head: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    brief_digest: Option<String>,
    /// Every verdict recorded on the patchset, by event.
    verdicts: Vec<String>,
    external_verdicts: Vec<String>,
    approval: ApprovalPin,
    holds: Vec<String>,
    blocking_findings: Vec<String>,
    /// The latest debt declared on the change, by event.
    #[serde(skip_serializing_if = "Option::is_none")]
    debt: Option<String>,
    /// The debt this landing would declare in place of an absent approval.
    #[serde(skip_serializing_if = "Option::is_none")]
    planned_debt: Option<PlannedDebt>,
    lands_with: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    cross_repo_lands_with: Vec<CrossRepoLandsWithPartner>,
    prerequisites: Vec<PrerequisitePin>,
    /// The member's required gates and their declaration identities.
    gates: BTreeMap<String, String>,
    gate_budgets: BTreeMap<String, BudgetConstraint>,
    budget_rules: Option<crate::gate_budget::BudgetRules>,
    policy: serde_json::Value,
    danger: crate::model::DangerScope,
    iterating: bool,
    /// Contribution trailers that landing would auto-stamp onto this member's
    /// commits when enabled and non-empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    auto_trailers: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
struct ApprovalPin {
    #[serde(skip_serializing_if = "Option::is_none")]
    reviewed_with_findings: Option<crate::model::ReviewedWithFindings>,
    #[serde(skip_serializing_if = "Option::is_none")]
    replayed_approval: Option<crate::model::ReplayedIdentical>,
    #[serde(skip_serializing_if = "Option::is_none")]
    verdict_event_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    external_verdict_event_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    debt_event_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct PlannedDebt {
    kind: crate::model::DebtMissing,
    reason: String,
}

#[derive(Debug, Clone, Serialize)]
struct PrerequisitePin {
    change_id: String,
    /// `landing` for an earlier member of this landing, else the closure
    /// event that satisfied it.
    satisfied_by: String,
}

fn is_legacy_mode(mode: &crate::gate_budget::BudgetMode) -> bool {
    mode.is_legacy()
}

#[derive(Debug, Clone, Serialize)]
struct BudgetConstraint {
    concurrent_acceptance: Option<crate::gate_concurrency::AcceptanceRef>,
    budget_ms: Option<u64>,
    sources: Vec<crate::gate_budget::BudgetSource>,
    #[serde(default, skip_serializing_if = "is_legacy_mode")]
    budget_mode: crate::gate_budget::BudgetMode,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    budget_mode_sources: Vec<crate::gate_budget::BudgetModeSource>,
    /// A condition of the moment of judgement, outside the pinned basis.
    #[serde(skip)]
    suspension: Option<std::sync::Arc<crate::gate_suspension::Suspension>>,
}

#[derive(Debug, Clone, Serialize)]
struct GateUnion {
    exclusive: Option<String>,
    admission_ms: Option<u128>,
    identity: String,
    binds: &'static str,
    command: String,
    required_by: Vec<String>,
}

/// What a landing would do, decided before anything is written.
#[derive(Debug, Clone, Serialize)]
struct Plan {
    schema: &'static str,
    /// `stack` when every member stands on the one before it, the first on
    /// the target; `composed` when arc replays a member onto another base.
    shape: Shape,
    target_branch: String,
    target_before: String,
    /// The revision the landing installs: the top member's head for a
    /// stack, the composed head once a composed landing has replayed.
    target_after: Option<String>,
    tree: Option<String>,
    members: Vec<MemberPin>,
    components: Vec<Vec<String>>,
    gates: BTreeMap<String, GateUnion>,
    budget_rules: Option<crate::gate_budget::BudgetRules>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Shape {
    Stack,
    Composed,
}

impl Plan {
    fn after(&self) -> &str {
        self.target_after
            .as_deref()
            .expect("a landing about to move its target knows its head")
    }

    fn installed_tree(&self) -> &str {
        self.tree
            .as_deref()
            .expect("a landing about to move its target knows its tree")
    }
}

/// A plan with the readings authorization is built from.
struct Planned {
    plan: Plan,
    states: Vec<ChangeState>,
    reports: Vec<crate::status::StatusReport>,
    declarations: Vec<crate::integration::Declarations>,
    /// Every gate a member requires, under its one shared declaration (for stack landings).
    gates: Vec<(String, crate::gates::Gate)>,
    /// Per-member, per-commit scoped contribution trailers keyed by original
    /// commit SHA (empty when auto-stamping is disabled or nothing is missing).
    projected_trailers: Vec<BTreeMap<String, Vec<String>>>,
    /// Whether at least one member has missing applicable trailers to stamp.
    any_stamping: bool,
    /// Every distinct `(gate_name, declaration_identity)` obligation across members,
    /// preserving distinct per-member `Witness:` / `Change-size:` inputs for composed landings.
    composed_obligations: Vec<(String, crate::gates::Gate)>,
}

fn brief_digest(state: &ChangeState) -> Option<String> {
    use sha2::{Digest, Sha256};
    state.latest_brief().map(|brief| {
        format!(
            "sha256:{}",
            hex::encode(Sha256::digest(brief.body.as_bytes()))
        )
    })
}

/// Blockers a landing answers itself: gates run once at the top head, an
/// earlier member satisfies a prerequisite, and the landing holds the whole
/// component. Every other blocker refuses.
fn landing_answers(blocker: crate::blockers::Blocker, replayed: bool) -> bool {
    use crate::blockers::Blocker;
    matches!(
        blocker,
        Blocker::GatesNotGreen
            | Blocker::MergedTreeUnevaluated
            | Blocker::BlockedByChanges
            | Blocker::LandsWith
    ) || (replayed && blocker == Blocker::NeedsRebase)
}

/// The members in dependency order: each after every member it is
/// `blocked_by`, ties kept in the order given. `None` when the prerequisites
/// among them form a cycle.
fn dependency_order(members: &[ChangeState]) -> Option<Vec<usize>> {
    let ids: Vec<&str> = members.iter().map(|m| m.change_id.as_str()).collect();
    let mut placed: Vec<usize> = Vec::new();
    while placed.len() < members.len() {
        let next = (0..members.len()).find(|index| {
            !placed.contains(index)
                && members[*index].blocked_by.iter().all(|prerequisite| {
                    ids.iter()
                        .position(|id| id == prerequisite)
                        .is_none_or(|position| placed.contains(&position))
                })
        })?;
        placed.push(next);
    }
    Some(placed)
}

/// Plan a stack landing of `references`. Reads only; a refusal carries the
/// exit code of the blocker it answers to.
fn plan(
    ctx: &Ctx,
    store: &Store,
    references: &[String],
    target: Option<&str>,
    debt: Option<&str>,
    attempt: Option<&str>,
    no_trailers: bool,
) -> Result<std::result::Result<Planned, Refusal>> {
    gitio::forget_mutable_answers();
    use crate::blockers::Blocker;
    if references.is_empty() {
        bail!("name the changes to land, in landing order");
    }
    let mut ids = Vec::new();
    for reference in references {
        let id = store.resolve_change(reference)?;
        if ids.contains(&id) {
            bail!("{id} is named twice; each member lands once");
        }
        ids.push(id);
    }
    let states = store.readable_states()?;
    let mut members = Vec::new();
    for id in &ids {
        let state = states
            .get(id)
            .cloned()
            .with_context(|| format!("{id} cannot be read"))?;
        members.push(state);
    }
    let Some(order) = dependency_order(&members) else {
        return refuse(
            Blocker::BlockedByChanges.exit_code(),
            format!(
                "the prerequisites among {} form a cycle, so no member can land first",
                ids.join(", ")
            ),
        );
    };
    let members: Vec<ChangeState> = order.iter().map(|index| members[*index].clone()).collect();
    let ids: Vec<String> = order.iter().map(|index| ids[*index].clone()).collect();
    let explicit_target = target;
    let target = match target {
        Some(target) => target.to_string(),
        None => members[0].target_branch.clone(),
    };
    for member in &members {
        if member.is_closed() {
            return refuse(
                Blocker::Closed.exit_code(),
                format!("{} is already closed", member.change_id),
            );
        }
        if let Some(pending) = member
            .pending_landing
            .as_deref()
            .filter(|pending| Some(*pending) != attempt)
        {
            return refuse(
                Blocker::LandingPending.exit_code(),
                format!(
                    "{} is a member of pending landing {pending}; finish it with `arc land --recover \
                     --recover {pending}`",
                    member.change_id
                ),
            );
        }
        if explicit_target.is_none() && member.target_branch != target {
            return refuse(
                1,
                format!(
                    "{} targets {}, not {target}; one landing moves one target",
                    member.change_id, member.target_branch
                ),
            );
        }
    }
    let Ok(target_before) = gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &target)) else {
        return refuse(
            Blocker::TargetUnreadable.exit_code(),
            format!("target branch {target:?} cannot be resolved"),
        );
    };

    // A member stands where it lands when its recorded base is the revision
    // before it: the target for the first, the previous member's landed head
    // for the rest. Every other member is replayed onto that revision, and
    // every member after a replayed one lands on a commit nobody recorded.
    let mut replayed = Vec::new();
    let mut tip = Some(target_before.clone());
    let mut commits = 0usize;
    for member in &members {
        let Some(patchset) = member.latest_patchset() else {
            return refuse(
                Blocker::NoValidApproval.exit_code(),
                format!("{} has no patchset; snapshot it first", member.change_id),
            );
        };
        crate::git_health::guard_shipped_patchset(
            &ctx.cwd,
            &patchset.base,
            &patchset.head,
            &target_before,
        )?;
        if gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &member.branch))
            .ok()
            .as_deref()
            != Some(&patchset.head)
        {
            return refuse(
                Blocker::NoValidApproval.exit_code(),
                format!(
                    "{}'s branch moved from its recorded patchset {}; snapshot it first",
                    member.change_id, patchset.id
                ),
            );
        }
        let own: usize = gitio::git(
            &ctx.cwd,
            &[
                "rev-list",
                "--count",
                &format!("{}..{}", patchset.base, patchset.head),
            ],
        )?
        .trim()
        .parse()?;
        if own == 0 {
            return refuse(
                Blocker::NoValidApproval.exit_code(),
                format!(
                    "{}'s patchset {} has no commits to land",
                    member.change_id, patchset.id
                ),
            );
        }
        commits += own;
        let replays = tip.as_deref() != Some(patchset.base.as_str());
        replayed.push(replays);
        tip = (!replays).then(|| patchset.head.clone());
    }
    let shape = if replayed.contains(&true) {
        Shape::Composed
    } else {
        Shape::Stack
    };
    let target_after = tip;
    let tree = target_after
        .as_deref()
        .map(|after| gitio::commit_tree(&ctx.cwd, after))
        .transpose()?;

    // Must-land-together components travel whole.
    let mut components: Vec<Vec<String>> = Vec::new();
    for member in &members {
        let Some(report) =
            lands_with_report_ignoring(member, &states, &ctx.ignored_cross_repo_lands_with)
        else {
            continue;
        };
        if report.needs_withdrawal() {
            return refuse(
                Blocker::LandsWith.exit_code(),
                describe_block(&member.change_id, &report),
            );
        }
        let mut missing: Vec<String> = report
            .open_members
            .iter()
            .filter(|other| !ids.contains(other))
            .cloned()
            .collect();
        missing.extend(report.open_cross_repo.iter().cloned());
        if !missing.is_empty() {
            let mut all = ids.clone();
            all.extend(missing.iter().cloned());
            return refuse(
                Blocker::LandsWith.exit_code(),
                format!(
                    "{} must land with {}, which this landing leaves out: arc land --together {}",
                    member.change_id,
                    missing.join(", "),
                    all.join(" ")
                ),
            );
        }
        if !member.lands_with.is_empty() {
            let mut component: Vec<String> = member.lands_with.clone();
            component.push(member.change_id.clone());
            component.sort();
            if !components.contains(&component) {
                components.push(component);
            }
        }
    }

    // The destination governs every member: its policy at the revision the
    // landing starts from.
    let policy = crate::policy::load_at(&ctx.cwd, &target_before)?;
    super::gatekeeping::ensure_destination_actor(ctx, &policy)?;
    if policy.contribution.is_some() {
        return refuse(
            1,
            format!("{target} receives contributions one change at a time; integrate each"),
        );
    }
    let style = crate::style::resolved_style_with_policy(&policy, Default::default())?;
    if style.shape() != crate::integration::Shape::FfOnly {
        return refuse(
            1,
            format!(
                "{target} integrates with a merge commit; a landing fast-forwards it, so \
                 integrate each member"
            ),
        );
    }
    if policy.integration_history == crate::policy::History::Squash {
        let count = commits;
        if count > 1 {
            return refuse(
                1,
                format!(
                    "integration history is squash and the landing has {count} commits since \
                     {}; squash each member and land one commit",
                    crate::render::short_sha(&target_before)
                ),
            );
        }
    }

    let mut pins = Vec::new();
    let mut reports = Vec::new();
    let mut projected_states = Vec::new();
    let mut declarations_used = Vec::new();
    let mut projected_trailers_list = Vec::new();
    let auto_trailers = !no_trailers && policy.trailers.auto;
    let mut union: BTreeMap<String, GateUnion> = BTreeMap::new();
    let mut gate_declarations: BTreeMap<String, crate::gates::Gate> = BTreeMap::new();
    let mut composed_by_key: BTreeMap<(String, String), crate::gates::Gate> = BTreeMap::new();
    let mut composed_order: Vec<(String, String)> = Vec::new();
    let mut budget_rules = None;
    let top_index = members.len() - 1;
    let mut top_gates: BTreeMap<String, String> = BTreeMap::new();
    let mut earlier_heads: Vec<String> = Vec::new();
    for (index, member) in members.iter().enumerate() {
        let mut selected = member.clone();
        selected.target_branch = target.clone();
        ctx.ensure_target_declares_actor(&selected)?;
        let mut report = ctx.report_for_landing_member(
            store,
            &selected,
            &target,
            crate::integration::Shape::FfOnly,
            &earlier_heads,
        )?;
        let mut planned_debt = None;
        if report.blockers().contains(&Blocker::NoValidApproval) {
            if let Some(reason) = debt {
                let debt_plan = super::audit::plan_debt(
                    ctx,
                    store,
                    &selected,
                    reason,
                    None,
                    &super::audit::IneligibleInputs::default(),
                )?;
                if let Payload::DebtDeclared { missing, .. } = debt_plan.payload() {
                    planned_debt = Some(PlannedDebt {
                        kind: *missing,
                        reason: reason.trim().to_string(),
                    });
                }
                selected = debt_plan.projected(store, &selected)?;
                selected.target_branch = target.clone();
                report = ctx.report_for_landing_member(
                    store,
                    &selected,
                    &target,
                    crate::integration::Shape::FfOnly,
                    &earlier_heads,
                )?;
            }
        }
        let observed_tree = gitio::merge_outcome(
            &ctx.cwd,
            &target_before,
            &member
                .latest_patchset()
                .context("a planned member has a patchset")?
                .head,
        )?
        .tree;
        if report.observed_target_head.as_deref() != Some(target_before.as_str())
            || report.merged_tree != observed_tree
        {
            return refuse(1, "landing readiness coordinates moved while planning");
        }
        if member.iterating {
            return refuse(
                Blocker::Iterating.exit_code(),
                format!(
                    "{} declares it is iterating; clear it with arc iterating {} --off",
                    member.change_id, member.change_id
                ),
            );
        }
        // Prerequisites: an earlier member satisfies one inside this
        // landing; any other must already be integrated.
        let mut prerequisites = Vec::new();
        for prerequisite in &member.blocked_by {
            if let Some(position) = ids.iter().position(|id| id == prerequisite) {
                if position >= index {
                    return refuse(
                        Blocker::BlockedByChanges.exit_code(),
                        format!(
                            "{} needs {prerequisite} first; name {prerequisite} before it",
                            member.change_id
                        ),
                    );
                }
                prerequisites.push(PrerequisitePin {
                    change_id: prerequisite.clone(),
                    satisfied_by: "landing".into(),
                });
                continue;
            }
            let ready = report
                .blocker_status
                .blockers_ready
                .iter()
                .find(|dependency| &dependency.change_id == prerequisite);
            match ready {
                Some(dependency) if dependency.integrated => prerequisites.push(PrerequisitePin {
                    change_id: prerequisite.clone(),
                    satisfied_by: states
                        .get(prerequisite)
                        .and_then(|state| state.closure.as_ref())
                        .map(|closure| closure.event_id.clone())
                        .unwrap_or_else(|| dependency.status.clone()),
                }),
                _ => {
                    return refuse(
                        Blocker::BlockedByChanges.exit_code(),
                        format!(
                            "{} needs {prerequisite}, which has not integrated and is not in \
                             this landing",
                            member.change_id
                        ),
                    )
                }
            }
        }
        // Its own attempt holds a member it is committing.
        let held_by_this_attempt =
            attempt.is_some() && member.pending_landing.as_deref() == attempt;
        if let Some(blocker) = report.blockers().iter().find(|blocker| {
            !landing_answers(**blocker, replayed[index])
                && !(held_by_this_attempt && **blocker == Blocker::LandingPending)
        }) {
            let mut explanation = crate::render::blocker_explanation(&selected, &report);
            if explanation.ends_with('\n') {
                explanation.pop();
            }
            return refuse(blocker.exit_code(), explanation);
        }
        let patchset = selected
            .latest_patchset()
            .context("a planned member has a patchset")?
            .clone();
        if replayed[index] && report.reviewed_with_findings.is_some() {
            return refuse(Blocker::NoValidApproval.exit_code(), format!(
                "{} has final-round findings on its recorded range; rebase and triage the replayed range before landing",
                member.change_id
            ));
        }
        let approval = crate::integration::approval(&selected, &report, &patchset.id);
        // Identify the review a composed replay must either preserve by
        // exact edit equality or account for with replayed-unread debt.
        let replayed_approval =
            (replayed[index] && planned_debt.is_none() && approval.audit_debt_event_id.is_none())
                .then(|| {
                    approval.verdict_event_id.clone().or_else(|| {
                        approval
                            .external_verdict
                            .as_ref()
                            .map(|external| external.event_id.clone())
                    })
                })
                .flatten();
        if let Some(read) = &replayed_approval {
            if let Some(reason) = debt {
                planned_debt = Some(PlannedDebt {
                    kind: crate::model::DebtMissing::ReplayedUnread,
                    reason: reason.trim().to_string(),
                });
            } else if approval.verdict_event_id.is_none() || approval.verdict_provisional.is_some()
            {
                return refuse(
                    Blocker::NoValidApproval.exit_code(),
                    format!("{} cannot carry approval {read} through replay; land with --debt <why>, or land it where it stands (replayed-unread)", member.change_id),
                );
            }
        }
        let declarations = ctx.declarations(&selected)?;
        let mut errors = declarations.gates.budget_errors();
        errors.extend(declarations.gates.declaration_errors());
        if !errors.is_empty() {
            return refuse(
                Blocker::GatesNotGreen.exit_code(),
                format!("{}: {}", member.change_id, errors.join("; ")),
            );
        }
        crate::gate_budget::merge_rules(&mut budget_rules, declarations.gates.budget.clone());
        let required: Vec<(String, String, String, bool, String, crate::gates::Gate)> =
            declarations
                .gates
                .required_for_event(&selected.profile, crate::model::GateEvent::Integration)
                .into_iter()
                .map(|(name, gate)| {
                    (
                        name.clone(),
                        crate::gates::definition_identity(gate),
                        crate::gates::declaration_identity(gate),
                        gate.binds.is_tree(),
                        gate.command.clone(),
                        (*gate).clone(),
                    )
                })
                .collect();
        let mut gates = BTreeMap::new();
        let mut def_gates = BTreeMap::new();
        for (name, def_identity, evidence_identity, binds_tree, command, declared) in required {
            let name = &name;
            match union.get_mut(name) {
                Some(existing) if existing.identity != def_identity => {
                    return refuse(
                        Blocker::GatesNotGreen.exit_code(),
                        format!(
                            "gate {name:?} is declared one way for {} and another for {}; \
                             one landing runs one declaration of each gate",
                            existing.required_by.join(", "),
                            member.change_id
                        ),
                    );
                }
                Some(existing) => {
                    existing.required_by.push(member.change_id.clone());
                    let combined = gate_declarations
                        .get_mut(name)
                        .expect("a union gate has a declaration");
                    if combined
                        .exclusive
                        .as_ref()
                        .zip(declared.exclusive.as_ref())
                        .is_some_and(|(left, right)| left != right)
                    {
                        return refuse(Blocker::GatesNotGreen.exit_code(), format!("gate {name:?} has conflicting exclusive locks across landing members"));
                    }
                    combined.absorb_budget(&declared);
                    combined.absorb_admission(&declared);
                    if index == top_index {
                        combined.gate_trailers = declared.gate_trailers.clone();
                    }
                    existing.exclusive = combined.exclusive.clone();
                    existing.admission_ms = crate::exclusive::Request::for_gate(combined)
                        .map(|request| request.admission.as_millis());
                }
                None => {
                    let exclusive = declared.exclusive.clone();
                    let admission_ms = crate::exclusive::Request::for_gate(&declared)
                        .map(|request| request.admission.as_millis());
                    gate_declarations.insert(name.clone(), declared.clone());
                    union.insert(
                        name.clone(),
                        GateUnion {
                            exclusive,
                            admission_ms,
                            identity: def_identity.clone(),
                            binds: if binds_tree { "tree" } else { "commit" },
                            command: command.clone(),
                            required_by: vec![member.change_id.clone()],
                        },
                    );
                }
            }
            let key = (name.clone(), evidence_identity.clone());
            match composed_by_key.get_mut(&key) {
                Some(existing) => {
                    existing.absorb_budget(&declared);
                    existing.absorb_admission(&declared);
                }
                None => {
                    composed_order.push(key.clone());
                    composed_by_key.insert(key, declared);
                }
            }
            gates.insert(name.clone(), evidence_identity);
            def_gates.insert(name.clone(), def_identity);
        }
        if index == top_index {
            top_gates = def_gates;
        }
        let (member_projected_trailers, member_auto_trailers) = if auto_trailers {
            let mut with_ctx = selected.clone();
            with_ctx.set_review_context(declarations.review_context.clone());
            // A replayed member lands on a base its pre-integration review did
            // not read, so review credit must not transfer onto replayed commits.
            let preview = crate::commands::rewrite::preview_range_trailers_for_landing(
                &ctx.cwd,
                &with_ctx,
                &policy,
                &report.danger,
                &patchset.base,
                &patchset.head,
                !replayed[index],
            )?;
            (preview.per_commit, preview.trailers)
        } else {
            (BTreeMap::new(), Vec::new())
        };
        projected_trailers_list.push(member_projected_trailers);
        let normalized = super::gatekeeping::normalized_declarations(declarations, &selected);
        pins.push(MemberPin {
            change_id: member.change_id.clone(),
            slug: member.slug.clone(),
            patchset_id: patchset.id.clone(),
            base: patchset.base.clone(),
            head: patchset.head.clone(),
            replayed: replayed[index],
            replayed_approval,
            branch_head: gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &member.branch)).ok(),
            brief_digest: brief_digest(member),
            verdicts: member
                .verdicts
                .iter()
                .filter(|verdict| verdict.patchset_id == patchset.id)
                .map(|verdict| verdict.event_id.clone())
                .collect(),
            external_verdicts: member
                .external_verdicts
                .iter()
                .map(|verdict| verdict.event_id.clone())
                .collect(),
            approval: ApprovalPin {
                reviewed_with_findings: report.reviewed_with_findings.clone(),
                replayed_approval: report.replayed_approval.clone(),
                verdict_event_id: approval.verdict_event_id.clone(),
                external_verdict_event_id: approval
                    .external_verdict
                    .as_ref()
                    .map(|external| external.event_id.clone()),
                debt_event_id: planned_debt
                    .is_none()
                    .then(|| approval.audit_debt_event_id.clone())
                    .flatten(),
            },
            holds: member.holds.keys().cloned().collect(),
            blocking_findings: report.open_blocking_findings.clone(),
            debt: member.debt.as_ref().map(|debt| debt.event_id.clone()),
            planned_debt,
            lands_with: member.lands_with.clone(),
            cross_repo_lands_with: member.cross_repo_lands_with.clone(),
            prerequisites,
            gates,
            gate_budgets: normalized
                .gates
                .iter()
                .map(|(name, gate)| {
                    (
                        name.clone(),
                        BudgetConstraint {
                            concurrent_acceptance: gate.concurrent_acceptance.clone(),
                            budget_ms: gate.budget_ms,
                            sources: gate.budget_sources.clone(),
                            budget_mode: gate
                                .budget_mode
                                .unwrap_or(crate::gate_budget::BudgetMode::Legacy),
                            budget_mode_sources: gate.budget_mode_sources.clone(),
                            suspension: gate_declarations
                                .get(name)
                                .and_then(|declared| declared.budget_suspension.clone()),
                        },
                    )
                })
                .collect(),
            budget_rules: normalized.budget_rules.clone(),
            policy: serde_json::to_value(&normalized.policy)?,
            danger: report.danger.clone(),
            iterating: member.iterating,
            auto_trailers: member_auto_trailers,
        });
        earlier_heads.push(patchset.head.clone());
        reports.push(report);
        projected_states.push(selected);
        declarations_used.push(normalized);
    }
    // Mixed-policy landings resolve strictest-wins across all members sharing a gate.
    for pin in &mut pins {
        for (name, constraint) in &mut pin.gate_budgets {
            if let Some(union_gate) = gate_declarations.get(name) {
                let union_mode = union_gate.effective_budget_mode();
                let resolved = constraint.budget_mode.strictest(union_mode);
                constraint.budget_mode = resolved;
                if !resolved.is_legacy() {
                    constraint
                        .budget_mode_sources
                        .extend(union_gate.effective_budget_mode_sources().iter().cloned());
                    constraint
                        .budget_mode_sources
                        .sort_by(|a, b| (&a.source, a.mode).cmp(&(&b.source, b.mode)));
                    constraint.budget_mode_sources.dedup();
                } else {
                    constraint.budget_mode_sources.clear();
                }
                if constraint.suspension.is_none() {
                    constraint.suspension = union_gate.budget_suspension.clone();
                }
            }
        }
    }
    for ((name, _), gate) in &mut composed_by_key {
        if let Some(union_gate) = gate_declarations.get(name) {
            gate.budget_mode = crate::gate_budget::BudgetMode::strictest_opt(
                gate.budget_mode,
                union_gate.budget_mode,
            );
            gate.budget_mode_sources
                .extend(union_gate.effective_budget_mode_sources().iter().cloned());
            gate.budget_mode_sources
                .sort_by(|a, b| (&a.source, a.mode).cmp(&(&b.source, b.mode)));
            gate.budget_mode_sources.dedup();
        }
    }
    let composed_obligations: Vec<(String, crate::gates::Gate)> = composed_order
        .into_iter()
        .map(|key| {
            let gate = composed_by_key
                .remove(&key)
                .expect("ordered key exists in composed obligations");
            (key.0, gate)
        })
        .collect();
    // Every distinct gate obligation runs in this attempt across sequential
    // passes, whatever member profile or trailer declaration required it.
    // The strictest total bounds the complete pass schedule.
    let combined = crate::gates::GatesFile {
        budget: budget_rules.clone(),
        gates: gate_declarations
            .iter()
            .map(|(name, gate)| (name.clone(), gate.clone()))
            .collect(),
        ..Default::default()
    };
    let mut errors = combined.budget_errors();
    if let Some(rules) = &combined.budget {
        let passes = super::gatekeeping::group_landing_passes(&composed_obligations);
        let cost = passes.iter().try_fold(0_u64, |acc, pass| {
            let pass_cost = crate::gate_concurrency::total(pass)?;
            acc.checked_add(pass_cost)
        });
        match (cost, rules.total) {
            (Some(cost), Some(total)) if cost > total => errors.push(format!(
                "budget: integration sum {} exceeds total {} (combined landing suite)",
                crate::gate_budget::duration(cost), crate::gate_budget::duration(total)
            )),
            (None, _) => errors.push("combined integration budget is unavailable; declare every budget and check for overflow".into()),
            _ => {}
        }
    }
    if !errors.is_empty() {
        return refuse(
            Blocker::GatesNotGreen.exit_code(),
            format!(
                "combined suite for {}: {}",
                ids.join(", "),
                errors.join("; ")
            ),
        );
    }
    if union.is_empty() {
        return refuse(
            Blocker::GatesNotGreen.exit_code(),
            "no required gates declared for this landing; declare an integration gate before landing",
        );
    }
    // A stack runs at its top head: every gate a member requires must be one
    // the top head requires, under the same gate definition (distinct per-member
    // trailer obligations are each executed and bound individually at the top head).
    for (name, gate) in union.iter().filter(|_| shape == Shape::Stack) {
        if top_gates.get(name) != Some(&gate.identity) {
            return refuse(
                Blocker::GatesNotGreen.exit_code(),
                format!(
                    "{} requires gate {name:?}, which the top head {} does not declare the \
                     same way; the landing runs one gate set at the top head",
                    gate.required_by.join(", "),
                    crate::render::short_sha(target_after.as_deref().unwrap_or_default())
                ),
            );
        }
    }
    let any_stamping = pins.iter().any(|pin| !pin.auto_trailers.is_empty());
    let target_after = if any_stamping { None } else { target_after };
    if gitio::fresh_branch_head(&ctx.cwd, &target)? != target_before {
        return refuse(1, "landing target moved while planning");
    }
    Ok(Ok(Planned {
        plan: Plan {
            schema: PLAN_SCHEMA,
            shape,
            target_branch: target,
            target_before,
            target_after,
            tree,
            members: pins,
            components,
            gates: union,
            budget_rules,
        },
        states: projected_states,
        reports,
        declarations: declarations_used,
        gates: gate_declarations.into_iter().collect(),
        projected_trailers: projected_trailers_list,
        any_stamping,
        composed_obligations,
    }))
}

/// The facts a landing pins, read straight from the ledger and Git with no
/// judgement over them, so a moved one is named even where the fresh plan
/// would refuse for it.
fn observe(
    ctx: &Ctx,
    store: &Store,
    members: &[String],
    target: &str,
) -> Result<serde_json::Value> {
    gitio::forget_mutable_answers();
    let states = store.readable_states()?;
    let mut observed = serde_json::Map::new();
    observed.insert(
        "target_before".into(),
        serde_json::json!(gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, target)).ok()),
    );
    for id in members {
        let Some(state) = states.get(id) else {
            observed.insert(id.clone(), serde_json::Value::Null);
            continue;
        };
        let patchset = state.latest_patchset();
        let branch_head = gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &state.branch)).ok();
        let mut findings =
            crate::status::open_blocking_finding_ids(Some(&ctx.cwd), state, branch_head.as_deref());
        findings.sort();
        observed.insert(
            id.clone(),
            serde_json::json!({
                "lifecycle": state.closure.as_ref().map(|closure| format!("{:?}", closure.outcome)),
                "pending_landing": state.pending_landing,
                "patchset_id": patchset.map(|patchset| &patchset.id),
                "base": patchset.map(|patchset| &patchset.base),
                "head": patchset.map(|patchset| &patchset.head),
                "branch_head": gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &state.branch)).ok(),
                "brief_digest": brief_digest(state),
                "verdicts": state.verdicts.iter().map(|verdict| &verdict.event_id).collect::<Vec<_>>(),
                "external_verdicts": state
                    .external_verdicts
                    .iter()
                    .map(|verdict| &verdict.event_id)
                    .collect::<Vec<_>>(),
                "holds": state.holds.keys().collect::<Vec<_>>(),
                "blocking_findings": findings,
                "debt": state.debt.as_ref().map(|debt| &debt.event_id),
                "lands_with": state.lands_with,
                "cross_repo_lands_with": state.cross_repo_lands_with,
                "blocked_by": state.blocked_by,
                "iterating": state.iterating,
            }),
        );
    }
    Ok(serde_json::Value::Object(observed))
}

/// The first observed fact that differs between two readings.
fn moved_observation(pinned: &serde_json::Value, fresh: &serde_json::Value) -> Option<String> {
    if pinned["target_before"] != fresh["target_before"] {
        return Some("target_before".into());
    }
    let members = pinned.as_object()?;
    for (id, old) in members.iter().filter(|(key, _)| *key != "target_before") {
        let new = &fresh[id.as_str()];
        let (Some(old_fields), Some(new_fields)) = (old.as_object(), new.as_object()) else {
            if old != new {
                return Some(id.clone());
            }
            continue;
        };
        for (key, value) in old_fields {
            // Its own attempt holds a member once prepared.
            if key == "pending_landing" {
                continue;
            }
            if new_fields.get(key) != Some(value) {
                return Some(format!("{id}.{key}"));
            }
        }
    }
    None
}

/// The first field where two readings of a plan differ, named by member.
fn moved_field(pinned: &Plan, fresh: &Plan) -> Result<Option<String>> {
    let pinned = serde_json::to_value(pinned)?;
    let fresh = serde_json::to_value(fresh)?;
    for key in [
        "target_branch",
        "target_before",
        "target_after",
        "tree",
        "components",
        "gates",
        "budget_rules",
    ] {
        if pinned[key] != fresh[key] {
            return Ok(Some(key.to_string()));
        }
    }
    let (Some(old), Some(new)) = (pinned["members"].as_array(), fresh["members"].as_array()) else {
        return Ok(Some("members".into()));
    };
    if old.len() != new.len() {
        return Ok(Some("members".into()));
    }
    for (old, new) in old.iter().zip(new) {
        let (Some(old_fields), Some(new_fields)) = (old.as_object(), new.as_object()) else {
            continue;
        };
        let mut keys: Vec<&String> = old_fields.keys().chain(new_fields.keys()).collect();
        keys.sort();
        keys.dedup();
        for key in keys {
            if old_fields.get(key) != new_fields.get(key) {
                return Ok(Some(format!(
                    "{}.{key}",
                    old["change_id"].as_str().unwrap_or("member")
                )));
            }
        }
    }
    Ok(None)
}

fn print_plan(plan: &Plan, json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(plan)?);
        return Ok(());
    }
    match (&plan.target_after, &plan.tree) {
        (Some(after), Some(tree)) => println!(
            "land onto {} at {} -> {} (tree {})",
            plan.target_branch,
            crate::render::short_sha(&plan.target_before),
            crate::render::short_sha(after),
            crate::render::short_sha(tree)
        ),
        (None, Some(tree)) => println!(
            "land onto {} at {} (tree {}, auto-stamping contribution trailers)",
            plan.target_branch,
            crate::render::short_sha(&plan.target_before),
            crate::render::short_sha(tree)
        ),
        _ => println!(
            "land onto {} at {}, composed by replaying the members marked replayed",
            plan.target_branch,
            crate::render::short_sha(&plan.target_before),
        ),
    }
    for (index, member) in plan.members.iter().enumerate() {
        let basis = match (&member.approval, &member.planned_debt) {
            (_, Some(debt)) => format!("debt {} would be declared", debt.kind.as_str()),
            (_, None) if member.replayed_approval.is_some() => {
                format!(
                    "verdict {} if the replay is identical",
                    member.replayed_approval.as_deref().unwrap()
                )
            }
            (approval, None) => approval
                .verdict_event_id
                .as_deref()
                .map(|id| format!("verdict {id}"))
                .or_else(|| {
                    approval
                        .external_verdict_event_id
                        .as_deref()
                        .map(|id| format!("external verdict {id}"))
                })
                .or_else(|| {
                    approval
                        .debt_event_id
                        .as_deref()
                        .map(|id| format!("debt {id}"))
                })
                .unwrap_or_else(|| "no approval".into()),
        };
        println!(
            "  {}. {} ({}) {} {}..{}{}: {basis}",
            index + 1,
            member.slug,
            member.change_id,
            member.patchset_id,
            crate::render::short_sha(&member.base),
            crate::render::short_sha(&member.head),
            if member.replayed { ", replayed" } else { "" },
        );
        if !member.auto_trailers.is_empty() {
            println!("     auto-trailers: {}", member.auto_trailers.join("; "));
        }
    }
    for component in &plan.components {
        println!("  lands together: {}", component.join(", "));
    }
    for (name, gate) in &plan.gates {
        println!(
            "  gate {name} (binds {}): required by {}",
            gate.binds,
            gate.required_by.join(", ")
        );
    }
    Ok(())
}

/// Stop a test run at a named point, as a crash there would.
fn crash_point(phase: &str) {
    #[cfg(debug_assertions)]
    if std::env::var("ARC_TEST_LANDING_CRASH").as_deref() == Ok(phase) {
        eprintln!("arc test: landing stopped at {phase}");
        std::process::exit(86);
    }
    let _ = phase;
}

/// Missing receipts block authorization; observed cost refusals also stop splitting.
enum BudgetRefusal {
    MissingReceipt(String),
    Observed(String),
}

/// Evidence receipts keyed by `(gate_name, declaration_identity)` for composed
/// landings (so distinct per-member witness/change-size inputs retain distinct
/// receipts) or by `gate_name` for stacked landings.
#[derive(Clone)]
enum SelectedEvidence {
    Composed(super::gatekeeping::LandingEvidence),
    Stack(BTreeMap<String, String>),
}

impl SelectedEvidence {
    fn get(&self, gate: &str, identity: &str) -> Option<&String> {
        match self {
            SelectedEvidence::Composed(map) => map.get(&(gate.to_string(), identity.to_string())),
            SelectedEvidence::Stack(map) => map.get(gate),
        }
    }
}

/// Judge the selected receipts against each member's effective obligations.
fn budget_refusal(
    plan: &Plan,
    top: &ChangeState,
    evidence: &SelectedEvidence,
) -> Option<BudgetRefusal> {
    let mut missing = None;
    for member in &plan.members {
        for (name, gate) in &member.gate_budgets {
            let Some(budget) = gate.budget_ms else {
                continue;
            };
            let identity = member.gates.get(name).map(String::as_str).unwrap_or("");
            let receipt = evidence.get(name, identity).and_then(|id| {
                top.verifications
                    .iter()
                    .find(|receipt| &receipt.event_id == id)
            });
            match receipt {
                Some(receipt) => {
                    let decision = crate::gate_budget::decide_destination(
                        crate::gate_budget::ExecutionOutcome::from_receipt(
                            receipt.result,
                            receipt.timed_out,
                        ),
                        &crate::gate_budget::DestinationBudgetPolicy {
                            budget_ms: Some(budget),
                            budget_sources: &gate.sources,
                            mode: gate.budget_mode,
                            mode_sources: &gate.budget_mode_sources,
                            surface: crate::gate_budget::BudgetSurface::Integration,
                            suspension: crate::gate_suspension::current(gate.suspension.as_deref()),
                        },
                        &receipt.timing,
                    );
                    if decision.raw_passed && !decision.accepted() {
                        let reason = decision
                            .to_judgement()
                            .reason(&receipt.timing, &receipt.hostname)
                            .unwrap_or_else(|| {
                                format!("budget decision refused ({})", decision.basis.as_str())
                            });
                        return Some(BudgetRefusal::Observed(format!(
                            "{}: gate {name}: {reason}",
                            member.change_id
                        )));
                    }
                }
                None => {
                    missing.get_or_insert_with(|| {
                        let selected = evidence
                            .get(name, identity)
                            .map(|id| format!(" {id}"))
                            .unwrap_or_default();
                        BudgetRefusal::MissingReceipt(format!(
                            "{}: gate {name}: no selected receipt{selected} in top change {}; run_ms is missing for budget {}; budget source {}",
                            member.change_id, top.change_id, crate::gate_budget::duration(budget),
                            crate::gate_budget::sources(&gate.sources),
                        ))
                    });
                }
            }
        }
    }
    missing
}

fn reported_evidence(report: &crate::status::StatusReport) -> BTreeMap<String, String> {
    report
        .gates
        .iter()
        .filter_map(|gate| {
            gate.evidence_event_id
                .as_ref()
                .map(|id| (gate.name.clone(), id.clone()))
        })
        .collect()
}

/// Run `arc land`.
pub fn land(ctx: &Ctx, args: LandArgs) -> Result<i32> {
    if args.preview {
        return preview::run(ctx, &args);
    }
    if args.diagnose.is_some() || args.max_comparisons.is_some() || !args.evidence.is_empty() {
        bail!("composition diagnosis requires --preview");
    }
    if let Some(attempt) = args.recover.as_deref() {
        if !args.changes.is_empty() || args.abandon.is_some() || args.debt.is_some() {
            bail!("--recover takes only the attempt it finishes");
        }
        return recover(ctx, attempt);
    }
    if let Some(attempt) = args.abandon.as_deref() {
        let reason = args
            .reason
            .as_deref()
            .map(str::trim)
            .filter(|reason| !reason.is_empty())
            .context("--abandon needs --reason: say why the attempt will not finish")?;
        if !args.changes.is_empty() || args.debt.is_some() {
            bail!("--abandon takes only the attempt it abandons");
        }
        return abandon_command(ctx, attempt, reason);
    }
    if args.reason.is_some() {
        bail!("--reason explains --abandon");
    }
    if args.json && !args.dry_run {
        bail!("--json prints the plan; pass it with --dry-run");
    }
    if args.max_attempts == 0 {
        bail!("--max-attempts counts the first attempt, so it is at least 1");
    }
    if args
        .changes
        .iter()
        .any(|change| change.contains(crate::journal::REFERENCE_SEPARATOR))
    {
        return land_cross_repo_or_dispatch(ctx, args);
    }
    let store = ctx.store()?;
    ctx.ensure_declared_actor(&store)?;
    if let Some(refusal) = crate::replica::integration_refusal(&store)? {
        eprintln!("Cannot land: {refusal}");
        return Ok(crate::replica::INTEGRATION_AUTHORITY_EXIT_CODE);
    }
    if args.dry_run {
        return match plan(
            ctx,
            &store,
            &args.changes,
            args.target.as_deref(),
            args.debt.as_deref(),
            None,
            args.no_trailers,
        )? {
            Ok(planned) => {
                print_plan(&planned.plan, args.json)?;
                Ok(0)
            }
            Err(refusal) => {
                eprintln!("Cannot land: {}", refusal.message);
                Ok(refusal.code)
            }
        };
    }
    let mut first = Attempted::default();
    let code = run_attempt(ctx, &store, &args, &args.changes, None, &mut first)?;
    if code == 0 || !first.gate_failed {
        return Ok(code);
    }
    split(ctx, &store, &args, first, code)
}

#[derive(Debug, Clone, Serialize)]
struct MultiRepoPlan {
    schema: &'static str,
    repositories: Vec<MultiRepoStepPlan>,
}

#[derive(Debug, Clone, Serialize)]
struct MultiRepoStepPlan {
    order: usize,
    project: String,
    repository_id: String,
    anchor: String,
    target_branch: String,
    target_before: String,
    mode: &'static str,
    members: Vec<MultiRepoMemberPlan>,
    #[serde(skip_serializing_if = "Option::is_none")]
    landing_plan: Option<Plan>,
}

#[derive(Debug, Clone, Serialize)]
struct MultiRepoMemberPlan {
    change_id: String,
    slug: String,
    patchset_id: String,
    base: String,
    head: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    planned_debt: Option<PlannedDebt>,
}

#[derive(Debug, PartialEq, Eq)]
struct RepoGroup {
    repository_id: String,
    project: String,
    anchor: PathBuf,
    is_local: bool,
    member_ids: Vec<String>,
}

struct PreparedRepoStep {
    group: RepoGroup,
    target_branch: String,
    needs_debt: bool,
    plan_view: MultiRepoStepPlan,
}

struct LandedRepoStep {
    project: String,
    anchor: PathBuf,
    target_branch: String,
    changes: Vec<(String, String)>,
}

/// Dispatch `arc land` when at least one argument carries a `<project>::<change>`
/// qualifier. If all resolved arguments live in one repository, runs the single-
/// repository path there; if they span 2+ repositories, runs two-phase
/// coordinated multi-repository landing.
fn land_cross_repo_or_dispatch(ctx: &Ctx, args: LandArgs) -> Result<i32> {
    let (groups, seen_members) = resolve_groups(ctx, &args)?;
    // If all references resolved to a single repository, delegate to the
    // single-repository landing path in that repository.
    if groups.len() == 1 {
        let group = groups.into_iter().next().expect("one group");
        let target_ctx = if group.is_local {
            ctx.with_cwd(ctx.cwd.clone())
        } else {
            ctx.with_partner_cwd(group.anchor.clone(), true)
        };
        let store = target_ctx.store()?;
        target_ctx.ensure_declared_actor(&store)?;
        if let Some(refusal) = crate::replica::integration_refusal(&store)? {
            eprintln!("Cannot land: {refusal}");
            return Ok(crate::replica::INTEGRATION_AUTHORITY_EXIT_CODE);
        }
        if args.dry_run {
            return match plan(
                &target_ctx,
                &store,
                &group.member_ids,
                args.target.as_deref(),
                args.debt.as_deref(),
                None,
                args.no_trailers,
            )? {
                Ok(planned) => {
                    print_plan(&planned.plan, args.json)?;
                    Ok(0)
                }
                Err(refusal) => {
                    eprintln!("Cannot land: {}", refusal.message);
                    Ok(refusal.code)
                }
            };
        }
        let mut first = Attempted::default();
        let code = run_attempt(
            &target_ctx,
            &store,
            &args,
            &group.member_ids,
            None,
            &mut first,
        )?;
        if code == 0 || !first.gate_failed {
            return Ok(code);
        }
        return split(&target_ctx, &store, &args, first, code);
    }

    land_multi_repo(ctx, &args, groups, &seen_members)
}

type Selection = BTreeSet<(String, String)>;

fn resolve_groups(ctx: &Ctx, args: &LandArgs) -> Result<(Vec<RepoGroup>, Selection)> {
    if args.changes.is_empty() {
        bail!("name the changes to land, in landing order");
    }
    let local_store = if args.preview {
        preview::store(ctx)?
    } else {
        ctx.store()?
    };
    let local_repo_id = local_store.repository_id.clone();
    let local_anchor = gitio::primary_worktree(&ctx.cwd).unwrap_or_else(|_| ctx.cwd.clone());
    let cfg = crate::config::load()?;
    let projects = crate::registry::journal_projects(&cfg)?;
    let local_project_label = local_project_name(&projects, &ctx.cwd);

    // Cache opened stores per repository_id for reference resolution.
    let mut stores_by_id: BTreeMap<String, (PathBuf, String, bool, Store)> = BTreeMap::new();
    stores_by_id.insert(
        local_repo_id.clone(),
        (
            local_anchor.clone(),
            local_project_label.clone(),
            true,
            local_store,
        ),
    );

    let mut groups: Vec<RepoGroup> = Vec::new();
    let mut seen_members: BTreeSet<(String, String)> = BTreeSet::new();
    let mut seen_repos: BTreeSet<String> = BTreeSet::new();

    for raw in &args.changes {
        let (repo_id, project, anchor, is_local, change_id) = match parse_cross_repo_ref(raw)? {
            None => {
                let change_id = stores_by_id[&local_repo_id].3.resolve_change(raw)?;
                (
                    local_repo_id.clone(),
                    local_project_label.clone(),
                    local_anchor.clone(),
                    true,
                    change_id,
                )
            }
            Some((prefix, partner_ref)) => {
                let (_proj, anchor, project_name) = resolve_partner_project(&projects, prefix)?;
                let store = if args.preview {
                    preview::store(&ctx.with_partner_cwd(anchor.clone(), true))?
                } else {
                    Store::discover_for_partner(&anchor, false)?
                };
                let repo_id = store.repository_id.clone();
                let is_local = repo_id == local_repo_id;
                let entry = stores_by_id
                    .entry(repo_id.clone())
                    .or_insert_with(|| (anchor.clone(), project_name.clone(), is_local, store));
                let change_id = entry.3.resolve_change(partner_ref).with_context(|| {
                    format!(
                        "cannot resolve {partner_ref:?} in registered project {}",
                        entry.1
                    )
                })?;
                (
                    repo_id,
                    entry.1.clone(),
                    entry.0.clone(),
                    entry.2,
                    change_id,
                )
            }
        };

        if !seen_members.insert((repo_id.clone(), change_id.clone())) {
            bail!("{project}::{change_id} is named twice; each member lands once");
        }
        if let Some(last) = groups.last_mut().filter(|g| g.repository_id == repo_id) {
            last.member_ids.push(change_id);
        } else {
            if !seen_repos.insert(repo_id.clone()) {
                bail!(
                    "changes for repository {project} must be grouped contiguously so landing \
                     order across repositories is unambiguous"
                );
            }
            groups.push(RepoGroup {
                repository_id: repo_id,
                project,
                anchor,
                is_local,
                member_ids: vec![change_id],
            });
        }
    }

    Ok((groups, seen_members))
}

fn format_member_arg(group: &RepoGroup, change_id: &str) -> String {
    if group.is_local {
        change_id.to_string()
    } else {
        format!("{}::{change_id}", group.project)
    }
}

fn format_cross_repo_command(groups: &[RepoGroup], extras: &[String]) -> String {
    let mut parts: Vec<String> = Vec::new();
    for group in groups {
        for member in &group.member_ids {
            parts.push(format_member_arg(group, member));
        }
    }
    for extra in extras {
        if !parts.contains(extra) {
            parts.push(extra.clone());
        }
    }
    format!("arc land --together {}", parts.join(" "))
}

/// Phase 1 read-only preflight for a repository contributing one change to a
/// coordinated multi-repo landing. Verifies integration authority, openness,
/// target cleanliness, rebase/target readiness, gates, probes, and approval
/// (or `--debt`), ignoring only the mutual cross-repo `lands-with` partners
/// being landed together.
fn preflight_single_member(
    repo_ctx: &Ctx,
    store: &Store,
    group: &RepoGroup,
    order: usize,
    target_override: Option<&str>,
    debt: Option<&str>,
) -> Result<std::result::Result<PreparedRepoStep, Refusal>> {
    use crate::blockers::Blocker;
    gitio::forget_mutable_answers();

    let change_id = &group.member_ids[0];
    let state = store.state(change_id)?;
    if state.closure.is_some() {
        return refuse(
            Blocker::Closed.exit_code(),
            format!("{}::{change_id} is already closed", group.project),
        );
    }
    if let Some(pending) = &state.pending_landing {
        return refuse(
            Blocker::LandingPending.exit_code(),
            format!(
                "{}::{change_id} is a member of pending landing {pending}; finish it with \
                 `arc land --recover {pending}`",
                group.project
            ),
        );
    }
    if state.iterating && debt.is_none() {
        return refuse(
            Blocker::Iterating.exit_code(),
            format!(
                "{}::{change_id} declares it is iterating; clear it with `arc iterating \
                 {change_id} --off`",
                group.project
            ),
        );
    }

    let target = target_override.unwrap_or(&state.target_branch).to_string();
    let mut selected = state.clone();
    selected.target_branch = target.clone();
    repo_ctx.ensure_target_declares_actor(&selected)?;

    let Ok(target_before) = gitio::fresh_read(|| gitio::branch_head(&repo_ctx.cwd, &target)) else {
        return refuse(
            Blocker::TargetUnreadable.exit_code(),
            format!(
                "{}::{change_id}: target branch {target:?} cannot be resolved",
                group.project
            ),
        );
    };

    let policy = crate::policy::load_at(&repo_ctx.cwd, &target_before)?;
    super::gatekeeping::ensure_destination_actor(repo_ctx, &policy)?;
    if policy.contribution.is_some() {
        return refuse(
            1,
            format!(
                "{}::{change_id}: {target} is a contribution target and cannot be integrated directly",
                group.project
            ),
        );
    }
    let style = crate::style::resolved_style_with_policy(&policy, Default::default())?;
    let shape = style.shape();

    let Some(patchset) = selected.latest_patchset().cloned() else {
        return refuse(
            Blocker::NoValidApproval.exit_code(),
            format!(
                "{}::{change_id} has no patchset; snapshot it first",
                group.project
            ),
        );
    };

    if shape == crate::integration::Shape::FfOnly {
        let (ancestor, contained) =
            crate::integration::ancestry(&repo_ctx.cwd, &target_before, &patchset.head)?;
        if !crate::integration::ff_eligible(ancestor, contained) {
            return refuse(
                Blocker::NeedsRebase.exit_code(),
                format!(
                    "{}::{change_id} has diverged from {target} ({}); rebase it with `arc \
                     rebase {change_id}` before landing",
                    group.project,
                    crate::render::short_sha(&target_before)
                ),
            );
        }
    }

    // Check target checkout cleanliness before mutating ANY repository.
    if let Some(checkout_path) = gitio::worktree_for_branch(&repo_ctx.cwd, &target)? {
        if gitio::fresh_read(|| gitio::head(&checkout_path))? != target_before {
            return refuse(
                1,
                format!(
                    "{}::{change_id}: target checkout {} is not at {}",
                    group.project,
                    checkout_path.display(),
                    crate::render::short_sha(&target_before)
                ),
            );
        }
        if let Err(error) = super::gatekeeping::checkout_tracked_dirt(&checkout_path) {
            return refuse(
                1,
                format!(
                    "{}::{change_id}: target checkout is dirty: {error:#}",
                    group.project
                ),
            );
        }
    }

    let mut report = repo_ctx.report_for_integration(store, &selected, &target, shape)?;
    let mut needs_debt = false;
    let mut planned_debt = None;
    if report.blockers().contains(&Blocker::NoValidApproval) {
        if let Some(reason) = debt {
            let debt_plan = super::audit::plan_debt(
                repo_ctx,
                store,
                &selected,
                reason,
                None,
                &super::audit::IneligibleInputs::default(),
            )?;
            if let Payload::DebtDeclared { missing, .. } = debt_plan.payload() {
                planned_debt = Some(PlannedDebt {
                    kind: *missing,
                    reason: reason.trim().to_string(),
                });
            }
            selected = debt_plan.projected(store, &selected)?;
            selected.target_branch = target.clone();
            report = repo_ctx.report_for_integration(store, &selected, &target, shape)?;
            needs_debt = true;
        }
    }

    if let Some(&first_blocker) = report.blockers().first() {
        let mut explanation = crate::render::blocker_explanation(&selected, &report);
        if explanation.ends_with('\n') {
            explanation.pop();
        }
        let blocker_names: Vec<&str> = report.blockers().iter().map(|b| b.as_str()).collect();
        return refuse(
            first_blocker.exit_code(),
            format!(
                "{}::{change_id} is not ready [{}]:\n{explanation}",
                group.project,
                blocker_names.join(", ")
            ),
        );
    }

    let plan_view = MultiRepoStepPlan {
        order,
        project: group.project.clone(),
        repository_id: group.repository_id.clone(),
        anchor: group.anchor.display().to_string(),
        target_branch: target.clone(),
        target_before,
        mode: "integrate",
        members: vec![MultiRepoMemberPlan {
            change_id: change_id.clone(),
            slug: selected.slug.clone(),
            patchset_id: patchset.id,
            base: patchset.base,
            head: patchset.head,
            planned_debt,
        }],
        landing_plan: None,
    };

    Ok(Ok(PreparedRepoStep {
        group: RepoGroup {
            repository_id: group.repository_id.clone(),
            project: group.project.clone(),
            anchor: group.anchor.clone(),
            is_local: group.is_local,
            member_ids: group.member_ids.clone(),
        },
        target_branch: target,
        needs_debt,
        plan_view,
    }))
}

fn print_multi_repo_plan(plan: &MultiRepoPlan, json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(plan)?);
        return Ok(());
    }
    println!(
        "multi-repo land ({} repositories, in declared order):",
        plan.repositories.len()
    );
    for step in &plan.repositories {
        println!(
            "  {}. {} ({}) -> {} at {} ({}):",
            step.order,
            step.project,
            step.repository_id,
            step.target_branch,
            crate::render::short_sha(&step.target_before),
            step.mode
        );
        for member in &step.members {
            let debt_note = member
                .planned_debt
                .as_ref()
                .map(|d| format!(" [debt: {}]", d.kind.as_str()))
                .unwrap_or_default();
            println!(
                "     - {} ({}) {} {}..{}{debt_note}",
                member.slug,
                member.change_id,
                member.patchset_id,
                crate::render::short_sha(&member.base),
                crate::render::short_sha(&member.head),
            );
        }
    }
    Ok(())
}

fn print_partial_landing_recovery(
    landed: &[LandedRepoStep],
    failed: &PreparedRepoStep,
    remaining: &[PreparedRepoStep],
    reason: &str,
) {
    eprintln!(
        "Partial multi-repo landing: {} earlier repository(ies) already landed, but {} failed:",
        landed.len(),
        failed.group.project
    );
    eprintln!("Already landed (do not re-run):");
    for step in landed {
        for (change_id, commit) in &step.changes {
            eprintln!(
                "  - {} ({}): {} -> {} at {}",
                step.project,
                step.anchor.display(),
                change_id,
                step.target_branch,
                commit
            );
        }
    }
    eprintln!("Failed:");
    eprintln!(
        "  - {} ({}): {} ({reason})",
        failed.group.project,
        failed.group.anchor.display(),
        failed.group.member_ids.join(", ")
    );
    if !remaining.is_empty() {
        eprintln!("Not attempted:");
        for step in remaining {
            eprintln!(
                "  - {} ({}): {}",
                step.group.project,
                step.group.anchor.display(),
                step.group.member_ids.join(", ")
            );
        }
    }
    eprintln!("Recovery:");
    eprintln!(
        "  Already-landed cross-repo partners now read as integrated and no longer block \
         remaining repositories."
    );
    if remaining.is_empty() {
        if failed.group.member_ids.len() == 1 {
            let change_id = &failed.group.member_ids[0];
            eprintln!(
                "  1. In {}: if {} moved, run `arc rebase {change_id}` (then re-verify/review as \
                 needed), and finish with `arc land {change_id}`",
                failed.group.anchor.display(),
                failed.target_branch
            );
        } else {
            eprintln!(
                "  1. In {}: resolve the failure (e.g. `arc rebase <change>` if {} moved), then \
                 finish with `arc land --together {}`",
                failed.group.anchor.display(),
                failed.target_branch,
                failed.group.member_ids.join(" ")
            );
        }
    } else {
        let mut cmd_args: Vec<String> = failed.group.member_ids.clone();
        for step in remaining {
            for id in &step.group.member_ids {
                cmd_args.push(format!("{}::{id}", step.group.project));
            }
        }
        eprintln!(
            "  1. In {}: resolve the failure (e.g. `arc rebase {}` if {} moved, then re-verify/\
             review as needed), and finish the remaining repositories with `arc land --together {}`",
            failed.group.anchor.display(),
            failed.group.member_ids[0],
            failed.target_branch,
            cmd_args.join(" ")
        );
    }
}

/// Every selected repository must include all open partners.
fn check_closure(
    ctx: &Ctx,
    groups: &[RepoGroup],
    selected_set: &Selection,
    preview: bool,
) -> Result<Option<i32>> {
    use crate::blockers::Blocker;

    // 1. Closure check across ALL open same-repo and cross-repo lands-with edges.
    for group in groups {
        let group_ctx = ctx.with_partner_cwd(group.anchor.clone(), !group.is_local);
        let store = if preview {
            preview::store(&group_ctx)?
        } else {
            group_ctx.store()?
        };
        let states = store.readable_states()?;
        for member_id in &group.member_ids {
            let state = states
                .get(member_id)
                .with_context(|| format!("{}::{member_id} cannot be read", group.project))?;
            let Some(report) = lands_with_report(state, &states) else {
                continue;
            };
            if report.needs_withdrawal() {
                eprintln!(
                    "Cannot land: {}::{}",
                    group.project,
                    describe_block(member_id, &report)
                );
                return Ok(Some(Blocker::LandsWith.exit_code()));
            }
            let mut missing: Vec<String> = Vec::new();
            for other in &report.open_members {
                if !group.member_ids.contains(other) {
                    missing.push(format_member_arg(group, other));
                }
            }
            for partner in &report.cross_repo_members {
                if partner.status == "open"
                    && !selected_set.contains(&(
                        partner.partner_repository_id.clone(),
                        partner.partner_change_id.clone(),
                    ))
                {
                    missing.push(format!(
                        "{}::{}",
                        partner.partner_project, partner.partner_change_id
                    ));
                }
            }
            if !missing.is_empty() {
                let cmd = format_cross_repo_command(groups, &missing);
                eprintln!(
                    "Cannot land: {}::{member_id} must land with {}, which this landing leaves \
                     out: {cmd}",
                    group.project,
                    missing.join(", ")
                );
                return Ok(Some(Blocker::LandsWith.exit_code()));
            }
        }
    }

    Ok(None)
}

/// Two-phase coordinated multi-repository `arc land`:
/// Phase 1 verifies closure and readiness across EVERY repository before
/// mutating ANY repository. Phase 2 integrates each repository in declared
/// command order, reporting exact partial-landing recovery instructions if a
/// later repository fails at install time.
fn land_multi_repo(
    ctx: &Ctx,
    args: &LandArgs,
    groups: Vec<RepoGroup>,
    selected_set: &BTreeSet<(String, String)>,
) -> Result<i32> {
    if let Some(code) = check_closure(ctx, &groups, selected_set, false)? {
        return Ok(code);
    }
    // 2. Phase 1: Read-only preflight across ALL repositories before mutating ANY.
    let mut prepared: Vec<PreparedRepoStep> = Vec::with_capacity(groups.len());
    for (index, group) in groups.iter().enumerate() {
        let ignored: BTreeSet<(String, String)> = selected_set
            .iter()
            .filter(|(repo_id, _)| repo_id != &group.repository_id)
            .cloned()
            .collect();
        let group_ctx = ctx
            .with_partner_cwd(group.anchor.clone(), !group.is_local)
            .with_ignored_cross_repo_lands_with(ignored);
        let store = group_ctx.store()?;
        group_ctx.ensure_declared_actor(&store)?;
        if let Some(refusal) = crate::replica::integration_refusal(&store)? {
            eprintln!("Cannot land: {}: {refusal}", group.project);
            return Ok(crate::replica::INTEGRATION_AUTHORITY_EXIT_CODE);
        }

        if group.member_ids.len() == 1 {
            match preflight_single_member(
                &group_ctx,
                &store,
                group,
                index + 1,
                args.target.as_deref(),
                args.debt.as_deref(),
            )? {
                Ok(step) => prepared.push(step),
                Err(refusal) => {
                    eprintln!("Cannot land: {}", refusal.message);
                    return Ok(refusal.code);
                }
            }
        } else {
            let planned = match plan(
                &group_ctx,
                &store,
                &group.member_ids,
                args.target.as_deref(),
                args.debt.as_deref(),
                None,
                args.no_trailers,
            )? {
                Ok(planned) => planned,
                Err(refusal) => {
                    eprintln!("Cannot land: {}: {}", group.project, refusal.message);
                    return Ok(refusal.code);
                }
            };
            if let Some(checkout_path) =
                gitio::worktree_for_branch(&group_ctx.cwd, &planned.plan.target_branch)?
            {
                if gitio::fresh_read(|| gitio::head(&checkout_path))? != planned.plan.target_before
                {
                    eprintln!(
                        "Cannot land: {}: target checkout {} is not at {}",
                        group.project,
                        checkout_path.display(),
                        crate::render::short_sha(&planned.plan.target_before)
                    );
                    return Ok(1);
                }
                if let Err(error) = super::gatekeeping::checkout_tracked_dirt(&checkout_path) {
                    eprintln!(
                        "Cannot land: {}: target checkout is dirty: {error:#}",
                        group.project
                    );
                    return Ok(1);
                }
            }
            let members = planned
                .plan
                .members
                .iter()
                .map(|m| MultiRepoMemberPlan {
                    change_id: m.change_id.clone(),
                    slug: m.slug.clone(),
                    patchset_id: m.patchset_id.clone(),
                    base: m.base.clone(),
                    head: m.head.clone(),
                    planned_debt: m.planned_debt.clone(),
                })
                .collect();
            let target_branch = planned.plan.target_branch.clone();
            let target_before = planned.plan.target_before.clone();
            let plan_view = MultiRepoStepPlan {
                order: index + 1,
                project: group.project.clone(),
                repository_id: group.repository_id.clone(),
                anchor: group.anchor.display().to_string(),
                target_branch: target_branch.clone(),
                target_before,
                mode: "land",
                members,
                landing_plan: Some(planned.plan),
            };
            prepared.push(PreparedRepoStep {
                group: RepoGroup {
                    repository_id: group.repository_id.clone(),
                    project: group.project.clone(),
                    anchor: group.anchor.clone(),
                    is_local: group.is_local,
                    member_ids: group.member_ids.clone(),
                },
                target_branch,
                needs_debt: false,
                plan_view,
            });
        }
    }

    if args.dry_run {
        let multi_plan = MultiRepoPlan {
            schema: MULTI_REPO_PLAN_SCHEMA,
            repositories: prepared.into_iter().map(|step| step.plan_view).collect(),
        };
        print_multi_repo_plan(&multi_plan, args.json)?;
        return Ok(0);
    }

    // 3. Phase 2: Ordered sequential integration across repositories.
    let mut landed: Vec<LandedRepoStep> = Vec::new();
    for (step_idx, step) in prepared.iter().enumerate() {
        // Bypass ONLY cross-repo partners in later (not yet integrated) repos;
        // earlier repos are already integrated and naturally satisfy their edges.
        let remaining_cross_repo: BTreeSet<(String, String)> = prepared[step_idx + 1..]
            .iter()
            .flat_map(|later| {
                later
                    .group
                    .member_ids
                    .iter()
                    .map(|id| (later.group.repository_id.clone(), id.clone()))
            })
            .collect();
        let step_ctx = ctx
            .with_partner_cwd(step.group.anchor.clone(), !step.group.is_local)
            .with_ignored_cross_repo_lands_with(remaining_cross_repo);

        let result: Result<i32> = if step.group.member_ids.len() == 1 {
            let debt = step
                .needs_debt
                .then(|| super::gatekeeping::DebtDeclaration {
                    reason: args.debt.clone().unwrap_or_default(),
                    kind: None,
                    read: Default::default(),
                    importance: None,
                });
            super::gatekeeping::integrate(
                &step_ctx,
                &step.group.member_ids,
                super::gatekeeping::IntegrateArgs {
                    provisional: false,
                    for_replica: None,
                    for_forge: None,
                    shape: None,
                    tags: Vec::new(),
                    into: args.target.clone(),
                    message: None,
                    cleanup: args.cleanup,
                    discard: args.discard,
                    dry_run: false,
                    json: false,
                    expect_basis: None,
                    debt,
                    no_trailers: args.no_trailers,
                },
            )
        } else {
            let store = step_ctx.store()?;
            let mut attempted = Attempted::default();
            run_attempt(
                &step_ctx,
                &store,
                args,
                &step.group.member_ids,
                None,
                &mut attempted,
            )
        };

        match result {
            Ok(0) => {
                let store = step_ctx.store()?;
                let mut changes = Vec::with_capacity(step.group.member_ids.len());
                for change_id in &step.group.member_ids {
                    let st = store.state(change_id)?;
                    let commit = st
                        .closure
                        .as_ref()
                        .and_then(|c| c.integrated_commit.clone())
                        .unwrap_or_else(|| "unknown".into());
                    println!(
                        "landed ({}/{}) {}: {} -> {} at {}",
                        step_idx + 1,
                        prepared.len(),
                        step.group.project,
                        change_id,
                        step.target_branch,
                        crate::render::short_sha(&commit)
                    );
                    changes.push((change_id.clone(), commit));
                }
                let _ = std::io::stdout().flush();
                landed.push(LandedRepoStep {
                    project: step.group.project.clone(),
                    anchor: step.group.anchor.clone(),
                    target_branch: step.target_branch.clone(),
                    changes,
                });
                if step_idx + 1 < prepared.len() {
                    super::pause_until_released("ARC_MULTI_LAND_PAUSE")?;
                }
            }
            Ok(code) => {
                if !landed.is_empty() {
                    print_partial_landing_recovery(
                        &landed,
                        step,
                        &prepared[step_idx + 1..],
                        &format!("exited with code {code}"),
                    );
                }
                return Ok(code);
            }
            Err(error) => {
                if !landed.is_empty() {
                    print_partial_landing_recovery(
                        &landed,
                        step,
                        &prepared[step_idx + 1..],
                        &format!("{error:#}"),
                    );
                }
                return Err(error);
            }
        }
    }

    println!(
        "multi-repo land complete: {} repositories landed in order",
        landed.len()
    );
    Ok(0)
}

fn landing_pins(plan: &Plan) -> Vec<crate::model::LandingPin> {
    plan.members
        .iter()
        .map(|member| crate::model::LandingPin {
            change_id: member.change_id.clone(),
            patchset_id: member.patchset_id.clone(),
            base: member.base.clone(),
            head: member.head.clone(),
            brief_digest: member.brief_digest.clone(),
        })
        .collect()
}

/// A must-land-together component, or a member that lands alone, as a
/// split moves it: whole, its members in landing order.
type Node = Vec<String>;

/// The plan's members contracted into must-land-together nodes, ordered so
/// every prerequisite inside the landing comes before its dependent, ties in
/// landing order. `Err` holds the nodes a prerequisite cycle runs through:
/// no part of such a landing can land before another.
fn contracted(plan: &Plan) -> std::result::Result<Vec<Node>, Vec<Node>> {
    let order: Vec<&String> = plan.members.iter().map(|m| &m.change_id).collect();
    let mut nodes: Vec<Node> = Vec::new();
    for id in &order {
        if nodes.iter().any(|node| node.contains(id)) {
            continue;
        }
        let component = plan
            .components
            .iter()
            .find(|component| component.contains(id));
        nodes.push(
            order
                .iter()
                .filter(|other| {
                    *other == id || component.is_some_and(|component| component.contains(other))
                })
                .map(|other| (*other).clone())
                .collect(),
        );
    }
    let node_of = |id: &str| nodes.iter().position(|node| node.iter().any(|m| m == id));
    let mut needs = vec![std::collections::BTreeSet::new(); nodes.len()];
    for member in &plan.members {
        let Some(dependent) = node_of(&member.change_id) else {
            continue;
        };
        for prerequisite in &member.prerequisites {
            if let Some(first) =
                node_of(&prerequisite.change_id).filter(|first| *first != dependent)
            {
                needs[dependent].insert(first);
            }
        }
    }
    let mut placed: Vec<usize> = Vec::new();
    while placed.len() < nodes.len() {
        let next = (0..nodes.len()).find(|index| {
            !placed.contains(index) && needs[*index].iter().all(|need| placed.contains(need))
        });
        match next {
            Some(next) => placed.push(next),
            None => {
                return Err((0..nodes.len())
                    .filter(|index| !placed.contains(index))
                    .map(|index| nodes[index].clone())
                    .collect())
            }
        }
    }
    Ok(placed
        .into_iter()
        .map(|index| nodes[index].clone())
        .collect())
}

/// One line of a split's report.
struct SplitRow {
    attempt: Option<String>,
    parent: Option<String>,
    members: Vec<String>,
    outcome: String,
}

struct SplitRun {
    used: u32,
    rows: Vec<SplitRow>,
}

/// Split a landing whose gates failed: a prefix child and a suffix child
/// of its contracted dependency order, each a new attempt naming its
/// parent, the suffix only once the prefix landed, and a failed child split
/// again while `--max-attempts` allows. The failed parent closes nothing.
fn split(ctx: &Ctx, store: &Store, args: &LandArgs, first: Attempted, code: i32) -> Result<i32> {
    let plan = first.plan.context("an attempt that gated has a plan")?;
    let parent = first.attempt.context("an attempt that gated has an id")?;
    let nodes = match contracted(&plan) {
        Ok(nodes) => nodes,
        Err(cycle) => {
            eprintln!(
                "landing {parent} is unsplittable: its must-land-together components and \
                 prerequisites form a cycle through {}, so no part of it can land before \
                 another",
                cycle
                    .iter()
                    .map(|node| node.join("+"))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            return Ok(code);
        }
    };
    if nodes.len() < 2 {
        eprintln!(
            "landing {parent} is one must-land-together component; there is nothing to split"
        );
        return Ok(code);
    }
    let budget = 2 * nodes.len() - 1;
    if args.max_attempts <= 1 {
        eprintln!(
            "split: `--max-attempts N` retries halves of its {} components in dependency \
             order, each half on what landed before it; finding every failing component \
             takes at most {budget} attempts",
            nodes.len()
        );
        return Ok(code);
    }
    let mut run = SplitRun {
        used: 1,
        rows: vec![SplitRow {
            attempt: Some(parent.clone()),
            parent: None,
            members: nodes.concat(),
            outcome: "a gate failed; split".into(),
        }],
    };
    let landed = split_nodes(ctx, store, args, &nodes, &parent, &mut run)?;
    println!(
        "landing attempts ({} of at most {}):",
        run.used, args.max_attempts
    );
    for row in &run.rows {
        println!(
            "  {}{}: {}: {}",
            row.attempt.as_deref().unwrap_or("(none)"),
            row.parent
                .as_deref()
                .map(|parent| format!(" from {parent}"))
                .unwrap_or_default(),
            row.members.join(" "),
            row.outcome
        );
    }
    Ok(if landed { 0 } else { code })
}

/// Land `nodes` as a prefix child and then a suffix child of `parent`.
/// Whether every member of `nodes` landed.
fn split_nodes(
    ctx: &Ctx,
    store: &Store,
    args: &LandArgs,
    nodes: &[Node],
    parent: &str,
    run: &mut SplitRun,
) -> Result<bool> {
    let (prefix, suffix) = nodes.split_at(nodes.len().div_ceil(2));
    if !split_child(ctx, store, args, prefix, parent, run)? {
        if !suffix.is_empty() {
            run.rows.push(SplitRow {
                attempt: None,
                parent: Some(parent.to_string()),
                members: suffix.concat(),
                outcome: "blocked: the prefix before it did not land".into(),
            });
        }
        return Ok(false);
    }
    if suffix.is_empty() {
        return Ok(true);
    }
    split_child(ctx, store, args, suffix, parent, run)
}

/// One child attempt of a split, split again when its gates fail and the
/// budget allows. Whether every member of `nodes` landed.
fn split_child(
    ctx: &Ctx,
    store: &Store,
    args: &LandArgs,
    nodes: &[Node],
    parent: &str,
    run: &mut SplitRun,
) -> Result<bool> {
    let members = nodes.concat();
    if run.used >= args.max_attempts {
        run.rows.push(SplitRow {
            attempt: None,
            parent: Some(parent.to_string()),
            members,
            outcome: format!(
                "not attempted: --max-attempts {} is spent",
                args.max_attempts
            ),
        });
        return Ok(false);
    }
    run.used += 1;
    let mut attempted = Attempted::default();
    let code = run_attempt(ctx, store, args, &members, Some(parent), &mut attempted)?;
    let landed = code == 0;
    run.rows.push(SplitRow {
        attempt: attempted.attempt.clone(),
        parent: Some(parent.to_string()),
        members,
        outcome: if landed {
            "landed".into()
        } else if attempted.gate_failed && nodes.len() > 1 {
            "a gate failed; split".into()
        } else if attempted.gate_failed {
            "a gate failed".into()
        } else {
            format!("refused (exit {code})")
        },
    });
    if landed {
        return Ok(true);
    }
    match (&attempted.attempt, attempted.gate_failed && nodes.len() > 1) {
        (Some(attempt), true) => split_nodes(ctx, store, args, nodes, attempt, run),
        _ => Ok(false),
    }
}

/// What one attempt did, beside its exit code.
#[derive(Default)]
struct Attempted {
    attempt: Option<String>,
    /// A required gate failed: the one outcome splitting answers.
    gate_failed: bool,
    plan: Option<Plan>,
}

/// One attempt at landing `changes`, from plan to completion. A split
/// child names the attempt it was split from.
fn run_attempt(
    ctx: &Ctx,
    store: &Store,
    args: &LandArgs,
    changes: &[String],
    parent: Option<&str>,
    report: &mut Attempted,
) -> Result<i32> {
    let started_at = chrono::Utc::now();
    let mut stage_recorder = crate::verification_timing::LandingStageRecorder::new();
    let planned = match plan(
        ctx,
        store,
        changes,
        args.target.as_deref(),
        args.debt.as_deref(),
        None,
        args.no_trailers,
    )? {
        Ok(planned) => planned,
        Err(refusal) => {
            eprintln!("Cannot land: {}", refusal.message);
            return Ok(refusal.code);
        }
    };
    report.plan = Some(planned.plan.clone());
    let mut pinned = planned.plan;
    let gate_declarations = planned.gates;
    let projected_trailers = planned.projected_trailers;
    let any_stamping = planned.any_stamping;
    let composed_obligations = planned.composed_obligations;
    let member_ids: Vec<String> = pinned
        .members
        .iter()
        .map(|member| member.change_id.clone())
        .collect();
    let observed = observe(ctx, store, &member_ids, &pinned.target_branch)?;

    // Intent, durable before anything moves.
    let attempt = crate::ids::new_identifier();
    report.attempt = Some(attempt.clone());
    let pins = landing_pins(&pinned);
    let mut intent = landing::Intent {
        schema: landing::INTENT_SCHEMA.into(),
        attempt: attempt.clone(),
        phase: landing::Phase::Prepared,
        target_branch: pinned.target_branch.clone(),
        target_before: pinned.target_before.clone(),
        target_after: pinned.target_after.clone(),
        members: pins.clone(),
        composed: Vec::new(),
        parent: parent.map(str::to_string),
        completion: None,
    };
    store.write_landing_intent(&intent)?;
    {
        let _repository_events = stage_recorder.time_lock(|| store.lock_repository_events())?;
        let mut prepared = ctx.event(
            store,
            Store::REPOSITORY_SCOPE,
            Payload::LandingPrepared {
                attempt: attempt.clone(),
                target_branch: pinned.target_branch.clone(),
                target_before: pinned.target_before.clone(),
                members: pins,
                parent: parent.map(str::to_string),
            },
        )?;
        store.append_local_repository_event(&mut prepared)?;
    }
    println!("landing: {attempt}");
    crash_point("prepared");

    let top = pinned
        .members
        .last()
        .context("a plan has members")?
        .change_id
        .clone();
    // A composed attempt replays first, and an attempt with auto-trailers
    // stamps each layer bottom-to-top first: the head it gates is the one it
    // installs. A stack whose members carry distinct per-member trailer
    // obligations also gates per distinct `(gate, declaration_identity)` at
    // the top head so one member's combined receipt never authorizes another.
    let needs_compose = pinned.shape == Shape::Composed || any_stamping;
    let has_distinct_obligations = composed_obligations.len() != gate_declarations.len();
    let mut verification_collector =
        crate::verification_timing::VerificationStageCollector::new(stage_recorder.origin_ns());
    let composed_evidence = if needs_compose || has_distinct_obligations {
        if needs_compose {
            match compose(ctx, store, &mut pinned, &mut intent, &projected_trailers) {
                Ok(Ok(())) => {}
                Ok(Err(refusal)) => {
                    abandon(ctx, store, &attempt, &refusal.message)?;
                    eprintln!("Cannot land: {}; nothing closed", refusal.message);
                    return Ok(refusal.code);
                }
                Err(error) => {
                    abandon(
                        ctx,
                        store,
                        &attempt,
                        &format!("composition failed: {error:#}"),
                    )?;
                    return Err(error);
                }
            }
            crash_point("composed");
        }
        // The gates every member requires run at the landing head, once per
        // distinct `(gate, gate_trailers)` obligation, in a checkout the
        // attempt owns, with no ledger or change lock held.
        verification_collector.begin();
        let gated = gate_composed(
            ctx,
            store,
            &pinned,
            &composed_obligations,
            &top,
            &attempt,
            &mut verification_collector,
        );
        verification_collector.end();
        match gated {
            Ok((0, evidence)) => Some(evidence),
            Ok((_, evidence)) => {
                if let Some(BudgetRefusal::Observed(reason)) = budget_refusal(
                    &pinned,
                    &store.state(&top)?,
                    &SelectedEvidence::Composed(evidence),
                ) {
                    abandon(ctx, store, &attempt, &reason)?;
                    eprintln!("Cannot land: {reason}; nothing closed");
                    return Ok(crate::blockers::Blocker::GatesNotGreen.exit_code());
                }
                report.gate_failed = true;
                let head_label = if needs_compose { "composed" } else { "top" };
                abandon(
                    ctx,
                    store,
                    &attempt,
                    &format!("a required gate failed at the {head_label} head"),
                )?;
                eprintln!(
                    "Cannot land: a required gate failed at the {head_label} head; nothing closed"
                );
                return Ok(crate::blockers::Blocker::GatesNotGreen.exit_code());
            }
            Err(error) => {
                abandon(
                    ctx,
                    store,
                    &attempt,
                    &format!("gates did not run: {error:#}"),
                )?;
                return Err(error);
            }
        }
    } else {
        // One gate run at the top head, with no ledger or change lock held:
        // a gate command may itself run arc.
        verification_collector.begin();
        let gated = super::gatekeeping::verify_landing_stack(
            ctx,
            &top,
            super::gatekeeping::VerifyArgs {
                event: Some(crate::model::GateEvent::Integration),
                all: true,
                parallel: false,
                rerun: false,
                gate: None,
                command: None,
                probe: None,
                brief_version: None,
                probe_phase: None,
                attest: false,
                after_integration: false,
                result: None,
                tested_revision: None,
                execution_host: None,
                runner: None,
                environment: None,
                note: None,
                waive_dirty: None,
                falsified_by: None,
                predicted: None,
                against: None,
                dry_run: false,
                json: false,
                bypass: None,
                landing: Some(attempt.clone()),
            },
            &pinned.target_branch,
            &gate_declarations,
            &mut verification_collector,
        );
        verification_collector.end();
        let gate_code = match gated {
            Ok(code) => code,
            Err(error) => {
                abandon(
                    ctx,
                    store,
                    &attempt,
                    &format!("gates did not run: {error:#}"),
                )?;
                return Err(error);
            }
        };
        if gate_code != 0 {
            let mut state = store.state(&top)?;
            state.target_branch = pinned.target_branch.clone();
            let top_report = ctx.report_for_integration(
                store,
                &state,
                &pinned.target_branch,
                crate::integration::Shape::FfOnly,
            )?;
            if let Some(BudgetRefusal::Observed(reason)) = budget_refusal(
                &pinned,
                &state,
                &SelectedEvidence::Stack(reported_evidence(&top_report)),
            ) {
                abandon(ctx, store, &attempt, &reason)?;
                eprintln!("Cannot land: {reason}; nothing closed");
                return Ok(crate::blockers::Blocker::GatesNotGreen.exit_code());
            }
            report.gate_failed = true;
            abandon(
                ctx,
                store,
                &attempt,
                "a required gate failed at the top head",
            )?;
            eprintln!("Cannot land: a required gate failed at the top head; nothing closed");
            return Ok(crate::blockers::Blocker::GatesNotGreen.exit_code());
        }
        None
    };
    stage_recorder.set_verification(verification_collector.finish_verification());
    stage_recorder.extend_hook_intervals(verification_collector.hook_intervals());
    crash_point("gated");
    #[cfg(debug_assertions)]
    crate::import_authorization::test_rendezvous("landing-gated")?;
    super::pause_until_released("ARC_LAND_PAUSE")?;

    commit(
        ctx,
        store,
        args,
        pinned,
        &observed,
        intent,
        started_at,
        composed_evidence,
        stage_recorder,
    )
}

/// Replay every member the plan marks replayed, in landing order, onto the
/// head the members before it left, and pin the result. Each member's
/// original commits and the commits they landed as are recorded in the
/// intent alone, so nothing outside the attempt resolves a trial commit. A
/// conflict stops the attempt, naming the member and the rebase that gives
/// it a reviewable patchset on the target.
fn compose(
    ctx: &Ctx,
    store: &Store,
    plan: &mut Plan,
    intent: &mut landing::Intent,
    projected_trailers: &[BTreeMap<String, Vec<String>>],
) -> Result<std::result::Result<(), Refusal>> {
    let sign = gitio::commit_gpgsign(&ctx.cwd)?.then_some(None);
    let mut composed = Vec::new();
    let tip = match calculate(
        &ctx.cwd,
        plan,
        projected_trailers,
        sign,
        &mut composed,
        None,
    )? {
        Ok(tip) => tip,
        Err(refusal) => return Ok(Err(refusal)),
    };
    gitio::update_ref(&ctx.cwd, &landing::pin_ref(&intent.attempt), &tip)?;
    plan.tree = Some(gitio::commit_tree(&ctx.cwd, &tip)?);
    plan.target_after = Some(tip.clone());
    intent.target_after = Some(tip.clone());
    intent.composed = composed;
    store.write_landing_intent(intent)?;
    println!("composed: {tip}");
    Ok(Ok(()))
}

/// Compute the ordered parent chain. Only the installing caller pins it.
fn calculate(
    cwd: &Path,
    plan: &Plan,
    projected_trailers: &[BTreeMap<String, Vec<String>>],
    sign: Option<Option<&str>>,
    composed: &mut Vec<landing::ComposedMember>,
    mut inspect: Option<&mut Vec<preview::Layer>>,
) -> Result<std::result::Result<String, Refusal>> {
    let empty_trailers = BTreeMap::new();
    let mut tip = plan.target_before.clone();
    for (index, member) in plan.members.iter().enumerate() {
        let member_trailers = projected_trailers.get(index).unwrap_or(&empty_trailers);
        let (landed, commits) = if member.replayed {
            let replayed_tip = match gitio::replay_range(cwd, &member.base, &member.head, &tip)? {
                gitio::RangeReplay::Replayed { tip } => tip,
                gitio::RangeReplay::Conflict { detail } => {
                    return refuse(
                        crate::blockers::Blocker::NeedsRebase.exit_code(),
                        format!(
                            "{} conflicts when replayed onto {}{}; give it a patchset on \
                             the target with `arc rebase {}`, have it reviewed, and land again",
                            member.change_id,
                            crate::render::short_sha(&tip),
                            if detail.is_empty() {
                                String::new()
                            } else {
                                format!(" ({})", detail.lines().next().unwrap_or_default())
                            },
                            member.change_id
                        ),
                    );
                }
            };
            let original = gitio::git(
                cwd,
                &[
                    "rev-list",
                    "--topo-order",
                    "--reverse",
                    &member.head,
                    &format!("^{}", member.base),
                ],
            )?;
            let replayed = gitio::git(
                cwd,
                &[
                    "rev-list",
                    "--topo-order",
                    "--reverse",
                    &replayed_tip,
                    &format!("^{tip}"),
                ],
            )?;
            let original: Vec<&str> = original.lines().collect();
            let replayed: Vec<&str> = replayed.lines().collect();
            if original.len() != replayed.len() {
                return refuse(
                    crate::blockers::Blocker::NeedsRebase.exit_code(),
                    format!(
                        "{} replayed onto {} as {} commits from {}; give it a patchset on the \
                         target with `arc rebase {}`",
                        member.change_id,
                        crate::render::short_sha(&tip),
                        replayed.len(),
                        original.len(),
                        member.change_id
                    ),
                );
            }
            let replayed_trailers: BTreeMap<String, Vec<String>> = original
                .iter()
                .zip(&replayed)
                .filter_map(|(orig, repl)| {
                    member_trailers
                        .get(*orig)
                        .filter(|lines| !lines.is_empty())
                        .map(|lines| ((*repl).to_string(), lines.clone()))
                })
                .collect();
            if replayed_trailers.is_empty() {
                let pairs = original
                    .iter()
                    .zip(&replayed)
                    .map(|(from, to)| (from.to_string(), to.to_string()))
                    .collect();
                (replayed_tip, pairs)
            } else {
                let (stamped_tip, stamped_pairs) = super::rewrite::stamp_commit_range(
                    cwd,
                    &tip,
                    &replayed_tip,
                    &tip,
                    &replayed_trailers,
                    sign,
                )?;
                let by_replayed: BTreeMap<&str, &str> = stamped_pairs
                    .iter()
                    .map(|(from, to)| (from.as_str(), to.as_str()))
                    .collect();
                let pairs = original
                    .iter()
                    .zip(&replayed)
                    .map(|(from, mid)| {
                        let to = by_replayed.get(mid).copied().unwrap_or(mid);
                        (from.to_string(), to.to_string())
                    })
                    .collect();
                (stamped_tip, pairs)
            }
        } else {
            super::rewrite::stamp_commit_range(
                cwd,
                &member.base,
                &member.head,
                &tip,
                member_trailers,
                sign,
            )?
        };
        let requires_identity = member.replayed_approval.is_some() && member.planned_debt.is_none();
        let identical = if requires_identity || inspect.is_some() {
            gitio::identical_change_diff(cwd, &member.base, &member.head, &tip, &landed)?
        } else {
            false
        };
        if let Some(layers) = inspect.as_deref_mut() {
            layers.push(preview::Layer::read(cwd, member, &tip, &landed, identical)?);
        }
        if requires_identity && !identical {
            return refuse(
                crate::blockers::Blocker::NoValidApproval.exit_code(),
                format!("{}'s composed replay changed its reviewed edit (replayed-unread); land with --debt <why> or record and review a rebased patchset", member.change_id),
            );
        }
        composed.push(landing::ComposedMember {
            change_id: member.change_id.clone(),
            parent: tip.clone(),
            tip: landed.clone(),
            commits,
        });
        tip = landed;
    }
    Ok(Ok(tip))
}

/// The checkout a composed attempt gates in: a leased slot when the
/// repository declares `[slots]`, otherwise a worktree of its own under the
/// worktrees directory. Either is released or removed when it drops.
enum GateCheckout {
    Slot(crate::slots::HeldSlot, std::path::PathBuf),
    Scratch(super::gatekeeping::ScratchWorktree),
}

impl GateCheckout {
    fn path(&self) -> &std::path::Path {
        match self {
            GateCheckout::Slot(held, _) => &held.path,
            GateCheckout::Scratch(scratch) => &scratch.path,
        }
    }
}

impl Drop for GateCheckout {
    fn drop(&mut self) {
        if let GateCheckout::Slot(held, cwd) = self {
            match crate::slots::release_held(held, cwd) {
                Ok(None) => {}
                Ok(Some(kept)) => eprintln!("warning: {kept}"),
                Err(error) => eprintln!(
                    "warning: {} keeps its lease ({error:#}); once resolved, run `arc slots \
                     release {} --token {}`",
                    held.name, held.name, held.token
                ),
            }
        }
    }
}

fn gate_checkout(ctx: &Ctx, store: &Store, attempt: &str, commit: &str) -> Result<GateCheckout> {
    let toplevel = gitio::toplevel(&ctx.cwd)?;
    if let Some(declaration) = crate::warm_worktree::slot_declaration(&toplevel, true)? {
        let pool = crate::slots::Pool::declared(&ctx.cwd, &declaration)?;
        let branch = format!("landing/{attempt}");
        let leased = crate::slots::lease(
            &ctx.cwd,
            pool,
            &declaration,
            &crate::slots::LeaseRequest {
                wait_for_warm: false,
                change_id: Some(attempt),
                branch: Some(&branch),
                target: commit,
                actor: Some(&ctx.actor),
                session: ctx.session.as_deref(),
            },
        )?;
        let path = crate::config::resolved(&leased.path);
        let states = store.readable_states()?;
        let open_change = states
            .values()
            .filter(|state| state.closure.is_none())
            .find(|state| {
                state.worktree.as_deref().is_some_and(|worktree| {
                    crate::config::resolved(std::path::Path::new(worktree)) == path
                })
            })
            .map(|state| state.change_id.clone());
        let held = leased.hold_detached(&ctx.cwd, &declaration, commit, open_change.as_deref())?;
        println!("slot: {} at {}", held.name, held.path.display());
        return Ok(GateCheckout::Slot(held, ctx.cwd.clone()));
    }
    let path = super::lifecycle::worktree_path_for(&ctx.cwd, &format!("landing-{attempt}"))?;
    Ok(GateCheckout::Scratch(
        super::gatekeeping::ScratchWorktree::create(&ctx.cwd, path, commit)?,
    ))
}

/// Run the gates every member requires, once per distinct obligation, at the
/// composed head, recorded on the top member.
fn gate_composed(
    ctx: &Ctx,
    store: &Store,
    plan: &Plan,
    gates: &[(String, crate::gates::Gate)],
    top: &str,
    attempt: &str,
    collector: &mut crate::verification_timing::VerificationStageCollector,
) -> Result<(i32, super::gatekeeping::LandingEvidence)> {
    let commit = plan.after().to_string();
    let tree = plan.installed_tree().to_string();
    let confinement = crate::confinement::at(&ctx.cwd, &plan.target_before)?;
    let _confinement = crate::confinement::Scope::new(&confinement);
    let checkout_start = crate::verification_timing::monotonic_ns();
    let checkout = gate_checkout(ctx, store, attempt, &commit)?;
    let checkout_end = crate::verification_timing::monotonic_ns();
    let preparation_ms = match &checkout {
        GateCheckout::Scratch(scratch) => {
            if let Some((start, end)) = scratch.hook_interval {
                collector.record_hook(Some(start), Some(end));
            }
            if let Some((start, end)) = scratch.preparation_interval {
                collector.record_prepare(Some(start), Some(end));
            }
            scratch.preparation_ms
        }
        GateCheckout::Slot(_, _) => {
            collector.record_prepare(checkout_start, checkout_end);
            0
        }
    };
    super::gatekeeping::verify_landing_head(
        ctx,
        store,
        super::gatekeeping::LandingGateRun {
            change_id: top,
            gates,
            commit: &commit,
            tree: &tree,
            checkout: checkout.path(),
            attempt,
            preparation_ms,
        },
        collector,
    )
}

/// Revalidate under the commit guards, authorize, move the target, and
/// publish the completion.
#[allow(clippy::too_many_arguments)]
fn commit(
    ctx: &Ctx,
    store: &Store,
    args: &LandArgs,
    pinned: Plan,
    observed: &serde_json::Value,
    mut intent: landing::Intent,
    started_at: chrono::DateTime<chrono::Utc>,
    composed_evidence: Option<super::gatekeeping::LandingEvidence>,
    mut stage_recorder: crate::verification_timing::LandingStageRecorder,
) -> Result<i32> {
    let attempt = intent.attempt.clone();
    let _authority = stage_recorder.time_lock(|| crate::replica::lock(store))?;
    if let Some(refusal) = crate::replica::integration_refusal(store)? {
        abandon(
            ctx,
            store,
            &attempt,
            &format!("integration authority: {refusal}"),
        )?;
        eprintln!("Cannot land: {refusal}");
        return Ok(crate::replica::INTEGRATION_AUTHORITY_EXIT_CODE);
    }
    let _target = stage_recorder.time_lock(|| store.lock_target(&pinned.target_branch))?;
    let _graph = stage_recorder.time_lock(|| store.lock_graph())?;
    let mut sorted: Vec<&String> = pinned
        .members
        .iter()
        .map(|member| &member.change_id)
        .collect();
    sorted.sort();
    let mut _transitions = Vec::new();
    for change_id in sorted {
        _transitions.push(stage_recorder.time_lock(|| store.lock_transition(change_id))?);
    }
    let _repository_events = stage_recorder.time_lock(|| store.lock_repository_events())?;

    let references: Vec<String> = pinned
        .members
        .iter()
        .map(|member| member.change_id.clone())
        .collect();
    let now = observe(ctx, store, &references, &pinned.target_branch)?;
    if let Some(field) = moved_observation(observed, &now) {
        abandon_locked(ctx, store, &attempt, &format!("stale-{field}"))?;
        bail!("{field} moved while landing {attempt} was gated; nothing closed, land again");
    }
    let mut fresh = match plan(
        ctx,
        store,
        &references,
        Some(&pinned.target_branch),
        args.debt.as_deref(),
        Some(&attempt),
        args.no_trailers,
    )? {
        Ok(fresh) => fresh,
        Err(refusal) => {
            abandon_locked(ctx, store, &attempt, &format!("stale: {}", refusal.message))?;
            eprintln!("Cannot land: {}; nothing closed", refusal.message);
            return Ok(refusal.code);
        }
    };
    // A plan does not replay or stamp; the head this attempt composed or
    // stamped is its own.
    if !intent.composed.is_empty() && fresh.plan.shape == pinned.shape {
        if fresh.plan.shape == Shape::Stack && fresh.plan.tree != pinned.tree {
            abandon_locked(ctx, store, &attempt, "stale-tree")?;
            bail!("tree moved while landing {attempt} was gated; nothing closed, land again");
        }
        fresh.plan.target_after = pinned.target_after.clone();
        fresh.plan.tree = pinned.tree.clone();
    }
    if let Some(field) = moved_field(&pinned, &fresh.plan)? {
        abandon_locked(ctx, store, &attempt, &format!("stale-{field}"))?;
        bail!("{field} moved while landing {attempt} was gated; nothing closed, land again");
    }
    #[cfg(debug_assertions)]
    crate::import_authorization::test_rendezvous("landing-revalidated")?;
    let plan = fresh.plan;
    let top_index = plan.members.len() - 1;
    let top_report = &fresh.reports[top_index];
    let top_state = &fresh.states[top_index];
    let selected_evidence = match &composed_evidence {
        Some(evidence) => SelectedEvidence::Composed(evidence.clone()),
        None => SelectedEvidence::Stack(reported_evidence(top_report)),
    };
    if let Some(BudgetRefusal::MissingReceipt(reason) | BudgetRefusal::Observed(reason)) =
        budget_refusal(&plan, top_state, &selected_evidence)
    {
        abandon_locked(ctx, store, &attempt, &reason)?;
        eprintln!("Cannot land: {reason}; nothing closed");
        return Ok(crate::blockers::Blocker::GatesNotGreen.exit_code());
    }
    let mut gate_evidence: BTreeMap<String, String> = BTreeMap::new();
    if let Some(composed) = &composed_evidence {
        for member in &plan.members {
            for (name, identity) in &member.gates {
                if !composed.contains_key(&(name.clone(), identity.clone())) {
                    abandon_locked(
                        ctx,
                        store,
                        &attempt,
                        "a required gate has no evidence at the composed head",
                    )?;
                    eprintln!(
                        "Cannot land: gate {name} for {} has no evidence at the composed head; nothing closed",
                        member.change_id
                    );
                    return Ok(crate::blockers::Blocker::GatesNotGreen.exit_code());
                }
            }
        }
        // Top-level summary retains one receipt per gate name, preferring the
        // top member's receipt while each member's authorization carries its own.
        for name in plan.gates.keys() {
            let receipt = plan
                .members
                .iter()
                .rev()
                .find_map(|member| {
                    member
                        .gates
                        .get(name)
                        .and_then(|identity| composed.get(&(name.clone(), identity.clone())))
                })
                .cloned();
            if let Some(receipt) = receipt {
                gate_evidence.insert(name.clone(), receipt);
            }
        }
    }
    for gate in top_report
        .gates
        .iter()
        .filter(|_| composed_evidence.is_none())
    {
        if !plan.gates.contains_key(&gate.name) {
            continue;
        }
        match (&gate.evidence_event_id, gate.green_at_head) {
            (Some(evidence), true) => {
                gate_evidence.insert(gate.name.clone(), evidence.clone());
            }
            _ => {
                abandon_locked(
                    ctx,
                    store,
                    &attempt,
                    "a required gate is not green at the top head",
                )?;
                eprintln!(
                    "Cannot land: gate {} is not green at the top head; nothing closed",
                    gate.name
                );
                return Ok(crate::blockers::Blocker::GatesNotGreen.exit_code());
            }
        }
    }
    if let Some(missing) = plan
        .gates
        .keys()
        .find(|name| !gate_evidence.contains_key(*name))
    {
        abandon_locked(
            ctx,
            store,
            &attempt,
            "a required gate has no evidence at the top head",
        )?;
        eprintln!("Cannot land: gate {missing} has no evidence at the top head; nothing closed");
        return Ok(crate::blockers::Blocker::GatesNotGreen.exit_code());
    }

    // The checkout the target is installed in, when one holds it.
    let checkout = gitio::worktree_for_branch(&ctx.cwd, &plan.target_branch)?;
    if let Some(path) = &checkout {
        let checkout = crate::integration::TargetCheckout {
            path: path.clone(),
            switch_from: None,
        };
        let refusal = (|| -> Result<()> {
            if gitio::fresh_read(|| gitio::head(path))? != plan.target_before {
                bail!("{} is not at {}", path.display(), plan.target_before);
            }
            super::gatekeeping::checkout_tracked_dirt(path)?;
            super::gatekeeping::checkout_writes(
                &checkout,
                &plan.target_before,
                Some(plan.installed_tree()),
            )
        })();
        if let Err(error) = refusal {
            abandon_locked(ctx, store, &attempt, &format!("target checkout: {error:#}"))?;
            return Err(error);
        }
    }
    for state in &fresh.states {
        if let Some(worktree) = state.worktree.as_deref() {
            crate::journal::promote_worktree_spool(ctx, std::path::Path::new(worktree));
        }
    }

    // Authorize: the exact completion and its basis are saved before the
    // target moves.
    // Planned against the change as its ledger holds it, not the projection
    // that already reads the planned declaration.
    let debts: Vec<Option<super::audit::DebtPlan>> = plan
        .members
        .iter()
        .map(|member| {
            member
                .planned_debt
                .as_ref()
                .map(|debt| {
                    let mut recorded = store.state(&member.change_id)?;
                    recorded.target_branch = plan.target_branch.clone();
                    match (debt.kind, &member.replayed_approval) {
                        (crate::model::DebtMissing::ReplayedUnread, Some(approval)) => {
                            let landed = intent
                                .composed
                                .iter()
                                .find(|composed| composed.change_id == member.change_id)
                                .context("a replayed member has a composed record")?;
                            super::audit::plan_replayed_debt(
                                ctx,
                                store,
                                &recorded,
                                &debt.reason,
                                crate::model::ReplayedRead {
                                    approval: approval.clone(),
                                    base: member.base.clone(),
                                    parent: landed.parent.clone(),
                                },
                            )
                        }
                        _ => super::audit::plan_debt(
                            ctx,
                            store,
                            &recorded,
                            &debt.reason,
                            None,
                            &super::audit::IneligibleInputs::default(),
                        ),
                    }
                })
                .transpose()
                .map(|plan| plan.filter(|plan| plan.restated_event_id().is_none()))
        })
        .collect::<Result<_>>()?;
    let reserved = debts.iter().filter(|debt| debt.is_some()).count() + plan.members.len() + 1;
    let lander = ctx
        .event(
            store,
            Store::REPOSITORY_SCOPE,
            Payload::LandingAbandoned {
                attempt: attempt.clone(),
                reason: String::new(),
            },
        )?
        .into_event();
    // Each member's own landed range: where its first commit was placed and
    // its last landed commit.
    let landed_range = |index: usize| -> (String, String) {
        let member = &plan.members[index];
        intent
            .composed
            .iter()
            .find(|composed| composed.change_id == member.change_id)
            .map(|composed| (composed.parent.clone(), composed.tip.clone()))
            .unwrap_or_else(|| (member.base.clone(), member.head.clone()))
    };
    let built = |ids: Vec<String>| -> Result<landing::Intent> {
        let mut ids = ids.into_iter();
        let mut debt_ids = Vec::new();
        for debt in &debts {
            debt_ids.push(debt.as_ref().map(|_| ids.next().expect("reserved")));
        }
        let closure_ids: Vec<String> = plan
            .members
            .iter()
            .map(|_| ids.next().expect("reserved"))
            .collect();
        let completion_id = ids.next().expect("reserved");
        let mut landed = Vec::new();
        for (index, member) in plan.members.iter().enumerate() {
            let state = &fresh.states[index];
            let report = &fresh.reports[index];
            let approval = crate::integration::approval(state, report, &member.patchset_id);
            let mut prerequisites = super::gatekeeping::prerequisite_closures(store, state)?;
            for prerequisite in &member.prerequisites {
                if prerequisite.satisfied_by != "landing" {
                    continue;
                }
                let position = plan
                    .members
                    .iter()
                    .position(|other| other.change_id == prerequisite.change_id)
                    .context("a landing prerequisite is a member")?;
                prerequisites.push(crate::model::PrerequisiteClosure {
                    change_id: prerequisite.change_id.clone(),
                    closure_event_id: closure_ids[position].clone(),
                    integrated_commit: Some(landed_range(position).1),
                    landing: Some(attempt.clone()),
                });
            }
            let selected_verdict_provenance = approval
                .verdict_event_id
                .as_ref()
                .and_then(|id| {
                    state
                        .verdicts
                        .iter()
                        .find(|verdict| &verdict.event_id == id)
                })
                .map(
                    |verdict| crate::import_authorization::SelectedVerdictProvenance {
                        origin_replica_id: verdict.origin_replica_id.clone(),
                        admission_provenance: state
                            .privilege_scope
                            .as_ref()
                            .map(|scope| scope.provenance(&verdict.event_id))
                            .unwrap_or("legacy-unknown")
                            .into(),
                        receipt: state
                            .privilege_scope
                            .as_ref()
                            .and_then(|scope| scope.admission_for(&verdict.event_id))
                            .cloned(),
                    },
                );
            let debt = match (&debts[index], &debt_ids[index]) {
                (Some(plan_debt), Some(event_id)) => match plan_debt.payload() {
                    Payload::DebtDeclared {
                        reason,
                        patchset_id,
                        missing,
                        coverage,
                        production,
                        ineligible,
                        replayed,
                        ..
                    } => Some(crate::model::LandedDebt {
                        event_id: event_id.clone(),
                        reason: reason.clone(),
                        patchset_id: patchset_id
                            .clone()
                            .unwrap_or_else(|| member.patchset_id.clone()),
                        missing: *missing,
                        coverage: coverage.clone(),
                        production: production.clone(),
                        ineligible: ineligible.clone(),
                        replayed: replayed.clone(),
                    }),
                    _ => None,
                },
                _ => None,
            };
            let declarations = fresh.declarations[index].clone();
            let (range_base, integrated_commit) = landed_range(index);
            let replayed_approval =
                if member.replayed_approval.is_some() && member.planned_debt.is_none() {
                    let carried = report.replayed_approval.as_ref();
                    Some(crate::model::ReplayedIdentical {
                        kind: crate::model::ReplayApprovalKind::ReplayedIdentical,
                        reviewed_patchset: carried.map_or_else(
                            || member.patchset_id.clone(),
                            |read| read.reviewed_patchset.clone(),
                        ),
                        reviewed_base: carried
                            .map_or_else(|| member.base.clone(), |read| read.reviewed_base.clone()),
                        replayed_base: range_base.clone(),
                    })
                } else {
                    report.replayed_approval.clone().filter(|_| {
                        approval.verdict_event_id.is_some() && !report.approval_waived_by_debt
                    })
                };
            let member_gate_evidence: BTreeMap<String, String> = member
                .gates
                .iter()
                .filter_map(|(name, identity)| {
                    composed_evidence
                        .as_ref()
                        .and_then(|composed| composed.get(&(name.clone(), identity.clone())))
                        .or_else(|| gate_evidence.get(name))
                        .map(|evidence| (name.clone(), evidence.clone()))
                })
                .collect();
            let mut member_gate_budget_authorizations = BTreeMap::new();
            for (name, constraint) in &member.gate_budgets {
                if constraint.budget_ms.is_none() && constraint.budget_mode.is_legacy() {
                    continue;
                }
                let Some(evidence_id) = member_gate_evidence.get(name) else {
                    continue;
                };
                let (outcome, timing) = top_state
                    .verifications
                    .iter()
                    .find(|receipt| &receipt.event_id == evidence_id)
                    .map(|receipt| {
                        (
                            crate::gate_budget::ExecutionOutcome::from_receipt(
                                receipt.result,
                                receipt.timed_out,
                            ),
                            &receipt.timing,
                        )
                    })
                    .or_else(|| {
                        top_report
                            .gates
                            .iter()
                            .find(|gate| &gate.name == name)
                            .map(|gate| {
                                (
                                    crate::gate_budget::ExecutionOutcome::completed_pass(),
                                    &gate.timing,
                                )
                            })
                    })
                    .with_context(|| {
                        format!(
                            "{}: gate {name}: selected receipt {evidence_id} missing when recording landing authorization",
                            member.change_id
                        )
                    })?;
                let decision = crate::gate_budget::decide_destination(
                    outcome,
                    &crate::gate_budget::DestinationBudgetPolicy {
                        budget_ms: constraint.budget_ms,
                        budget_sources: &constraint.sources,
                        mode: constraint.budget_mode,
                        mode_sources: &constraint.budget_mode_sources,
                        surface: crate::gate_budget::BudgetSurface::Integration,
                        suspension: crate::gate_suspension::current(
                            constraint.suspension.as_deref(),
                        ),
                    },
                    timing,
                );
                anyhow::ensure!(
                    decision.accepted(),
                    "{}: gate {name}: budget decision refused when recording landing authorization ({})",
                    member.change_id,
                    decision.basis.as_str()
                );
                member_gate_budget_authorizations.insert(
                    name.clone(),
                    crate::model::GateBudgetAuthorization::from_decision(&decision),
                );
            }
            landed.push(crate::model::LandedMember {
                change_id: member.change_id.clone(),
                closure_event_id: closure_ids[index].clone(),
                source_patchset_id: member.patchset_id.clone(),
                source_head: member.head.clone(),
                range_base,
                integrated_commit,
                authorization: crate::model::AuthorizationBasis {
                    reviewed_with_findings: report.reviewed_with_findings.clone(),
                    replayed_approval,
                    budget_rules: declarations.budget_rules,
                    selected_verdict_provenance,
                    verdict_event_id: approval.verdict_event_id,
                    external_verdict: approval.external_verdict,
                    verdict_provisional: approval.verdict_provisional,
                    gate_evidence: member_gate_evidence,
                    gate_budget_authorizations: member_gate_budget_authorizations,
                    prerequisites,
                    provisional_prerequisites: Vec::new(),
                    blocking_findings: report.open_blocking_findings.clone(),
                    holds: report
                        .holds
                        .iter()
                        .map(|hold| hold.hold_event_id.clone())
                        .collect(),
                    gates: declarations.gates,
                    policy: declarations.policy,
                    danger: Some(report.danger.clone()),
                    audit_debt_event_id: debt
                        .as_ref()
                        .map(|debt| debt.event_id.clone())
                        .or(approval.audit_debt_event_id),
                },
                debt,
            });
        }
        let mut completion = lander.clone();
        completion.event_id = completion_id;
        completion.created_at = chrono::Utc::now();
        completion.stamp_invocation();
        completion.payload = Payload::LandingCompleted {
            attempt: attempt.clone(),
            target_branch: plan.target_branch.clone(),
            target_before: plan.target_before.clone(),
            target_after: plan.after().to_string(),
            tree: plan.installed_tree().to_string(),
            gate_evidence: gate_evidence.clone(),
            members: landed,
            started_at: Some(started_at),
            stage_timings: stage_recorder.build().map(Box::new),
        };
        let mut authorized = intent.clone();
        authorized.phase = landing::Phase::Authorized;
        authorized.completion = Some(completion);
        Ok(authorized)
    };
    intent = store.reserve_landing_ids(reserved, built)?;
    crash_point("authorized");

    // Apply: the target and the applied ref move in one transaction.
    let target_ref = format!("refs/heads/{}", plan.target_branch);
    let applied = landing::applied_ref(&attempt);
    let ref_start = crate::verification_timing::monotonic_ns();
    if let Err(error) = gitio::update_refs(
        &ctx.cwd,
        &[
            gitio::RefUpdate {
                name: target_ref.clone(),
                old: plan.target_before.clone(),
                new: plan.after().to_string(),
            },
            gitio::RefUpdate {
                name: applied.clone(),
                old: gitio::absent_oid(plan.after()),
                new: plan.after().to_string(),
            },
        ],
    ) {
        abandon_locked(
            ctx,
            store,
            &attempt,
            &format!("target did not move: {error:#}"),
        )?;
        return Err(error.context("the target did not move; nothing closed"));
    }
    crash_point("moved");
    if let Err(error) = reconcile_checkout(
        &ctx.cwd,
        checkout.as_deref(),
        &plan.target_branch,
        &plan.target_before,
        plan.after(),
    ) {
        let rollback = gitio::update_refs(
            &ctx.cwd,
            &[
                gitio::RefUpdate {
                    name: target_ref,
                    old: plan.after().to_string(),
                    new: plan.target_before.clone(),
                },
                gitio::RefUpdate {
                    name: applied,
                    old: plan.after().to_string(),
                    new: gitio::absent_oid(plan.after()),
                },
            ],
        );
        return match rollback {
            Ok(()) => {
                abandon_locked(
                    ctx,
                    store,
                    &attempt,
                    &format!("checkout update failed: {error:#}"),
                )?;
                Err(error.context(
                    "the target checkout could not be updated; the target was \
                                   restored and nothing closed",
                ))
            }
            Err(rollback) => Err(error.context(format!(
                "the target checkout could not be updated and restoring the target failed \
                 ({rollback:#}); run `arc land --recover {attempt}`"
            ))),
        };
    }
    let ref_end = crate::verification_timing::monotonic_ns();
    stage_recorder.record_ref_update(ref_start, ref_end);
    if let Some(completion) = intent.completion.as_mut() {
        if let Payload::LandingCompleted { stage_timings, .. } = &mut completion.payload {
            *stage_timings = stage_recorder.build().map(Box::new);
        }
    }
    intent.phase = landing::Phase::Applied;
    store.write_landing_intent(&intent)?;
    crash_point("applied");
    publish(store, &mut intent)?;
    drop(_repository_events);
    record_baseline(ctx, store, &intent)?;
    drop(_transitions);
    drop(_graph);
    drop(_target);
    finish_with_cleanup(ctx, store, &intent, args.cleanup, args.discard, args.json)?;
    Ok(0)
}

/// Bring the target checkout to `after`, where it still holds `before`, and
/// confirm it. A checkout that holds neither is left alone and refused.
fn reconcile_checkout(
    cwd: &std::path::Path,
    checkout: Option<&std::path::Path>,
    target: &str,
    before: &str,
    after: &str,
) -> Result<()> {
    let Some(path) = checkout else {
        return Ok(());
    };
    if gitio::fresh_read(|| gitio::current_branch(path))?.as_deref() != Some(target) {
        bail!("{} no longer holds {target}", path.display());
    }
    // Stat information alone must not read as a modified file.
    let _ = gitio::git(path, &["update-index", "-q", "--refresh"]);
    let index = gitio::git(path, &["write-tree"])?;
    let before_tree = gitio::commit_tree(cwd, before)?;
    let after_tree = gitio::commit_tree(cwd, after)?;
    let worktree_matches_index = gitio::git(path, &["diff-files", "--quiet"]).is_ok();
    if index == before_tree && worktree_matches_index {
        gitio::git(path, &["read-tree", "-u", "-m", before, after])?;
    } else if !(index == after_tree && worktree_matches_index) {
        bail!(
            "{} matches neither {} nor {}; reconcile it by hand",
            path.display(),
            crate::render::short_sha(before),
            crate::render::short_sha(after)
        );
    }
    if gitio::fresh_read(|| gitio::head(path))? != after
        || gitio::git(path, &["write-tree"])? != after_tree
        || gitio::dirt(path)?.tracked
    {
        bail!("{} did not come to {after}", path.display());
    }
    Ok(())
}

/// Append the saved completion and record that it is published.
fn publish(store: &Store, intent: &mut landing::Intent) -> Result<()> {
    let completion = intent
        .completion
        .as_ref()
        .context("an applied landing intent holds its completion")?;
    store.publish_reserved_repository_event(completion)?;
    intent.phase = landing::Phase::Published;
    store.write_landing_intent(intent)
}

fn record_baseline(ctx: &Ctx, store: &Store, intent: &landing::Intent) -> Result<()> {
    let completion = intent
        .completion
        .as_ref()
        .context("a published landing holds its completion")?;
    if let Some(member) = intent.members.last() {
        let state = store.state(&member.change_id)?;
        if let Err(error) = crate::base_pass::record(ctx, store, completion, &state, || {
            let mut declarations = ctx.declarations(&state)?.gates;
            for member in &intent.members {
                let member_state = store.state(&member.change_id)?;
                declarations.owe_also(
                    ctx.declarations(&member_state)?.gates,
                    "landing destination",
                    "landing member",
                );
            }
            Ok(declarations)
        }) {
            eprintln!("warning: landing recorded; baseline unavailable: {error:#}");
        }
    }
    Ok(())
}

/// Cleanup after publication: the applied ref, the intent, and each member's
/// retention pins.
fn finish(ctx: &Ctx, store: &Store, intent: &landing::Intent) -> Result<()> {
    finish_with_cleanup(ctx, store, intent, None, None, false)
}

fn finish_with_cleanup(
    ctx: &Ctx,
    store: &Store,
    intent: &landing::Intent,
    cleanup: Option<bool>,
    discard: Option<crate::style::Discard>,
    json: bool,
) -> Result<()> {
    let completion = intent
        .completion
        .as_ref()
        .context("a published landing intent holds its completion")?;
    println!(
        "landed: {} into {} ({} members)",
        crate::render::short_sha(intent.target_after.as_deref().unwrap_or_default()),
        intent.target_branch,
        intent.members.len()
    );
    println!("event: {}", completion.event_id);
    let mut landed_states = Vec::new();
    for member in &intent.members {
        if let Err(error) =
            super::gatekeeping::release_retention_refs(ctx, &member.change_id, Some(&member.head))
        {
            eprintln!(
                "warning: {} landed; retention cleanup failed: {error:#}",
                member.change_id
            );
        }
        if let Ok(state) = store.state(&member.change_id) {
            landed_states.push(state);
        }
    }
    super::gatekeeping::advise_plan_promotions_for(store, &landed_states);
    let landed_refs: Vec<&ChangeState> = landed_states.iter().collect();
    crate::host::t3::emit_settle_cues(&landed_refs, json);
    let applied = landing::applied_ref(&intent.attempt);
    if gitio::fresh_read(|| gitio::ref_value(&ctx.cwd, &applied))?.is_some() {
        gitio::delete_ref(&ctx.cwd, &applied)?;
    }
    release_pin(&ctx.cwd, &intent.attempt)?;
    store.clear_landing_intent(&intent.attempt)?;
    if cleanup == Some(true) {
        cleanup_landed_members(ctx, store, intent, discard);
    }
    Ok(())
}

fn cleanup_landed_members(
    ctx: &Ctx,
    store: &Store,
    intent: &landing::Intent,
    discard: Option<crate::style::Discard>,
) {
    let flags = crate::style::StyleFlags {
        cleanup: Some(true),
        discard,
        ..Default::default()
    };
    let style = match crate::policy::load_at(&ctx.cwd, &intent.target_before)
        .and_then(|policy| crate::style::resolved_style_with_policy(&policy, flags))
    {
        Ok(resolved) => super::gatekeeping::CleanupStyle {
            enabled: resolved.cleanup(),
            discard: resolved.discard(),
            disposable: resolved.disposable(),
        },
        Err(error) => {
            eprintln!(
                "warning: landing recorded; cleanup policy unavailable at {}: {error:#}",
                crate::render::short_sha(&intent.target_before)
            );
            super::gatekeeping::CleanupStyle {
                enabled: true,
                discard: discard.unwrap_or(crate::style::Discard::Artifacts),
                disposable: Vec::new(),
            }
        }
    };
    if !style.enabled {
        return;
    }
    let target = gitio::primary_worktree(&ctx.cwd).unwrap_or_else(|_| ctx.cwd.clone());
    for member in &intent.members {
        let state = match store.state(&member.change_id) {
            Ok(state) => state,
            Err(error) => {
                eprintln!(
                    "warning: landing recorded; cleanup could not load {}: {error:#}",
                    member.change_id
                );
                continue;
            }
        };
        super::slots::release_change_slot(
            ctx,
            store,
            &state,
            intent.target_after.as_deref(),
            Some(&state.branch),
        );
        super::gatekeeping::cleanup_landed_member(ctx, &state, &target, &ctx.cwd, &style);
    }
}

/// Drop the pin on a composed attempt's head: the target holds it once the
/// attempt completed, and nothing should once it was abandoned.
fn release_pin(cwd: &std::path::Path, attempt: &str) -> Result<()> {
    let pin = landing::pin_ref(attempt);
    if gitio::fresh_read(|| gitio::ref_value(cwd, &pin))?.is_some() {
        gitio::delete_ref(cwd, &pin)?;
    }
    Ok(())
}

/// Record that the attempt closes nothing. The caller holds no
/// repository-events lock.
fn abandon(ctx: &Ctx, store: &Store, attempt: &str, reason: &str) -> Result<()> {
    let _repository_events = store.lock_repository_events()?;
    abandon_locked(ctx, store, attempt, reason)
}

/// `abandon`, for a caller holding the repository-events lock.
fn abandon_locked(ctx: &Ctx, store: &Store, attempt: &str, reason: &str) -> Result<()> {
    let landings = Landings::from_events(store.repository_events()?.iter());
    if landings.completion(attempt).is_none() && landings.abandonment(attempt).is_none() {
        let mut event = ctx.event(
            store,
            Store::REPOSITORY_SCOPE,
            Payload::LandingAbandoned {
                attempt: attempt.to_string(),
                reason: reason.to_string(),
            },
        )?;
        store.append_local_repository_event(&mut event)?;
        println!("landing {attempt} abandoned: {reason}");
    }
    release_pin(&ctx.cwd, attempt)?;
    store.clear_landing_intent(attempt)
}

/// The attempt's target and members, from its intent or its prepared event.
fn attempt_facts(store: &Store, attempt: &str) -> Result<(String, String, String, Vec<String>)> {
    if let Some(intent) = store.landing_intent(attempt)? {
        return Ok((
            intent.target_branch,
            intent.target_before,
            intent.target_after.unwrap_or_default(),
            intent
                .members
                .into_iter()
                .map(|member| member.change_id)
                .collect(),
        ));
    }
    let landings = Landings::from_events(store.repository_events()?.iter());
    match landings.prepared(attempt).map(|event| &event.payload) {
        Some(Payload::LandingPrepared {
            target_branch,
            target_before,
            members,
            ..
        }) => Ok((
            target_branch.clone(),
            target_before.clone(),
            members
                .last()
                .map(|member| member.head.clone())
                .unwrap_or_default(),
            members
                .iter()
                .map(|member| member.change_id.clone())
                .collect(),
        )),
        _ => bail!("no landing attempt {attempt} is recorded here"),
    }
}

/// Take the commit guards an attempt's recovery or abandonment needs.
fn attempt_locks(
    store: &Store,
    target: &str,
    members: &[String],
) -> Result<Vec<crate::store::TransitionLock>> {
    let mut locks = vec![store.lock_target(target)?, store.lock_graph()?];
    let mut sorted: Vec<&String> = members.iter().collect();
    sorted.sort();
    for member in sorted {
        locks.push(store.lock_transition(member)?);
    }
    locks.push(store.lock_repository_events()?);
    Ok(locks)
}

/// `arc land --recover <attempt>`: publish a saved, authorized completion
/// whose applied ref exists, abandon an attempt that never moved the target,
/// and report anything else without closing anything. A finished attempt
/// frees the slot it leased to gate in.
fn recover(ctx: &Ctx, attempt: &str) -> Result<i32> {
    let code = finish_attempt(ctx, attempt)?;
    if code == 0 {
        super::slots::release_landing_slots(ctx, attempt);
    }
    Ok(code)
}

fn finish_attempt(ctx: &Ctx, attempt: &str) -> Result<i32> {
    let store = ctx.store()?;
    ctx.ensure_declared_actor(&store)?;
    let _authority = crate::replica::lock(&store)?;
    let (target, before, after, members) = attempt_facts(&store, attempt)?;
    let mut locks = attempt_locks(&store, &target, &members)?;
    let landings = Landings::from_events(store.repository_events()?.iter());
    if let Some(completion) = landings.completion(attempt) {
        println!(
            "landing {attempt} is complete: event {}",
            completion.event_id
        );
        let applied = landing::applied_ref(attempt);
        if gitio::fresh_read(|| gitio::ref_value(&ctx.cwd, &applied))?.is_some() {
            gitio::delete_ref(&ctx.cwd, &applied)?;
        }
        release_pin(&ctx.cwd, attempt)?;
        store.clear_landing_intent(attempt)?;
        return Ok(0);
    }
    if let Some(abandoned) = landings.abandonment(attempt) {
        if let Payload::LandingAbandoned { reason, .. } = &abandoned.payload {
            println!("landing {attempt} was abandoned: {reason}");
        }
        release_pin(&ctx.cwd, attempt)?;
        store.clear_landing_intent(attempt)?;
        return Ok(0);
    }
    let intent = store.landing_intent(attempt)?;
    let applied = gitio::fresh_read(|| gitio::ref_value(&ctx.cwd, &landing::applied_ref(attempt)))?;
    let target_now = gitio::fresh_read(|| gitio::branch_head(&ctx.cwd, &target)).ok();
    let authorized = intent
        .as_ref()
        .filter(|intent| intent.phase >= landing::Phase::Authorized && intent.completion.is_some());
    match (authorized, applied.as_deref(), target_now.as_deref()) {
        (Some(intent), Some(applied), _) if Some(applied) == intent.target_after.as_deref() => {
            let mut intent = intent.clone();
            let checkout = gitio::worktree_for_branch(&ctx.cwd, &target)?;
            if let Err(error) =
                reconcile_checkout(&ctx.cwd, checkout.as_deref(), &target, &before, &after)
            {
                eprintln!(
                    "Cannot recover landing {attempt}: {error:#}; it stays pending until the \
                     checkout holds either side"
                );
                return Ok(1);
            }
            if intent.phase < landing::Phase::Applied {
                intent.phase = landing::Phase::Applied;
                store.write_landing_intent(&intent)?;
            }
            publish(&store, &mut intent)?;
            drop(locks.pop());
            record_baseline(ctx, &store, &intent)?;
            drop(locks);
            finish(ctx, &store, &intent)?;
            Ok(0)
        }
        (_, None, Some(now)) if now == before => {
            abandon_locked(ctx, &store, attempt, "recovered: the target never moved")?;
            Ok(0)
        }
        _ => {
            eprintln!(
                "Cannot recover landing {attempt}: {target} is at {}, the attempt started at {} \
                 and {}; arc did not authorize that movement, so nothing closes. Inspect the \
                 target, then `arc land --abandon {attempt} --reason <why>`",
                target_now
                    .as_deref()
                    .map(crate::render::short_sha)
                    .unwrap_or_else(|| "nothing".into()),
                crate::render::short_sha(&before),
                if applied.is_some() {
                    "its applied ref has no authorized completion".to_string()
                } else {
                    "its applied ref is absent".to_string()
                }
            );
            Ok(1)
        }
    }
}

/// `arc land --abandon <attempt> --reason <why>`.
fn abandon_command(ctx: &Ctx, attempt: &str, reason: &str) -> Result<i32> {
    let store = ctx.store()?;
    ctx.ensure_declared_actor(&store)?;
    let _authority = crate::replica::lock(&store)?;
    let (target, _, _, members) = attempt_facts(&store, attempt)?;
    let locks = attempt_locks(&store, &target, &members)?;
    let landings = Landings::from_events(store.repository_events()?.iter());
    if landings.completion(attempt).is_some() {
        bail!("landing {attempt} completed; there is nothing to abandon");
    }
    if gitio::fresh_read(|| gitio::ref_value(&ctx.cwd, &landing::applied_ref(attempt)))?.is_some() {
        bail!("landing {attempt} moved its target; finish it with `arc land --recover {attempt}`");
    }
    abandon_locked(ctx, &store, attempt, reason)?;
    drop(locks);
    super::slots::release_landing_slots(ctx, attempt);
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{DangerRule, DangerScope, Event, Payload};
    use chrono::Utc;

    fn init_repo(dir: &Path) {
        gitio::git(dir, &["init", "-q", "-b", "master"]).unwrap();
        gitio::git(dir, &["config", "user.name", "Test"]).unwrap();
        gitio::git(dir, &["config", "user.email", "test@example.com"]).unwrap();
    }

    fn commit_file(dir: &Path, name: &str, body: &str, msg: &str) -> String {
        std::fs::write(dir.join(name), body).unwrap();
        gitio::git(dir, &["add", name]).unwrap();
        gitio::git(dir, &["commit", "-q", "-m", msg]).unwrap();
        gitio::git(dir, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string()
    }

    fn make_event(payload: Payload, harness: Option<&str>, model: Option<&str>) -> Event {
        Event {
            schema_version: crate::model::SCHEMA_VERSION,
            event_id: crate::ids::new_identifier(),
            repository_id: "repo".to_string(),
            change_id: "chg-scoped".to_string(),
            created_at: Utc::now(),
            actor: "Lead <lead@example.com>".to_string(),
            actor_source: Some(crate::model::ActorSource::Flag),
            operator: None,
            on_behalf_of: None,
            harness: harness.map(str::to_string),
            session: harness.map(|_| "sess-1".to_string()),
            model: model.map(str::to_string),
            model_provenance: Default::default(),
            session_link: None,
            session_resolution: None,
            session_resolution_reason: None,
            invocation_id: None,
            invocation_elapsed_ms: None,
            invocation_gated_ms: None,
            payload,
        }
    }

    #[test]
    fn composed_landing_scopes_contribution_trailers_per_commit() {
        let dir = tempfile::tempdir().unwrap();
        init_repo(dir.path());
        let base = commit_file(dir.path(), "root.txt", "root\n", "chore: root");

        // Advance master so the branch must be replayed during composed landing.
        let target_head = commit_file(dir.path(), "upstream.txt", "up\n", "chore: upstream");

        gitio::git(dir.path(), &["checkout", "-q", "-b", "arc/scoped", &base]).unwrap();
        let c1 = commit_file(dir.path(), "c1.txt", "one\n", "feat: first phase");
        let c2 = commit_file(dir.path(), "c2.txt", "two\n", "fix: repair phase");

        let opened: Payload = serde_json::from_value(serde_json::json!({
            "event_type": "change-opened",
            "slug": "scoped",
            "title": "Scoped trailers",
            "profile": "default",
            "target_branch": "master",
            "branch": "arc/scoped",
            "base": base,
        }))
        .unwrap();
        let ps1: Payload = serde_json::from_value(serde_json::json!({
            "event_type": "patchset-added",
            "patchset_id": "ps-01",
            "base": base,
            "head": c1,
            "contributors": ["codex:gpt-5#high"],
        }))
        .unwrap();
        let ps2: Payload = serde_json::from_value(serde_json::json!({
            "event_type": "patchset-added",
            "patchset_id": "ps-02",
            "base": base,
            "head": c2,
            "contributors": ["claude:sonnet#high"],
        }))
        .unwrap();
        let orch_phase2: Payload = serde_json::from_value(serde_json::json!({
            "event_type": "change-roles-asserted",
            "asserted": {
                "Orchestrated-by": ["antigravity:neon#high"]
            },
            "withdrawn": {},
        }))
        .unwrap();
        let verdict: Payload = serde_json::from_value(serde_json::json!({
            "event_type": "verdict-recorded",
            "patchset_id": "ps-02",
            "verdict": "approved",
            "body": "looks good",
        }))
        .unwrap();

        let events = vec![
            make_event(opened, None, None),
            make_event(ps1, Some("codex"), Some("gpt-5#high")),
            make_event(orch_phase2, None, None),
            make_event(ps2, Some("claude"), Some("sonnet#high")),
            make_event(verdict, Some("claude"), Some("opus#high")),
        ];
        let state = crate::state::reduce(&events).unwrap();
        let policy = crate::policy::PolicyFile::default();
        let danger = DangerScope {
            dangerous: false,
            rule: DangerRule::NotDeclared,
            paths: Vec::new(),
            opening_range: None,
            effective_range: None,
        };

        // Preview for a replayed landing withholds `Reviewed-by:` and scopes
        // each commit's `Implemented-by:` and `Orchestrated-by:` to its phase.
        let preview = crate::commands::rewrite::preview_range_trailers_for_landing(
            dir.path(),
            &state,
            &policy,
            &danger,
            &base,
            &c2,
            false,
        )
        .unwrap();
        let c1_lines = preview.per_commit.get(&c1).cloned().unwrap_or_default();
        let c2_lines = preview.per_commit.get(&c2).cloned().unwrap_or_default();
        assert!(
            c1_lines
                .iter()
                .any(|l| l == "Implemented-by: codex:gpt-5#high"),
            "c1 should carry phase-1 implementer: {c1_lines:?}"
        );
        assert!(
            !c1_lines.iter().any(|l| l.contains("claude:sonnet#high")),
            "c1 must not receive repair contributor: {c1_lines:?}"
        );
        assert!(
            !c1_lines.iter().any(|l| l.starts_with("Orchestrated-by:")),
            "c1 must not receive phase-2 orchestrator: {c1_lines:?}"
        );
        assert!(
            !c1_lines.iter().any(|l| l.starts_with("Reviewed-by:")),
            "replayed c1 must not receive Reviewed-by: {c1_lines:?}"
        );
        assert!(
            c2_lines
                .iter()
                .any(|l| l == "Implemented-by: claude:sonnet#high"),
            "c2 should carry repair implementer: {c2_lines:?}"
        );
        assert!(
            c2_lines
                .iter()
                .any(|l| l == "Orchestrated-by: antigravity:neon#high"),
            "c2 should carry phase-2 orchestrator: {c2_lines:?}"
        );
        assert!(
            !c2_lines.iter().any(|l| l.contains("codex:gpt-5#high")),
            "c2 must not receive phase-1 implementer: {c2_lines:?}"
        );

        // Run `calculate` on a replayed member and verify the actual landed
        // commits keep per-commit scoped trailers.
        let plan = Plan {
            schema: "arc-land-plan/1",
            shape: Shape::Composed,
            target_branch: "master".to_string(),
            target_before: target_head.clone(),
            target_after: None,
            tree: None,
            members: vec![MemberPin {
                change_id: "chg-scoped".to_string(),
                slug: "scoped".to_string(),
                patchset_id: "ps-02".to_string(),
                base: base.clone(),
                head: c2.clone(),
                replayed: true,
                replayed_approval: None,
                branch_head: Some(c2.clone()),
                brief_digest: None,
                verdicts: Vec::new(),
                external_verdicts: Vec::new(),
                approval: ApprovalPin {
                    reviewed_with_findings: None,
                    replayed_approval: None,
                    verdict_event_id: None,
                    external_verdict_event_id: None,
                    debt_event_id: None,
                },
                holds: Vec::new(),
                blocking_findings: Vec::new(),
                debt: None,
                planned_debt: None,
                lands_with: Vec::new(),
                cross_repo_lands_with: Vec::new(),
                prerequisites: Vec::new(),
                gates: BTreeMap::new(),
                gate_budgets: BTreeMap::new(),
                budget_rules: None,
                policy: serde_json::json!({}),
                danger: danger.clone(),
                iterating: false,
                auto_trailers: preview.trailers.clone(),
            }],
            components: vec![vec!["chg-scoped".to_string()]],
            gates: BTreeMap::new(),
            budget_rules: None,
        };
        let mut composed = Vec::new();
        let landed_tip = calculate(
            dir.path(),
            &plan,
            &[preview.per_commit],
            None,
            &mut composed,
            None,
        )
        .unwrap()
        .unwrap_or_else(|r| panic!("unexpected refusal ({}): {}", r.code, r.message));
        assert_eq!(composed.len(), 1);
        assert_eq!(composed[0].commits.len(), 2);
        let landed_c1 = &composed[0].commits[0].1;
        let landed_c2 = &composed[0].commits[1].1;
        assert_eq!(landed_c2, &landed_tip);
        let msg_c1 = gitio::git(dir.path(), &["log", "-1", "--format=%B", landed_c1]).unwrap();
        let msg_c2 = gitio::git(dir.path(), &["log", "-1", "--format=%B", landed_c2]).unwrap();
        assert!(
            msg_c1.contains("Implemented-by: codex:gpt-5#high"),
            "{msg_c1}"
        );
        assert!(!msg_c1.contains("claude:sonnet#high"), "{msg_c1}");
        assert!(!msg_c1.contains("Orchestrated-by:"), "{msg_c1}");
        assert!(!msg_c1.contains("Reviewed-by:"), "{msg_c1}");
        assert!(
            msg_c2.contains("Implemented-by: claude:sonnet#high"),
            "{msg_c2}"
        );
        assert!(
            msg_c2.contains("Orchestrated-by: antigravity:neon#high"),
            "{msg_c2}"
        );
        assert!(!msg_c2.contains("codex:gpt-5#high"), "{msg_c2}");
        assert!(!msg_c2.contains("Reviewed-by:"), "{msg_c2}");
    }
}
