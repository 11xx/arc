//! Raw event replay/follow with resumable cursors and shell hooks, plus
//! feed followers that can wait for the first of several conditions.

use super::*;
use crate::perf::Counted;

/// Bound discovery of copied history, older writers and failed feed appends.
/// Thirty seconds keeps idle reads to two per minute while bounding recovery.
const FEED_RECHECK: Duration = Duration::from_secs(30);

fn recovery_period(test_millis: Option<&str>) -> Duration {
    test_millis
        .and_then(|millis| millis.parse().ok())
        .map(Duration::from_millis)
        .filter(|period| !period.is_zero() && *period <= FEED_RECHECK)
        .unwrap_or(FEED_RECHECK)
}

struct Follower {
    feed: Option<crate::feed::Feed>,
    recheck: Instant,
    recovery_period: Duration,
    poll_interval: Duration,
}

impl Follower {
    fn open() -> Self {
        #[cfg(debug_assertions)]
        let test_millis = std::env::var("ARC_TEST_FEED_RECHECK_MS").ok();
        #[cfg(not(debug_assertions))]
        let test_millis: Option<String> = None;
        let recovery_period = recovery_period(test_millis.as_deref());
        Self {
            feed: crate::feed::Feed::open().ok(),
            recheck: Instant::now() + recovery_period,
            recovery_period,
            poll_interval: POLL_MIN,
        }
    }

    /// True asks for fresh history; a timed derived check reuses held history.
    fn wait(&mut self, due: Option<Instant>, relevant: impl Fn(&[u8]) -> bool) -> Result<bool> {
        loop {
            crate::interruption::check()?;
            let now = Instant::now();
            if let Some(feed) = &mut self.feed {
                let mut relevant_notice = false;
                match feed.drain_wakeups() {
                    Ok(true) => match feed.lines() {
                        Ok((lines, lost)) => {
                            relevant_notice = lost || lines.iter().any(|line| relevant(line));
                        }
                        Err(_) => {
                            self.feed = None;
                            return Ok(true);
                        }
                    },
                    Ok(false) => {}
                    Err(_) => {
                        self.feed = None;
                        return Ok(true);
                    }
                }
                if relevant_notice || now >= self.recheck {
                    self.recheck = now + self.recovery_period;
                    return Ok(true);
                }
                if due.is_some_and(|due| now >= due) {
                    return Ok(false);
                }
                if let Err(error) = feed.wait(due.map_or(self.recheck, |due| due.min(self.recheck)))
                {
                    if error
                        .downcast_ref::<crate::interruption::Interrupted>()
                        .is_some()
                    {
                        return Err(error);
                    }
                    self.feed = None;
                }
            } else {
                if due.is_some_and(|due| now >= due) {
                    return Ok(false);
                }
                let pause = due.map_or(self.poll_interval, |due| {
                    self.poll_interval.min(due.saturating_duration_since(now))
                });
                thread::sleep(pause);
                crate::interruption::check()?;
                self.poll_interval = (self.poll_interval * 2).min(POLL_MAX);
                return Ok(true);
            }
        }
    }
}

fn earlier(left: Option<Instant>, right: Option<Instant>) -> Option<Instant> {
    match (left, right) {
        (Some(left), Some(right)) => Some(left.min(right)),
        (left, right) => left.or(right),
    }
}

fn clock_deadline(at: chrono::DateTime<chrono::Utc>) -> Instant {
    Instant::now() + (at - chrono::Utc::now()).to_std().unwrap_or_default()
}

/// Match the canonical ledger root even when a named event has been removed.
fn canonical_notice_path(path: &Path) -> PathBuf {
    path.canonicalize()
        .or_else(|_| {
            let parent = path.parent().unwrap_or(path).canonicalize()?;
            Ok::<_, std::io::Error>(parent.join(path.file_name().unwrap_or_default()))
        })
        .unwrap_or_else(|_| path.to_path_buf())
}

/// Unreadable notices may name anything; valid unrelated notices name nothing
/// this observer needs. Repository notices affect every selected change.
fn ledger_notice(line: &[u8], root: &Path, changes: Option<&[String]>) -> bool {
    let Ok(notice) = serde_json::from_slice::<serde_json::Value>(line) else {
        return true;
    };
    if notice["schema"] != crate::feed::SCHEMA {
        return true;
    }
    match notice["source"].as_str() {
        Some("ledger") => {
            let Some(path) = notice["path"].as_str() else {
                return true;
            };
            if !canonical_notice_path(Path::new(path)).starts_with(canonical_notice_path(root)) {
                return false;
            }
            match notice.get("change") {
                None => true,
                Some(serde_json::Value::String(change)) => {
                    changes.is_none_or(|changes| changes.contains(change))
                }
                _ => true,
            }
        }
        Some("journal") if notice["dir"].is_string() => false,
        _ => true,
    }
}

fn journal_notice(line: &[u8], dir: &Path) -> bool {
    let Ok(notice) = serde_json::from_slice::<serde_json::Value>(line) else {
        return true;
    };
    if notice["schema"] != crate::feed::SCHEMA {
        return true;
    }
    match notice["source"].as_str() {
        Some("journal") => notice["dir"].as_str().is_none_or(|written| {
            canonical_notice_path(Path::new(written)) == canonical_notice_path(dir)
        }),
        Some("ledger") if notice["path"].is_string() => false,
        _ => true,
    }
}

/// Machine-readable ledger presence report (`arc ledger status --json`).
pub const LEDGER_STATUS_SCHEMA: &str = "arc-ledger-status/1";

/// Machine-readable exact raw event lookup (`arc events --id <EVENT_ID>`).
pub const EVENT_LOOKUP_SCHEMA: &str = "arc-event/1";

#[derive(Debug, Serialize)]
struct LedgerStatusOutput {
    schema: &'static str,
    state: crate::store::LedgerPresence,
    ledger_exists: Option<bool>,
    ledger_root: Option<String>,
    repository_id: Option<String>,
    change_count: Option<usize>,
    cause: Option<String>,
}

#[derive(Debug, Serialize)]
struct EventLookupOutput {
    schema: &'static str,
    scope: &'static str,
    change_id: Option<String>,
    event_id: String,
    event: serde_json::Value,
}

/// Report whether this directory has a repository and initialized change
/// ledger, without creating directories, config files, locks, or Git refs.
pub fn ledger_status(ctx: &Ctx, json: bool) -> Result<i32> {
    let status = Store::ledger_status(&ctx.cwd);
    let exit = i32::from(status.state == crate::store::LedgerPresence::Unreadable);
    let output = LedgerStatusOutput {
        schema: LEDGER_STATUS_SCHEMA,
        state: status.state,
        ledger_exists: status.ledger_exists,
        ledger_root: status
            .ledger_root
            .as_ref()
            .map(|path| path.display().to_string()),
        repository_id: status.repository_id,
        change_count: status.change_count,
        cause: status.cause,
    };
    if json {
        println!("{}", serde_json::to_string(&output)?);
    } else {
        let state_label = match output.state {
            crate::store::LedgerPresence::NoRepository => "no-repository",
            crate::store::LedgerPresence::Absent => "absent",
            crate::store::LedgerPresence::Empty => "empty",
            crate::store::LedgerPresence::Present => "present",
            crate::store::LedgerPresence::Unreadable => "unreadable",
        };
        println!("state: {state_label}");
        if let Some(root) = &output.ledger_root {
            println!("ledger_root: {root}");
        }
        if let Some(repository_id) = &output.repository_id {
            println!("repository_id: {repository_id}");
        }
        if let Some(change_count) = output.change_count {
            println!("changes: {change_count}");
        }
        if let Some(cause) = &output.cause {
            println!("cause: {cause}");
        }
    }
    Ok(exit)
}

/// Replay raw ledger events as compact NDJSON, optionally continuing as new
/// event files arrive. Local issuance order equals ID order across processes.
/// A cursor waits below every unresolved provisional reservation.
/// Imported IDs retain origin order; each read emits unseen imports even when
/// their IDs precede the initial replay cursor.
/// What to stream, as the CLI expresses it. One struct rather than eight
/// arguments, because the selectors are mutually exclusive and a call site
/// should show which one it chose.
pub struct EventsArgs<'a> {
    pub follow: bool,
    pub event_id: Option<&'a str>,
    pub change: Option<&'a str>,
    pub tags: &'a [String],
    pub repository_scope: bool,
    pub event_type: Option<&'a str>,
    pub since: Option<ulid::Ulid>,
    pub exec_command: Option<&'a str>,
}

fn event_by_id(
    ctx: &Ctx,
    id: &str,
    change: Option<&str>,
    repository_scope: bool,
    event_type: Option<&str>,
) -> Result<()> {
    ids::validate_id_component(id)?;
    let root = Store::resolve_root(&ctx.cwd)?;
    let store = match Store::open_at_for(&root, &ctx.cwd) {
        Ok(Some(mut store)) => {
            store.read_only = true;
            store
        }
        Ok(None) => {
            bail!(
                "event {id} missing: no initialized ledger at {}",
                root.display()
            );
        }
        Err(error) => {
            bail!("event {id} unreadable: {error:#}");
        }
    };
    let change_id = change
        .map(|reference| store.resolve_change(reference))
        .transpose()?;
    match store.find_raw_event_by_id(id, change_id.as_deref(), repository_scope)? {
        crate::store::EventLookup::Found(record) => {
            if let Some(wanted) = event_type {
                let actual = record
                    .event
                    .get("event_type")
                    .and_then(serde_json::Value::as_str);
                if actual != Some(wanted) {
                    bail!(
                        "event {id} missing for --type {wanted}: found event_type {} in {}",
                        actual.unwrap_or("<missing>"),
                        record.scope.label()
                    );
                }
            }
            let (scope, change_id) = match record.scope {
                crate::store::EventScope::Repository => ("repository", None),
                crate::store::EventScope::Change(cid) => ("change", Some(cid)),
            };
            let output = EventLookupOutput {
                schema: EVENT_LOOKUP_SCHEMA,
                scope,
                change_id,
                event_id: record.event_id,
                event: record.event,
            };
            let mut out = std::io::stdout().lock();
            let mut line = serde_json::to_vec(&output)?;
            line.push(b'\n');
            out.write_all(&line)?;
            out.flush()?;
            Ok(())
        }
        crate::store::EventLookup::Missing { searched } => {
            bail!("event {id} missing: not found in {searched}")
        }
        crate::store::EventLookup::Ambiguous { matches } => {
            let scopes = matches
                .iter()
                .map(crate::store::EventScope::label)
                .collect::<Vec<_>>()
                .join(", ");
            bail!(
                "event {id} ambiguous: matched multiple scopes ({scopes}); narrow with --repository or --change <change>"
            )
        }
        crate::store::EventLookup::Unreadable { errors } => {
            bail!("event {id} unreadable: {}", errors.join("; "))
        }
    }
}

pub fn events(ctx: &Ctx, args: EventsArgs<'_>) -> Result<()> {
    let EventsArgs {
        follow,
        event_id,
        change,
        tags,
        repository_scope,
        event_type,
        since,
        exec_command,
    } = args;
    if let Some(id) = event_id {
        return event_by_id(ctx, id, change, repository_scope, event_type);
    }
    if change.is_some() && !tags.is_empty() {
        bail!("--change and --tag select different scopes; supply one");
    }
    let mut follower = follow.then(Follower::open);
    let store = if follow || ctx.for_partner_repo {
        ctx.store()?
    } else {
        match Store::discover_existing_for_reading(&ctx.cwd)? {
            Some(store) => store,
            None => {
                if let Some(reference) = change {
                    bail!("no change matches {reference:?}");
                }
                return Ok(());
            }
        }
    };
    // A flag rather than a reserved reference value: `repository` is a
    // perfectly good slug, and a magic string would shadow the change a
    // caller actually named.
    let change_id = change
        .map(|reference| store.resolve_change(reference))
        .transpose()?;
    // A tagged program is the unit an orchestrator waits on, and following
    // each member separately loses the interleaving that makes the stream
    // worth reading. Membership is re-derived each pass, so a change that
    // acquires the tag mid-follow joins the stream — which is what "the
    // changes carrying this tag" means while it is being followed.
    let tags = if tags.is_empty() {
        Vec::new()
    } else {
        normalize_tags(tags.to_vec())?
    };
    let mut seen = BTreeSet::new();
    let since = since.map(|cursor| cursor.to_string());
    let mut replay = true;

    // Membership is what it is when the stream is read, but deriving it means
    // replaying every change, so it is re-derived only when an event that can
    // change it has appeared. A steady stream of ordinary events costs
    // nothing.
    let mut tagged: Option<BTreeSet<String>> = if tags.is_empty() {
        None
    } else {
        Some(resolve_tagged(ctx, &tags)?.into_iter().collect())
    };
    loop {
        let (raw_events, reservation) = store.read_event_cursor(|| {
            let reservation = store.oldest_event_reservation()?;
            let raw = match (&change_id, repository_scope) {
                (Some(id), _) => store.raw_events_unseen(id, &seen)?,
                (None, true) => store.raw_repository_events_unseen(&seen)?,
                (None, false) => store.raw_events_all_unseen(&seen)?,
            };
            Ok((raw, reservation))
        })?;
        if replay
            && since
                .as_ref()
                .zip(reservation.as_ref())
                .is_some_and(|(cursor, reserved)| cursor >= reserved)
        {
            bail!("--since cursor is at or above unresolved provisional reservation {}; replay without --since or resume below that ID", reservation.as_deref().unwrap());
        }
        let raw_events: Vec<_> = raw_events
            .into_iter()
            .filter(|(id, _)| reservation.as_ref().is_none_or(|reserved| id < reserved))
            .collect();
        let observed_events = !raw_events.is_empty();
        if tagged.is_some()
            && raw_events.iter().any(|(_, value)| {
                matches!(
                    value.get("event_type").and_then(serde_json::Value::as_str),
                    Some("change-opened") | Some("metadata-updated")
                )
            })
        {
            tagged = Some(matching_tagged(&store, &tags)?.into_iter().collect());
        }
        let mut out = std::io::stdout().lock();
        for (event_id, value) in raw_events {
            seen.insert(event_id.clone());
            if replay
                && since
                    .as_deref()
                    .is_some_and(|cursor| event_id.as_str() <= cursor)
            {
                continue;
            }
            if !event_type.is_none_or(|wanted| {
                value.get("event_type").and_then(serde_json::Value::as_str) == Some(wanted)
            }) {
                continue;
            }
            if let Some(members) = &tagged {
                let belongs = value
                    .get("change_id")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|id| members.contains(id));
                if !belongs {
                    continue;
                }
            }
            let mut line = serde_json::to_vec(&value)?;
            line.push(b'\n');
            out.write_all(&line)?;
            out.flush()?;
            if let Some(command) = exec_command {
                run_hook(command, &line, &value);
            }
        }
        if !follow {
            return Ok(());
        }
        replay = false;
        let follower = follower.as_mut().unwrap();
        if observed_events {
            follower.poll_interval = POLL_MIN;
        }
        follower.wait(None, |line| ledger_notice(line, &store.root, None))?;
    }
}

/// Every document `arc watch --json` prints and `--exec` reads on stdin:
/// reached, timed out, or reached on a journal artifact. A tagged `--all`
/// watch nests its members under `changes`, and only the document carries the
/// schema.
const WATCH_SCHEMA: &str = "arc-watch/1";

/// Which members of a watched set must reach a condition before `watch` returns.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WatchQuorum {
    /// Return as soon as one member reaches a condition, naming that member.
    Any,
    /// Return once every member has reached at least one condition.
    All,
}

/// One member that satisfied the watch, with the condition it reached and the
/// event that made it true.
///
/// Some conditions are a fact somebody recorded — a snapshot, a closure — and
/// name the event that recorded it. Others are derived from elapsed time or
/// from policy, and no event made them true; those say so rather than naming
/// the newest event and implying a causal link that is not there.
struct WatchHit {
    change_id: String,
    condition: WatchUntil,
    event_id: Option<String>,
    provisional: Option<String>,
    stall: Option<Stall>,
}

/// One condition that holds, with the event that made it hold when one can be
/// named. The provisional reason travels with an approving verdict, and the
/// stall timing with a stalled claim, so the watch diagnostic does not have to
/// replay the selection a second time.
struct WatchReached {
    event_id: Option<String>,
    provisional: Option<String>,
    stall: Option<Stall>,
}

/// Why a claim reads as stalled: it has sat in one stage longer than that
/// stage's budget. The clock is the stage, so a reader can tell an executor
/// that is over budget while busy from one that is hung only by naming it.
struct Stall {
    stage: String,
    age_seconds: u64,
    budget_seconds: u64,
}

/// The only events that restart a stage's clock.
const STALL_RESET: &str = "reset by arc stage or arc snapshot";

impl Stall {
    fn describe(&self) -> String {
        format!(
            "stage {} for {}, budget {}",
            self.stage,
            format_duration(self.age_seconds),
            format_duration(self.budget_seconds)
        )
    }
}

pub struct WatchArgs<'a> {
    pub tags: &'a [String],
    pub quorum: Option<WatchQuorum>,
    pub until: &'a [WatchUntil],
    pub wave: Option<&'a str>,
    pub timeout_secs: Option<u64>,
    pub exec_command: Option<&'a str>,
    pub json: bool,
}

pub fn watch(ctx: &Ctx, reference: Option<&str>, args: WatchArgs) -> Result<i32> {
    let WatchArgs {
        tags,
        quorum,
        until,
        wave,
        timeout_secs,
        exec_command,
        json,
    } = args;
    // Follow before selection reads either the ledger or the journal.
    let mut follower = Follower::open();
    let asks_series = until
        .iter()
        .any(|c| matches!(c, WatchUntil::ItemReady | WatchUntil::WaveDone));
    if asks_series || wave.is_some() {
        return watch_series(
            ctx,
            reference,
            tags,
            quorum,
            until,
            wave,
            timeout_secs,
            exec_command,
            json,
            &mut follower,
        );
    }
    if let Some(file) = reference
        .map(|reference| crate::journal::artifact_subject(&ctx.cwd, reference))
        .transpose()?
        .flatten()
    {
        return watch_artifact(
            ctx,
            &file,
            tags,
            quorum,
            until,
            timeout_secs,
            exec_command,
            json,
            &mut follower,
        );
    }
    crate::store::share_reads();
    // A single change and a tagged set are different questions, and a quorum is
    // meaningless for one change. Refuse rather than guess, because both wrong
    // guesses — returning early or waiting forever — are silent.
    let selection = match (reference, tags.is_empty()) {
        (Some(_), false) => bail!("<CHANGE> and --tag select different scopes; supply one"),
        (None, true) => bail!("watch requires <CHANGE> or --tag"),
        (Some(reference), true) => {
            if quorum.is_some() {
                bail!("--any and --all apply to --tag, not a single change");
            }
            WatchSelection::Single(ctx.store()?.resolve_change(reference)?)
        }
        (None, false) => {
            let quorum = quorum.context("--tag requires --any or --all")?;
            let tags = normalize_tags(tags.to_vec())?;
            WatchSelection::Tagged(resolve_tagged(ctx, &tags)?, quorum)
        }
    };
    let deadline = timeout_secs.map(|timeout| Instant::now() + Duration::from_secs(timeout));
    let result = gitio::with_deadline(deadline, || {
        watch_until_reached(ctx, &selection, until, deadline, &mut follower)
    });
    match result {
        Ok(Some(hits)) => {
            let value = watch_hook_payload(&selection, &hits, until);
            if json {
                println!("{}", serde_json::to_string(&value)?);
            } else {
                report_reached(&selection, &hits, until);
            }
            if let Some(command) = exec_command {
                let mut diagnostic = serde_json::to_vec(&value)?;
                diagnostic.push(b'\n');
                run_hook(command, &diagnostic, &value);
            }
            Ok(0)
        }
        Ok(None) => {
            report_timeout(until, json)?;
            Ok(2)
        }
        Err(_) if deadline.is_some_and(|deadline| Instant::now() >= deadline) => {
            report_timeout(until, json)?;
            Ok(2)
        }
        Err(error) => Err(error),
    }
}

/// Wait until the claim on a journal artifact stops being worked.
///
/// Only `stalled` is a question about an artifact. The rest of the vocabulary
/// asks about patchsets, verdicts, and gates, which belong to a change; a
/// watch that silently never fired would be indistinguishable from work still
/// in progress, which is the failure the whole surface exists to avoid.
#[allow(clippy::too_many_arguments)]
fn watch_artifact(
    ctx: &Ctx,
    file: &str,
    tags: &[String],
    quorum: Option<WatchQuorum>,
    until: &[WatchUntil],
    timeout_secs: Option<u64>,
    exec_command: Option<&str>,
    json: bool,
    follower: &mut Follower,
) -> Result<i32> {
    if !tags.is_empty() || quorum.is_some() {
        bail!("--tag, --any, and --all select changes, not a journal artifact");
    }
    if let Some(other) = until
        .iter()
        .find(|condition| !matches!(condition, WatchUntil::Stalled))
    {
        bail!(
            "--until {} asks about a change; a journal artifact answers only `stalled`",
            other.label()
        );
    }
    if until.is_empty() {
        bail!("watch requires --until");
    }
    let deadline = timeout_secs.map(|timeout| Instant::now() + Duration::from_secs(timeout));
    let dir = crate::journal::resolve_dir(&ctx.cwd)?;
    let result = gitio::with_deadline(deadline, || loop {
        gitio::forget_answers();
        let (stalled, expires) = crate::journal::artifact_claim_watch(ctx, file)?;
        if let Some(claim_id) = stalled {
            return Ok(Some(claim_id));
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Ok(None);
        }
        let due = earlier(deadline, expires.map(clock_deadline));
        gitio::close_object_readers();
        follower.wait(due, |line| journal_notice(line, &dir))?;
        crate::journal::forget_projections();
    });
    let claim_id = match result {
        Ok(Some(claim_id)) => claim_id,
        Ok(None) => {
            report_timeout(until, json)?;
            return Ok(2);
        }
        Err(_) if deadline.is_some_and(|deadline| Instant::now() >= deadline) => {
            report_timeout(until, json)?;
            return Ok(2);
        }
        Err(error) => return Err(error),
    };
    let value = serde_json::json!({
        "schema": WATCH_SCHEMA,
        "event_type": "watch-reached",
        "condition": WatchUntil::Stalled.label(),
        "file": file,
        "claim_id": claim_id,
    });
    if json {
        println!("{}", serde_json::to_string(&value)?);
    } else {
        println!("reached: {} ({file})", WatchUntil::Stalled.label());
    }
    if let Some(command) = exec_command {
        let mut diagnostic = serde_json::to_vec(&value)?;
        diagnostic.push(b'\n');
        run_hook(command, &diagnostic, &value);
    }
    Ok(0)
}

/// Wait until a progress series has a ready item (`item-ready`) or a completed
/// wave (`wave-done`), following the workspace feed.
#[allow(clippy::too_many_arguments)]
fn watch_series(
    ctx: &Ctx,
    reference: Option<&str>,
    tags: &[String],
    quorum: Option<WatchQuorum>,
    until: &[WatchUntil],
    wave: Option<&str>,
    timeout_secs: Option<u64>,
    exec_command: Option<&str>,
    json: bool,
    follower: &mut Follower,
) -> Result<i32> {
    if !tags.is_empty() || quorum.is_some() {
        bail!("--tag, --any, and --all select changes, not a progress series");
    }
    let Some(series_name) = reference else {
        bail!("--until item-ready and wave-done require a progress <SERIES> argument");
    };
    if let Some(other) = until
        .iter()
        .find(|c| !matches!(c, WatchUntil::ItemReady | WatchUntil::WaveDone))
    {
        bail!(
            "--until {} asks about a change or claim; a progress series answers only `item-ready` and `wave-done`",
            other.label()
        );
    }
    if until.is_empty() {
        bail!("watch requires --until");
    }
    // Validate the series (and optional wave) before entering the wait loop.
    let initial = super::progress::reader::build(ctx, Some(series_name), false)?;
    let first = initial
        .series
        .first()
        .context("series report returned no series")?;
    if let Some(wave_id) = wave {
        if !first.waves.iter().any(|w| w.id == wave_id) {
            bail!("series {} has no declared wave {wave_id:?}", first.file);
        }
    }
    let deadline = timeout_secs.map(|timeout| Instant::now() + Duration::from_secs(timeout));
    let mut marked = false;
    let result = gitio::with_deadline(deadline, || loop {
        gitio::forget_answers();
        let report = super::progress::reader::build(ctx, Some(series_name), false)?;
        let Some(series) = report.series.first() else {
            bail!("series {series_name:?} disappeared");
        };
        let mut hit: Option<serde_json::Value> = None;
        for &cond in until {
            match cond {
                WatchUntil::ItemReady => {
                    let ready: Vec<&str> = series
                        .items
                        .iter()
                        .filter(|row| {
                            row.readiness == "ready"
                                && wave.is_none_or(|w| row.wave.as_deref() == Some(w))
                        })
                        .map(|row| row.id.as_str())
                        .collect();
                    if !ready.is_empty() {
                        hit = Some(serde_json::json!({
                            "schema": WATCH_SCHEMA,
                            "event_type": "watch-reached",
                            "condition": WatchUntil::ItemReady.label(),
                            "file": series.file,
                            "wave": wave,
                            "items": ready,
                        }));
                        break;
                    }
                }
                WatchUntil::WaveDone => {
                    let target_waves: Vec<&str> = match wave {
                        Some(w) => vec![w],
                        None => series.waves.iter().map(|w| w.id.as_str()).collect(),
                    };
                    let done_wave = target_waves.into_iter().find(|wave_id| {
                        let members: Vec<_> = series
                            .items
                            .iter()
                            .filter(|row| {
                                row.readiness != "inactive" && row.wave.as_deref() == Some(*wave_id)
                            })
                            .collect();
                        !members.is_empty() && members.iter().all(|row| row.readiness == "complete")
                    });
                    if let Some(wave_id) = done_wave {
                        hit = Some(serde_json::json!({
                            "schema": WATCH_SCHEMA,
                            "event_type": "watch-reached",
                            "condition": WatchUntil::WaveDone.label(),
                            "file": series.file,
                            "wave": wave_id,
                        }));
                        break;
                    }
                }
                _ => {}
            }
        }
        if let Some(value) = hit {
            return Ok(Some(value));
        }
        if !marked {
            mark_evaluated_unreached();
            marked = true;
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Ok(None);
        }
        // When watching for `item-ready`, also wake when the earliest live
        // pre-change claim expires so a quiet watch notices claim expiry
        // without needing any feed traffic.
        let claim_expiry = if until.iter().any(|c| matches!(c, WatchUntil::ItemReady)) {
            series
                .items
                .iter()
                .filter(|row| {
                    row.readiness == "claimed"
                        && wave.is_none_or(|w| row.wave.as_deref() == Some(w))
                })
                .filter_map(|row| row.claimed.as_ref().and_then(|c| c.expires_at))
                .min()
        } else {
            None
        };
        let due = earlier(
            deadline,
            claim_expiry.map(|at| clock_deadline(at) + Duration::from_millis(25)),
        );
        gitio::close_object_readers();
        // Wake on any workspace feed notice (journal or ledger write in this
        // or a referenced project) or when the earliest claim expires.
        let _ = follower.wait(due, |line| !line.trim_ascii().is_empty())?;
        crate::journal::forget_projections();
    });
    let value = match result {
        Ok(Some(value)) => value,
        Ok(None) => {
            report_timeout(until, json)?;
            return Ok(2);
        }
        Err(_) if deadline.is_some_and(|deadline| Instant::now() >= deadline) => {
            report_timeout(until, json)?;
            return Ok(2);
        }
        Err(error) => return Err(error),
    };
    if json {
        println!("{}", serde_json::to_string(&value)?);
    } else {
        let cond = value["condition"].as_str().unwrap_or_default();
        let file = value["file"].as_str().unwrap_or_default();
        if let Some(items) = value["items"].as_array() {
            let ids: Vec<&str> = items.iter().filter_map(|v| v.as_str()).collect();
            println!("reached: {cond} ({file}: {})", ids.join(", "));
        } else if let Some(wave_id) = value["wave"].as_str() {
            println!("reached: {cond} ({file} wave {wave_id})");
        } else {
            println!("reached: {cond} ({file})");
        }
    }
    if let Some(command) = exec_command {
        let mut diagnostic = serde_json::to_vec(&value)?;
        diagnostic.push(b'\n');
        run_hook(command, &diagnostic, &value);
    }
    Ok(0)
}

enum WatchSelection {
    Single(String),
    Tagged(Vec<String>, WatchQuorum),
}

impl WatchSelection {
    fn change_ids(&self) -> &[String] {
        match self {
            WatchSelection::Single(change_id) => std::slice::from_ref(change_id),
            WatchSelection::Tagged(change_ids, _) => change_ids,
        }
    }
}

fn matching_tagged(store: &Store, tags: &[String]) -> Result<Vec<String>> {
    let states = store.readable_states()?;
    Ok(states
        .values()
        .filter(|state| tags.iter().all(|tag| state.tags.contains(tag)))
        .map(|state| state.change_id.clone())
        .collect())
}

fn resolve_tagged(ctx: &Ctx, tags: &[String]) -> Result<Vec<String>> {
    let store = ctx.store()?;
    let selected = matching_tagged(&store, tags)?;
    if selected.is_empty() {
        bail!("no changes match tags {}", tags.join(", "));
    }
    Ok(selected)
}

/// A timeout is an outcome a script has to branch on, so it is reported in
/// whichever shape the caller asked for rather than only as prose: a
/// `timeout:` line, or an `arc-watch/1` document under `--json`.
fn report_timeout(until: &[WatchUntil], json: bool) -> Result<()> {
    if json {
        println!(
            "{}",
            serde_json::to_string(&serde_json::json!({
                "schema": WATCH_SCHEMA,
                "event_type": "watch-timeout",
                "condition": until_labels(until),
            }))?
        );
    } else {
        println!("timeout: {}", until_labels(until));
    }
    Ok(())
}

fn report_reached(selection: &WatchSelection, hits: &[WatchHit], until: &[WatchUntil]) {
    match selection {
        WatchSelection::Single(_) => {
            let hit = &hits[0];
            let mut details = Vec::new();
            if let Some(stall) = &hit.stall {
                details.extend([stall.describe(), STALL_RESET.to_string()]);
            }
            println!(
                "reached: {}{}{}",
                hit.condition.label(),
                parenthesized(&details),
                provisional_suffix(&hit.provisional)
            )
        }
        WatchSelection::Tagged(_, WatchQuorum::Any) => {
            let hit = &hits[0];
            let details = match &hit.stall {
                Some(stall) => vec![
                    format!("{}: {}", hit.change_id, stall.describe()),
                    STALL_RESET.to_string(),
                ],
                None => vec![hit.change_id.clone()],
            };
            println!(
                "reached: {}{}{}",
                hit.condition.label(),
                parenthesized(&details),
                provisional_suffix(&hit.provisional)
            )
        }
        WatchSelection::Tagged(change_ids, WatchQuorum::All) => {
            let mut details = vec![format!("{} changes", change_ids.len())];
            let stalls = hits
                .iter()
                .filter_map(|hit| {
                    hit.stall
                        .as_ref()
                        .map(|stall| format!("{}: {}", hit.change_id, stall.describe()))
                })
                .collect::<Vec<_>>();
            if !stalls.is_empty() {
                details.extend(stalls);
                details.push(STALL_RESET.to_string());
            }
            let reasons = hits
                .iter()
                .filter_map(|hit| hit.provisional.as_deref().map(render::one_line))
                .collect::<Vec<_>>();
            if !reasons.is_empty() {
                details.push(format!("provisional: {}", reasons.join(", ")));
            }
            println!(
                "reached: {}{}",
                until_labels(until),
                parenthesized(&details)
            );
        }
    }
}

fn parenthesized(details: &[String]) -> String {
    if details.is_empty() {
        String::new()
    } else {
        format!(" ({})", details.join("; "))
    }
}

fn provisional_suffix(reason: &Option<String>) -> String {
    reason
        .as_deref()
        .map(|reason| format!(" (provisional: {})", render::one_line(reason)))
        .unwrap_or_default()
}

fn watch_hook_payload(
    selection: &WatchSelection,
    hits: &[WatchHit],
    until: &[WatchUntil],
) -> serde_json::Value {
    match selection {
        // Each member carries its own change, condition, and satisfying
        // event, so there is nothing for a top-level placeholder to say.
        WatchSelection::Tagged(_, WatchQuorum::All) => serde_json::json!({
            "schema": WATCH_SCHEMA,
            "changes": hits.iter().map(watch_hit_object).collect::<Vec<_>>(),
            "condition": until_labels(until),
            "event_type": "watch-reached",
        }),
        _ => {
            let mut value = watch_hit_object(&hits[0]);
            value["schema"] = WATCH_SCHEMA.into();
            value["event_type"] = "watch-reached".into();
            value
        }
    }
}

/// One satisfied member. `event_id` is present only when an event satisfied
/// the condition: a field that otherwise holds an event ID should not
/// sometimes hold a placeholder, and a condition derived from elapsed time or
/// from policy was satisfied by no event at all. A stalled member carries
/// `stage`, `age_seconds`, and `budget_seconds`, the stage clock it ran past.
fn watch_hit_object(hit: &WatchHit) -> serde_json::Value {
    let mut value = serde_json::json!({
        "change_id": hit.change_id,
        "condition": hit.condition.label(),
    });
    if let Some(event_id) = &hit.event_id {
        value["event_id"] = event_id.clone().into();
    }
    if let Some(reason) = &hit.provisional {
        value["provisional"] = reason.clone().into();
    }
    if let Some(stall) = &hit.stall {
        value["stage"] = stall.stage.clone().into();
        value["age_seconds"] = stall.age_seconds.into();
        value["budget_seconds"] = stall.budget_seconds.into();
    }
    value
}

fn watch_until_reached(
    ctx: &Ctx,
    selection: &WatchSelection,
    until: &[WatchUntil],
    deadline: Option<Instant>,
    follower: &mut Follower,
) -> Result<Option<Vec<WatchHit>>> {
    let store = ctx.store()?;
    let change_ids = selection.change_ids();
    let quorum = match selection {
        WatchSelection::Single(_) => WatchQuorum::Any,
        WatchSelection::Tagged(_, quorum) => *quorum,
    };
    let mut evaluated = false;
    let mut refresh = true;
    let mut held = BTreeMap::new();
    loop {
        gitio::forget_answers();
        if refresh {
            held.clear();
        }
        let mut hits = Vec::new();
        for change_id in change_ids {
            if !held.contains_key(change_id) {
                let events = store.load_events(change_id)?;
                let mut state = store.project_state(&events, &store.rewrites()?)?;
                crate::replica::localize_change(&store.repository_id, &events, &mut state);
                held.insert(change_id.clone(), (events, state));
            }
            let (events, state) = &held[change_id];
            for condition in until {
                if let Some(reached) = watch_reached(ctx, &store, events, state, *condition)? {
                    hits.push(WatchHit {
                        change_id: change_id.clone(),
                        condition: *condition,
                        event_id: reached.event_id,
                        provisional: reached.provisional,
                        stall: reached.stall,
                    });
                    break;
                }
            }
            // One satisfied member is the whole answer under `any`, so stop
            // reducing the rest rather than replaying every member's ledger.
            if quorum == WatchQuorum::Any && !hits.is_empty() {
                return Ok(Some(hits));
            }
        }
        if quorum == WatchQuorum::All && hits.len() == change_ids.len() {
            return Ok(Some(hits));
        }
        if !evaluated {
            mark_evaluated_unreached();
            evaluated = true;
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Ok(None);
        }
        // Git-derived conditions can change without ledger writes. Their
        // checks reuse held ledger state; stage clocks wake at their boundary.
        let mut due = deadline;
        if until.iter().any(|condition| {
            matches!(
                condition,
                WatchUntil::Ready | WatchUntil::Approved | WatchUntil::GatesGreen
            )
        }) {
            due = earlier(due, Some(Instant::now() + POLL_MAX));
        }
        if until
            .iter()
            .any(|condition| matches!(condition, WatchUntil::Stalled))
        {
            for (_, state) in held.values() {
                if let Some(claim) = &state.claim {
                    let now = chrono::Utc::now();
                    let timing = state::claim_timing_at(claim, now);
                    if let Some(budget) = timing.budget_seconds {
                        let seconds = i64::try_from(budget).unwrap_or(i64::MAX).saturating_add(1);
                        if let Some(stalls_at) = chrono::TimeDelta::try_seconds(seconds)
                            .and_then(|delta| timing.stage_started_at.checked_add_signed(delta))
                            .filter(|at| *at > now && *at < timing.expires_at)
                        {
                            due = earlier(due, Some(clock_deadline(stalls_at)));
                        }
                    }
                }
            }
        }
        gitio::close_object_readers();
        refresh = follower.wait(due, |line| {
            ledger_notice(line, &store.root, Some(change_ids))
        })?;
        crate::journal::forget_projections();
        if refresh {
            crate::store::forget_ledger(&store.root);
        }
    }
}

/// A signal the test suite reads to know a watcher has evaluated its
/// conditions and found them unreached, so a state change made afterwards is
/// one the running watch observes rather than one raced against its start.
/// `ARC_WATCH_EVALUATED` names a file the watch creates after its first
/// unreached pass. Unset, which is every run that is not a test, this does
/// nothing.
fn mark_evaluated_unreached() {
    if let Some(marker) = std::env::var_os("ARC_WATCH_EVALUATED") {
        let _ = std::fs::write(marker, b"");
    }
}

fn until_labels(until: &[WatchUntil]) -> String {
    until
        .iter()
        .map(|condition| condition.label())
        .collect::<Vec<_>>()
        .join(",")
}

fn run_hook(command: &str, input: &[u8], value: &serde_json::Value) {
    match hook_outcome(command, input, value) {
        Ok(status) if status.success() => {}
        Ok(status) => eprintln!("warning: event hook exited with {status}"),
        Err(error) => eprintln!("warning: event hook failed: {error}"),
    }
}

fn hook_outcome(
    command: &str,
    input: &[u8],
    value: &serde_json::Value,
) -> std::io::Result<std::process::ExitStatus> {
    let event_id = value
        .get("event_id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let event_type = value
        .get("event_type")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let change_id = value
        .get("change_id")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    #[allow(
        clippy::disallowed_methods,
        reason = "The operator supplied this watch/events handler explicitly; project policy does not constrain it."
    )]
    let mut child_command = crate::child_command::command("sh");
    child_command
        .args(["-c", command])
        .env("ARC_EVENT_ID", event_id)
        .env("ARC_EVENT_TYPE", event_type)
        .env("ARC_CHANGE_ID", change_id)
        .stdin(std::process::Stdio::piped())
        .counted_spawn()
        .and_then(|mut child| {
            let mut stdin = child.stdin.take().unwrap();
            let written = crate::process_group::write_input(&mut stdin, input);
            drop(stdin);
            let status = child.wait()?;
            // A hook may exit without reading its payload; its exit status
            // is its answer.
            match written {
                Err(error) if error.kind() != std::io::ErrorKind::BrokenPipe => Err(error),
                _ => Ok(status),
            }
        })
}

/// Whether a condition holds, and the event that made it hold when one did.
/// The outer `Option` is the answer; `event_id` is whether an event can be
/// named for it.
fn watch_reached(
    ctx: &Ctx,
    store: &Store,
    events: &[Event],
    state: &ChangeState,
    until: WatchUntil,
) -> Result<Option<WatchReached>> {
    let snapshot_event = || {
        events
            .iter()
            .rev()
            .find(|event| matches!(event.payload, Payload::PatchsetAdded { .. }))
            .map(|event| event.event_id.clone())
    };
    Ok(match until {
        WatchUntil::Snapshot => state.latest_patchset().is_some().then(|| WatchReached {
            event_id: snapshot_event(),
            provisional: None,
            stall: None,
        }),
        WatchUntil::Stalled => state.claim.as_ref().and_then(|claim| {
            let timing = state::claim_timing_at(claim, chrono::Utc::now());
            let budget_seconds = timing.budget_seconds.filter(|_| timing.stale)?;
            Some(WatchReached {
                event_id: None,
                provisional: None,
                stall: Some(Stall {
                    stage: timing.stage,
                    age_seconds: timing.age_seconds,
                    budget_seconds,
                }),
            })
        }),
        // Any verdict against the patchset under review, whatever it concluded.
        // `ready` cannot express this: a review returning changes-requested or
        // comment-only never satisfies it, so the watch runs to its timeout and
        // leaves *still working*, *changes requested*, and *reviewer died*
        // indistinguishable from each other. The caller reads the verdict named
        // here to learn which.
        //
        // Bound to the latest patchset, because a verdict on an earlier one was
        // answered by a commit since: satisfying the wait with it would report a
        // review of code the reviewer never saw.
        WatchUntil::Reviewed => state.latest_patchset().and_then(|latest| {
            state
                .verdicts
                .iter()
                .rev()
                .find(|verdict| verdict.patchset_id == latest.id)
                .map(|verdict| WatchReached {
                    event_id: Some(verdict.event_id.clone()),
                    provisional: None,
                    stall: None,
                })
        }),
        // The sole authoritative verdict, which is the same question the
        // approval gate asks. Recency is not that question: a corroborating
        // approval is never a tip, and a contested graph has no authority at
        // all, so a watch reading the newest event would report reached on
        // exactly the changes `check` refuses.
        //
        // A provisional approval gates checks and integration, so it satisfies
        // this wait; its reason is carried into the diagnostic for the caller.
        WatchUntil::Approved => {
            // Authority is necessary and not sufficient: an approval the
            // repository's policy or an external decision refuses is one
            // `check` will not integrate on, while an eligible external
            // approval satisfies it. Read `has_valid_approval` from the
            // status layer so `watch --until approved` agrees with `check`.
            let report = ctx.report(store, state)?;
            approved_reached(&report, state)
        }
        WatchUntil::GatesGreen => {
            let report = ctx.report(store, state)?;
            gates_green_reached(&report)
        }
        WatchUntil::Ready => ctx
            .report(store, state)?
            .integrate_ready()
            .then_some(WatchReached {
                event_id: None,
                provisional: None,
                stall: None,
            }),
        WatchUntil::Blocked => {
            state
                .blocked_on_stages
                .last()
                .cloned()
                .map(|event_id| WatchReached {
                    event_id: Some(event_id),
                    provisional: None,
                    stall: None,
                })
        }
        WatchUntil::BriefRecorded => state.latest_brief().map(|brief| WatchReached {
            event_id: Some(brief.event_id.clone()),
            provisional: None,
            stall: None,
        }),
        WatchUntil::Integrated => state
            .closure
            .as_ref()
            .filter(|closure| closure.outcome == Closure::Integrated)
            .map(|closure| WatchReached {
                event_id: Some(closure.event_id.clone()),
                provisional: None,
                stall: None,
            }),
        WatchUntil::Closed => state.closure.as_ref().map(|closure| WatchReached {
            event_id: Some(closure.event_id.clone()),
            provisional: None,
            stall: None,
        }),
        WatchUntil::ItemReady | WatchUntil::WaveDone => None,
    })
}

fn approved_reached(report: &status::StatusReport, state: &ChangeState) -> Option<WatchReached> {
    if !report.has_valid_approval {
        return None;
    }
    if let Some(local) = report
        .verdict
        .as_ref()
        .filter(|verdict| verdict.valid_for_current_head && verdict.verdict == Verdict::Approved)
        .and_then(|verdict| {
            state
                .latest_verdict()
                .filter(|authoritative| authoritative.patchset_id == verdict.patchset_id)
                .map(|authoritative| WatchReached {
                    event_id: Some(authoritative.event_id.clone()),
                    provisional: authoritative.provisional.clone(),
                    stall: None,
                })
        })
    {
        return Some(local);
    }
    let event_id = report
        .external_verdicts
        .iter()
        .find(|external| external.gates_current_head)
        .map(|external| external.event_id.clone());
    Some(WatchReached {
        event_id,
        provisional: None,
        stall: None,
    })
}

fn gates_green_reached(report: &status::StatusReport) -> Option<WatchReached> {
    let target_unreadable = report
        .blockers()
        .contains(&status::Blocker::TargetUnreadable);
    let green = !target_unreadable
        && report.budget_errors.is_empty()
        && report.gate_declaration_errors.is_empty()
        && report.gates.iter().all(|gate| gate.green_at_head);
    green.then_some(WatchReached {
        event_id: None,
        provisional: None,
        stall: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_event(id: &str, actor: &str, payload: serde_json::Value) -> Event {
        let mut obj = serde_json::json!({
            "schema_version": crate::model::SCHEMA_VERSION,
            "event_id": id,
            "repository_id": "repo",
            "change_id": "chg",
            "actor": actor,
            "created_at": "2026-10-01T00:00:00Z",
        });
        obj.as_object_mut()
            .unwrap()
            .extend(payload.as_object().unwrap().clone());
        serde_json::from_value(obj).unwrap()
    }

    fn report_for_policy(
        state: &ChangeState,
        target_unreadable: bool,
        forbid_self_approval: bool,
    ) -> status::StatusReport {
        let mut policy = crate::policy::PolicyFile::default();
        policy.policy.forbid_self_approval = forbid_self_approval;
        status::build_as_of(
            state,
            &crate::gates::GatesFile::default(),
            &policy,
            target_unreadable,
            status::BlockerStatus {
                schema: status::BLOCKER_STATUS_SCHEMA,
                blocked: false,
                blockers_ready: Vec::new(),
            },
            Vec::new(),
            chrono::Utc::now(),
            Some(Path::new(".")),
            None,
        )
        .unwrap()
    }

    fn report_for(state: &ChangeState, target_unreadable: bool) -> status::StatusReport {
        report_for_policy(state, target_unreadable, true)
    }

    #[test]
    fn approved_watch_respects_external_refusal_and_external_approval() {
        let base_rev = "1111111111111111111111111111111111111111";
        let head_rev = "2222222222222222222222222222222222222222";
        let opened = test_event(
            "01J00000000000000000000001",
            "author",
            serde_json::json!({
                "event_type": "change-opened",
                "slug": "demo",
                "title": "Demo",
                "profile": "local",
                "target_branch": "master",
                "branch": "arc/demo",
                "base": base_rev,
            }),
        );
        let patchset = test_event(
            "01J00000000000000000000002",
            "author",
            serde_json::json!({
                "event_type": "patchset-added",
                "patchset_id": "ps-1",
                "base": base_rev,
                "head": head_rev,
            }),
        );
        let local_approval = test_event(
            "01J00000000000000000000003",
            "reviewer",
            serde_json::json!({
                "event_type": "verdict-recorded",
                "patchset_id": "ps-1",
                "verdict": "approved",
            }),
        );

        // Local approval without external refusal satisfies the watch.
        let local_state =
            state::reduce(&[opened.clone(), patchset.clone(), local_approval.clone()]).unwrap();
        let local_report = report_for(&local_state, false);
        assert!(local_report.has_valid_approval);
        let local_hit = approved_reached(&local_report, &local_state).unwrap();
        assert_eq!(
            local_hit.event_id.as_deref(),
            Some("01J00000000000000000000003")
        );

        // External changes-requested overrides local approval so watch must not fire.
        let external_refusal = test_event(
            "01J00000000000000000000004",
            "bridge",
            serde_json::json!({
                "event_type": "external-verdict-recorded",
                "revision": head_rev,
                "verdict": "changes-requested",
                "decided_by": "maintainer",
                "reference": "pr-42",
            }),
        );
        let refused_state = state::reduce(&[
            opened.clone(),
            patchset.clone(),
            local_approval,
            external_refusal,
        ])
        .unwrap();
        let refused_report = report_for(&refused_state, false);
        assert!(refused_report
            .verdict
            .as_ref()
            .is_some_and(|v| v.valid_for_current_head));
        assert!(!refused_report.has_valid_approval);
        assert!(approved_reached(&refused_report, &refused_state).is_none());

        // Valid external approval alone (no local verdict) satisfies the watch
        // when policy accepts external approval without local corroboration,
        // and does not fire when policy requires local review.
        let external_approval = test_event(
            "01J00000000000000000000005",
            "bridge",
            serde_json::json!({
                "event_type": "external-verdict-recorded",
                "revision": head_rev,
                "verdict": "approved",
                "decided_by": "maintainer",
                "reference": "pr-43",
            }),
        );
        let ext_state = state::reduce(&[opened, patchset, external_approval]).unwrap();
        let ext_restricted = report_for_policy(&ext_state, false, true);
        assert!(!ext_restricted.has_valid_approval);
        assert!(approved_reached(&ext_restricted, &ext_state).is_none());

        let ext_report = report_for_policy(&ext_state, false, false);
        assert!(ext_report.verdict.is_none());
        assert!(ext_report.has_valid_approval);
        let ext_hit = approved_reached(&ext_report, &ext_state).unwrap();
        assert_eq!(
            ext_hit.event_id.as_deref(),
            Some("01J00000000000000000000005")
        );
    }

    #[test]
    fn gates_green_watch_refuses_unreadable_target_and_declaration_or_budget_errors() {
        let base_rev = "1111111111111111111111111111111111111111";
        let opened = test_event(
            "01J00000000000000000000001",
            "author",
            serde_json::json!({
                "event_type": "change-opened",
                "slug": "demo",
                "title": "Demo",
                "profile": "local",
                "target_branch": "master",
                "branch": "arc/demo",
                "base": base_rev,
            }),
        );
        let state = state::reduce(&[opened]).unwrap();

        let unreadable = report_for(&state, true);
        assert!(unreadable.gates.is_empty());
        assert!(gates_green_reached(&unreadable).is_none());

        let mut with_budget_err = report_for(&state, false);
        assert!(gates_green_reached(&with_budget_err).is_some());
        with_budget_err
            .budget_errors
            .push("invalid budget declaration".into());
        assert!(gates_green_reached(&with_budget_err).is_none());

        let mut with_decl_err = report_for(&state, false);
        with_decl_err
            .gate_declaration_errors
            .push("invalid witness trailer".into());
        assert!(gates_green_reached(&with_decl_err).is_none());
    }

    #[test]
    fn matching_tagged_allows_empty_set_after_tag_removal() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        gitio::git(&root, &["init", "-b", "master"]).unwrap();
        gitio::git(&root, &["config", "user.name", "Alice"]).unwrap();
        gitio::git(&root, &["config", "user.email", "alice@arc-fixture.dev"]).unwrap();
        gitio::git(&root, &["config", "commit.gpgsign", "false"]).unwrap();
        std::fs::write(root.join("a.txt"), "a\n").unwrap();
        gitio::git(&root, &["add", "a.txt"]).unwrap();
        gitio::git(&root, &["commit", "-m", "init"]).unwrap();
        let base = gitio::head(&root).unwrap();

        let ctx = Ctx {
            cwd: root.clone(),
            reads_only: false,
            actor: "alice".into(),
            actor_source: ActorSource::Flag,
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
        };
        let store = ctx.store().unwrap();
        let opened: Payload = serde_json::from_value(serde_json::json!({
            "event_type": "change-opened",
            "slug": "tagged-demo",
            "title": "Tagged",
            "profile": "local",
            "target_branch": "master",
            "branch": "arc/tagged-demo",
            "base": base,
            "tags": ["wave-1"]
        }))
        .unwrap();
        let mut ev1 = ctx.event(&store, "chg-tagged", opened).unwrap();
        store.append_local_event(&mut ev1).unwrap();
        assert_eq!(
            matching_tagged(&store, &["wave-1".into()]).unwrap(),
            vec!["chg-tagged".to_string()]
        );

        let removed: Payload = serde_json::from_value(serde_json::json!({
            "event_type": "metadata-updated",
            "remove_tags": ["wave-1"]
        }))
        .unwrap();
        let mut ev2 = ctx.event(&store, "chg-tagged", removed).unwrap();
        store.append_local_event(&mut ev2).unwrap();
        assert!(matching_tagged(&store, &["wave-1".into()])
            .unwrap()
            .is_empty());
        assert!(resolve_tagged(&ctx, &["wave-1".into()])
            .unwrap_err()
            .to_string()
            .contains("no changes match tags"));
    }

    /// Claim: followers default to thirty-second silent-write recovery, and
    /// debug fixture periods can only shorten it. Rejects a changed default
    /// or an invalid override that changes the idle read rate or recovery bound.
    #[test]
    fn recovery_period_preserves_the_default_and_bounds_debug_overrides() {
        let default = Duration::from_secs(30);
        assert_eq!(recovery_period(None), default);
        for invalid in ["", "0", "-1", "invalid", "30001", "18446744073709551615"] {
            assert_eq!(recovery_period(Some(invalid)), default, "{invalid}");
        }
        assert_eq!(recovery_period(Some("200")), Duration::from_millis(200));
    }

    /// An event hook that exits without reading its payload is reported by
    /// its own exit status, and arc keeps running. Rejects the payload write
    /// meeting the pipe the hook closed and raising SIGPIPE, which under the
    /// disposition `main` restores ends `arc watch --exec` or
    /// `arc events --exec` by the signal instead of its documented exit.
    #[test]
    fn a_hook_that_skips_its_payload_reports_its_own_exit() {
        crate::process_group::test_support::under_default_sigpipe(
            "commands::observe::tests::a_hook_that_skips_its_payload_reports_its_own_exit",
            || {
                let payload = vec![b'x'; 1024 * 1024];
                let value = serde_json::json!({"event_type": "watch-reached"});
                for (script, code) in [("exit 0", 0), ("exit 3", 3)] {
                    let status = hook_outcome(script, &payload, &value).unwrap();
                    assert_eq!(status.code(), Some(code), "hook `{script}`");
                }
            },
        );
    }
}
