use super::*;
use crate::operation_println as println;

#[allow(clippy::too_many_arguments)]
pub fn export_bundle(
    ctx: &Ctx,
    reference: &str,
    output: &str,
    since: Option<&str>,
    objects_json: Option<&str>,
    git_bundle: Option<&str>,
    custody_dir: Option<&str>,
    scope: crate::delivery_closure::DeliveryScope,
    json: bool,
) -> Result<()> {
    anyhow::ensure!(
        !json || output != "-",
        "--json requires --output <FILE>; stdout cannot carry both the bundle and its summary"
    );
    let store = ctx.store()?;
    let change_id = store.resolve_change(reference)?;
    let mut files = Vec::new();
    if output != "-" {
        files.push(("--output", Path::new(output)));
    }
    if let Some(path) = objects_json {
        files.push(("--objects-json", Path::new(path)));
    }
    if let Some(path) = git_bundle {
        files.push(("--git-bundle", Path::new(path)));
    }
    bundle_output::check_destinations(&files, custody_dir.map(Path::new))?;
    let closure = crate::delivery_closure::plan_export(&store, &ctx.cwd, &change_id, since, scope)?;
    let mut bundle = Bundle::from_export_closure(&store, &ctx.cwd, &closure)?;
    // The sidecar is staged first because the bundle binds its manifest
    // digest. Nothing is published until every artifact is finished, and the
    // sidecar is published first: a failed export leaves each destination as
    // it was.
    let staged = custody_dir
        .map(|dir| {
            let wanted = crate::delivery_closure::closure_custody(&closure)?;
            crate::custody::export_sidecar(
                &crate::custody::Custody::at(&store.root),
                &change_id,
                &wanted,
                Path::new(dir),
            )
            .with_context(|| format!("cannot write custody sidecar {dir}"))
        })
        .transpose()?;
    bundle.custody = staged
        .as_ref()
        .map(|(exported, _)| exported.binding.clone());
    let (sidecar, staged) = match staged {
        Some((exported, staged)) => (Some(exported), Some(staged)),
        None => (None, None),
    };
    let objects = bundle.objects.as_deref().unwrap_or_default();
    let mut publication = bundle_output::Publication {
        sidecar: staged,
        files: Vec::new(),
        stdout: None,
    };
    if let Some(path) = objects_json {
        let mut bytes = serde_json::to_vec_pretty(&serde_json::json!({
            "schema": "arc-bundle-objects/1",
            "objects": objects,
        }))?;
        bytes.push(b'\n');
        publication.files.push((
            format!("cannot write object list {path}"),
            bundle_output::StagedFile::stage(Path::new(path), &bytes)
                .with_context(|| format!("cannot write object list {path}"))?,
        ));
    }
    let git_bundle_meta = if let Some(path) = git_bundle {
        let (git_bytes, ref_count, sha256) =
            build_companion_git_bundle(&store, &ctx.cwd, &closure, objects)?;
        publication.files.push((
            format!("cannot write Git bundle {path}"),
            bundle_output::StagedFile::stage(Path::new(path), &git_bytes)
                .with_context(|| format!("cannot write Git bundle {path}"))?,
        ));
        Some((path, ref_count, sha256))
    } else {
        None
    };
    let mut counts = BTreeMap::new();
    for object in objects {
        *counts.entry(object.role.as_str()).or_insert(0usize) += 1;
    }
    let summary = counts
        .iter()
        .map(|(role, count)| format!("{role}={count}"))
        .collect::<Vec<_>>()
        .join(" ");
    let bytes = bundle.to_bytes()?;
    let mut reported = format!("events: {}", bundle.event_count);
    if let Some(prefix) = &bundle.since {
        reported.push_str(&format!(
            "\nprefix: {} ({} events)",
            prefix.sha256, prefix.event_count
        ));
    }
    reported.push_str(&format!("\nsha256: {}", bundle.events_sha256));
    reported.push_str(&format!("\nobjects: {} {summary}", objects.len()));
    if let Some((path, ref_count, sha256)) = &git_bundle_meta {
        reported.push_str(&format!(
            "\ngit-bundle: {path} ({ref_count} refs)\ngit-bundle-sha256: {sha256}"
        ));
    }
    if let (Some(exported), Some(dir)) = (&sidecar, custody_dir) {
        reported.push_str(&format!(
            "\ncustody: {} entries, {} available, {} unavailable ({})",
            exported.entries,
            exported.available,
            exported.unavailable,
            if exported.complete() {
                "complete"
            } else {
                "incomplete"
            }
        ));
        reported.push_str(&format!(
            "\ncustody-manifest: {}\ncustody-dir: {dir}",
            exported.binding.manifest_sha256
        ));
    }
    if output == "-" {
        publication.stdout = Some(bytes);
    } else {
        publication.files.push((
            format!("cannot write export bundle {output}"),
            bundle_output::StagedFile::stage(Path::new(output), &bytes)
                .with_context(|| format!("cannot write export bundle {output}"))?,
        ));
    }
    publication.commit()?;
    if json {
        let custody = sidecar.as_ref().map(|exported| {
            serde_json::json!({
                "entries": exported.entries,
                "available": exported.available,
                "unavailable": exported.unavailable,
                "complete": exported.complete(),
                "manifest_sha256": exported.binding.manifest_sha256,
                "directory": custody_dir,
            })
        });
        let git_bundle_json = git_bundle_meta.as_ref().map(|(path, ref_count, sha256)| {
            serde_json::json!({
                "path": path,
                "refs": ref_count,
                "sha256": sha256,
            })
        });
        println!(
            "{}",
            serde_json::json!({
                "schema": "arc-export/1",
                "change_id": change_id,
                "scope": scope.as_str(),
                "inventory": closure.inventory,
                "events": bundle.event_count,
                "prefix": bundle.since,
                "sha256": bundle.events_sha256,
                "objects": { "total": objects.len(), "by_role": counts },
                "git_bundle": git_bundle_json,
                "custody": custody,
                "output": output,
            })
        );
    } else if output == "-" {
        eprintln!("{reported}\noutput: -");
    } else {
        println!("{reported}\noutput: {output}");
    }
    Ok(())
}

/// Assemble a read-only standard Git bundle carrying the closure's branch
/// refs, `refs/arc/{tree,keep,retained,provisional}/<change>/*` pins, matching
/// repository retention/publication pins, and any remaining listed Git objects
/// (such as evaluated trees, keep/retained commits, or rewrite objects not
/// reachable from the branch alone).
fn build_companion_git_bundle(
    store: &Store,
    cwd: &Path,
    closure: &crate::delivery_closure::ExportClosure,
    objects: &[crate::bundle::BundleObject],
) -> Result<(Vec<u8>, usize, String)> {
    let mut missing = Vec::new();
    for object in objects {
        if gitio::object_type(cwd, &object.oid)
            .context("failed to inspect exported Git object")?
            .is_none()
        {
            missing.push(format!("{} ({})", object.oid, object.role));
        }
    }
    if !missing.is_empty() {
        bail!(
            "cannot write --git-bundle: missing local Git objects:\n{}",
            missing.join("\n")
        );
    }

    let mut refs: BTreeMap<String, String> = BTreeMap::new();
    let mut change_ids: Vec<&str> = vec![closure.root_change_id.as_str()];
    for related in &closure.related_changes {
        change_ids.push(related.change_id.as_str());
    }

    let mut branches: BTreeSet<String> = BTreeSet::new();
    for cid in &change_ids {
        if let Ok(state) = store.state(cid) {
            if !state.branch.is_empty() {
                branches.insert(state.branch);
            }
        }
    }
    for branch in branches {
        if let Ok(head) = gitio::branch_head(cwd, &branch) {
            refs.insert(format!("refs/heads/{branch}"), head);
        }
    }

    for cid in &change_ids {
        for prefix in [
            format!("refs/arc/tree/{cid}/"),
            format!("refs/arc/keep/{cid}/"),
            format!("refs/arc/retained/{cid}/"),
            format!("refs/arc/provisional/{cid}/"),
        ] {
            for (name, oid) in gitio::list_refs(cwd, &prefix)? {
                refs.insert(name, oid);
            }
        }
    }

    let closure_oids: BTreeSet<&str> = objects.iter().map(|object| object.oid.as_str()).collect();
    for prefix in ["refs/arc/retained/repository/", "refs/arc/publication/"] {
        for (name, oid) in gitio::list_refs(cwd, prefix)? {
            if closure_oids.contains(oid.as_str()) {
                refs.insert(name, oid);
            }
        }
    }

    let mut covered_oids: BTreeSet<String> = refs.values().cloned().collect();
    for object in objects {
        if covered_oids.insert(object.oid.clone()) {
            refs.insert(
                format!(
                    "refs/arc/delivery/{}/objects/{}",
                    closure.root_change_id, object.oid
                ),
                object.oid.clone(),
            );
        }
    }

    if refs.is_empty() {
        bail!(
            "cannot write --git-bundle: change {} cites no Git objects to bundle",
            closure.root_change_id
        );
    }
    let ref_list: Vec<(String, String)> = refs.into_iter().collect();
    let ref_count = ref_list.len();
    let bytes = gitio::write_git_bundle(cwd, &ref_list)?;
    let sha256 = crate::import_authorization::digest(&bytes);
    Ok((bytes, ref_count, sha256))
}

/// Judge the sidecar a caller supplies against the bundle that binds it.
pub(super) fn load_custody_sidecar(
    validated: &ValidatedBundle,
    dir: Option<&str>,
) -> Result<Option<crate::custody::Sidecar>> {
    let Some(dir) = dir else {
        return Ok(None);
    };
    let referenced = referenced_content(validated);
    crate::custody::load_sidecar(
        Path::new(dir),
        validated.bundle.custody.as_ref(),
        &validated.bundle.change_id,
        &referenced,
    )
    .map(Some)
    .with_context(|| format!("custody sidecar {dir} refused; nothing was imported"))
}

fn referenced_content(
    validated: &ValidatedBundle,
) -> std::collections::BTreeSet<crate::custody::Content> {
    crate::delivery_closure::bundle_custody(validated)
}

#[allow(clippy::too_many_arguments)]
pub fn import_bundle(
    ctx: &Ctx,
    input: &str,
    dry_run: bool,
    provenance_only: bool,
    publisher: Option<&str>,
    received_sha256: Option<&str>,
    custody_dir: Option<&str>,
    json: bool,
) -> Result<crate::import_authorization::ImportResult> {
    let operation = || {
        import_bundle_inner(
            ctx,
            input,
            dry_run,
            provenance_only,
            publisher,
            received_sha256,
            custody_dir,
        )
    };
    if !json {
        return operation();
    }
    let (result, diagnostics) = crate::operation_output::capture(operation);
    let result = result?;
    println!(
        "{}",
        serde_json::json!({
            "schema": "arc-import/1",
            "dry_run": dry_run,
            "published": result.published,
            "exit_code": result.exit_code,
            "introduced_event_ids": result.output.introduced_event_ids,
            "authorization": result.output.authorization,
            "custody": result.output.custody,
            "diagnostics": diagnostics,
        })
    );
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
fn import_bundle_inner(
    ctx: &Ctx,
    input: &str,
    dry_run: bool,
    provenance_only: bool,
    publisher: Option<&str>,
    received_sha256: Option<&str>,
    custody_dir: Option<&str>,
) -> Result<crate::import_authorization::ImportResult> {
    let bytes = if input == "-" {
        let mut bytes = Vec::new();
        std::io::stdin().read_to_end(&mut bytes)?;
        bytes
    } else {
        std::fs::read(input).with_context(|| format!("cannot read import bundle {input}"))?
    };
    crate::import_authorization::verify_received_digest(&bytes, received_sha256)?;
    // Parsing validates every path-bearing ID, checksum, envelope, and
    // patchset field before the local store is inspected or created.
    let validated = Bundle::parse(&bytes)?;
    // The sidecar is judged in full before the store is inspected: a refusal
    // leaves no event, ref or custody file behind.
    let sidecar = load_custody_sidecar(&validated, custody_dir)?;
    import_validated_guarded(
        ctx,
        &bytes,
        &validated,
        dry_run,
        provenance_only,
        publisher,
        received_sha256,
        None,
        sidecar.as_ref(),
    )
}

/// Import a validated bundle. A bundle that binds a custody sidecar the caller
/// did not supply says what that leaves unavailable and how to install it,
/// rather than reading as if custody had arrived.
#[allow(clippy::too_many_arguments)]
pub(super) fn import_validated_guarded(
    ctx: &Ctx,
    bytes: &[u8],
    validated: &ValidatedBundle,
    dry_run: bool,
    provenance_only: bool,
    publisher: Option<&str>,
    received_sha256: Option<&str>,
    before_publish: Option<&dyn Fn() -> Result<()>>,
    sidecar: Option<&crate::custody::Sidecar>,
) -> Result<crate::import_authorization::ImportResult> {
    let mut members = Vec::new();
    let mut admitted = Vec::new();
    let mut introduced = BTreeSet::new();
    if !validated.bundle.related_changes.is_empty() {
        // Preflight the delivered primary change first so refusals and remedies
        // attribute to the delivered change rather than an earlier related member.
        let (primary_preflight, primary_output) = crate::operation_output::capture(|| {
            import_events(
                ctx,
                bytes,
                validated,
                true,
                provenance_only,
                publisher,
                received_sha256,
                None,
                sidecar,
                None,
            )
        });
        let primary_preflight = primary_preflight?;
        if primary_preflight.exit_code != 0 {
            println!("{primary_output}");
            return Ok(primary_preflight);
        }
        let root = Store::resolve_root(&ctx.cwd)?;
        let local_store = Store::repository_id_at(&root)?.map(|repository_id| Store {
            operator_policy_path: crate::policy::operator_path(&ctx.cwd).ok(),
            root: root.clone(),
            repository_id,
            require_declared_actor: false,
            require_declared_actor_sources: Vec::new(),
            review_clearance: Default::default(),
            read_only: true,
        });
        let delivered_closure =
            crate::delivery_closure::analyze_bundle(&ctx.cwd, local_store.as_ref(), validated)?;
        for related in &validated.bundle.related_changes {
            let mut member = Bundle::parse(&related.to_bytes()?)?;
            member.bundle.related_changes = validated
                .bundle
                .related_changes
                .iter()
                .filter(|b| b.change_id != related.change_id)
                .cloned()
                .collect();
            let mut primary = validated.bundle.clone();
            primary.related_changes.clear();
            primary.custody = None;
            primary.delivery_scope = None;
            member.bundle.related_changes.push(primary);
            let (preflight, output) = crate::operation_output::capture(|| {
                import_events(
                    ctx,
                    bytes,
                    &member,
                    true,
                    provenance_only,
                    publisher,
                    received_sha256,
                    None,
                    None,
                    Some(&delivered_closure),
                )
            });
            let preflight = preflight?;
            if dry_run || preflight.exit_code != 0 {
                println!("{output}");
            }
            if preflight.exit_code != 0 {
                return Ok(preflight);
            }
            members.push(member);
        }
        if !dry_run {
            if let Some(guard) = before_publish {
                guard()?;
            }
            for member in &members {
                let mut imported = import_events(
                    ctx,
                    bytes,
                    member,
                    false,
                    provenance_only,
                    publisher,
                    received_sha256,
                    before_publish,
                    None,
                    Some(&delivered_closure),
                )
                .map_err(|error| related_failure(error, &admitted))?;
                introduced.extend(imported.output.introduced_event_ids.iter().cloned());
                if imported.published {
                    admitted.push(member.bundle.change_id.clone());
                }
                if imported.exit_code != 0 {
                    imported.published |= !admitted.is_empty();
                    imported.output.introduced_event_ids = introduced.into_iter().collect();
                    return Ok(imported);
                }
            }
        }
    }
    let mut result = import_events(
        ctx,
        bytes,
        validated,
        dry_run,
        provenance_only,
        publisher,
        received_sha256,
        before_publish,
        sidecar,
        None,
    )
    .map_err(|error| related_failure(error, &admitted))?;
    result.published |= !admitted.is_empty();
    introduced.extend(result.output.introduced_event_ids.iter().cloned());
    result.output.introduced_event_ids = introduced.into_iter().collect();
    if let (0, None, Some(binding)) = (result.exit_code, sidecar, &validated.bundle.custody) {
        let custody = crate::custody::Custody::at(&Store::resolve_root(&ctx.cwd)?);
        let referenced = referenced_content(validated);
        let unavailable = crate::custody::unavailable_among(&custody, &referenced);
        println!(
            "custody: sidecar not supplied; {}",
            crate::custody::unsupplied_note(binding, unavailable)
        );
        result.output.custody = Some(crate::custody::TransferSummary::from_outcome(
            "not-supplied",
            &crate::custody::Outcome {
                installed: 0,
                held: referenced.len() - unavailable,
                unavailable,
            },
            binding,
        ));
    }
    Ok(result)
}

fn related_failure(error: anyhow::Error, admitted: &[String]) -> anyhow::Error {
    if admitted.is_empty() {
        error
    } else {
        crate::model::OperationFailure {
            published: true,
            message: format!(
                "related changes already admitted ({}); {error:#}",
                admitted.join(", ")
            ),
        }
        .into()
    }
}

fn validate_work_reference_ancestry(
    cwd: &Path,
    validated: &ValidatedBundle,
    new_event_ids: &[String],
    rewrites: &crate::rewrite::RewriteMap,
) -> Result<()> {
    let new_ids: BTreeSet<&str> = new_event_ids.iter().map(String::as_str).collect();
    for event in &validated.events {
        if !new_ids.contains(event.event_id.as_str()) {
            continue;
        }
        let Some(Event {
            payload: Payload::VerificationRecorded { timing, .. },
            ..
        }) = &event.typed
        else {
            continue;
        };
        let Some([ancestor, descendant]) = timing
            .work_reference
            .as_deref()
            .and_then(|reference| reference.ancestry.as_ref())
        else {
            continue;
        };
        let resolved_ancestor = rewrites
            .current(ancestor)
            .unwrap_or_else(|_| ancestor.clone());
        let resolved_descendant = rewrites
            .current(descendant)
            .unwrap_or_else(|_| descendant.clone());
        let valid = gitio::is_ancestor(cwd, ancestor, descendant)?
            || (resolved_ancestor != *ancestor
                && gitio::is_ancestor(cwd, &resolved_ancestor, descendant)?)
            || ((resolved_ancestor != *ancestor || resolved_descendant != *descendant)
                && gitio::is_ancestor(cwd, &resolved_ancestor, &resolved_descendant)?);
        if !valid {
            bail!(
                "invalid imported work-reference ancestry on {}: {} is not an ancestor of {}; \
                 nothing was imported",
                event.event_id,
                ancestor,
                descendant
            );
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn import_events(
    ctx: &Ctx,
    bytes: &[u8],
    validated: &ValidatedBundle,
    dry_run: bool,
    provenance_only: bool,
    publisher: Option<&str>,
    received_sha256: Option<&str>,
    before_publish: Option<&dyn Fn() -> Result<()>>,
    sidecar: Option<&crate::custody::Sidecar>,
    delivered_closure: Option<&crate::delivery_closure::BundleClosureAnalysis>,
) -> Result<crate::import_authorization::ImportResult> {
    if let Some(objects) = &validated.bundle.objects {
        let mut missing = Vec::new();
        for object in objects {
            if gitio::object_type(&ctx.cwd, &object.oid)
                .context("failed to check bundled Git object")?
                .is_none()
            {
                missing.push(format!("{} ({})", object.oid, object.role));
            }
        }
        if !missing.is_empty() {
            let report = missing.join("\n");
            if !provenance_only {
                bail!(
                    "missing bundled Git objects:\n{report}\nfetch these objects (for non-branch \
                     objects such as evaluated-tree, keep, or retained pins, export with \
                     `arc replica bundle export {} --output <bundle> --git-bundle <objects.bundle>` and unpack \
                     with `git bundle unbundle <objects.bundle>`) or use --provenance-only; \
                     nothing was imported",
                    validated.bundle.change_id
                );
            }
            println!("warning: provenance-only import is missing Git objects:\n{report}");
        }
    }
    let baselines = validated
        .bundle
        .repository_events
        .iter()
        .filter_map(|value| crate::bundle::parse_typed_event(value).transpose())
        .collect::<Result<Vec<_>>>()?;
    let mut checked = BTreeSet::new();
    for event in &validated.events {
        if let Some(Event {
            payload: Payload::VerificationBaseReused { witness, .. },
            ..
        }) = &event.typed
        {
            let baseline = baselines
                .iter()
                .find_map(|event| match &event.payload {
                    Payload::GateBaselineRecorded { baseline }
                        if event.event_id == witness.baseline_event_id =>
                    {
                        Some(baseline.as_ref())
                    }
                    _ => None,
                })
                .context("imported base pass has no authenticated integration baseline")?;
            witness.validate(baseline, &baseline.profile)?;
            if checked.insert(witness.git_subject()) {
                crate::base_pass::validate_git(&ctx.cwd, witness, baseline)
                    .context("invalid imported base-pass witness; nothing was imported")?;
            }
        }
    }
    let root = Store::resolve_root(&ctx.cwd)?;
    if sidecar.is_some() {
        crate::custody::Custody::at(&root)
            .verify_destination()
            .context("cannot install custody; nothing was imported")?;
    }
    let local_repository_id = Store::repository_id_at(&root)?;
    let local_store = local_repository_id.as_ref().map(|repository_id| Store {
        operator_policy_path: crate::policy::operator_path(&ctx.cwd).ok(),
        root: root.clone(),
        repository_id: repository_id.clone(),
        require_declared_actor: false,
        require_declared_actor_sources: Vec::new(),
        review_clearance: Default::default(),
        read_only: true,
    });
    // A suffix is only meaningful against the prefix it extends, and the
    // checksum of the whole history is what ties the two together.
    verify_bundle_prefix(local_store.as_ref(), validated)?;

    let mut missing_objects = Vec::new();
    let mut pins = Vec::new();
    for patchset in &validated.patchsets {
        if !gitio::commit_exists(&ctx.cwd, &patchset.base)? {
            missing_objects.push((patchset.event_id.clone(), "base", patchset.base.clone()));
        }
        if gitio::commit_exists(&ctx.cwd, &patchset.head)? {
            pins.push((
                gitio::retention_ref(&validated.bundle.change_id, &patchset.patchset_id),
                patchset.head.clone(),
            ));
        } else {
            missing_objects.push((patchset.event_id.clone(), "head", patchset.head.clone()));
        }
    }

    for value in &validated.bundle.events {
        let event: Event = serde_json::from_value(value.clone())?;
        if let Payload::ChangeProvisionallyIntegrated {
            provisional_commit, ..
        } = &event.payload
        {
            if gitio::commit_exists(&ctx.cwd, provisional_commit)? {
                pins.push((
                    crate::provisional::retention_ref(&event.change_id, &event.event_id),
                    provisional_commit.clone(),
                ));
            } else {
                missing_objects.push((
                    event.event_id.clone(),
                    "provisional-merge",
                    provisional_commit.clone(),
                ));
            }
        }
    }
    // A commit a provider reported stays held here when the objects arrived:
    // the ledger cites it, and nothing else need keep it reachable.
    let mut pinned_observed = BTreeSet::new();
    for event in &validated.events {
        if let Some(typed) = &event.typed {
            if let Payload::VerificationRecorded {
                revision,
                against_target,
                tested_tree,
                target_revision,
                ..
            } = &typed.payload
            {
                if let Some(target) = target_revision {
                    if gitio::held_commit(&ctx.cwd, target)? {
                        pins.push((
                            gitio::target_retention_ref(&validated.bundle.change_id, target),
                            target.clone(),
                        ));
                    }
                }
                if let Some(tree) = tested_tree {
                    if gitio::object_type(&ctx.cwd, tree)?.as_deref() == Some("tree") {
                        pins.push((
                            gitio::tree_retention_ref(&validated.bundle.change_id, &event.event_id),
                            tree.clone(),
                        ));
                    }
                }
                if against_target.is_some() && gitio::held_commit(&ctx.cwd, revision)? {
                    pins.push((
                        gitio::merge_retention_ref(&validated.bundle.change_id, revision),
                        revision.clone(),
                    ));
                }
            }
            for commit in crate::forge_round_trip::disclosure_commits(&typed.payload) {
                if gitio::held_commit(&ctx.cwd, commit)? {
                    pins.push((
                        gitio::retained_ref(&validated.bundle.change_id, &event.event_id, commit),
                        commit.to_string(),
                    ));
                }
            }
        }
        let Some(observed) = event
            .typed
            .as_ref()
            .and_then(|event| crate::forge_observation::observed_commits(&event.payload))
        else {
            continue;
        };
        for (_, commit) in observed {
            if matches!(commit.len(), 40 | 64)
                && pinned_observed.insert(commit)
                && gitio::held_commit(&ctx.cwd, commit)?
            {
                pins.push((
                    gitio::retained_ref(&validated.bundle.change_id, &event.event_id, commit),
                    commit.to_string(),
                ));
            }
        }
    }
    let mut candidate_changes = BTreeMap::new();
    let held_repository_events = local_store
        .as_ref()
        .map(Store::load_repository_events)
        .transpose()?
        .unwrap_or_default();
    let incoming_repository_events = validated
        .bundle
        .repository_events
        .iter()
        .map(crate::bundle::parse_typed_event)
        .collect::<Result<Vec<_>>>()?;
    for event in held_repository_events
        .iter()
        .chain(incoming_repository_events.iter().flatten())
    {
        if let Payload::CandidateRegistered {
            candidate_id,
            brief,
            ..
        } = &event.payload
        {
            candidate_changes.insert(candidate_id.clone(), brief.change_id.clone());
        }
    }
    for value in &validated.bundle.repository_events {
        let Some(event) = crate::bundle::parse_typed_event(value)? else {
            continue;
        };
        if let Payload::CandidateEvidenceReceived {
            candidate_id,
            evidence,
        } = &event.payload
        {
            if let Some(change_id) = candidate_changes.get(candidate_id) {
                for (_, head) in evidence.heads.each() {
                    if gitio::held_commit(&ctx.cwd, &head.commit)? {
                        pins.push((
                            gitio::retained_ref(change_id, candidate_id, &head.commit),
                            head.commit.clone(),
                        ));
                    }
                }
            }
        }
    }
    // The commits a rewrite recorded as replaced stay held here as they were
    // where the rewrite ran, for as many of them as this repository has.
    for value in &validated.bundle.repository_events {
        let Some(event) = crate::bundle::parse_typed_event(value)? else {
            continue;
        };
        for commit in crate::forge_round_trip::disclosure_commits(&event.payload) {
            if gitio::held_commit(&ctx.cwd, commit)? {
                pins.push((
                    gitio::retained_ref(Store::REPOSITORY_SCOPE, &event.event_id, commit),
                    commit.to_string(),
                ));
            }
        }
        if let Some(pin) = crate::bundle::publication_pin(&ctx.cwd, &event)? {
            pins.push(pin);
        }
        let Payload::HistoryRewritten { retained, .. } = &event.payload else {
            continue;
        };
        for (name, commit) in crate::bundle::retained_scopes(retained, &validated.bundle.change_id)
        {
            if gitio::commit_exists(&ctx.cwd, &commit)? {
                pins.push((name, commit));
            }
        }
    }
    let initial_policy = crate::policy::load(&ctx.cwd)?;
    let preflight = classify_import_events(&root, validated)?;
    if !preflight.conflicts.is_empty() {
        print_import_report(
            validated,
            local_repository_id.as_deref(),
            &preflight.new_events,
            &preflight.skipped_events,
            &preflight.conflicts,
            &missing_objects,
            &pins,
            dry_run,
        );
        println!("aborted: no events or refs written");
        return Ok(crate::model::OperationResult::unpublished(1));
    }
    // Verify the delivery's dependency closure before authorization or
    // publication so cyclic or incomplete dependencies refuse atomically with
    // an event-specific remedy.
    let closure =
        crate::delivery_closure::analyze_bundle(&ctx.cwd, local_store.as_ref(), validated)?;
    let repository = plan_repository_events(&ctx.cwd, local_store.as_ref(), validated)?;
    let initial_authorization = authorize_import(
        ctx,
        &initial_policy.replica,
        local_store.as_ref(),
        bytes,
        validated,
        &preflight.new_events,
        &repository,
        delivered_closure.unwrap_or(&closure),
        publisher,
        received_sha256,
    )?;
    let rewrites = admitted_rewrites(
        Some(&ctx.cwd),
        local_store.as_ref(),
        &repository,
        initial_authorization.as_ref(),
    )?;
    validated.validate_replay(&rewrites)?;
    if !provenance_only {
        validate_work_reference_ancestry(&ctx.cwd, validated, &preflight.new_events, &rewrites)?;
    }
    if let Some(store) = &local_store {
        if let Some(contest) = claim_contest_for_import(
            store,
            validated,
            &preflight.new_events,
            &repository,
            &rewrites,
        )? {
            println!("{}", contest.render(&validated.bundle.change_id));
            println!("aborted: no events or refs written");
            return Ok(crate::model::OperationResult::unpublished(1));
        }
    }
    validate_import_candidate(
        local_store.as_ref(),
        validated,
        &preflight.new_events,
        &repository,
        &rewrites,
    )?;

    if dry_run {
        let plan = classify_import_events(&root, validated)?;
        let mut claim_contest = None;
        if plan.conflicts.is_empty() {
            let store = local_store.as_ref();
            if let Some(store) = store {
                claim_contest = claim_contest_for_import(
                    store,
                    validated,
                    &plan.new_events,
                    &repository,
                    &rewrites,
                )?;
            }
            if claim_contest.is_none() {
                validate_import_candidate(
                    store,
                    validated,
                    &plan.new_events,
                    &repository,
                    &rewrites,
                )?;
            }
            // The same refusals the import makes: a preflight that reports
            // success for a bundle the real path rejects is believed, and
            // wrong. A destination with no store still checks the bundle
            // against itself.
            if claim_contest.is_none() {
                plan_repository_events(&ctx.cwd, store, validated)?;
            }
        }
        print_import_report(
            validated,
            local_repository_id.as_deref(),
            &plan.new_events,
            &plan.skipped_events,
            &plan.conflicts,
            &missing_objects,
            &pins,
            true,
        );
        if !plan.conflicts.is_empty() {
            println!("aborted: no events or refs written");
            return Ok(crate::model::OperationResult::unpublished(1));
        }
        if let Some(contest) = claim_contest {
            println!("{}", contest.render(&validated.bundle.change_id));
            println!("aborted: no events or refs written");
            return Ok(crate::model::OperationResult::unpublished(1));
        }
        let custody = sidecar.map(|sidecar| {
            let outcome = sidecar.plan(&crate::custody::Custody::at(&root));
            print_custody_outcome(&outcome, "would install");
            crate::custody::TransferSummary::from_outcome(
                "planned",
                &outcome,
                validated
                    .bundle
                    .custody
                    .as_ref()
                    .expect("validated sidecar binding"),
            )
        });
        return Ok(crate::model::OperationResult {
            exit_code: 0,
            published: false,
            output: crate::import_authorization::ImportSummary {
                custody,
                introduced_event_ids: plan
                    .new_events
                    .iter()
                    .chain(repository.keys())
                    .cloned()
                    .collect(),
                authorization: initial_authorization,
            },
        });
    }

    let store = Store {
        root: root.clone(),
        repository_id: local_repository_id
            .clone()
            .unwrap_or_else(crate::ids::new_identifier),
        operator_policy_path: Some(crate::policy::operator_path(&ctx.cwd)?),
        require_declared_actor: initial_policy.policy.require_declared_actor,
        require_declared_actor_sources: initial_policy
            .sources
            .sources_for("policy.require_declared_actor=true"),
        review_clearance: initial_policy.policy.review_clearance,
        read_only: false,
    };
    #[cfg(debug_assertions)]
    crate::import_authorization::test_rendezvous("authorized")?;
    let _replica_state = crate::replica::lock(&store)?;
    let transition = store.lock_transition(&validated.bundle.change_id)?;
    if Store::repository_id_at(&root)? != local_repository_id {
        return Err(crate::import_authorization::Refusal(
            "authorization input moved before publication: receiver repository ID".into(),
        )
        .into());
    }
    // The prefix is judged under the same lock as the replay it authorises,
    // so a concurrent import cannot move the history between the two.
    verify_bundle_prefix(Some(&store), validated)?;
    // Classification and candidate replay must happen after taking the same
    // per-change lock used by claim, release, stage, and snapshot. Otherwise a
    // local transition could land between validation and the raw appends.
    let plan = classify_import_events(&root, validated)?;
    let claim_contest = if plan.conflicts.is_empty() {
        claim_contest_for_import(&store, validated, &plan.new_events, &repository, &rewrites)?
    } else {
        None
    };
    if plan.conflicts.is_empty() && claim_contest.is_none() {
        validate_import_candidate(
            Some(&store),
            validated,
            &plan.new_events,
            &repository,
            &rewrites,
        )?;
    }

    print_import_report(
        validated,
        local_repository_id.as_deref(),
        &plan.new_events,
        &plan.skipped_events,
        &plan.conflicts,
        &missing_objects,
        &pins,
        false,
    );
    if !plan.conflicts.is_empty() {
        println!("aborted: no events or refs written");
        return Ok(crate::model::OperationResult::unpublished(1));
    }
    if let Some(contest) = claim_contest {
        println!("{}", contest.render(&validated.bundle.change_id));
        println!("aborted: no events or refs written");
        return Ok(crate::model::OperationResult::unpublished(1));
    }

    if local_repository_id.is_none() && store.repository_id != validated.bundle.repository_id {
        println!(
            "repository: bundle {} differs from local {} (expected for cross-machine import)",
            validated.bundle.repository_id, store.repository_id
        );
    }
    // Every repository event is checked before the first one is written, and
    // all of them before any change event: an import that discovered a
    // contradiction halfway would leave one rewrite recorded, another not, and
    // a change whose revisions resolve through half a map.
    // Held across planning and writing: the combined map is judged as a
    // whole, so two imports of different changes must not interleave between
    // the judgement and the write that makes it true.
    let _repository_events = store.lock_repository_events()?;
    let incoming = plan_repository_events(&ctx.cwd, Some(&store), validated)?;
    let current_policy = crate::policy::load(&ctx.cwd)?;
    let changed_input = if current_policy.replica != initial_policy.replica {
        Some("operator replica policy")
    } else if current_policy.policy.require_declared_actor
        != initial_policy.policy.require_declared_actor
    {
        Some("policy.require_declared_actor")
    } else {
        None
    };
    if let Some(changed_input) = changed_input {
        return Err(crate::import_authorization::Refusal(format!(
            "authorization configuration moved before publication: {changed_input}"
        ))
        .into());
    }
    if let Some(guard) = before_publish {
        guard()?;
    }
    let locked_closure =
        crate::delivery_closure::analyze_bundle(&ctx.cwd, Some(&store), validated)?;
    let authorization = authorize_import(
        ctx,
        &current_policy.replica,
        Some(&store),
        bytes,
        validated,
        &plan.new_events,
        &incoming,
        delivered_closure.unwrap_or(&locked_closure),
        publisher,
        received_sha256,
    )?;
    let rewrites = admitted_rewrites(
        Some(&ctx.cwd),
        Some(&store),
        &incoming,
        authorization.as_ref(),
    )?;
    validated.validate_replay(&rewrites)?;
    if !provenance_only {
        validate_work_reference_ancestry(&ctx.cwd, validated, &plan.new_events, &rewrites)?;
    }
    if let Some(contest) =
        claim_contest_for_import(&store, validated, &plan.new_events, &incoming, &rewrites)?
    {
        println!("{}", contest.render(&validated.bundle.change_id));
        println!("aborted: no events or refs written");
        return Ok(crate::model::OperationResult::unpublished(1));
    }
    let imported_state = validate_import_candidate(
        Some(&store),
        validated,
        &plan.new_events,
        &incoming,
        &rewrites,
    )?;
    ctx.ensure_declared_actor(&store)?;
    let rewrites = incoming.len();
    let batch = crate::store::ImportBatch {
        schema: "arc-import-batch/1".into(),
        change_id: validated.bundle.change_id.clone(),
        events: validated
            .events
            .iter()
            .filter(|event| plan.new_events.contains(&event.event_id))
            .map(|event| event.value.clone())
            .collect(),
        repository_events: incoming
            .values()
            .map(|bytes| serde_json::from_slice(bytes))
            .collect::<Result<Vec<_>, _>>()?,
        authorization: authorization.clone(),
    };
    let published = !batch.events.is_empty() || !batch.repository_events.is_empty();
    if published {
        let budgeted = ctx
            .declarations(&imported_state)
            .is_ok_and(|d| d.gates.has_budgets())
            || imported_state.latest_patchset().is_some_and(|p| {
                crate::gates::inspect_at(&ctx.cwd, &p.head).is_ok_and(|g| g.has_budgets())
            });
        store.publish_import_with_budget_adoption(&batch, budgeted)?;
    }
    if rewrites > 0 {
        println!("repository events: {rewrites} imported");
    }
    let (pinned, unpinned) =
        super::candidate::pin_imported(&ctx.cwd, &store, &incoming.keys().cloned().collect())
            .map_err(|error| crate::model::OperationFailure {
                published,
                message: format!("candidate retention maintenance failed: {error:#}"),
            })?;
    for candidate_id in pinned {
        println!("candidate {candidate_id}: pinned");
    }
    for candidate_id in unpinned {
        println!("candidate {candidate_id}: tree not held here; pin absent");
    }
    drop(transition);
    for (name, head) in pins {
        gitio::update_ref(&ctx.cwd, &name, &head).map_err(|error| {
            crate::model::OperationFailure {
                published,
                message: format!("retention-ref maintenance failed: {error:#}"),
            }
        })?;
    }
    // After the pins: what they reach needs no ref of its own.
    let delivered: BTreeSet<String> = validated
        .bundle
        .objects
        .iter()
        .flatten()
        .map(|object| crate::rewrite::canonical_revision(&object.oid))
        .collect();
    let held = crate::retention::delivered(&ctx.cwd, &store, &delivered)
        .and_then(|retain| crate::retention::creations(&ctx.cwd, &retain))
        .and_then(|(creations, _)| {
            gitio::update_refs(&ctx.cwd, &creations)?;
            Ok(creations)
        })
        .map_err(|error| crate::model::OperationFailure {
            published,
            message: format!("retention-ref maintenance failed: {error:#}"),
        })?;
    for created in &held {
        println!("retained: {} {}", created.name, created.new);
    }
    // Custody is reported installed only once the events are published. Its
    // bytes are verified and content-addressed, so a failure here costs
    // nothing but the installation, which repeating the import completes.
    let custody = if let Some(sidecar) = sidecar {
        let outcome = sidecar
            .install(&crate::custody::Custody::at(&root))
            .map_err(|error| crate::model::OperationFailure {
                published,
                message: format!(
                    "custody installation failed: {error:#}; {}repeat the import with \
                     --custody-dir to install it",
                    if published {
                        "the events are published; "
                    } else {
                        ""
                    }
                ),
            })?;
        print_custody_outcome(&outcome, "installed");
        Some(crate::custody::TransferSummary::from_outcome(
            "installed",
            &outcome,
            validated
                .bundle
                .custody
                .as_ref()
                .expect("validated sidecar binding"),
        ))
    } else {
        None
    };
    Ok(crate::model::OperationResult {
        exit_code: 0,
        published,
        output: crate::import_authorization::ImportSummary {
            custody,
            introduced_event_ids: plan
                .new_events
                .iter()
                .chain(incoming.keys())
                .cloned()
                .collect(),
            authorization,
        },
    })
}

fn print_custody_outcome(outcome: &crate::custody::Outcome, installed: &str) {
    println!(
        "custody: {} {installed}, {} held, {} unavailable ({})",
        outcome.installed,
        outcome.held,
        outcome.unavailable,
        if outcome.complete() {
            "complete"
        } else {
            "incomplete"
        }
    );
}

#[allow(clippy::too_many_arguments)]
fn authorize_import(
    ctx: &Ctx,
    policy: &crate::import_authorization::ReplicaPolicy,
    store: Option<&Store>,
    bytes: &[u8],
    validated: &ValidatedBundle,
    new_events: &[String],
    repository: &BTreeMap<String, Vec<u8>>,
    closure: &crate::delivery_closure::BundleClosureAnalysis,
    publisher: Option<&str>,
    received_sha256: Option<&str>,
) -> Result<Option<crate::import_authorization::ImportAuthorization>> {
    let replica = store.map(crate::replica::status).transpose()?;
    let mut events: Vec<_> = validated
        .events
        .iter()
        .filter(|event| new_events.contains(&event.event_id))
        .map(|event| ("change".into(), event.value.clone()))
        .collect();
    for bytes in repository.values() {
        events.push(("repository".into(), serde_json::from_slice(bytes)?));
    }
    if let Some(store) = store {
        crate::import_authorization::validate_import_identities(store, &events)?;
    }
    let authorization = crate::import_authorization::plan_import(
        policy,
        &crate::policy::operator_path(&ctx.cwd)?,
        crate::import_authorization::ImportRequest {
            bytes,
            principal: publisher,
            received_sha256,
            source_replica_id: validated.bundle.source_replica_id.as_deref(),
            project_id: validated.bundle.project_id.as_deref(),
            receiver_id: store
                .map(|store| store.repository_id.as_str())
                .unwrap_or("uninitialized"),
            receiver_project: replica
                .as_ref()
                .and_then(|replica| replica.project_id.as_deref()),
            events: &events,
            closure: Some(crate::import_authorization::ClosureRemedyContext {
                change_id: &closure.root_change_id,
                required_repository_event_ids: &closure.required_repository_event_ids,
            }),
        },
    )?;
    if let Some(replica) = replica
        .as_ref()
        .filter(|replica| replica.project_id.is_some())
    {
        let members: BTreeSet<_> = replica
            .local
            .iter()
            .chain(&replica.peers)
            .map(|identity| identity.repository_id.as_str())
            .collect();
        for (_, value) in &events {
            let origin = value["repository_id"]
                .as_str()
                .context("event has no recorded origin")?;
            if !members.contains(origin) {
                return Err(crate::import_authorization::Refusal(format!(
                    "project {:?}: event {} origin {origin} is not a project member",
                    replica.project_id, value["event_id"]
                ))
                .into());
            }
        }
        if !validated
            .bundle
            .source_replica_id
            .as_deref()
            .is_some_and(|id| members.contains(id))
        {
            return Err(crate::import_authorization::Refusal(format!(
                "project {:?}: exporter {:?} is not a project member",
                replica.project_id, validated.bundle.source_replica_id
            ))
            .into());
        }
    }
    Ok(authorization)
}

/// A delta bundle carries the suffix of a history. The receiver must hold
/// the prefix the bundle names: its first `event_count` events, in event-id
/// order, must checksum to `sha256`, and that same prefix followed by the
/// bundled events must checksum to the bundle's own `events_sha256`. Both
/// halves are checked before the first write, so a suffix over a different
/// history, or a tampered one, is refused with nothing imported.
fn verify_bundle_prefix(store: Option<&Store>, validated: &ValidatedBundle) -> Result<()> {
    let Some(prefix) = &validated.bundle.since else {
        return Ok(());
    };
    let Some(store) = store else {
        bail!(
            "this destination holds no store, so it cannot hold prefix checksum {}; \
             nothing was imported",
            prefix.sha256
        );
    };
    let mut held = Vec::new();
    if store
        .list_change_ids()?
        .iter()
        .any(|change_id| change_id == &validated.bundle.change_id)
    {
        held = store
            .raw_events(&validated.bundle.change_id)?
            .into_iter()
            .map(|(_, value)| value)
            .collect();
    }
    if held.len() < prefix.event_count {
        bail!(
            "this store holds {} events for change {}; the bundle extends a prefix of {}; \
             nothing was imported",
            held.len(),
            validated.bundle.change_id,
            prefix.event_count
        );
    }
    let head = &held[..prefix.event_count];
    let actual = crate::bundle::checksum(head)?;
    if actual != prefix.sha256 {
        bail!(
            "the receiving store's first {} events for change {} checksum to {actual}, \
             the bundle extends {}; nothing was imported",
            prefix.event_count,
            validated.bundle.change_id,
            prefix.sha256
        );
    }
    let mut combined = head.to_vec();
    combined.extend(validated.bundle.events.iter().cloned());
    let history = crate::bundle::checksum(&combined)?;
    if history != validated.bundle.events_sha256 {
        bail!(
            "the bundle's checksum {} does not cover prefix {} and its events; \
             nothing was imported",
            validated.bundle.events_sha256,
            prefix.sha256
        );
    }
    Ok(())
}

fn claim_contest_for_import(
    store: &Store,
    validated: &ValidatedBundle,
    new_event_ids: &[String],
    repository: &BTreeMap<String, Vec<u8>>,
    rewrites: &crate::rewrite::RewriteMap,
) -> Result<Option<crate::replica::ClaimContest>> {
    let mut incoming = validated
        .events
        .iter()
        .filter_map(|event| event.typed.clone())
        .collect::<Vec<_>>();
    if let Some(prefix) = &validated.bundle.since {
        for (_, value) in store
            .raw_events(&validated.bundle.change_id)?
            .into_iter()
            .take(prefix.event_count)
        {
            if let Some(event) = crate::bundle::parse_typed_event(&value)? {
                incoming.push(event);
            }
        }
    }
    let new_event_ids = new_event_ids.iter().cloned().collect::<BTreeSet<_>>();
    let repository = combined_repository_events(Some(store), repository)?;
    crate::replica::live_claim_contest(
        store,
        &validated.bundle.change_id,
        &incoming,
        &repository,
        &new_event_ids,
        rewrites,
    )
}

fn combined_repository_events(
    store: Option<&Store>,
    incoming: &BTreeMap<String, Vec<u8>>,
) -> Result<Vec<Event>> {
    let mut events = store
        .map(Store::load_repository_events)
        .transpose()?
        .unwrap_or_default();
    for bytes in incoming.values() {
        events.push(serde_json::from_slice(bytes)?);
    }
    events.sort_by(|a, b| a.event_id.cmp(&b.event_id));
    Ok(events)
}

/// Stored assertions require bound admission; introduced assertions require
/// the authorization this publication will record. Legacy transport grants
/// no rewrite capability for falsification identity.
fn admitted_rewrites(
    cwd: Option<&Path>,
    store: Option<&Store>,
    incoming: &BTreeMap<String, Vec<u8>>,
    authorization: Option<&crate::import_authorization::ImportAuthorization>,
) -> Result<crate::rewrite::RewriteMap> {
    let events = combined_repository_events(store, incoming)?;
    let scope = store.map(Store::privilege_scope).transpose()?;
    let incoming_ids: BTreeSet<String> = incoming.keys().cloned().collect();
    let permits = rewrite_permissions(scope.as_deref(), incoming, authorization)?;
    crate::rewrite::RewriteMap::from_permitted_events(events.iter(), permits)
        .map_err(|error| crate::rewrite::format_rewrite_error(error, cwd, store, &incoming_ids))
}

/// A preview grant applies only to the exact event bytes planned for publication.
/// A newly received event cannot use the local-origin exception.
pub(super) fn rewrite_permissions<'a>(
    scope: Option<&'a crate::import_authorization::PrivilegeScope>,
    incoming: &'a BTreeMap<String, Vec<u8>>,
    authorization: Option<&crate::import_authorization::ImportAuthorization>,
) -> Result<impl Fn(&Event) -> bool + 'a> {
    let mut granted = BTreeMap::new();
    for receipt in authorization.into_iter().flat_map(|auth| &auth.events) {
        if receipt.scope == "repository"
            && receipt
                .authorized_roles
                .contains(&crate::import_authorization::Role::Rewrite)
        {
            let Some(bytes) = incoming.get(&receipt.event_id) else {
                continue;
            };
            let value = serde_json::from_slice(bytes)?;
            anyhow::ensure!(
                crate::import_authorization::canonical_event_digest(&value)?
                    == receipt.event_sha256,
                "rewrite event {} changed since authorization",
                receipt.event_id
            );
            granted.insert(receipt.event_id.clone(), receipt.origin_replica_id.clone());
        }
    }
    Ok(move |event: &Event| {
        if incoming.contains_key(&event.event_id) {
            granted.get(&event.event_id) == Some(&event.repository_id)
        } else {
            scope.is_some_and(|scope| crate::rewrite::admitted(scope, event))
        }
    })
}

/// The repository events an import would write, refusing every contradiction
/// before the first is written — including two bundled events sharing an ID,
/// which no check against the destination can see.
///
/// An incoming `history-rewritten` event that contradicts a locally held
/// rewrite map but is completely unrelated to the imported change (its events,
/// related changes, and non-rewrite repository events) is skipped with a
/// warning rather than blocking unrelated deliveries.
pub(super) fn plan_repository_events(
    cwd: &Path,
    store: Option<&Store>,
    validated: &ValidatedBundle,
) -> Result<BTreeMap<String, Vec<u8>>> {
    let mut incoming: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for value in &validated.bundle.repository_events {
        let Some(event_id) = value.get("event_id").and_then(serde_json::Value::as_str) else {
            bail!("bundled repository event has no event_id");
        };
        let mut bytes = serde_json::to_vec_pretty(value)?;
        bytes.push(b'\n');
        if store
            .map(|store| store.repository_event_conflicts(event_id, &bytes))
            .transpose()?
            .unwrap_or(false)
        {
            bail!(
                "repository event {event_id} already exists here with different content; \
                 nothing was imported"
            );
        }
        if let Some(existing) = incoming.get(event_id) {
            if existing != &bytes {
                bail!(
                    "the bundle carries two different repository events with ID {event_id}; \
                     nothing was imported"
                );
            }
        }
        incoming.insert(event_id.to_string(), bytes);
    }
    // Two events with different IDs can still disagree about one revision, and
    // no per-event check sees that. The combined map is the thing that has to
    // hold together, so it is built before anything is written.
    let mut combined = match store {
        Some(store) => store.load_repository_events()?,
        // A destination with no store holds nothing to contradict, but the
        // bundle must still hold together on its own.
        None => Vec::new(),
    };
    let held: BTreeSet<String> = match store {
        Some(store) => store
            .raw_repository_events_unseen(&BTreeSet::new())?
            .into_iter()
            .map(|(id, _)| id)
            .collect(),
        None => BTreeSet::new(),
    };
    let mut bundle_only = Vec::new();
    let mut novel = Vec::new();
    for value in &validated.bundle.repository_events {
        if let Some(mut event) = crate::bundle::parse_typed_event(value)? {
            bundle_only.push(event.clone());
            if !held.contains(&event.event_id) {
                novel.push(event.clone());
                // What the sender judged is no link here: the map that
                // re-judges the bundle's rewrites carries none of its claims.
                if let Payload::HistoryRewritten {
                    signature_only,
                    role_additions,
                    ..
                } = &mut event.payload
                {
                    signature_only.clear();
                    role_additions.clear();
                }
                combined.push(event);
            }
        }
    }
    let novel_ids: BTreeSet<String> = novel.iter().map(|event| event.event_id.clone()).collect();
    // Only what the bundle adds is judged against the objects held here.
    // Evidence already held was admitted earlier, and a later contradiction
    // of it is a read-time diagnostic, never a reason to refuse an import.
    for event in &novel {
        if let Payload::CandidateEvidenceReceived { evidence, .. } = &event.payload {
            evidence.validate_admission().with_context(|| {
                format!(
                    "the bundle's received evidence event {} is refused; nothing was imported",
                    event.event_id
                )
            })?;
            evidence.validate_held_heads(cwd).with_context(|| {
                format!(
                    "the bundle's received evidence event {} is refused; nothing was imported",
                    event.event_id
                )
            })?;
        }
    }
    // A bundle that contradicts itself is always refused before consulting
    // unrelated-conflict filtering.
    bundle_only.sort_by(|a, b| a.event_id.cmp(&b.event_id));
    bundle_only.dedup_by(|a, b| a.event_id == b.event_id);
    // Validate intra-bundle rewrites only when every withdrawal target is in
    // the bundle itself; delta bundles may carry a withdrawal targeting a
    // rewrite already held locally.
    let bundle_ids: BTreeSet<&str> = bundle_only.iter().map(|e| e.event_id.as_str()).collect();
    let self_contained_bundle: Vec<&Event> = bundle_only
        .iter()
        .filter(|event| match &event.payload {
            Payload::HistoryRewriteWithdrawn {
                rewrite_event_id, ..
            } => bundle_ids.contains(rewrite_event_id.as_str()),
            _ => true,
        })
        .collect();
    if let Err(error) = crate::rewrite::validate_recorded(self_contained_bundle.into_iter()) {
        return Err(crate::rewrite::format_rewrite_error(
            error,
            Some(cwd),
            store,
            &novel_ids,
        ))
        .context("the bundle's rewrites contradict this repository's; nothing was imported");
    }
    combined.sort_by(|a, b| a.event_id.cmp(&b.event_id));
    if let Err(error) = crate::rewrite::validate_recorded(combined.iter()) {
        if let Some(skipped) =
            skip_unrelated_conflicting_rewrites(cwd, store, validated, &held, &combined)?
        {
            incoming.retain(|id, _| !skipped.contains(id));
            novel.retain(|event| !skipped.contains(&event.event_id));
            combined.retain(|event| !skipped.contains(&event.event_id));
            let remaining_novel: BTreeSet<String> =
                novel.iter().map(|event| event.event_id.clone()).collect();
            crate::rewrite::validate_recorded(combined.iter())
                .map_err(|err| {
                    crate::rewrite::format_rewrite_error(err, Some(cwd), store, &remaining_novel)
                })
                .context(
                    "the bundle's rewrites contradict this repository's; nothing was imported",
                )?
        } else {
            return Err(crate::rewrite::format_rewrite_error(
                error,
                Some(cwd),
                store,
                &novel_ids,
            ))
            .context("the bundle's rewrites contradict this repository's; nothing was imported");
        }
    }
    // Candidate events are judged with the ledger they join, by every rule
    // that needs no local object: a parent or an adoption may arrive in the
    // same bundle or already be here, and a tree this object store lacks is
    // not a refusal.
    let candidates = super::candidate::Ledger::replay(&combined).map_err(|refusal| {
        anyhow::anyhow!(
            "the bundle's candidate events are refused: {refusal}; nothing was imported"
        )
    })?;
    for event in &novel {
        if let Payload::CandidateEvidenceReceived { candidate_id, .. } = &event.payload {
            let registration = candidates
                .registration(candidate_id)
                .expect("replayed evidence has a registration");
            if registration.requested_evidence_sha256.is_none() {
                bail!(
                    "received evidence event {} for {candidate_id} has no original \
                     requested-evidence intent (evidence-not-requested); nothing was imported",
                    event.event_id
                );
            }
        }
    }
    crate::relations::Relations::replay(&combined).map_err(|refusal| {
        anyhow::anyhow!(
            "the bundle's candidate relations are refused: {refusal}; nothing was imported"
        )
    })?;
    // All novel maps are rejudged together before authorization binds their
    // bytes. They enter projection only through the resulting receipts. Held
    // events can supply parent carry or cancel a link only with permission.
    let scope = store.map(Store::privilege_scope).transpose()?;
    let permits = |event: &Event| {
        !held.contains(&event.event_id)
            || scope
                .as_ref()
                .is_some_and(|scope| crate::rewrite::admitted(scope, event))
    };
    let judge = |events: &[Event]| {
        crate::rewrite::RewriteMap::from_permitted_events(events.iter(), permits).map_err(|error| {
            crate::rewrite::format_rewrite_error(error, Some(cwd), store, &novel_ids)
        })
    };
    let mut rewrites = judge(&combined)?;
    let withdrawn: BTreeSet<String> = {
        let borrowed: Vec<_> = combined.iter().collect();
        crate::rewrite::permitted_withdrawals(&borrowed, permits)?
            .into_iter()
            .map(str::to_owned)
            .collect()
    };
    let extra: Vec<_> = validated
        .events
        .iter()
        .filter_map(|event| event.typed.clone())
        .collect();
    // Parent carry can cross new events. Each pass uses receiver judgments
    // from the preceding pass, never the sender's claims.
    stabilize_rewrite_judgments(|| {
        let mut changed = false;
        for event in &mut combined {
            if held.contains(&event.event_id) || withdrawn.contains(&event.event_id) {
                continue;
            }
            let Payload::HistoryRewritten {
                mapping,
                signature_only,
                role_additions,
                ..
            } = &mut event.payload
            else {
                continue;
            };
            let retain = |judged| {
                crate::provisional::retain_signature_only(cwd, store, &extra, &rewrites, judged)
            };
            let signed = retain(crate::rewrite::signature_only_successors(
                cwd, mapping, &rewrites,
            ))?;
            let added = retain(crate::rewrite::role_addition_successors(
                cwd, mapping, &rewrites, &signed,
            ))?;
            changed |= *signature_only != signed || *role_additions != added;
            *signature_only = signed;
            *role_additions = added;
        }
        if !changed {
            return Ok(None);
        }
        rewrites = judge(&combined)?;
        Ok(Some(
            combined
                .iter()
                .filter_map(|event| {
                    if let Payload::HistoryRewritten {
                        signature_only,
                        role_additions,
                        ..
                    } = &event.payload
                    {
                        Some((signature_only.clone(), role_additions.clone()))
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>(),
        ))
    })?;
    for event in &combined {
        if held.contains(&event.event_id) || withdrawn.contains(&event.event_id) {
            continue;
        }
        let Payload::HistoryRewritten {
            signature_only,
            role_additions,
            ..
        } = &event.payload
        else {
            continue;
        };
        let bytes = incoming
            .get_mut(&event.event_id)
            .expect("new rewrite has incoming bytes");
        let mut value: serde_json::Value = serde_json::from_slice(bytes)?;
        if let Some(object) = value.as_object_mut() {
            for (field, judged) in [
                (crate::store::SIGNATURE_ONLY_FIELD, signature_only),
                (crate::store::ROLE_ADDITIONS_FIELD, role_additions),
            ] {
                object.remove(field);
                if !judged.is_empty() {
                    object.insert(field.to_string(), serde_json::json!(judged));
                }
            }
        }
        *bytes = serde_json::to_vec_pretty(&value)?;
        bytes.push(b'\n');
    }
    incoming.retain(|id, _| !held.contains(id));
    Ok(incoming)
}

/// Identify novel incoming `history-rewritten` events that contradict locally
/// held active rewrites and are completely unrelated to the imported bundle.
///
/// Returns `Ok(Some(skipped))` when every conflicting incoming rewrite is
/// unrelated to the bundle (and at least one was found), after printing a
/// warning for each skipped event. Returns `Ok(None)` if any conflicting
/// incoming rewrite touches this bundle's change, related changes, or
/// non-rewrite repository events, or if the local store itself is contradictory.
fn skip_unrelated_conflicting_rewrites(
    cwd: &Path,
    store: Option<&Store>,
    validated: &ValidatedBundle,
    held_ids: &BTreeSet<String>,
    combined: &[Event],
) -> Result<Option<BTreeSet<String>>> {
    let borrowed: Vec<&Event> = combined.iter().collect();
    let Ok(withdrawn) = crate::rewrite::withdrawn_event_ids(&borrowed) else {
        return Ok(None);
    };
    // Verify the held local rewrites are internally consistent first; if the
    // local store already contradicts itself, skipping incoming events cannot
    // fix it.
    let mut held_steps: BTreeMap<String, (Option<String>, &Event)> = BTreeMap::new();
    for event in combined {
        if !held_ids.contains(&event.event_id) || withdrawn.contains(event.event_id.as_str()) {
            continue;
        }
        let Payload::HistoryRewritten { mapping, .. } = &event.payload else {
            continue;
        };
        if crate::rewrite::validate_mapping(mapping).is_err() {
            continue;
        }
        for (old, new) in mapping {
            let old = crate::rewrite::canonical_revision(old);
            let new = new.as_deref().map(crate::rewrite::canonical_revision);
            if let Some((existing, _)) = held_steps.get(&old) {
                if existing != &new {
                    return Ok(None);
                }
            } else {
                held_steps.insert(old, (new, event));
            }
        }
    }

    // Collect every active novel incoming rewrite that disagrees with held_steps.
    let mut conflicting: Vec<(&Event, String, &Event)> = Vec::new();
    let mut active_novel: Vec<&Event> = Vec::new();
    for event in combined {
        if held_ids.contains(&event.event_id) || withdrawn.contains(event.event_id.as_str()) {
            continue;
        }
        let Payload::HistoryRewritten { mapping, .. } = &event.payload else {
            continue;
        };
        if crate::rewrite::validate_mapping(mapping).is_err() {
            continue;
        }
        active_novel.push(event);
        for (old, new) in mapping {
            let old = crate::rewrite::canonical_revision(old);
            let new = new.as_deref().map(crate::rewrite::canonical_revision);
            if let Some((existing, local_event)) = held_steps.get(&old) {
                if existing != &new {
                    conflicting.push((event, old, local_event));
                    break;
                }
            }
        }
    }
    if conflicting.is_empty() {
        return Ok(None);
    }

    // Reuse the shared read-only dependency closure analysis to identify every
    // change, branch, target branch, and revision relevant to this bundle.
    let analysis = crate::delivery_closure::analyze_bundle(cwd, store, validated)?;
    let bundle_changes = &analysis.required_change_ids;
    let mut bundle_branches = analysis.closure_branches.clone();
    bundle_branches.extend(analysis.closure_target_branches.iter().cloned());
    let cited_revisions = &analysis.cited_revisions;

    // Build the relevance graph across ALL active rewrites (both locally held
    // and novel incoming) so a chain through locally held mappings from a
    // bundle-cited commit to a conflicting incoming rewrite is recognized as
    // relevant and refused.
    let mut relevant: BTreeSet<String> = BTreeSet::new();
    let mut active_revs: Vec<(&str, Vec<String>)> = Vec::new();
    for event in combined {
        if withdrawn.contains(event.event_id.as_str()) {
            continue;
        }
        let Payload::HistoryRewritten {
            mapping,
            refs,
            retained,
            ..
        } = &event.payload
        else {
            continue;
        };
        if crate::rewrite::validate_mapping(mapping).is_err() {
            continue;
        }
        let changes = crate::rewrite::event_change_ids(refs, retained);
        let branches = crate::rewrite::event_branches(refs);
        let revs: Vec<String> = mapping
            .iter()
            .flat_map(|(old, new)| {
                std::iter::once(crate::rewrite::canonical_revision(old))
                    .chain(new.as_deref().map(crate::rewrite::canonical_revision))
            })
            .collect();
        let touches_change = changes.iter().any(|c| bundle_changes.contains(c))
            || branches.iter().any(|b| bundle_branches.contains(b))
            || revs.iter().any(|rev| {
                cited_revisions
                    .iter()
                    .any(|cited| crate::rewrite::names_one_commit(rev, cited))
            });
        if touches_change {
            relevant.insert(event.event_id.clone());
        }
        active_revs.push((event.event_id.as_str(), revs));
    }
    loop {
        let relevant_revs: Vec<&str> = active_revs
            .iter()
            .filter(|(id, _)| relevant.contains(*id))
            .flat_map(|(_, revs)| revs.iter().map(String::as_str))
            .collect();
        let mut grew = false;
        for (id, revs) in &active_revs {
            if relevant.contains(*id) {
                continue;
            }
            if revs.iter().any(|rev| {
                relevant_revs
                    .iter()
                    .any(|other| crate::rewrite::names_one_commit(rev, other))
            }) {
                relevant.insert((*id).to_string());
                grew = true;
            }
        }
        if !grew {
            break;
        }
    }

    if conflicting
        .iter()
        .any(|(incoming_ev, _, _)| relevant.contains(&incoming_ev.event_id))
    {
        return Ok(None);
    }

    let mut skipped = BTreeSet::new();
    let incoming_set: BTreeSet<String> = active_novel
        .iter()
        .map(|event| event.event_id.clone())
        .collect();
    for (incoming_ev, rev, local_ev) in &conflicting {
        skipped.insert(incoming_ev.event_id.clone());
        let local_successor = match &local_ev.payload {
            Payload::HistoryRewritten { mapping, .. } => mapping
                .iter()
                .find(|(k, _)| crate::rewrite::canonical_revision(k) == *rev)
                .and_then(|(_, v)| v.as_deref().map(crate::rewrite::canonical_revision)),
            _ => None,
        };
        let incoming_successor = match &incoming_ev.payload {
            Payload::HistoryRewritten { mapping, .. } => mapping
                .iter()
                .find(|(k, _)| crate::rewrite::canonical_revision(k) == *rev)
                .and_then(|(_, v)| v.as_deref().map(crate::rewrite::canonical_revision)),
            _ => None,
        };
        let conflict = crate::rewrite::RewriteConflict {
            revision: rev.clone(),
            first: crate::rewrite::summarize_event(local_ev, &local_successor),
            second: crate::rewrite::summarize_event(incoming_ev, &incoming_successor),
        };
        println!(
            "warning: skipped unrelated conflicting rewrite {} from bundle for {}:\n{}",
            incoming_ev.event_id,
            validated.bundle.change_id,
            conflict.render_with_context(Some(cwd), store, &incoming_set)
        );
    }
    Ok(Some(skipped))
}

/// Each pass returns changed judgments, or `None` when they are stable.
fn stabilize_rewrite_judgments<T: Ord>(mut pass: impl FnMut() -> Result<Option<T>>) -> Result<()> {
    let mut seen = BTreeSet::new();
    while let Some(judged) = pass()? {
        if !seen.insert(judged) {
            bail!("rewrite judgments do not stabilize; nothing was imported");
        }
    }
    Ok(())
}

fn classify_import_events(root: &Path, validated: &ValidatedBundle) -> Result<ImportEventPlan> {
    let mut plan = ImportEventPlan {
        new_events: Vec::new(),
        skipped_events: Vec::new(),
        conflicts: Vec::new(),
    };
    for event in &validated.events {
        match Store::raw_event_at(root, &validated.bundle.change_id, &event.event_id)? {
            None => plan.new_events.push(event.event_id.clone()),
            Some(existing) => match serde_json::from_slice::<serde_json::Value>(&existing) {
                Ok(value) if value == event.value => {
                    plan.skipped_events.push(event.event_id.clone())
                }
                _ => plan.conflicts.push(event.event_id.clone()),
            },
        }
    }
    Ok(plan)
}

/// Whether the bundle's events, combined with whatever this store already
/// holds, form a history that can exist. `None` is a destination with no store
/// yet: there is nothing local to combine with, and the bundle must still
/// stand on its own — otherwise a dry run against a fresh destination reports
/// success for an import that will fail.
fn validate_import_candidate(
    store: Option<&Store>,
    validated: &ValidatedBundle,
    new_events: &[String],
    repository: &BTreeMap<String, Vec<u8>>,
    rewrites: &crate::rewrite::RewriteMap,
) -> Result<ChangeState> {
    let mut candidate = Vec::new();
    if let Some(store) = store {
        if store
            .list_change_ids()?
            .iter()
            .any(|change_id| change_id == &validated.bundle.change_id)
        {
            for (_, value) in store.raw_events(&validated.bundle.change_id)? {
                if let Some(event) = crate::bundle::parse_typed_event(&value)? {
                    candidate.push(event);
                }
            }
        }
    }
    let new_events = new_events.iter().collect::<BTreeSet<_>>();
    candidate.extend(
        validated
            .events
            .iter()
            .filter(|event| new_events.contains(&event.event_id))
            .filter_map(|event| event.typed.clone()),
    );
    candidate.sort_by(|a, b| a.event_id.cmp(&b.event_id));
    // A derived obligation must originate in the completion that records
    // its authorization; a standalone declaration cannot reproduce it.
    if let Some((declared, missing)) = candidate.iter().find_map(|event| match &event.payload {
        Payload::DebtDeclared { missing, .. }
            if matches!(
                missing,
                crate::model::DebtMissing::ReplayedUnread
                    | crate::model::DebtMissing::FindingsDeferred
            ) =>
        {
            Some((event, *missing))
        }
        _ => None,
    }) {
        bail!(
            "bundled event {} declares {} on {}: that debt is derived from a completion, never declared; nothing was imported",
            declared.event_id,
            missing.as_str(),
            validated.bundle.change_id
        );
    }
    let admission_history = if validated.bundle.since.is_none() {
        validated
            .events
            .iter()
            .filter_map(|event| event.typed.clone())
            .collect::<Vec<_>>()
    } else {
        candidate.clone()
    };
    crate::forge_observation::validate_import_admission(
        &admission_history,
        &combined_repository_events(store, repository)?,
        &new_events,
        rewrites,
    )?;
    let mut round_trip_history = store
        .map(crate::forge_round_trip::held_events)
        .transpose()?
        .unwrap_or_default();
    round_trip_history.retain(|e| e.change_id != validated.bundle.change_id);
    round_trip_history.extend(candidate.clone());
    round_trip_history.extend(combined_repository_events(store, repository)?);
    round_trip_history.extend(validated.bundle.related_events()?);
    round_trip_history.sort_by(|a, b| a.event_id.cmp(&b.event_id));
    for pair in round_trip_history.windows(2) {
        if pair[0].event_id == pair[1].event_id {
            anyhow::ensure!(
                serde_json::to_value(&pair[0])? == serde_json::to_value(&pair[1])?,
                "conflicting related event identity"
            );
        }
    }
    round_trip_history.dedup_by(|a, b| a.event_id == b.event_id);
    let mut introduced_round_trip = new_events.clone();
    introduced_round_trip.extend(repository.keys());
    crate::forge_round_trip::validate_history(
        &round_trip_history,
        &introduced_round_trip,
        crate::forge_round_trip::Standing::Recorded,
    )?;
    // A landed member's closure, and any debt its landing declared, are part
    // of its history: what follows them is judged as following a closure.
    let repository_events = combined_repository_events(store, repository)?;
    let candidate = crate::landing::joined(&candidate, &repository_events);
    // Local and landing-derived debts count at their position in replay,
    // even when this import adds only the rank.
    let mut debt_events = BTreeSet::new();
    for event in &candidate {
        if matches!(
            &event.payload,
            Payload::DebtDeclared { .. }
                | Payload::AuditDebtDeclared { .. }
                | Payload::ChangeIntegrated {
                    authorization: Some(crate::model::AuthorizationBasis {
                        reviewed_with_findings: Some(_),
                        ..
                    }),
                    ..
                }
        ) {
            debt_events.insert(event.event_id.as_str());
        }
        if !new_events.contains(&event.event_id) {
            continue;
        }
        if let Payload::DebtImportanceDeclared {
            note,
            debt_event_id,
            ..
        } = &event.payload
        {
            if let Some(note) = note {
                if note.trim().is_empty() {
                    bail!(
                        "bundled event {} carries a blank debt importance note on {}; nothing was imported",
                        event.event_id,
                        validated.bundle.change_id
                    );
                }
            }
            if debt_event_id.trim().is_empty()
                || debt_event_id >= &event.event_id
                || !debt_events.contains(debt_event_id.as_str())
            {
                bail!(
                    "bundled event {} declares debt importance against unknown or non-debt event {:?} on {}: expected a preceding debt declaration or completion; nothing was imported",
                    event.event_id,
                    debt_event_id,
                    validated.bundle.change_id
                );
            }
        }
        if let Payload::RoleCorrectionRecorded {
            scope,
            asserted,
            withdrawn,
            reason,
        } = &event.payload
        {
            if reason.as_deref().is_some_and(|r| r.trim().is_empty()) {
                bail!(
                    "bundled event {} carries a blank role correction reason on {}; nothing was imported",
                    event.event_id,
                    validated.bundle.change_id
                );
            }
            scope.validate().with_context(|| {
                format!(
                    "bundled event {} carries an invalid role correction scope on {}; nothing was imported",
                    event.event_id, validated.bundle.change_id
                )
            })?;
            crate::trailers::validate_roles(asserted).with_context(|| {
                format!(
                    "bundled event {} carries invalid asserted roles on {}; nothing was imported",
                    event.event_id, validated.bundle.change_id
                )
            })?;
            crate::trailers::validate_roles(withdrawn).with_context(|| {
                format!(
                    "bundled event {} carries invalid withdrawn roles on {}; nothing was imported",
                    event.event_id, validated.bundle.change_id
                )
            })?;
        }
        if let Payload::RoleCorrectionWithdrawn {
            correction_event_id,
            reason,
        } = &event.payload
        {
            if reason.as_deref().is_some_and(|r| r.trim().is_empty()) {
                bail!(
                    "bundled event {} carries a blank role correction withdrawal reason on {}; nothing was imported",
                    event.event_id,
                    validated.bundle.change_id
                );
            }
            let has_preceding_correction = candidate.iter().any(|prior| {
                prior.event_id == *correction_event_id
                    && prior.event_id < event.event_id
                    && matches!(prior.payload, Payload::RoleCorrectionRecorded { .. })
            });
            if !has_preceding_correction {
                bail!(
                    "bundled event {} withdraws unknown or non-preceding role correction {:?} on {}; nothing was imported",
                    event.event_id,
                    correction_event_id,
                    validated.bundle.change_id
                );
            }
        }
    }
    let mut projected = state::reduce_with_repository(&candidate, rewrites, &repository_events)
        .context("combined local and bundled known events are not replayable")?;
    projected.follow_rewrites(rewrites)?;
    // A completion closes a member only at a patchset that member's ledger
    // here holds: the bundle's change against every completion naming it,
    // and each other member held here against a completion this import
    // introduces.
    crate::landing::Landings::from_events(repository_events.iter())
        .require_held_patchsets(&projected)?;
    if let Some(store) = store {
        let introduced = repository_events
            .iter()
            .filter(|event| repository.contains_key(&event.event_id))
            .collect::<Vec<_>>();
        let held = store.list_change_ids()?;
        let landings = crate::landing::Landings::from_events(introduced.iter().copied());
        for event in &introduced {
            let Payload::LandingCompleted { members, .. } = &event.payload else {
                continue;
            };
            for member in members {
                if member.change_id != validated.bundle.change_id
                    && held.contains(&member.change_id)
                {
                    let events = crate::landing::joined(
                        &store.load_events(&member.change_id)?,
                        &repository_events,
                    );
                    let mut partner =
                        state::reduce_with_repository(&events, rewrites, &repository_events)
                            .with_context(|| {
                                format!(
                                    "held landing member {} is not replayable",
                                    member.change_id
                                )
                            })?;
                    partner.follow_rewrites(rewrites)?;
                    landings.require_held_patchsets(&partner)?;
                }
            }
        }
    }
    crate::provisional::validate_resolution_history(&projected, &candidate, store)?;
    // Relations on the change are judged by the rules a local write is.
    crate::relations::Relations::replay(&candidate).map_err(|refusal| {
        anyhow::anyhow!("the bundle's relations on the change are refused: {refusal}")
    })?;
    // Replayability is not admissibility. A bundle legitimately carries the
    // lifecycle events a command would not append by hand, so the CLI's own
    // permission table is the wrong question here; what an import must still
    // refuse is a history that contradicts itself — a change closed twice,
    // work recorded after it closed, or post-integration work recorded before
    // it integrated.
    let mut closed_at: Option<&str> = None;
    let mut integrated = false;
    for event in &candidate {
        let terminal = matches!(
            event.payload,
            Payload::ChangeClosed { .. }
                | Payload::ChangeIntegrated { .. }
                | Payload::IntegrationAsserted { .. }
        );
        if let Some(first) = closed_at {
            if terminal {
                bail!(
                    "bundle closes {} twice: {first}, then {}",
                    validated.bundle.change_id,
                    event.event_id
                );
            }
            // What may follow a closure depends on which closure it was: the
            // audit domain records review after an integration, and a
            // changelog entry belongs to something that shipped. Neither
            // belongs after an abandonment.
            let admissible = match append_permission(&event.payload) {
                AppendPermission::AnyPhaseFact => true,
                AppendPermission::IntegratedOnlyFact | AppendPermission::OpenOrIntegratedFact => {
                    integrated
                }
                _ => false,
            };
            if !admissible {
                bail!(
                    "bundled event {} records work after {} closed at {first}",
                    event.event_id,
                    validated.bundle.change_id
                );
            }
        } else if append_permission(&event.payload) == AppendPermission::IntegratedOnlyFact {
            bail!(
                "bundled event {} records post-integration work before {} integrated",
                event.event_id,
                validated.bundle.change_id
            );
        }
        if terminal {
            closed_at = Some(&event.event_id);
            integrated = matches!(
                event.payload,
                Payload::ChangeIntegrated { .. }
                    | Payload::IntegrationAsserted { .. }
                    | Payload::ChangeClosed {
                        outcome: Closure::Integrated,
                        ..
                    }
            );
        }
    }
    Ok(projected)
}

#[allow(clippy::too_many_arguments)]
fn print_import_report(
    validated: &ValidatedBundle,
    local_repository_id: Option<&str>,
    new_events: &[String],
    skipped_events: &[String],
    conflicts: &[String],
    missing_objects: &[(String, &str, String)],
    pins: &[(String, String)],
    dry_run: bool,
) {
    if let Some(prefix) = &validated.bundle.since {
        println!(
            "prefix: {} ({} events verified)",
            prefix.sha256, prefix.event_count
        );
    }
    if let Some(local) = local_repository_id {
        if local != validated.bundle.repository_id {
            println!(
                "repository: bundle {} differs from local {local} (expected for cross-machine import)",
                validated.bundle.repository_id
            );
        }
    }
    for event_id in new_events {
        println!("new: {event_id}");
    }
    for event_id in skipped_events {
        println!("skipped: {event_id}");
    }
    for event_id in conflicts {
        println!("conflict: {event_id}");
    }
    for (event_id, kind, oid) in missing_objects {
        println!("warning: event {event_id} is missing {kind} commit {oid}");
    }
    for (event_id, event_type) in &validated.unknown_event_types {
        println!("unknown event type: {event_id} {event_type} (preserved verbatim)");
    }
    for (name, head) in pins {
        if dry_run {
            println!("would pin: {name} -> {head}");
        } else {
            println!("pin: {name} -> {head}");
        }
    }
    println!(
        "summary: new={} skipped={} conflicts={} missing_objects={}",
        new_events.len(),
        skipped_events.len(),
        conflicts.len(),
        missing_objects.len()
    );
    if dry_run {
        println!("dry-run: no events or refs written");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Rejudging must refuse a cycle instead of waiting for stability forever.
    /// The fixture supplies the carry/removal cycle at the production pass boundary.
    #[test]
    fn oscillating_rewrite_judgments_refuse_import() {
        let states = [vec!["X", "Y"], vec!["X"], vec![], vec!["Y"]];
        let mut passes = 0;
        let result = stabilize_rewrite_judgments(|| {
            assert!(passes < 5, "rejudging continued after a judgment state repeated instead of refusing the import");
            let state = states[passes % states.len()].clone();
            passes += 1;
            Ok(Some(state))
        });
        assert_eq!(
            result.unwrap_err().to_string(),
            "rewrite judgments do not stabilize; nothing was imported"
        );
        assert_eq!(passes, 5, "the first repeated non-stable state refuses");
    }
}
