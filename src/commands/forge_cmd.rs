use super::*;

/// Record a forge projection declaration. Allowed for any profile: a local
/// change may later be projected. Latest declaration supersedes, history
/// stays append-only.
#[allow(clippy::too_many_arguments)]
pub fn forge_declare(
    ctx: &Ctx,
    reference: &str,
    host: String,
    base_repo: String,
    base_ref: String,
    head_repo: String,
    head_ref: String,
    policy: String,
) -> Result<()> {
    let policy = crate::forge::ForgePolicy::parse(&policy)?;
    let store = ctx.store()?;
    let change_id = store.resolve_change(reference)?;
    let _transition = store.lock_transition(&change_id)?;
    let st = store.state(&change_id)?;
    let payload = Payload::ForgeProjection {
        host,
        base_repo,
        base_ref,
        head_repo,
        head_ref,
        policy,
    };
    crate::forge_observation::validate_projection(&payload, &st.forge)?;
    ensure_append_allowed(&st, &payload)?;
    let mut event = ctx.event(&store, &change_id, payload)?;
    store.append_local_event(&mut event)?;
    println!("forge projection declared: {change_id}");
    println!("event: {}", event.event_id);
    Ok(())
}

use crate::forge_observation::{ForgeObservation, ItemFacts, ObservationRecord};

fn observation<'a>(
    st: &'a ChangeState,
    named: Option<&str>,
) -> Result<Option<&'a ObservationRecord>> {
    let Some(named) = named else {
        return Ok(None);
    };
    if named.trim().is_empty() {
        bail!("empty observation reference");
    }
    let exact: Vec<_> = st
        .forge
        .observations
        .iter()
        .filter(|r| r.document.read_id == named || r.names_event(named))
        .collect();
    match exact.as_slice() {
        [r] if r.usable() => return Ok(Some(*r)),
        [..] if exact.len() == 1 => bail!("observation is conflicting or invalid"),
        [] => {}
        _ => bail!("observation reference is ambiguous between read and event IDs"),
    }
    let matches: Vec<_> = st
        .forge
        .observations
        .iter()
        .filter(|r| r.names_prefix(named))
        .collect();
    match matches.as_slice() {
        [r] if r.usable() => Ok(Some(*r)),
        [_] => bail!("observation is conflicting or invalid"),
        _ => bail!("observation reference must name exactly one recorded read"),
    }
}
fn value<T: Clone + PartialEq>(explicit: Option<T>, observed: Option<T>, name: &str) -> Result<T> {
    if let (Some(a), Some(b)) = (&explicit, &observed) {
        if a != b {
            bail!("explicit {name} disagrees with observation");
        }
    }
    explicit
        .or(observed)
        .ok_or_else(|| anyhow::anyhow!("{name} is required without a usable observation"))
}
fn current_link<'a>(
    st: &'a ChangeState,
    named: Option<&str>,
    obs: Option<&ObservationRecord>,
) -> Result<&'a crate::forge::ForgeLinkRecord> {
    let current = st
        .forge
        .link
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("no forge link recorded"))?;
    if let Some(named) = named {
        if named.trim().is_empty() {
            bail!("empty link reference");
        }
        let matches: Vec<_> = st
            .forge
            .links
            .iter()
            .filter(|r| r.event_id.starts_with(named))
            .collect();
        match matches.as_slice() {
            [r] if r.event_id == current.event_id => {}
            _ => bail!("link reference must name the current link unambiguously"),
        }
    }
    if let Some(obs) = obs {
        crate::forge_observation::validate_current_identity(&obs.document, &st.forge)?;
    }
    Ok(current)
}
/// Each reference a read carries, the claim it supports and whether custody
/// can supply its bytes. Availability is read from the bytes at the moment of
/// the receipt; the recorded facts never depend on it.
fn references(
    document: &ForgeObservation,
    custody: &crate::custody::Custody,
) -> Vec<(serde_json::Value, crate::custody::Availability)> {
    let responses = document.responses.iter().map(|r| {
        (
            &r.content,
            serde_json::json!({"kind":"response","response_id":r.response_id}),
        )
    });
    let items = document.items.iter().map(|i| {
        (
            &i.content,
            serde_json::json!({"kind":"item","item_kind":i.kind,"node_id":i.node_id,"generation_id":i.generation_id}),
        )
    });
    responses
        .chain(items)
        .map(|(content, supports)| {
            let availability = custody.availability(&crate::custody::Content::from(content));
            let mut entry = serde_json::json!({
                "provider":content.provider, "handle":content.handle,
                "sha256":content.sha256, "byte_length":content.byte_length,
                "reported_capture":content.capture, "supports":supports,
                "availability":availability.label(),
            });
            if let crate::custody::Availability::Corrupt(reason) = &availability {
                entry["detail"] = serde_json::json!(reason);
            }
            (entry, availability)
        })
        .collect()
}
fn receipt(
    command: &str,
    change: &str,
    event_id: &str,
    obs: Option<&ObservationRecord>,
    custody: &crate::custody::Custody,
    outcome: &str,
    json: bool,
) -> Result<()> {
    let doc = obs.map(|o| &o.document);
    let references = doc.map(|d| references(d, custody)).unwrap_or_default();
    let result = serde_json::json!({
        "schema":"arc-forge-receipt/1", "command":command, "change":change,
        "event_ids":[event_id], "observation_id":obs.map(|o| &o.event_id),
        "read_id":doc.map(|d| &d.read_id), "generation_ids":doc.map(|d| d.generations.iter().map(|g| &g.generation_id).collect::<Vec<_>>()).unwrap_or_default(),
        "outcome":outcome, "coverage":doc.map(|d| &d.coverage),
        "availability":references.iter().map(|(entry, _)| entry).collect::<Vec<_>>()
    });
    if json {
        println!("{}", serde_json::to_string_pretty(&result)?);
    } else {
        println!("forge {command} {outcome}: {change}");
        println!("event: {event_id}");
        if let Some(d) = doc {
            println!("read: {} observation: {}", d.read_id, obs.unwrap().event_id);
            let count = |wanted: &str| {
                references
                    .iter()
                    .filter(|(_, availability)| availability.label() == wanted)
                    .count()
            };
            let corrupt = count("corrupt");
            println!(
                "coverage: {:?}; generations: {}; references: {} available, {} unavailable{}",
                d.coverage.overall.state,
                d.generations.len(),
                count("available"),
                count("unavailable"),
                if corrupt > 0 {
                    format!(", {corrupt} corrupt")
                } else {
                    String::new()
                }
            );
        } else {
            println!("unretained assertion; acquisition time: unknown");
        }
    }
    Ok(())
}

pub fn forge_observe_example() -> Result<()> {
    let example = crate::forge_ingest::example_observation();
    println!("{}", serde_json::to_string_pretty(&example)?);
    Ok(())
}

pub struct ForgeIngestArgs {
    pub file: String,
    pub format: crate::forge_ingest::InputFormat,
    pub overrides: crate::forge_ingest::IngestOverrides,
    pub comments_file: Option<String>,
    pub reviews_file: Option<String>,
    pub checks_file: Option<String>,
    pub out_manifest: Option<std::path::PathBuf>,
    pub out_custody_dir: Option<std::path::PathBuf>,
    pub dry_run: bool,
    pub json: bool,
}

fn read_input_bytes(path: &str) -> Result<Vec<u8>> {
    if path == "-" {
        let mut buf = Vec::new();
        std::io::stdin()
            .read_to_end(&mut buf)
            .context("cannot read provider payload from stdin")?;
        Ok(buf)
    } else {
        std::fs::read(path).with_context(|| format!("cannot read {path}"))
    }
}

pub fn forge_ingest(ctx: &Ctx, reference: &str, args: ForgeIngestArgs) -> Result<()> {
    let primary_bytes = read_input_bytes(&args.file)?;
    let comments_bytes = args
        .comments_file
        .as_deref()
        .map(read_input_bytes)
        .transpose()?;
    let reviews_bytes = args
        .reviews_file
        .as_deref()
        .map(read_input_bytes)
        .transpose()?;
    let checks_bytes = args
        .checks_file
        .as_deref()
        .map(read_input_bytes)
        .transpose()?;

    let store = if args.dry_run {
        Store::discover_for_reading(&ctx.cwd)?
    } else {
        ctx.store()?
    };
    let change_id = store.resolve_change(reference)?;
    let _transition = (!args.dry_run)
        .then(|| store.lock_transition(&change_id))
        .transpose()?;
    let st = store.state(&change_id)?;

    let build_with_history = |history: &[ObservationRecord]| {
        crate::forge_ingest::build_observation(
            &primary_bytes,
            &args.file,
            comments_bytes
                .as_deref()
                .map(|bytes| crate::forge_ingest::SupplementalInput {
                    response_id: "comments",
                    handle: args.comments_file.as_deref().unwrap_or("comments"),
                    bytes,
                }),
            reviews_bytes
                .as_deref()
                .map(|bytes| crate::forge_ingest::SupplementalInput {
                    response_id: "reviews",
                    handle: args.reviews_file.as_deref().unwrap_or("reviews"),
                    bytes,
                }),
            checks_bytes
                .as_deref()
                .map(|bytes| crate::forge_ingest::SupplementalInput {
                    response_id: "checks",
                    handle: args.checks_file.as_deref().unwrap_or("checks"),
                    bytes,
                }),
            args.format,
            &args.overrides,
            history,
        )
    };
    let existing_pos = args.overrides.read_id.as_deref().and_then(|rid| {
        st.forge
            .observations
            .iter()
            .position(|r| r.document.read_id == rid)
    });
    let mut built = build_with_history(match existing_pos {
        Some(pos) => &st.forge.observations[..pos],
        None => &st.forge.observations,
    })?;
    if existing_pos.is_none() {
        if let Some(pos) = st
            .forge
            .observations
            .iter()
            .position(|r| r.document.read_id == built.document.read_id)
        {
            built = build_with_history(&st.forge.observations[..pos])?;
        }
    }

    if let Some(path) = &args.out_manifest {
        let rendered = serde_json::to_vec_pretty(&built.document)?;
        std::fs::write(path, rendered)
            .with_context(|| format!("cannot write manifest {}", path.display()))?;
    }
    if let Some(dir) = &args.out_custody_dir {
        crate::forge_ingest::write_custody_dir(dir, &built.blobs)?;
    }

    if args.dry_run {
        if args.json || args.out_manifest.is_none() {
            println!("{}", serde_json::to_string_pretty(&built.document)?);
        } else {
            println!(
                "forge ingest dry-run: {change_id} (read {}, {} generations, {} custody blobs)",
                built.document.read_id,
                built.document.generations.len(),
                built.blobs.len()
            );
        }
        return Ok(());
    }

    let document = built.document;
    let custody = crate::custody::Custody::at(&store.root);
    let publish_blobs = || -> Result<()> {
        for reference in document.contents() {
            let content = crate::custody::Content::from(reference);
            if let Some(bytes) = built.blobs.get(&content.sha256) {
                custody.install_bytes(&content, bytes)?;
            }
        }
        Ok(())
    };

    if let Some(original) = st
        .forge
        .observations
        .iter()
        .find(|r| r.document.read_id == document.read_id)
    {
        if !original.usable() {
            bail!("read_id is conflicting or invalid");
        }
        if original.document != document {
            bail!("read_id conflicts with recorded observation");
        }
        publish_blobs()?;
        return receipt(
            "ingest",
            &change_id,
            &original.event_id,
            Some(original),
            &custody,
            "already-recorded",
            args.json,
        );
    }

    let payload = Payload::ForgeObservationRecorded {
        observation: document.clone(),
    };
    crate::forge_observation::validate_projection(&payload, &st.forge)?;
    ensure_append_allowed(&st, &payload)?;
    ctx.ensure_declared_actor(&store)?;
    custody.verify_destination()?;
    publish_blobs()?;
    let mut event = ctx.event(&store, &change_id, payload)?;
    store.append_local_event(&mut event)?;
    let obs = ObservationRecord {
        event_id: event.event_id.clone(),
        created_at: event.created_at,
        document,
        aliases: Vec::new(),
        conflict: false,
        invalid: None,
    };
    receipt(
        "ingest",
        &change_id,
        &event.event_id,
        Some(&obs),
        &custody,
        "recorded",
        args.json,
    )
}

pub fn forge_observe(
    ctx: &Ctx,
    reference: &str,
    file: &str,
    custody_dir: Option<&str>,
    json: bool,
) -> Result<()> {
    let document: ForgeObservation = serde_json::from_slice(&std::fs::read(file)?)?;
    let store = ctx.store()?;
    let change_id = store.resolve_change(reference)?;
    let _transition = store.lock_transition(&change_id)?;
    let st = store.state(&change_id)?;
    let custody = crate::custody::Custody::at(&store.root);
    if let Some(original) = st
        .forge
        .observations
        .iter()
        .find(|r| r.document.read_id == document.read_id)
    {
        if !original.usable() {
            bail!("read_id is conflicting or invalid");
        }
        if original.document != document {
            bail!("read_id conflicts with recorded observation");
        }
        materialize(&custody, &document, custody_dir)?;
        return receipt(
            "observe",
            &change_id,
            &original.event_id,
            Some(original),
            &custody,
            "already-recorded",
            json,
        );
    }
    document.validate(&st.forge.observations)?;
    let payload = Payload::ForgeObservationRecorded {
        observation: document.clone(),
    };
    crate::forge_observation::validate_projection(&payload, &st.forge)?;
    ensure_append_allowed(&st, &payload)?;
    ctx.ensure_declared_actor(&store)?;
    // Verified bytes land before the event that cites them, and a refusal in
    // either step leaves the other unwritten.
    let planned = plan_materialization(&document, custody_dir)?;
    if let Some(planned) = &planned {
        planned.publish(&custody)?;
    }
    let mut event = ctx.event(&store, &change_id, payload)?;
    store.append_local_event(&mut event)?;
    let obs = ObservationRecord {
        event_id: event.event_id.clone(),
        created_at: event.created_at,
        document,
        aliases: Vec::new(),
        conflict: false,
        invalid: None,
    };
    receipt(
        "observe",
        &change_id,
        &event.event_id,
        Some(&obs),
        &custody,
        "recorded",
        json,
    )
}

/// Adapter-supplied files for the references a read carries, all verified.
fn plan_materialization(
    document: &ForgeObservation,
    custody_dir: Option<&str>,
) -> Result<Option<crate::custody::Materialization>> {
    let Some(dir) = custody_dir else {
        return Ok(None);
    };
    let wanted = document
        .contents()
        .map(crate::custody::Content::from)
        .collect();
    crate::custody::plan_materialization(std::path::Path::new(dir), &wanted)
        .with_context(|| format!("custody directory {dir} refused; nothing was recorded"))
        .map(Some)
}
fn materialize(
    custody: &crate::custody::Custody,
    document: &ForgeObservation,
    custody_dir: Option<&str>,
) -> Result<()> {
    if let Some(planned) = plan_materialization(document, custody_dir)? {
        planned.publish(custody)?;
    }
    Ok(())
}

pub fn forge_link(ctx: &Ctx, reference: &str, args: ForgeLinkArgs) -> Result<i32> {
    let store = ctx.store()?;
    let change_id = store.resolve_change(reference)?;
    let _transition = store.lock_transition(&change_id)?;
    let st = store.state(&change_id)?;
    let obs = observation(&st, args.observation.as_deref())?;
    let p = obs.map(|r| &r.document.provider_identity);
    let tuple = crate::forge::ForgeTuple {
        base_repo: value(args.base_repo, p.map(|p| p.base_repo.clone()), "base-repo")?,
        base_ref: value(args.base_ref, p.map(|p| p.base_ref.clone()), "base-ref")?,
        head_repo: value(args.head_repo, p.map(|p| p.head_repo.clone()), "head-repo")?,
        head_ref: value(args.head_ref, p.map(|p| p.head_ref.clone()), "head-ref")?,
    };
    if let Err(refusal) = crate::forge::validate_link(st.forge.projection.as_ref(), &tuple) {
        eprintln!("forge link refused: {}", refusal.message());
        return Ok(10);
    }
    if let Some(p) = p {
        if st
            .forge
            .projection
            .as_ref()
            .is_none_or(|d| d.host != p.host)
        {
            eprintln!("forge link refused: observation host differs from declared host");
            return Ok(10);
        }
    }
    let head = obs.and_then(|o| o.document.observed_head_sha.clone());
    if obs.is_some() && head.is_none() {
        bail!("observation has no raw head");
    }
    let payload = Payload::ForgeLink {
        observation: obs.map(|r| r.event_id.clone()),
        pr_number: value(args.pr_number, p.map(|p| p.pr_number), "pr")?,
        url: value(args.url, p.map(|p| p.url.clone()), "url")?,
        base_repo: tuple.base_repo,
        base_ref: tuple.base_ref,
        head_repo: tuple.head_repo,
        head_ref: tuple.head_ref,
        head_sha: value(args.head_sha, head, "head-sha")?,
    };
    crate::forge_observation::validate_projection(&payload, &st.forge)?;
    ensure_append_allowed(&st, &payload)?;
    let mut event = ctx.event(&store, &change_id, payload)?;
    store.append_local_event(&mut event)?;
    receipt(
        "link",
        &change_id,
        &event.event_id,
        obs,
        &crate::custody::Custody::at(&store.root),
        "recorded",
        args.json,
    )?;
    Ok(0)
}

pub fn forge_checks(ctx: &Ctx, reference: &str, args: ForgeChecksArgs) -> Result<()> {
    let store = ctx.store()?;
    let change_id = store.resolve_change(reference)?;
    let _transition = store.lock_transition(&change_id)?;
    let st = store.state(&change_id)?;
    let obs = observation(&st, args.observation.as_deref())?;
    if args.link.is_some() || obs.is_some() {
        current_link(&st, args.link.as_deref(), obs)?;
    }
    let observed = obs
        .map(|r| {
            let facts: Vec<_> = r
                .document
                .items
                .iter()
                .filter_map(|i| {
                    if let ItemFacts::Checks { state, .. } = i.facts {
                        Some(state)
                    } else {
                        None
                    }
                })
                .collect();
            match facts.as_slice() {
                [state] => Ok(*state),
                _ => bail!("observation must carry exactly one check rollup"),
            }
        })
        .transpose()?;
    if obs.is_some() && args.detail.is_some() {
        bail!("--detail has no typed observed value to agree with");
    }
    let pr_head = value(
        args.pr_head,
        obs.and_then(|r| r.document.observed_head_sha.clone()),
        "pr-head",
    )?;
    let payload = Payload::ForgeChecks {
        binding_recorded: true,
        link_event_id: st.forge.link.as_ref().map(|link| link.event_id.clone()),
        observation: obs.map(|r| r.event_id.clone()),
        pr_head,
        state: value(args.state, observed, "state")?,
        detail: args.detail,
    };
    crate::forge_observation::validate_projection(&payload, &st.forge)?;
    ensure_append_allowed(&st, &payload)?;
    let mut event = ctx.event(&store, &change_id, payload)?;
    store.append_local_event(&mut event)?;
    receipt(
        "checks",
        &change_id,
        &event.event_id,
        obs,
        &crate::custody::Custody::at(&store.root),
        "recorded",
        args.json,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn forge_pr_state(
    ctx: &Ctx,
    reference: &str,
    state: Option<crate::forge::ForgePrState>,
    merge_sha: Option<String>,
    link: Option<String>,
    named: Option<String>,
    json: bool,
) -> Result<()> {
    let store = ctx.store()?;
    let change_id = store.resolve_change(reference)?;
    let _transition = store.lock_transition(&change_id)?;
    let st = store.state(&change_id)?;
    let obs = observation(&st, named.as_deref())?;
    let current = current_link(&st, link.as_deref(), obs)?;
    let fact = obs
        .map(|r| {
            let facts: Vec<_> = r
                .document
                .items
                .iter()
                .filter_map(|i| {
                    if let ItemFacts::PullRequest { state, merge_sha } = &i.facts {
                        Some((*state, merge_sha.clone()))
                    } else {
                        None
                    }
                })
                .collect();
            match facts.as_slice() {
                [fact] => Ok(fact.clone()),
                _ => bail!("observation must carry exactly one PR lifecycle fact"),
            }
        })
        .transpose()?;
    let state = value(state, fact.as_ref().map(|f| f.0), "state")?;
    let merge_sha = if let Some((_, observed)) = fact {
        if merge_sha.is_some() && merge_sha != observed {
            bail!("explicit merge-sha disagrees with observation");
        }
        observed
    } else {
        merge_sha
    };
    if (state == crate::forge::ForgePrState::Merged) != merge_sha.is_some() {
        bail!("merged requires --merge-sha; merge-sha is only valid with state merged");
    }
    let payload = Payload::ForgePrState {
        observation: obs.map(|r| r.event_id.clone()),
        state,
        merge_sha,
        link_event_id: Some(current.event_id.clone()),
        pr_head: Some(current.observed_head_sha.clone()),
    };
    crate::forge_observation::validate_projection(&payload, &st.forge)?;
    ensure_append_allowed(&st, &payload)?;
    let mut event = ctx.event(&store, &change_id, payload)?;
    store.append_local_event(&mut event)?;
    receipt(
        "pr-state",
        &change_id,
        &event.event_id,
        obs,
        &crate::custody::Custody::at(&store.root),
        "recorded",
        json,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_ctx(cwd: PathBuf, actor_source: ActorSource) -> Ctx {
        Ctx {
            cwd,
            reads_only: false,
            actor: "alice".into(),
            actor_source,
            operator: None,
            fallback_announced: std::sync::atomic::AtomicBool::new(false),
            harness: None,
            session: None,
            session_link: None,
            model: None,
            model_source: None,
            invoker_attribution: Default::default(),
            subagent_diagnostic: Default::default(),
            subagent_warning_announced: Default::default(),
            model_attribution: Default::default(),
            model_unavailable_announced: Default::default(),
            on_behalf_of: None,
            for_partner_repo: false,
            ignored_cross_repo_lands_with: BTreeSet::new(),
        }
    }

    #[test]
    fn forge_observe_refuses_undeclared_actor_before_publishing_custody() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        gitio::git(&root, &["init", "-b", "master"]).unwrap();
        gitio::git(&root, &["config", "user.name", "Alice"]).unwrap();
        gitio::git(&root, &["config", "user.email", "alice@arc-fixture.dev"]).unwrap();
        gitio::git(&root, &["config", "commit.gpgsign", "false"]).unwrap();
        std::fs::create_dir_all(root.join(".arc")).unwrap();
        std::fs::write(
            root.join(".arc/policy.toml"),
            "[policy]\nrequire_declared_actor = true\n",
        )
        .unwrap();
        gitio::git(&root, &["add", ".arc/policy.toml"]).unwrap();
        gitio::git(&root, &["commit", "-m", "init"]).unwrap();
        let base = gitio::head(&root).unwrap();

        let declared = test_ctx(root.clone(), ActorSource::Flag);
        let store = declared.store().unwrap();
        let change_id = "chg-forge-observe-actor";
        let opened_payload: Payload = serde_json::from_value(serde_json::json!({
            "event_type": "change-opened",
            "slug": "forge-observe-actor",
            "title": "Observe actor gate",
            "branch": "arc/forge-observe-actor",
            "target_branch": "master",
            "base": base,
            "profile": "forge"
        }))
        .unwrap();
        let mut opened = declared.event(&store, change_id, opened_payload).unwrap();
        store.append_local_event(&mut opened).unwrap();

        let payload = serde_json::to_vec(&serde_json::json!({
            "number": 42,
            "id": "PR_42",
            "url": "https://github.com/acme/widget/pull/42",
            "state": "OPEN",
            "title": "Observe check",
            "body": "Body",
            "baseRefName": "master",
            "baseRefOid": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            "headRefName": "arc/forge-observe-actor",
            "headRefOid": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "comments": [
                { "id": "IC_1", "author": { "login": "bob" }, "body": "hello" }
            ]
        }))
        .unwrap();
        let built = crate::forge_ingest::build_observation(
            &payload,
            "pr.json",
            None,
            None,
            None,
            crate::forge_ingest::InputFormat::Auto,
            &crate::forge_ingest::IngestOverrides::default(),
            &[],
        )
        .unwrap();
        let obs_path = dir.path().join("obs.json");
        std::fs::write(&obs_path, serde_json::to_vec(&built.document).unwrap()).unwrap();
        let custody_src = dir.path().join("custody-src");
        let custody_sha_dir = custody_src.join("sha256");
        std::fs::create_dir_all(&custody_sha_dir).unwrap();
        for (sha, bytes) in &built.blobs {
            std::fs::write(custody_sha_dir.join(sha), bytes).unwrap();
        }

        let assumed = test_ctx(root.clone(), ActorSource::GitFallback);
        let err = forge_observe(
            &assumed,
            change_id,
            obs_path.to_str().unwrap(),
            Some(custody_src.to_str().unwrap()),
            false,
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("actor") || err.to_string().contains("declared"),
            "unexpected error: {err:#}"
        );
        let custody_objects = store.root.join("custody/sha256");
        let leaked = std::fs::read_dir(&custody_objects)
            .ok()
            .map(|entries| entries.count())
            .unwrap_or(0);
        assert_eq!(
            leaked, 0,
            "custody files must not be published on actor refusal"
        );
    }
}
