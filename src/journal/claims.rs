use super::*;

/// The facility marker under which artifact claims are recorded. An artifact
/// filed before it can say nothing about whether anybody worked on it; one
/// filed after it, carrying no claim events, was never started.
pub(super) const ARTIFACT_CLAIM_CAPABILITY: &str = "artifact-claims";

/// The lease a claim takes when the caller names no other, matching the
/// ledger's default so a claim means the same span in either store.
pub(super) const DEFAULT_ARTIFACT_CLAIM_TTL: u64 = 2 * 60 * 60;

/// One checkpoint recorded against a claim.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct ArtifactCheckpoint {
    pub(crate) checkpoint_id: String,
    pub(crate) ts: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) next: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) gate: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) blocker: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) supersedes_checkpoint: Option<String>,
    /// Every checkpoint this one corrects when a takeover names more than
    /// one; the first target is repeated in `supersedes_checkpoint` for
    /// readers that predate this field. Empty on a checkpoint that names one
    /// or none, so its projection is unchanged.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) supersedes_checkpoints: Vec<String>,
    pub(crate) digest: String,
}

/// How a claim stopped being worked.
///
/// Owner closure and effective termination are distinct facts. An owner who
/// releases says why; an artifact consumed, transitioned, or taken up by a
/// change ends every claim on it without anybody declaring an outcome, and
/// inventing one would credit the dead owner with a decision they never made.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct ClaimClosure {
    /// The closure the owner declared, when the owner ended it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) outcome: Option<String>,
    /// The lifecycle event that ended it, when something other than the owner
    /// did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) ended_by: Option<String>,
    pub(crate) ts: String,
}

/// One claim on one journal artifact.
///
/// The lease itself is a [`ClaimState`], the same value a change claim
/// reduces to, so both are timed by [`state::claim_timing_at`] and neither
/// store carries its own idea of when a lease has run out.
#[derive(Clone, Serialize)]
pub(crate) struct ArtifactClaim {
    pub(crate) file: String,
    #[serde(flatten)]
    pub(crate) state: ClaimState,
    /// The blocker reference as the caller wrote it, beside the typed form
    /// the shared state carries.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) blocker: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) displaced: Option<DisplacedClaim>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) checkpoints: Vec<ArtifactCheckpoint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) closure: Option<ClaimClosure>,
}

impl ArtifactClaim {
    pub(crate) fn is_open(&self) -> bool {
        self.closure.is_none()
    }

    /// The checkpoints that remain this claim's answers to what a successor
    /// should read, given the artifact-wide supersessions.
    pub(crate) fn tip_checkpoints<'a>(
        &'a self,
        superseded: &HashSet<String>,
    ) -> Vec<&'a ArtifactCheckpoint> {
        self.checkpoints
            .iter()
            .filter(|checkpoint| !superseded.contains(checkpoint.checkpoint_id.as_str()))
            .collect()
    }
}

/// Every checkpoint on one artifact that a later checkpoint replaces.
///
/// A checkpoint supersedes its claim's earlier checkpoints: ordinary progress
/// moves the continuation forward without a `--supersedes` edge. A named
/// target supersedes across claims, which is how a takeover converges the tip
/// an earlier identity left. Only a named target crosses the claim boundary:
/// two claims' tips stay contested until one of them is named.
pub(super) fn superseded_checkpoints(claims: &[ArtifactClaim]) -> HashSet<String> {
    let mut superseded = HashSet::new();
    for claim in claims {
        if let Some((_, older)) = claim.checkpoints.split_last() {
            for checkpoint in older {
                superseded.insert(checkpoint.checkpoint_id.clone());
            }
        }
        for checkpoint in &claim.checkpoints {
            if let Some(target) = checkpoint.supersedes_checkpoint.as_deref() {
                superseded.insert(target.to_string());
            }
            for target in &checkpoint.supersedes_checkpoints {
                superseded.insert(target.clone());
            }
        }
    }
    superseded
}

/// Whether an artifact can be picked up, in one word.
///
/// Tier, blockers, and open questions are their own fields elsewhere: folding
/// them in here would make one enum answer several questions at once and
/// none of them legibly.
#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Availability {
    /// Nobody holds it.
    Available,
    /// The successor lacks complete publication evidence.
    PendingTransition,
    /// Somebody holds a lease that has not run out.
    Occupied,
    /// A lease is held and has run out, so it may be taken over.
    Reclaimable,
    /// The artifact has been consumed; no claim on it can be worked.
    Terminal,
}

/// What the promotion join says about the work an artifact drove.
#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum PromotionState {
    /// Every change this artifact was promoted into has closed. The artifact
    /// itself stays live: an umbrella plan can outlive one promotion, so this
    /// is a reading of the ledger join, not a lifecycle state.
    Closed,
}

impl PromotionState {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Closed => "closed",
        }
    }
}

impl Availability {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::PendingTransition => "pending-transition",
            Self::Occupied => "occupied",
            Self::Reclaimable => "reclaimable",
            Self::Terminal => "terminal",
        }
    }
}

/// What is known about who has worked an artifact.
///
/// An artifact older than the facility is not an artifact nobody worked; it
/// is one whose history was never recorded, and the two must not read alike.
#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum ClaimHistory {
    Unknown,
    NeverStarted,
}

/// The identity a claim event records: whoever the invocation represented,
/// falling back to whoever ran it. A lead claiming for an executor records
/// both, and it is the executor who holds the claim. An event that leaves out
/// any of the three names no holder, so it is no claim.
pub(super) fn claim_owner(event: &JournalEvent) -> Option<ClaimIdentity> {
    Some(ClaimIdentity {
        actor: event
            .on_behalf_of
            .as_deref()
            .or(event.actor.as_deref())
            .and_then(present)?
            .to_string(),
        harness: event.harness()?.to_string(),
        session: event.session()?.to_string(),
    })
}

/// The actor a claim made by this invocation is held under: the subject it
/// represents, else the declared actor.
pub(super) fn claim_actor(ctx: &Ctx) -> Option<String> {
    ctx.on_behalf_of.clone().or_else(|| declared_actor(ctx))
}

/// The caller's own claim identity, in the shape ownership is compared in,
/// when all three halves are established.
pub(super) fn caller_claim_identity(ctx: &Ctx) -> Option<ClaimIdentity> {
    let (harness, session) = identity(ctx);
    Some(ClaimIdentity {
        actor: claim_actor(ctx)?,
        harness: harness?,
        session: session?,
    })
}

/// A blocker reference in the ledger's typed shape. A reference naming an
/// open change is that change; anything else is external to arc, which is
/// what the free text beside it is for.
pub(super) fn artifact_blocker_ref(raw: &str) -> BlockerRef {
    match raw.split_once(':') {
        Some(("change", change_id)) if !change_id.is_empty() => BlockerRef::Change {
            change_id: change_id.to_string(),
        },
        _ => BlockerRef::External,
    }
}

/// Which lifecycle event ended the claims open on an artifact when it reached
/// one. A change taking the artifact up is named apart from an ordinary
/// consumption because a successor reads them differently: one says the work
/// moved into the ledger, the other says it was disposed of.
pub(super) fn terminal_kind(event: &JournalEvent) -> Option<&'static str> {
    match event.event.as_str() {
        "consumed" => Some(
            if event.outcome.as_deref() == Some("superseded")
                && event
                    .note
                    .as_deref()
                    .is_some_and(|note| note.starts_with("change "))
            {
                "change-opened"
            } else {
                "consumed"
            },
        ),
        "transition" => Some("transition"),
        "relocated" => Some("relocated"),
        "archived" | "storage-completed"
            if event.outcome.as_deref() == Some("unresolved")
                && event
                    .storage_operation
                    .as_deref()
                    .is_none_or(|op| op == "archive") =>
        {
            Some("archived")
        }
        _ => None,
    }
}

/// Every claim recorded on one artifact, oldest first.
///
/// Only events naming a claim's exact ID move it: an unrelated write by the
/// same session is not evidence that the work is still being done, and
/// treating it as activity is how an abandoned lease stays live forever.
pub(super) fn artifact_claims(events: &[JournalEvent], file: &str) -> Vec<ArtifactClaim> {
    let mut claims: Vec<ArtifactClaim> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    // Only an event naming the artifact, or superseding it, acts on its
    // claims. That test is cheap, so it runs before the full validity check.
    let addressed = |event: &&JournalEvent| {
        event.file.as_deref() == Some(file) || event.supersedes.as_deref() == Some(file)
    };
    for event in events
        .iter()
        .filter(addressed)
        .filter(|event| event.known())
    {
        let Some(timestamp) = event.timestamp() else {
            continue;
        };
        // A terminal event ends every claim still open at that point, and is
        // not addressed to any one of them.
        if let Some(kind) = terminal_kind(event) {
            for claim in claims.iter_mut().filter(|claim| claim.is_open()) {
                claim.closure = Some(ClaimClosure {
                    outcome: None,
                    ended_by: Some(kind.to_string()),
                    ts: event.ts.clone(),
                });
            }
            continue;
        }
        if event.file.as_deref() != Some(file) {
            continue;
        }
        let Some(claim_id) = event.claim_id.as_deref() else {
            continue;
        };
        if event.event == "claim-set" {
            let Some(owner) = claim_owner(event) else {
                continue;
            };
            // A displaced claim ends here. Nothing else would close it, and a
            // lease nobody can renew that still reads as held would occupy the
            // artifact forever.
            if let Some(displaced) = &event.displaced {
                if let Some(previous) = index
                    .get(&displaced.claim_id)
                    .copied()
                    .and_then(|at| claims.get_mut(at))
                    .filter(|claim| claim.is_open())
                {
                    previous.closure = Some(ClaimClosure {
                        outcome: None,
                        ended_by: Some("displaced".to_string()),
                        ts: event.ts.clone(),
                    });
                }
            }
            index.insert(claim_id.to_string(), claims.len());
            claims.push(ArtifactClaim {
                file: file.to_string(),
                state: ClaimState {
                    claim_id: claim_id.to_string(),
                    owner,
                    ttl_seconds: event.ttl_seconds.unwrap_or(DEFAULT_ARTIFACT_CLAIM_TTL),
                    // Artifact work is not staged against per-stage budgets:
                    // its lease is the whole of what expires.
                    stage_budgets: std::collections::BTreeMap::new(),
                    claimed_at: timestamp,
                    last_activity_at: timestamp,
                    progress: None,
                    // The artifact claim records its displacement in its own
                    // field, beside the lease rather than inside it.
                    displaced: None,
                },
                blocker: None,
                displaced: event.displaced.clone(),
                checkpoints: Vec::new(),
                closure: None,
            });
            continue;
        }
        let Some(claim) = index
            .get(claim_id)
            .copied()
            .and_then(|at| claims.get_mut(at))
            .filter(|claim| claim.is_open())
        else {
            continue;
        };
        if claim_owner(event).as_ref() != Some(&claim.state.owner) {
            continue;
        }
        match event.event.as_str() {
            "claim-renewed" => {
                if let Some(ttl) = event.ttl_seconds {
                    claim.state.ttl_seconds = ttl;
                }
                claim.state.last_activity_at = claim.state.last_activity_at.max(timestamp);
            }
            "claim-stage" => {
                let Some(stage) = event.stage.as_deref().and_then(parse_claim_stage) else {
                    continue;
                };
                claim.blocker = event.blocker.clone();
                claim.state.progress = Some(StageProgress {
                    stage,
                    note: event.note.clone(),
                    blocker: event.blocker.as_deref().map(artifact_blocker_ref),
                    changed_at: timestamp,
                });
                claim.state.last_activity_at = claim.state.last_activity_at.max(timestamp);
            }
            "checkpoint" => {
                claim.checkpoints.push(ArtifactCheckpoint {
                    checkpoint_id: event.checkpoint_id.clone().unwrap_or_default(),
                    ts: event.ts.clone(),
                    next: event.next.clone(),
                    gate: event.gate.clone(),
                    blocker: event.blocker.clone(),
                    supersedes_checkpoint: event.supersedes_checkpoint.clone(),
                    supersedes_checkpoints: event
                        .supersedes_checkpoints
                        .clone()
                        .unwrap_or_default(),
                    digest: event.digest.clone().unwrap_or_default(),
                });
                claim.state.last_activity_at = claim.state.last_activity_at.max(timestamp);
            }
            "claim-released" => {
                claim.closure = Some(ClaimClosure {
                    outcome: event.outcome.clone(),
                    ended_by: None,
                    ts: event.ts.clone(),
                });
            }
            _ => {}
        }
    }
    claims
}

/// The claims on an artifact that nothing has ended, oldest first.
pub(crate) fn open_artifact_claims(events: &[JournalEvent], file: &str) -> Vec<ArtifactClaim> {
    artifact_claims(events, file)
        .into_iter()
        .filter(ArtifactClaim::is_open)
        .collect()
}

/// The active advisory claim on `file` at `now`, when one is live.
pub(crate) fn active_artifact_claim(
    events: &[JournalEvent],
    file: &str,
    now: DateTime<Utc>,
) -> Option<ActiveArtifactClaim> {
    if is_consumed(events, file) {
        return None;
    }
    open_artifact_claims(events, file)
        .into_iter()
        .rev()
        .find_map(|claim| {
            let timing = state::claim_timing_at(&claim.state, now);
            timing.active.then(|| ActiveArtifactClaim {
                owner: format!(
                    "{} via {}",
                    claim.state.owner.actor, claim.state.owner.harness
                ),
                at: claim
                    .state
                    .claimed_at
                    .to_rfc3339_opts(SecondsFormat::Secs, true),
                expires_at: timing.expires_at,
            })
        })
}

pub(super) fn pending_transition(dir: &Path, events: &[JournalEvent], file: &str) -> bool {
    if relocation(events, file).is_some() {
        return false;
    }
    events.iter().any(|event| {
        event.event == "transition"
            && event.file.as_deref() == Some(file)
            && !event.creates_artifact(dir, events)
    })
}

/// A successor whose publication evidence is incomplete is not live work:
/// promoting, converting, or claiming it would carry partial bytes forward.
/// Its source transition is what completes it.
pub(super) fn refuse_pending_successor(
    dir: &Path,
    events: &[JournalEvent],
    file: &str,
) -> Result<()> {
    if pending_transition(dir, events, file) {
        bail!("{file} is a pending transition without complete publication evidence; retry its source transition before promotion");
    }
    Ok(())
}

/// Whether an artifact can be picked up, and what is known about who has.
pub(super) fn artifact_availability(
    events: &[JournalEvent],
    file: &str,
    claims: &[ArtifactClaim],
    now: DateTime<Utc>,
) -> (Availability, Option<ClaimHistory>) {
    if is_consumed(events, file) {
        return (Availability::Terminal, None);
    }
    let open: Vec<&ArtifactClaim> = claims.iter().filter(|claim| claim.is_open()).collect();
    if open
        .iter()
        .any(|claim| state::claim_timing_at(&claim.state, now).active)
    {
        return (Availability::Occupied, None);
    }
    if !open.is_empty() {
        return (Availability::Reclaimable, None);
    }
    // Nothing holds it. Whether that means nobody ever worked it depends on
    // whether this journal was recording claims when the artifact was filed.
    let history = if claims.is_empty() {
        Some(match claim_history_covered(events, file) {
            true => ClaimHistory::NeverStarted,
            false => ClaimHistory::Unknown,
        })
    } else {
        None
    };
    (Availability::Available, history)
}

/// Whether claim history for this artifact is knowable: the facility marker
/// must stand before the write that filed it.
pub(super) fn claim_history_covered(events: &[JournalEvent], file: &str) -> bool {
    let Some(marker) = capability(events, ARTIFACT_CLAIM_CAPABILITY) else {
        return false;
    };
    events
        .iter()
        .position(|event| event.file.as_deref() == Some(file))
        .is_some_and(|filed| marker.position < filed)
}

/// How a claim reads in a queue row: the ledger's own words, so a reader
/// moving between a change and an artifact is never asked which vocabulary
/// this one uses.
pub(super) fn claim_condition(claim: &ArtifactClaim, now: DateTime<Utc>) -> &'static str {
    let timing = state::claim_timing_at(&claim.state, now);
    if timing.expired {
        "expired"
    } else if timing.stale {
        "stale"
    } else {
        "active"
    }
}

/// `[claimed by <actor> via <harness>: <condition>]` for every claim still
/// open on a row. Lanes render beside these and are never converted into
/// them: a lane is occupancy of a topic, a claim is occupancy of a file.
pub(super) fn render_artifact_claims(claims: &[ArtifactClaim], now: DateTime<Utc>) -> String {
    claims
        .iter()
        .filter(|claim| claim.is_open())
        .map(|claim| {
            format!(
                " [claimed by {} via {}: {}]",
                claim.state.owner.actor,
                claim.state.owner.harness,
                claim_condition(claim, now)
            )
        })
        .collect()
}

/// The first claim on an artifact whose lease has run out, if any has.
///
/// A stalled claim, or the next lease expiry a watch must check. An artifact
/// with no claim has not stalled: there is nobody to stop hearing from.
pub(crate) fn artifact_claim_watch(
    ctx: &Ctx,
    file: &str,
) -> Result<(Option<String>, Option<DateTime<Utc>>)> {
    let dir = resolve_dir(&ctx.cwd)?;
    let events = read_events(&dir)?;
    let now = Utc::now();
    let mut expires = None;
    for claim in open_artifact_claims(&events, file) {
        let timing = state::claim_timing_at(&claim.state, now);
        if !timing.active {
            return Ok((Some(claim.state.claim_id), None));
        }
        expires = Some(expires.map_or(timing.expires_at, |held: DateTime<Utc>| {
            held.min(timing.expires_at)
        }));
    }
    Ok((None, expires))
}

/// What a successor needs in order to pick up an artifact somebody left.
#[derive(Serialize)]
pub(super) struct ArtifactRescue {
    file: String,
    heading: Option<String>,
    availability: Availability,
    #[serde(skip_serializing_if = "Option::is_none")]
    claim_history: Option<ClaimHistory>,
    claims: Vec<ArtifactClaim>,
}

/// Report where work on an artifact stopped, and optionally take it over.
///
/// The reading list is the tip checkpoints: the newest ones no later
/// checkpoint corrects. A superseded checkpoint stays in the record, because
/// a direction that was reversed is evidence about the one that replaced it.
pub fn rescue_artifact(ctx: &Ctx, file: &str, json: bool, take: bool) -> Result<i32> {
    if take {
        // Rescue recovers work somebody else abandoned. An unclaimed artifact
        // is taken with `claim`, and a live claim is not abandoned: taking
        // either here would let `rescue` acquire work nobody had left.
        let context = claim_context(ctx, file)?;
        let owner = require_claim_identity(ctx)?;
        let now = Utc::now();
        if !open_artifact_claims(&context.events, file)
            .iter()
            .any(|claim| {
                claim.state.owner != owner && !state::claim_timing_at(&claim.state, now).active
            })
        {
            eprintln!(
                "rescue --take requires a claim owned by another identity whose lease has run out"
            );
            return Ok(8);
        }
        let code = claim_artifact(ctx, file, None, true, None)?;
        if code != 0 {
            return Ok(code);
        }
    }
    let context = claim_context(ctx, file)?;
    let events = read_events(&context.dir)?;
    let now = Utc::now();
    let claims = artifact_claims(&events, file);
    let (availability, claim_history) = artifact_availability(&events, file, &claims, now);
    let report = ArtifactRescue {
        heading: amended_heading(&events, &context.dir, file),
        availability,
        claim_history,
        claims,
        file: file.to_string(),
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(0);
    }
    println!("artifact: {}", report.file);
    if let Some(heading) = &report.heading {
        println!("heading: {heading}");
    }
    println!("availability: {}", report.availability.label());
    if let Some(history) = &report.claim_history {
        println!(
            "history: {}",
            match history {
                ClaimHistory::Unknown => "unknown (filed before claims were recorded)",
                ClaimHistory::NeverStarted => "never-started",
            }
        );
    }
    println!("claims:");
    if report.claims.is_empty() {
        println!("  (none)");
    }
    let superseded = superseded_checkpoints(&report.claims);
    for claim in &report.claims {
        let condition = match &claim.closure {
            Some(closure) => closure
                .outcome
                .clone()
                .or_else(|| closure.ended_by.clone())
                .unwrap_or_else(|| "ended".to_string()),
            None => claim_condition(claim, now).to_string(),
        };
        println!(
            "  {}  {} via {} {}  {}",
            claim.state.claim_id,
            claim.state.owner.actor,
            claim.state.owner.harness,
            claim.state.owner.session,
            condition
        );
        if let Some(progress) = &claim.state.progress {
            println!("    stage: {}", progress.stage.as_str());
            if let Some(note) = &progress.note {
                println!("    note: {note}");
            }
        }
        if let Some(blocker) = &claim.blocker {
            println!("    blocker: {blocker}");
        }
        for checkpoint in claim.tip_checkpoints(&superseded) {
            println!("    checkpoint {}:", checkpoint.checkpoint_id);
            for (label, value) in [
                ("next", &checkpoint.next),
                ("gate", &checkpoint.gate),
                ("blocker", &checkpoint.blocker),
            ] {
                if let Some(value) = value {
                    println!("      {label}: {value}");
                }
            }
        }
    }
    Ok(0)
}

/// Refuse a terminal operation that would end work nobody said they were
/// ending.
///
/// Consumption, a kind change, and a change opening all stop the work on an
/// artifact whether or not its holder is watching. Naming each claim is the
/// caller saying they know what they are ending; a lease that has run out
/// needs the acknowledgment just the same, because the claim being dead is a
/// fact about the clock rather than its holder's consent.
pub(super) fn ensure_claims_acknowledged(
    events: &[JournalEvent],
    file: &str,
    acknowledged: &[String],
    verb: &str,
) -> Result<()> {
    let open = open_artifact_claims(events, file);
    let unacknowledged: Vec<&ArtifactClaim> = open
        .iter()
        .filter(|claim| !acknowledged.iter().any(|id| id == &claim.state.claim_id))
        .collect();
    if unacknowledged.is_empty() {
        return Ok(());
    }
    let now = Utc::now();
    let listed = unacknowledged
        .iter()
        .map(|claim| {
            format!(
                "{} ({} via {}, {})",
                claim.state.claim_id,
                claim.state.owner.actor,
                claim.state.owner.harness,
                claim_condition(claim, now)
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    bail!(
        "{file} carries {} open claim{}: {listed}\n\
         tip: {verb} it with --acknowledge-claim <id> for each, which ends them \
         without inventing an outcome their owners never declared",
        unacknowledged.len(),
        if unacknowledged.len() == 1 { "" } else { "s" },
    )
}

/// The artifact a subject positional names, when it names one.
///
/// A bare `.md` filename held by the current journal names an artifact.
/// A filename held only by other known journals is refused with its owners.
/// Change IDs cannot contain a dot, so the namespaces cannot collide.
pub(crate) fn artifact_subject(cwd: &Path, reference: &str) -> Result<Option<String>> {
    if !reference.ends_with(".md") || reference.contains(['/', '\\']) {
        return Ok(None);
    }
    let Ok(dir) = resolve_dir(cwd) else {
        return Ok(None);
    };
    if dir.join(reference).is_file() {
        return Ok(Some(reference.to_string()));
    }
    // Another journal that holds the file, or a search that could not say
    // whether one does, is a refusal; only a clean search that finds nothing
    // leaves the subject to name something else.
    if !journals_holding(&dir, reference).is_ok_and(|holders| holders.is_empty()) {
        return Err(missing_write_target(&dir, reference));
    }
    Ok(None)
}

/// The caller's identity, refused unless every half was declared.
///
/// Ownership is compared on all three, so a claim recorded under a fallback
/// would be a lease nobody can prove they hold and anybody can appear to.
pub(super) fn require_claim_identity(ctx: &Ctx) -> Result<ClaimIdentity> {
    let (harness, session) = identity(ctx);
    let Some(actor) = claim_actor(ctx) else {
        bail!("claiming an artifact requires a declared actor (ARC_ACTOR or --actor)");
    };
    let Some(harness) = harness else {
        bail!("claiming an artifact requires a declared harness (ARC_HARNESS or --harness)");
    };
    let Some(session) = session else {
        bail!("claiming an artifact requires a declared session (ARC_SESSION or --session)");
    };
    Ok(ClaimIdentity {
        actor,
        harness,
        session,
    })
}

pub(super) fn print_artifact_claim_conflict(
    message: &str,
    claim: &ArtifactClaim,
    now: DateTime<Utc>,
) {
    let timing = state::claim_timing_at(&claim.state, now);
    eprintln!(
        "claim conflict: {message}; claim={} owner={} harness={} session={} expires={}",
        claim.state.claim_id,
        claim.state.owner.actor,
        claim.state.owner.harness,
        claim.state.owner.session,
        timing.expires_at
    );
}

pub(super) fn new_claim_id() -> String {
    format!(
        "claim-{}",
        ulid::Ulid::new().to_string().to_ascii_lowercase()
    )
}

pub(super) fn new_checkpoint_id() -> String {
    format!("cp-{}", ulid::Ulid::new().to_string().to_ascii_lowercase())
}

/// Refuse to work an artifact that has been disposed of.
pub(super) fn refuse_if_consumed(events: &[JournalEvent], file: &str) -> Result<()> {
    if let Some(outcome) = consumption(events, file) {
        bail!("{file} was consumed [{outcome}]; work on it ended with the artifact");
    }
    Ok(())
}

/// Everything a claim command needs about an artifact, read under the lock.
pub(super) struct ClaimContext {
    dir: PathBuf,
    anchor: Option<PathBuf>,
    topic: String,
    events: Vec<JournalEvent>,
}

pub(super) fn claim_context(ctx: &Ctx, file: &str) -> Result<ClaimContext> {
    let resolution = resolve(&ctx.cwd)?;
    let dir = resolution.directory.clone();
    let Some((_, topic, _)) = parse_artifact_name(file) else {
        bail!("{file:?} is not a journal artifact name (<timestamp>-<topic>-<kind>.md)");
    };
    if !dir.join(file).is_file() {
        return Err(missing_write_target(&dir, file));
    }
    let events = read_events(&dir)?;
    ensure_storage_settled(&dir, &events, file)?;
    refuse_pending_successor(&dir, &events, file)?;
    Ok(ClaimContext {
        dir,
        anchor: resolution.anchor,
        topic,
        events,
    })
}

/// Acquire, renew, or take over the claim on a journal artifact.
///
/// The rule is the ledger's, read against a lease with no stage budgets: a
/// live claim held by somebody else is refused unless the caller states why
/// the lease is being cut short, and one whose lease has run out is displaced
/// only when the caller says so. Silence would let a second worker start on
/// an artifact whose owner is still writing.
pub fn claim_artifact(
    ctx: &Ctx,
    file: &str,
    ttl: Option<&str>,
    takeover: bool,
    because: Option<&str>,
) -> Result<i32> {
    let owner = require_claim_identity(ctx)?;
    let because = match because {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                bail!("--because must not be empty");
            }
            Some(trimmed)
        }
        None => None,
    };
    let ttl_seconds = ttl
        .map(crate::commands::parse_duration)
        .transpose()?
        .unwrap_or(DEFAULT_ARTIFACT_CLAIM_TTL);
    let context = claim_context(ctx, file)?;
    let _lock = lock_journal_transition(&context.dir)?;
    let events = read_events(&context.dir)?;
    refuse_if_consumed(&events, file)?;
    let now = Utc::now();
    let open = open_artifact_claims(&events, file);

    // Renewing in place keeps the claim ID stable, so every checkpoint and
    // stage already filed under it stays attached to the work it describes.
    if let Some(mine) = open.iter().find(|claim| {
        claim.state.owner == owner && state::claim_timing_at(&claim.state, now).active
    }) {
        let mut event = JournalEvent::base(ctx, now, &context.topic, "claim-renewed");
        event.file = Some(file.to_string());
        event.claim_id = Some(mine.state.claim_id.clone());
        event.ttl_seconds = ttl.is_some().then_some(ttl_seconds);
        append_event(ctx, &context.dir, &event)?;
        println!("renewed: {file} claim {}", mine.state.claim_id);
        return Ok(0);
    }

    let mut displaced = None;
    for existing in &open {
        let timing = state::claim_timing_at(&existing.state, now);
        if timing.active && existing.state.owner != owner && !(takeover && because.is_some()) {
            // A live lease is protected, and a stated reason is the whole of
            // what lifts the protection: arc records the text and checks none
            // of it, because the evidence that a worker died lives outside
            // the journal.
            print_artifact_claim_conflict("claim is already held", existing, now);
            eprintln!("--takeover is unavailable because the claim has not expired");
            eprintln!(
                "--takeover --because <reason> displaces it and records the reason, \
                 such as agent-status-absent or delegate-exit:<handle>"
            );
            return Ok(8);
        }
        if existing.state.owner != owner && !takeover {
            print_artifact_claim_conflict("claim has expired", existing, now);
            eprintln!("--takeover would displace this expired claim");
            return Ok(8);
        }
        displaced = Some(DisplacedClaim {
            claim_id: existing.state.claim_id.clone(),
            actor: existing.state.owner.actor.clone(),
            harness: existing.state.owner.harness.clone(),
            session: existing.state.owner.session.clone(),
            stage: timing.stage,
            reason: because.map(str::to_string),
        });
    }

    // The marker carries this write's own timestamp so it sorts before the
    // claim it covers: events are ordered by stamp with file position as the
    // tiebreak, and a later stamp would place the marker after the entry it
    // must precede.
    ensure_capability(
        ctx,
        &context.dir,
        now,
        context.anchor.as_deref(),
        &events,
        ARTIFACT_CLAIM_CAPABILITY,
    )?;
    let claim_id = new_claim_id();
    let mut event = JournalEvent::base(ctx, now, &context.topic, "claim-set");
    event.file = Some(file.to_string());
    event.claim_id = Some(claim_id.clone());
    event.ttl_seconds = Some(ttl_seconds);
    event.displaced = displaced.clone();
    append_event(ctx, &context.dir, &event)?;
    if let Some(displaced) = &displaced {
        println!(
            "displaced: claim={} owner={} harness={} session={} stage={}",
            displaced.claim_id,
            displaced.actor,
            displaced.harness,
            displaced.session,
            displaced.stage
        );
        if let Some(reason) = &displaced.reason {
            println!("displaced before its budget: {reason}");
        }
    }
    println!("claimed: {file} for {ttl_seconds}s");
    println!("claim: {claim_id}");
    Ok(0)
}

/// End the caller's own claim, saying how the work stopped.
///
/// Only the holder closes a claim. Another session's lease is taken over
/// rather than closed on its behalf: a release records an owner's decision,
/// and nobody else is in a position to make it.
pub fn release_artifact_claim(ctx: &Ctx, file: &str, outcome: &str) -> Result<i32> {
    let owner = require_claim_identity(ctx)?;
    let context = claim_context(ctx, file)?;
    let _lock = lock_journal_transition(&context.dir)?;
    let events = read_events(&context.dir)?;
    let open = open_artifact_claims(&events, file);
    let Some(mine) = open.iter().rev().find(|claim| claim.state.owner == owner) else {
        eprintln!("claim conflict: {file} has no open claim held by this identity");
        return Ok(8);
    };
    let mut event = JournalEvent::base(ctx, Utc::now(), &context.topic, "claim-released");
    event.file = Some(file.to_string());
    event.claim_id = Some(mine.state.claim_id.clone());
    event.outcome = Some(outcome.to_string());
    append_event(ctx, &context.dir, &event)?;
    println!("claim released: {file} [{outcome}]");
    println!("claim: {}", mine.state.claim_id);
    Ok(0)
}

/// Record typed progress against an owned claim on an artifact.
pub fn stage_artifact(
    ctx: &Ctx,
    file: &str,
    stage: ClaimStage,
    note: Option<String>,
    blocker: Option<String>,
    claim_if_needed: bool,
) -> Result<i32> {
    let note = note.filter(|note| !note.trim().is_empty());
    if stage == ClaimStage::BlockedOn && note.is_none() {
        bail!("blocked-on requires a nonempty --note");
    }
    if stage == ClaimStage::BlockedOn && blocker.is_none() {
        bail!("blocked-on requires --blocker");
    }
    if stage != ClaimStage::BlockedOn && blocker.is_some() {
        bail!("--blocker is only valid with blocked-on");
    }
    let owner = require_claim_identity(ctx)?;
    let context = claim_context(ctx, file)?;
    if claim_if_needed {
        let now = Utc::now();
        let held = open_artifact_claims(&context.events, file)
            .into_iter()
            .any(|claim| {
                claim.state.owner == owner && state::claim_timing_at(&claim.state, now).active
            });
        if !held {
            let code = claim_artifact(ctx, file, None, false, None)?;
            if code != 0 {
                return Ok(code);
            }
        }
    }
    let _lock = lock_journal_transition(&context.dir)?;
    let events = read_events(&context.dir)?;
    refuse_if_consumed(&events, file)?;
    let now = Utc::now();
    let open = open_artifact_claims(&events, file);
    let Some(mine) = open.iter().rev().find(|claim| claim.state.owner == owner) else {
        eprintln!("claim conflict: {file} has no claim held by this identity");
        return Ok(8);
    };
    if !state::claim_timing_at(&mine.state, now).active {
        print_artifact_claim_conflict("claim is expired", mine, now);
        return Ok(8);
    }
    let mut event = JournalEvent::base(ctx, now, &context.topic, "claim-stage");
    event.file = Some(file.to_string());
    event.claim_id = Some(mine.state.claim_id.clone());
    event.stage = Some(stage.as_str().to_string());
    event.note = note;
    event.blocker = blocker;
    append_event(ctx, &context.dir, &event)?;
    println!("stage: {} on {file}", stage.as_str());
    Ok(0)
}

/// Append a work checkpoint to a claimed artifact.
///
/// The block is the semantic half and the event is the structured one; the
/// digest binds them, so a reader can tell a checkpoint that still says what
/// it said from one whose prose has been rewritten underneath. A correction
/// is another checkpoint naming the one it supersedes, because a reader who
/// cannot see that a direction was contested cannot judge either.
#[allow(clippy::too_many_arguments)]
pub fn checkpoint(
    ctx: &Ctx,
    file: &str,
    body_file: &str,
    next: Option<&str>,
    gate: Option<&str>,
    blocker: Option<&str>,
    supersedes: &[String],
    attach: &[PathBuf],
) -> Result<i32> {
    let owner = require_claim_identity(ctx)?;
    let context = claim_context(ctx, file)?;
    let scanner = privacy_scanner_for_journal(ctx, &context.dir);
    let loaded_attachments = attachments::load_sources(attach, &scanner)?;
    let body = attachments::append_markdown_references(
        &read_body_verbatim(body_file)?,
        &loaded_attachments,
    );
    let _lock = lock_journal_transition(&context.dir)?;
    let context = claim_context(ctx, file)?;
    let events = read_events(&context.dir)?;
    refuse_if_consumed(&events, file)?;
    let now = Utc::now();
    let claims = artifact_claims(&events, file);
    let Some(mine) = claims
        .iter()
        .rev()
        .find(|claim| claim.is_open() && claim.state.owner == owner)
    else {
        bail!(
            "a checkpoint records progress on a claim; take one with \
             `arc claim {file}` before writing it"
        );
    };
    if !state::claim_timing_at(&mine.state, now).active {
        print_artifact_claim_conflict("claim is expired", mine, now);
        return Ok(8);
    }
    let mut targets: Vec<String> = Vec::new();
    for target in supersedes {
        if !targets.contains(target) {
            targets.push(target.clone());
        }
    }
    for target in &targets {
        if !claims
            .iter()
            .flat_map(|claim| claim.checkpoints.iter())
            .any(|checkpoint| &checkpoint.checkpoint_id == target)
        {
            bail!("no checkpoint {target} on {file}");
        }
    }
    let checkpoint_id = new_checkpoint_id();
    let ts = now.to_rfc3339_opts(SecondsFormat::Secs, true);
    let heading = format!(
        "### Work checkpoint {checkpoint_id} ({} via {}, {ts})",
        owner.actor, owner.harness
    );
    let path = context.dir.join(file);
    let artifact = read_to_string_nofollow(&path)?;
    let basis = crate::journal_exchange::body_digest(&artifact);
    let block = block_bytes(&heading, &body);
    let contents = artifact + &block;

    let mut event = JournalEvent::base(ctx, now, &context.topic, "checkpoint");
    event.file = Some(file.to_string());
    event.claim_id = Some(mine.state.claim_id.clone());
    event.checkpoint_id = Some(checkpoint_id.clone());
    event.next = next.map(str::to_string);
    event.gate = gate.map(str::to_string);
    event.blocker = blocker.map(str::to_string);
    event.supersedes_checkpoint = targets.first().cloned();
    event.supersedes_checkpoints = (targets.len() > 1).then_some(targets);
    event.digest = Some(format!("sha256:{}", hex::encode(Sha256::digest(&block))));
    event.attachments = loaded_attachments
        .iter()
        .map(attachments::ValidatedAttachment::reference)
        .collect();
    commit_body_and_event(
        ctx,
        &context.dir,
        file,
        Some(basis),
        contents,
        &event,
        &loaded_attachments,
    )?;
    for att in &loaded_attachments {
        eprintln!(
            "attached: {} ({}, {} bytes)",
            att.id.rel_path(),
            att.id.format.media_type(),
            att.bytes.len()
        );
    }
    println!("checkpoint: {checkpoint_id} on {file}");
    println!("{}", path.display());
    Ok(0)
}
