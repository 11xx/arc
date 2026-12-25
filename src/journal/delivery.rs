use super::*;

/// The facility that records who was asked an open question.
pub(super) const QUESTION_DELIVERY_CAPABILITY: &str = "question-delivery";

/// The topic a capability marker is filed under. A marker dates the journal
/// rather than any one subject in it, so the topic slot carries the only
/// honest thing available: the kind of fact being marked.
pub(super) const CAPABILITY_TOPIC: &str = "capability";

/// A facility the journal has begun recording, and where that began.
///
/// Derived state needs the boundary as much as the fact. An entry recorded
/// before the marker predates the facility, so a view reporting on that
/// facility has nothing to say about the entry; an entry recorded after it is
/// described by the facility's silence as much as by what it carries. Without
/// the boundary those two are the same absence.
#[derive(Serialize)]
pub(super) struct Capability {
    /// The marker's position in the append-only log, which is the boundary
    /// itself. Position rather than timestamp: stamps are second-granular and
    /// a marker is routinely appended in the same second as the entries around
    /// it, which would collapse the two sides exactly where the distinction is
    /// the whole point.
    #[serde(skip)]
    pub(super) position: usize,
    since: String,
    /// The anchor head the facility began at, when the project had one to
    /// read.
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<String>,
}

/// Where a named capability starts, if this journal has recorded it starting.
///
/// One reader serves every marker. A facility added later declares its own
/// name and reads it here; nothing about markers changes to accommodate it.
pub(super) fn capability(events: &[JournalEvent], name: &str) -> Option<Capability> {
    events.iter().enumerate().find_map(|(position, event)| {
        (event.event == "capability" && event.name.as_deref() == Some(name) && event.known()).then(
            || Capability {
                position,
                since: event.ts.clone(),
                revision: event.revision.clone(),
            },
        )
    })
}

/// Record that this journal has begun writing a named kind of fact, once.
///
/// The marker separates entries the facility can describe from entries that
/// predate it, so it is appended before the first write that needs it and
/// never again for that name. Every command that can record the facility
/// marks it, not only the one that populates it: a question this build poses
/// can say whether anybody was asked, and would otherwise be indistinguishable
/// from one written before the facility existed.
///
/// It carries the timestamp of the write that needed it, so that the two share
/// a stamp and the marker's earlier place in the file settles the order. A
/// later stamp would sort the marker after the very entry it must precede.
pub(super) fn ensure_capability(
    ctx: &Ctx,
    dir: &Path,
    now: DateTime<Utc>,
    anchor: Option<&Path>,
    events: &[JournalEvent],
    name: &str,
) -> Result<()> {
    if capability(events, name).is_some() {
        return Ok(());
    }
    let mut event = JournalEvent::base(ctx, now, CAPABILITY_TOPIC, "capability");
    event.name = Some(name.to_string());
    event.revision = match anchor {
        Some(anchor) => gitio::head_if_present(anchor)?,
        None => None,
    };
    append_event(ctx, dir, &event)
}

/// What is known about whether anybody was asked a question.
///
/// Distinct from whether it is answered, because the work each implies is
/// different: an unasked question needs a prompt, a delivered one needs
/// patience.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum DeliveryState {
    /// Posed before the journal recorded deliveries at all, so its silence is
    /// a missing record rather than a missing delivery.
    Unknown,
    /// Recorded under the facility and never delivered: prompting work remains.
    Unasked,
    /// Somebody was asked, and nothing here claims they read it.
    Delivered,
    /// Settled, whatever was asked on the way.
    Answered,
}

impl DeliveryState {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Unasked => "unasked",
            Self::Delivered => "delivered",
            Self::Answered => "answered",
        }
    }
}

/// One recorded delivery of one question.
///
/// Deliveries accumulate rather than replace: a question asked twice with no
/// answer is a different fact from one asked once, and erasing the earlier
/// attempt would hide the more urgent of the two.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct QuestionDelivery {
    pub(super) to: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) handle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) actor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) session_link: Option<String>,
    pub(super) ts: String,
}

/// Every recorded delivery of one question, oldest first.
pub(super) fn question_deliveries(
    events: &[JournalEvent],
    file: &str,
    question: &str,
) -> Vec<QuestionDelivery> {
    events
        .iter()
        .filter(|event| {
            event.event == "question-delivered"
                && event.file.as_deref() == Some(file)
                && event.question_id.as_deref() == Some(question)
                && event.known()
        })
        .map(|event| QuestionDelivery {
            to: event.delivered_to.clone().unwrap_or_default(),
            handle: event.handle.clone(),
            actor: event.actor.clone(),
            harness: event.harness().map(str::to_string),
            session: event.session().map(str::to_string),
            session_link: event.session_link.clone(),
            ts: event.ts.clone(),
        })
        .collect()
}

/// The state one question's delivery record puts it in.
///
/// An answer wins over any delivery: what was asked on the way stays listed,
/// but the question is no longer waiting on anybody.
pub(super) fn delivery_state(
    marker: Option<&Capability>,
    posed_at: usize,
    deliveries: usize,
    answered: bool,
) -> DeliveryState {
    if answered {
        return DeliveryState::Answered;
    }
    if deliveries > 0 {
        return DeliveryState::Delivered;
    }
    match marker {
        Some(marker) if posed_at > marker.position => DeliveryState::Unasked,
        _ => DeliveryState::Unknown,
    }
}

/// Record that a caller delivered an open question to somebody.
///
/// Arc keeps the fact and nothing else: it sends no prompt, holds no messaging
/// credentials, and infers no delivery from prose. The record is append-only,
/// so a repeat attempt is another row and the earlier one still stands.
pub(super) fn delivered(
    ctx: &Ctx,
    filename: &str,
    question_id: &str,
    to: &str,
    handle: Option<&str>,
) -> Result<i32> {
    let to = to.trim();
    if !valid_audience(to) {
        bail!("{to:?} is not a recipient; expected person, anyone, or delegate:<name>");
    }
    let handle = handle.map(str::trim).filter(|handle| !handle.is_empty());
    let resolution = resolve(&ctx.cwd)?;
    let anchor = resolution.anchor.clone();
    let _transition = lock_journal_transition(&resolution.directory)?;
    let (dir, _path, topic) = open_discussion_for_answer(ctx, filename)?;
    let events = read_events(&dir)?;

    let Some(posed) = events.iter().find(|event| {
        event.known()
            && event.event == "question"
            && event.file.as_deref() == Some(filename)
            && event.question_id.as_deref() == Some(question_id)
    }) else {
        bail!("no question {question_id} on {filename}");
    };
    if Amendments::collect(&events, filename).answer_stands(question_id) {
        bail!("{question_id} is already answered; there is nothing left to ask for");
    }
    // A question waiting on one named delegate is not asked by prompting
    // anybody else. Recording that as a delivery would report prompting work
    // done against an audience that cannot settle the question, which is the
    // false "delivered" this record exists to prevent. Who may answer is
    // changed by correcting or superseding the question, not by delivering it
    // elsewhere.
    if let Some(delegate) = posed
        .settle_by
        .as_deref()
        .filter(|value| value.starts_with("delegate:"))
    {
        if to != delegate {
            bail!(
                "{question_id} may be settled only by {delegate}, so delivery to {to} \
                 would record prompting that cannot settle it; correct or supersede \
                 the question to change who may answer"
            );
        }
    }

    let now = Utc::now();
    ensure_capability(
        ctx,
        &dir,
        now,
        anchor.as_deref(),
        &events,
        QUESTION_DELIVERY_CAPABILITY,
    )?;

    let mut event = JournalEvent::base(ctx, now, &topic, "question-delivered");
    event.file = Some(filename.to_string());
    event.question_id = Some(question_id.to_string());
    event.delivered_to = Some(to.to_string());
    event.handle = handle.map(str::to_string);
    append_event(ctx, &dir, &event)?;

    let recorded = question_deliveries(&events, filename, question_id).len() + 1;
    println!("delivered {question_id} to {to} ({recorded} recorded)");
    Ok(0)
}
