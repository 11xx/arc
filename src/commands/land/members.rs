use super::*;

/// Split a `<project>::<change>` cross-repository reference. Returns `Ok(None)`
/// for a bare same-repository reference, and `Err` for a malformed `::` form.
pub(super) fn parse_cross_repo_ref(raw: &str) -> Result<Option<(&str, &str)>> {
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
pub(super) fn canonical_project_name(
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
pub(super) fn local_project_name(projects: &[crate::registry::Project], cwd: &Path) -> String {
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
pub(super) fn resolve_partner_project(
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
pub(super) struct PlannedRelationWrite {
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
pub(super) fn evaluate_cross_repo_partner(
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
