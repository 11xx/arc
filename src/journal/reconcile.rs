//! Read-only comparison within a single journal. Cross-project references
//! are observations, never additional places to look for evidence.

mod history;
pub(crate) mod recurrence;

use super::*;
use crate::context::shell_quote;
use crate::model::Closure;
use serde_json::{json, Value};
use std::io::Read;

const SCHEMA: &str = "arc-journal-reconcile/1";
const FOLLOW_UP_LIMIT: usize = 20;

#[derive(Clone, Copy, PartialEq, ValueEnum, Serialize)]
#[serde(rename_all = "lowercase")]
enum Scope {
    /// Live, unpinned actionable filings
    Current,
    /// All actionable filings, including consumed, pinned and archived work
    Actionable,
    /// All kinds and dispositions, including reference records
    All,
}

#[derive(clap::Args, Serialize)]
pub struct Options {
    /// One bare local artifact filename, including archived or consumed history
    #[arg(value_name="FILE", conflicts_with_all=["scope","kind","since","until"])]
    file: Option<String>,
    /// Expand exact local history by FILE, ENTRY-ID, FILE#ENTRY-ID or change and event
    #[arg(long, conflicts_with_all=["scope","kind","since","until"])]
    history: bool,
    /// Exact change ID for reverse lookup of a ledger citation
    #[arg(long="cite-change", requires_all=["history","event"], conflicts_with="file")]
    change: Option<String>,
    /// Exact event ID on the named change
    #[arg(long = "cite-event", requires = "change")]
    event: Option<String>,
    /// Include possible context with this exact topic, without inferring a link
    #[arg(long, requires = "history")]
    context_topic: Option<String>,
    /// Population to count before narrowing by kind and filing time
    #[arg(long, value_enum, default_value = "current")]
    scope: Scope,
    /// Keep only this kind within the population (repeatable)
    #[arg(long, value_parser=parse_journal_kind_filter)]
    kind: Vec<String>,
    /// Inclusive filing time, as RFC 3339 or a journal stamp
    #[arg(long, value_parser=parse_since)]
    since: Option<DateTime<Utc>>,
    /// Exclusive filing time, as RFC 3339 or a journal stamp
    #[arg(long, value_parser=parse_since)]
    until: Option<DateTime<Utc>>,
    /// Mark open actionable filings stale beyond this many days of inactivity
    #[arg(long, default_value = "14")]
    stale: u64,
    /// Emit the structured report as JSON
    #[arg(long)]
    #[serde(skip)]
    json: bool,
}

#[derive(Default, Serialize)]
struct Coverage {
    #[serde(skip)]
    store: Option<Store>,
    ledger: &'static str,
    repository_id: Option<String>,
    journal_events: usize,
    changes: usize,
    bodies_read: usize,
    body_bytes: usize,
    gaps: Vec<String>,
}

impl Coverage {
    fn ledger(
        &mut self,
        hot: &Path,
        project: &Path,
        global: bool,
    ) -> BTreeMap<String, ChangeState> {
        if global {
            self.ledger = "out-of-scope";
            return BTreeMap::new();
        }
        match filed_store(hot, project).and_then(|s| {
            s.map(|s| {
                self.repository_id = Some(s.repository_id.clone());
                let result = s.read_states();
                self.store = Some(s);
                result
            })
            .transpose()
        }) {
            Ok(Some((states, warnings))) => {
                self.ledger = if warnings.is_empty() {
                    "readable"
                } else {
                    "partial"
                };
                self.gaps.extend(warnings);
                self.changes = states.len();
                states
            }
            Ok(None) => {
                self.ledger = "absent";
                self.gaps
                    .push("no local ledger to establish pickup history".into());
                BTreeMap::new()
            }
            Err(e) => {
                self.ledger = "unreadable";
                self.gaps.push(format!("cannot read local ledger: {e:#}"));
                BTreeMap::new()
            }
        }
    }

    fn names(&mut self, dir: &Path) -> BTreeSet<String> {
        let result = match dir.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(e.into()),
            Ok(m) if !m.is_dir() => Err(anyhow::anyhow!("not a regular directory")),
            Ok(_) => sorted_artifact_names(dir),
        };
        result
            .unwrap_or_else(|e| {
                self.gaps
                    .push(format!("cannot list {}: {e:#}", dir.display()));
                Vec::new()
            })
            .into_iter()
            .collect()
    }

    fn body(&mut self, dir: &Path, file: &str, events: &[JournalEvent]) -> Result<String> {
        ensure_storage_settled(dir, events, file)?;
        let mut body = String::new();
        open_artifact_body_nofollow(dir, file)?
            .context("body missing")?
            .read_to_string(&mut body)?;
        self.bodies_read += 1;
        self.body_bytes += body.len();
        Ok(body)
    }
}

#[derive(Ord, PartialOrd, Eq, PartialEq, Serialize)]
#[serde(tag = "rule", rename_all = "kebab-case")]
enum Basis {
    KeyedSource {
        origin: String,
        name: String,
        id: String,
        item_key: String,
    },
    Body {
        digest: String,
    },
    Brief {
        digest: String,
    },
    Topic {
        topic: String,
    },
    Title {
        title: String,
    },
}

#[derive(Default)]
struct Groups {
    keys_valid: bool,
    verified: BTreeMap<String, String>,
    distinct: Vec<(String, String, String, String)>,
    by_basis: BTreeMap<Basis, BTreeSet<String>>,
}

impl Groups {
    fn add(&mut self, basis: Basis, subject: &str) {
        self.by_basis
            .entry(basis)
            .or_default()
            .insert(subject.into());
    }

    fn finish(self, focus: Option<&str>, global: bool) -> (Vec<Value>, Vec<Value>, Vec<Value>) {
        let distinct: Vec<_> = self
            .distinct
            .into_iter()
            .filter(|(source, target, basis, _)| {
                source != target
                    && self.verified.get(target) == Some(basis)
                    && focus.is_none_or(|f| f == source || f == target)
            })
            .collect();
        let suppressed = distinct.iter().map(|(source,target,basis,id)| {
            json!({"source":source,"target":target,"basis":basis,"evidence_id":id})
        }).collect();
        let mut inferred = Vec::new();
        let mut hints = Vec::new();
        for (basis, mut files) in self.by_basis {
            if files.len() < 2 || focus.is_some_and(|f| !files.contains(f)) {
                continue;
            }
            let mut excluded = Vec::new();
            for (source, target, _, _) in &distinct {
                if files.contains(source) && files.contains(target) {
                    if let Some(file) = focus {
                        files.remove(if file == source { target } else { source });
                    } else {
                        excluded.push([source, target]);
                    }
                }
            }
            if files.len() < 2 || (files.len() == 2 && !excluded.is_empty()) {
                continue;
            }
            let list = if matches!(basis, Basis::Topic { .. } | Basis::Title { .. }) {
                &mut hints
            } else {
                &mut inferred
            };
            let inspect: Vec<_> = files.iter().map(|f| read_command(global, f)).collect();
            list.push(json!({"basis": basis, "files": files, "inspect":inspect,"excluded_pairs":excluded}));
        }
        (inferred, hints, suppressed)
    }
}

fn digest(body: &str) -> String {
    format!("sha256:{}", hex::encode(Sha256::digest(body.as_bytes())))
}

fn comparison(recorded: Option<&str>, current: Option<&str>) -> &'static str {
    match (recorded, current) {
        (_, None) => "unavailable",
        (None, _) => "unrecorded",
        (Some(a), Some(b))
            if a.strip_prefix("sha256:").unwrap_or(a) == b.trim_start_matches("sha256:") =>
        {
            "same"
        }
        _ => "amended",
    }
}

/// Check each successor once against its source and staged or retired body.
/// A pending intent cannot bridge two otherwise unrelated lineages.
#[derive(Default)]
struct Transitions {
    pending: BTreeSet<String>,
    edges: BTreeMap<String, BTreeSet<(String, String)>>,
}

impl Transitions {
    fn read(dir: &Path, files: &FileIndex, events: &[JournalEvent]) -> Self {
        let mut result = Self::default();
        for event in events.iter().filter(|e| e.event == "transition") {
            let (Some(from), Some(to)) = (&event.supersedes, &event.file) else {
                continue;
            };
            if series::bare_artifact_kind(from).is_none()
                || series::bare_artifact_kind(to).is_none()
            {
                continue;
            }
            let related = files.of(to);
            let published = relocation(related, to).is_some()
                || (transition_paths_local(dir, to)
                    && ensure_storage_settled(dir, related, to).is_ok()
                    && open_artifact_body_nofollow(dir, to)
                        .ok()
                        .flatten()
                        .is_some()
                    && event.creates_artifact_in(dir, |name| files.of(name)));
            if !published {
                result.pending.insert(to.clone());
                continue;
            }
            for end in [from, to] {
                result
                    .edges
                    .entry(end.clone())
                    .or_default()
                    .insert((from.clone(), to.clone()));
            }
        }
        result
    }

    fn lineage(&self, file: &str) -> Vec<Value> {
        let mut remaining = vec![file];
        let mut seen = BTreeSet::new();
        let mut edges = BTreeSet::new();
        while let Some(name) = remaining.pop() {
            if seen.insert(name) {
                for (from, to) in self.edges.get(name).into_iter().flatten() {
                    edges.insert((from, to));
                    remaining.extend([from.as_str(), to.as_str()]);
                }
            }
        }
        edges
            .into_iter()
            .map(|(from, to)| json!({"from":from,"to":to}))
            .collect()
    }
}

#[derive(Default)]
struct Links<'a> {
    changes: Vec<&'a ChangeState>,
    context: Vec<Value>,
}

type Index<'a> = BTreeMap<String, Links<'a>>;

fn index_changes(states: &BTreeMap<String, ChangeState>) -> Index<'_> {
    let mut index = Index::new();
    for c in states.values() {
        let names = c
            .journal_ref
            .iter()
            .chain(c.briefs.iter().filter_map(|b| b.plan_ref.as_ref()))
            .chain(
                c.patchsets
                    .iter()
                    .flat_map(|p| p.journal_refs.iter().map(|r| &r.file)),
            )
            .collect::<BTreeSet<_>>();
        for file in names {
            index.entry(file.clone()).or_default().changes.push(c);
        }
    }
    index
}

fn index_context(index: &mut Index<'_>, files: &FileIndex) {
    let mut names: Vec<_> = files.by_file.keys().collect();
    names.sort();
    let question = |file: &str, id: &str| {
        let state = question_facts(files.of(file), file, id).map(|q| q.state);
        json!({"file":file,"question":id,"state":state,"outstanding":state.map(|s|s!="answered")})
    };
    for file in names {
        let events = files.of(file);
        if series::is_series_file(file) {
            let Some(s) = series::replay(events, file) else {
                continue;
            };
            for item in &s.items {
                let wait = item
                    .waits_on
                    .as_ref()
                    .map(|w| question(&w.file, &w.question));
                let link = json!({"series":file,"item":item.id,"state":item.state,
                    "retired":s.retired.is_some(),"wait":wait,"depends_on":item.depends_on,
                    "source":item.source,"follows":s.follows,
                    "change":item.change,"project":item.project});
                let targets = item
                    .source
                    .as_ref()
                    .filter(|src| src.project.is_none())
                    .map(|src| &src.file)
                    .into_iter()
                    .chain(s.follows.iter())
                    .chain(item.waits_on.iter().map(|w| &w.file));
                for target in targets.collect::<BTreeSet<_>>() {
                    index
                        .entry(target.clone())
                        .or_default()
                        .context
                        .push(link.clone());
                }
            }
        } else if let Some(m) = milestone::replay(events, file) {
            for wave in &m.waves {
                if let Some(w) = &wave.after_question {
                    let link = json!({"milestone":file,"wave":wave.id,"closed":m.closure.is_some(),
                        "follows":m.follows,"wait":question(&w.file,&w.question)});
                    for target in m.follows.iter().chain([&w.file]).collect::<BTreeSet<_>>() {
                        index
                            .entry(target.clone())
                            .or_default()
                            .context
                            .push(link.clone());
                    }
                }
            }
        }
    }
}

#[derive(Default, Serialize)]
struct Pickup {
    integrated: BTreeSet<String>,
    open: BTreeSet<String>,
    abandoned: BTreeSet<String>,
    superseded: BTreeSet<String>,
    unknown: BTreeSet<String>,
    mixed_outcomes: bool,
    abandoned_only: bool,
    closed_without_landing: bool,
}

impl Pickup {
    fn observe(
        promotions: &[InventoryPromotion],
        file: &str,
        events: &[JournalEvent],
        coverage: &Coverage,
    ) -> Self {
        let mut p = Self::default();
        for c in promotions {
            let ids = match c.closure.as_ref().map(|c| c.outcome) {
                Some(Closure::Integrated) => &mut p.integrated,
                Some(Closure::Abandoned) => &mut p.abandoned,
                Some(Closure::Superseded) => &mut p.superseded,
                None => &mut p.open,
            };
            ids.insert(c.change_id.clone());
        }
        for promotion in events
            .iter()
            .filter(|e| e.file.as_deref() == Some(file))
            .filter_map(|e| e.promotion.as_ref())
        {
            if Some(&promotion.repository_id) != coverage.repository_id.as_ref()
                || !promotions
                    .iter()
                    .any(|c| c.change_id == promotion.change_id && c.basis == promotion.basis)
            {
                p.unknown.insert(promotion.change_id.clone());
            }
        }
        p.mixed_outcomes = !p.integrated.is_empty()
            && !(p.open.is_empty() && p.abandoned.is_empty() && p.superseded.is_empty());
        p.closed_without_landing = coverage.ledger == "readable"
            && p.unknown.is_empty()
            && p.open.is_empty()
            && p.integrated.is_empty()
            && (!p.abandoned.is_empty() || !p.superseded.is_empty());
        p.abandoned_only = p.closed_without_landing && p.superseded.is_empty();
        p
    }

    fn ids(&self) -> Vec<String> {
        [
            &self.integrated,
            &self.open,
            &self.abandoned,
            &self.superseded,
            &self.unknown,
        ]
        .into_iter()
        .flatten()
        .cloned()
        .collect()
    }
}

/// One row per recorded promotion basis. A later brief can replace the plan
/// reference. Its probe results belong only to the brief they cite.
fn change_evidence(
    links: &Links<'_>,
    promotions: &[InventoryPromotion],
    file: &str,
    current: Option<&str>,
    groups: &mut Groups,
) -> (Value, bool) {
    let mut landed = false;
    let mut by_slice = BTreeMap::<&str, BTreeSet<&str>>::new();
    let mut rows = Vec::new();
    for promotion in promotions {
        let change = links
            .changes
            .iter()
            .find(|c| c.change_id == promotion.change_id)
            .expect("indexed promotion");
        let brief = promotion.brief_version.map(|n| &change.briefs[n - 1]);
        let recorded = if brief.is_some() {
            promotion.source_digest.as_deref()
        } else {
            change.journal_ref_digest.as_deref()
        };
        let brief_digest = brief
            .filter(|b| !b.body.trim().is_empty())
            .map(|b| digest(&b.body));
        if let Some(digest) = &brief_digest {
            groups.add(
                Basis::Brief {
                    digest: digest.clone(),
                },
                file,
            );
        }
        if let Some(slice) = &promotion.slice {
            by_slice
                .entry(slice)
                .or_default()
                .insert(&promotion.change_id);
        }
        let declarations: Vec<_> = change
            .briefs
            .iter()
            .filter(|b| brief.is_none_or(|selected| b.event_id == selected.event_id))
            .flat_map(|b| {
                b.acceptance_probes
                    .iter()
                    .map(move |p| json!({"brief":b.event_id,"probe":p.name,"items":p.items}))
            })
            .collect();
        let probes: Vec<_> = change.verifications.iter().filter_map(|v| {
            let probe = v.probe.as_ref()?;
            if brief.is_some_and(|b| b.event_id!=probe.brief_event_id) { return None; }
            Some(json!({"event":v.event_id,"probe":probe,"revision":v.recorded_revision,"result":v.result,"attested":v.attested}))
        }).collect();
        let landed_brief = change
            .closure
            .as_ref()
            .and_then(|closure| closure.source_patchset_id.as_ref())
            .and_then(|id| change.patchsets.iter().find(|p| &p.id == id))
            .and_then(|p| change.brief_for(p));
        let matches_landing =
            brief.and_then(|b| landed_brief.map(|landed| landed.event_id == b.event_id));
        landed |= promotion
            .closure
            .as_ref()
            .is_some_and(|c| c.outcome == Closure::Integrated)
            && (brief.is_none() || matches_landing == Some(true));
        rows.push(json!({
            "promotion":promotion, "recorded_digest":recorded, "comparison":comparison(recorded,current),
            "brief_digest":brief_digest, "latest_brief":brief.map(|b| change.latest_brief().is_some_and(|latest| b.event_id==latest.event_id)),
            "landed_brief":matches_landing,
            "blocked_by":change.blocked_by, "declared_probes":declarations,"probe_results":probes,
            "inspect":format!("arc show {}",shell_quote(&promotion.change_id))
        }));
    }
    by_slice.retain(|_, ids| ids.len() > 1);
    let citations: Vec<_> = inventory_citations(links.changes.iter().copied(), file)
        .into_iter()
        .map(|c| json!({"citation":c,"comparison":comparison(Some(&c.digest),current)}))
        .collect();
    (
        json!({"promotions":rows,"same_plan_slice":by_slice,"citations":citations,"progress":links.context}),
        landed,
    )
}

struct Content {
    current_digest: Option<String>,
    title: Option<String>,
    corrected: bool,
    sources: Vec<Value>,
}

fn content(
    file: &str,
    topic: String,
    body: Option<&str>,
    raw_title: Option<&str>,
    related: &[JournalEvent],
    groups: &mut Groups,
    coverage: &mut Coverage,
) -> Content {
    let own = || related.iter().filter(|e| e.file.as_deref() == Some(file));
    let current_digest = body.map(digest);
    let amendments = Amendments::collect(related, file);
    let heading = body
        .and_then(|s| s.lines().find(|l| l.trim_start().starts_with('#')))
        .map(|line| line.trim().trim_start_matches('#').trim())
        .filter(|s| !s.is_empty());
    let title = amendments.title().or(heading).or(raw_title);
    if let Some(title) = title {
        groups.add(
            Basis::Title {
                title: title.into(),
            },
            file,
        );
    }
    groups.add(Basis::Topic { topic }, file);
    if body.is_some_and(|s| !s.trim().is_empty()) {
        groups.add(
            Basis::Body {
                digest: current_digest.clone().unwrap(),
            },
            file,
        );
    }
    let blocks_valid = body.is_some_and(|s| {
        check_evidence_blocks(s, related, file)
            .map_err(|e| coverage.gaps.push(format!("{file}: {e:#}")))
            .is_ok()
    });
    if blocks_valid && groups.keys_valid {
        groups
            .verified
            .insert(file.to_owned(), current_digest.clone().unwrap());
    }
    let mut sources = Vec::new();
    for event in own().filter(|e| e.source.is_some() || e.event == "evidence") {
        let retracted = event
            .evidence_id
            .as_deref()
            .is_some_and(|id| amendments.is_retracted(id));
        if !retracted && blocks_valid && groups.keys_valid && event.relation_scope == current_digest
        {
            if let Some((target, basis)) = event
                .relation
                .as_ref()
                .and_then(relations::Link::distinct_pair)
            {
                groups.distinct.push((
                    file.to_owned(),
                    target.to_owned(),
                    basis.to_owned(),
                    event.evidence_id.clone().unwrap(),
                ));
            }
        }
        sources.push(json!({"event":event.event,"at":event.ts,"source":event.source,"item_key":event.item_key,
                "evidence_id":event.evidence_id,"payload_digest":event.evidence_payload_digest,
                "block_digest":event.digest,"retracted":retracted,"relation":event.relation,
                "receipt_verified":event.evidence_payload_digest.as_ref().map(|_|groups.keys_valid && blocks_valid),
                "writer":{"harness":event.harness(),"session":event.session(),"actor":event.actor,"model":event.model}}));
        if let (Some(source), Some(key)) = (&event.source, &event.item_key) {
            if groups.keys_valid
                && valid_item_key(key)
                && !retracted
                && (event.evidence_payload_digest.is_none() || blocks_valid)
            {
                let (origin, name, id) = source.origin();
                groups.add(
                    Basis::KeyedSource {
                        origin: origin.into(),
                        name: name.into(),
                        id: id.into(),
                        item_key: key.clone(),
                    },
                    file,
                );
            }
        }
    }

    Content {
        current_digest,
        title: title.map(str::to_owned),
        corrected: amendments.title().is_some(),
        sources,
    }
}

#[derive(Default, Serialize)]
struct Counts {
    total: usize,
    actionable: usize,
    reference: usize,
    by_kind: BTreeMap<String, usize>,
    by_fate: BTreeMap<String, usize>,
    integrated: usize,
    open_pickup: usize,
    abandoned_only: usize,
    closed_without_landing: usize,
    unknown_pickup: usize,
}

impl Counts {
    fn add(&mut self, kind: &str, fate: &str, pickup: &Pickup, ledger_known: bool) {
        let actionable = is_actionable_kind(kind);
        self.total += 1;
        self.actionable += usize::from(actionable);
        self.reference += usize::from(!actionable);
        *self.by_kind.entry(kind.to_owned()).or_default() += 1;
        *self.by_fate.entry(fate.to_owned()).or_default() += 1;
        self.integrated += usize::from(!pickup.integrated.is_empty());
        self.open_pickup += usize::from(!pickup.open.is_empty());
        self.abandoned_only += usize::from(pickup.abandoned_only);
        self.closed_without_landing += usize::from(pickup.closed_without_landing);
        self.unknown_pickup += usize::from(!ledger_known || !pickup.unknown.is_empty());
    }
}

fn read_history(dir: &Path) -> Result<Vec<JournalEvent>> {
    for path in [dir, &dir.join("events.jsonl")] {
        if let Ok(meta) = path.symlink_metadata() {
            anyhow::ensure!(!meta.is_symlink(), "redirected journal history");
        }
    }
    read_events_strict_in(dir)?.context("journal history missing")
}

fn read_command(global: bool, file: &str) -> String {
    let scope = if global { " --global" } else { "" };
    format!("arc journal{scope} show -- {}", shell_quote(file))
}

pub(super) fn run(ctx: &Ctx, global: bool, options: Options) -> Result<i32> {
    if !options.history
        && options
            .file
            .as_deref()
            .is_some_and(|f| series::bare_artifact_kind(f).is_none())
    {
        bail!("expected a bare local journal artifact filename");
    }
    if options
        .since
        .zip(options.until)
        .is_some_and(|(a, b)| a >= b)
    {
        bail!("--since must precede --until");
    }
    let dir = resolve_with(&ctx.cwd, JournalSearch::Local)?.directory;
    if global != is_global_dir(&dir)? {
        bail!("select the operator journal explicitly with --global");
    }
    let now = Utc::now();
    let mut coverage = Coverage::default();
    if dir.symlink_metadata().is_ok_and(|m| m.is_symlink()) {
        bail!("redirected journal directory");
    }
    let history = read_history(&dir);
    let events = history.unwrap_or_else(|e| {
        coverage
            .gaps
            .push(format!("journal history unavailable: {e:#}"));
        Vec::new()
    });
    let (subject, entry) = if options.history {
        history::subject(&options, &events)?
    } else {
        (options.file.clone(), None)
    };
    let focus = subject.as_deref();
    if focus.is_some_and(|s| series::bare_artifact_kind(s).is_none())
        || options
            .context_topic
            .as_deref()
            .is_some_and(|t| !valid_topic(t))
    {
        bail!("invalid local history file or topic");
    }
    coverage.journal_events = events.len();
    let keys_valid = check_evidence_keys(&events)
        .map_err(|e| coverage.gaps.push(e.to_string()))
        .is_ok();
    if exchange_pending_path(&dir).try_exists()? {
        coverage
            .gaps
            .push("pending journal exchange, evidence may be incomplete".into());
    }
    let files = FileIndex::new(&events);
    let pinned = pins::pinned_files(&events);
    let project = if global {
        None
    } else {
        recorded_anchor(&dir)?.map(PathBuf::from)
    };
    let states = coverage.ledger(&dir, project.as_deref().unwrap_or(&ctx.cwd), global);
    let mut index = index_changes(&states);
    index_context(&mut index, &files);
    let hot = coverage.names(&dir);
    let cold = coverage.names(&archive_dir(&dir));
    let mut names = hot.union(&cold).cloned().collect::<BTreeSet<_>>();
    names.extend(files.by_file.keys().cloned());
    if let Some(file) = focus {
        if !names.contains(file) {
            coverage
                .gaps
                .push(format!("{file}: no local artifact or event"));
        }
    }
    let mut groups = Groups {
        keys_valid,
        ..Default::default()
    };
    let transitions = Transitions::read(&dir, &files, &events);
    let mut focus_body = None;
    let expanded = if options.history {
        let valid = relations::check_identities(events.iter())
            .map_err(|e| coverage.gaps.push(e.to_string()))
            .is_ok();
        Some(
            history::Observation {
                dir: &dir,
                global,
                events: &events,
                files: &files,
                states: &states,
                index: &index,
                transitions: &transitions,
                coverage: &mut coverage,
                keys_valid: keys_valid && valid,
                focus_body: &mut focus_body,
            }
            .expand(&options, focus, entry.as_deref()),
        )
    } else {
        None
    };
    let mut items = Vec::new();
    let mut pending = Vec::new();
    let mut follow_ups = Vec::new();
    let mut omitted = 0;
    let mut counts = Counts::default();
    for file in names {
        if options.history && focus != Some(&file) {
            continue;
        }
        if series::bare_artifact_kind(&file).is_none() {
            continue;
        }
        let (_, topic, kind) = parse_artifact_name(&file).expect("bare filename");
        let exact = focus == Some(&file);
        let actionable = is_actionable_kind(&kind);
        if !exact
            && ((!actionable && options.scope != Scope::All)
                || (!options.kind.is_empty() && !options.kind.contains(&kind)))
        {
            continue;
        }
        let related = files.of(&file);
        let own = || related.iter().filter(|e| e.file.as_ref() == Some(&file));
        let filing = own().find(|e| matches!(e.event.as_str(), "note" | "transition"));
        let filed_at = filing.and_then(JournalEvent::timestamp);
        if options.since.is_some() || options.until.is_some() {
            let Some(at) = filed_at else {
                coverage
                    .gaps
                    .push(format!("{file}: missing filing time, excluded from window"));
                continue;
            };
            if options.since.is_some_and(|start| at < start)
                || options.until.is_some_and(|end| at >= end)
            {
                continue;
            }
        }
        let consumed = standing_consumption(related, &file);
        let relocated = relocation(related, &file).is_some();
        let current =
            hot.contains(&file) && consumed.is_none() && !pinned.contains(&file) && !relocated;
        let links = index.remove(&file).unwrap_or_default();
        let promotions = inventory_promotions(links.changes.iter().copied(), &file);
        let pickup = Pickup::observe(&promotions, &file, related, &coverage);
        if transitions.pending.contains(&file) {
            if focus.is_none() || exact {
                pending.push(
                    json!({"file":file,"source":filing.and_then(|e|e.supersedes.as_deref())}),
                );
                coverage
                    .gaps
                    .push(format!("{file}: transition publication unconfirmed"));
            }
            continue;
        }
        if !exact && options.scope == Scope::Current && !current {
            if focus.is_none() && consumed.is_some() && pickup.closed_without_landing {
                if follow_ups.len() < FOLLOW_UP_LIMIT {
                    follow_ups.push(
                        json!({"file":file,"pickup":pickup,"inspect":read_command(global,&file)}),
                    );
                } else {
                    omitted += 1;
                }
            }
            if pending_storage(related, &file).is_some()
                || (hot.contains(&file) && cold.contains(&file))
            {
                coverage.gaps.push(format!("{file}: unresolved storage"));
            }
            if !cold.contains(&file) && !hot.contains(&file) && !relocated {
                coverage
                    .gaps
                    .push(format!("{file}: body missing from both stores"));
            }
            continue;
        }
        let storage = match (hot.contains(&file), cold.contains(&file)) {
            _ if relocated => "relocated",
            (true, false) => "hot",
            (false, true) => "archived",
            (true, true) => "conflict",
            _ => "missing",
        };
        let body = if options.history {
            focus_body.take()
        } else if relocated {
            None
        } else {
            match coverage.body(&dir, &file, related) {
                Ok(body) => Some(body),
                Err(e) => {
                    coverage.gaps.push(format!("{file}: {e:#}"));
                    None
                }
            }
        };
        if filing.is_none() {
            coverage
                .gaps
                .push(format!("{file}: filing event unavailable"));
        }
        let raw_title = filing.and_then(|e| e.title.as_deref());
        let Content {
            current_digest,
            title,
            corrected,
            sources,
        } = content(
            &file,
            topic,
            body.as_deref(),
            raw_title,
            related,
            &mut groups,
            &mut coverage,
        );
        let (evidence, landed) = change_evidence(
            &links,
            &promotions,
            &file,
            current_digest.as_deref(),
            &mut groups,
        );
        if focus.is_some() && !exact {
            continue;
        }
        let activity = own().max_by_key(|e| e.timestamp());
        let last_at = activity.and_then(JournalEvent::timestamp);
        let claims = artifact_claims(related, &file);
        let superseded = superseded_checkpoints(&claims);
        let held = claims
            .iter()
            .any(|c| c.is_open() && state::claim_timing_at(&c.state, now).active);
        let claim_rows: Vec<_> = claims
            .iter()
            .map(|c| {
                json!({"claim":c,"condition":if c.is_open(){claim_condition(c,now)}else{"ended"},
            "expires_at":state::claim_timing_at(&c.state,now).expires_at,
                    "checkpoint_tips":c.tip_checkpoints(&superseded)})
            })
            .collect();
        let questions: Vec<_> = own()
            .filter(|e| e.event == "question")
            .filter_map(|e| {
                let id = e.question_id.as_deref()?;
                let facts = question_facts(related, &file, id)?;
                Some(json!({"id":id,"state":facts.state,"settle_by":facts.settle_by}))
            })
            .collect();
        let ids = pickup.ids();
        let ledger_known = coverage.ledger == "readable";
        if !pickup.unknown.is_empty() {
            coverage.gaps.push(format!(
                "{file}: promotion outside the readable local ledger"
            ));
        }
        let mut fate = filing_fate(related, &file, &ids);
        if filing.is_none()
            || (!global
                && !ledger_known
                && ids.is_empty()
                && matches!(fate.as_str(), "open" | "parked" | "superseded"))
        {
            fate = "unknown".into();
        } else if filing_is_stale(
            &fate,
            &kind,
            held,
            pinned.contains(&file),
            last_at,
            now,
            options.stale,
        ) {
            fate = "stale".into();
        }
        counts.add(&kind, &fate, &pickup, ledger_known);
        let lineage = transitions.lineage(&file);
        if links
            .context
            .iter()
            .any(|l| !l["wait"].is_null() && l["wait"]["state"].is_null())
        {
            coverage
                .gaps
                .push(format!("{file}: unresolved linked question"));
        }
        let (resolution, basis) = artifact_resolution(related, &file);
        items.push(json!({
            "file":file, "inspect":read_command(global,&file), "kind":kind, "actionable":actionable, "filed_at":filed_at,
            "writer":filing.map(|e|json!({"harness":e.harness(),"session":e.session()})),
            "consumptions":active_consumptions(related,&file).iter().map(|c|json!({
                "id":c.id,"at":c.event.ts,"outcome":c.event.outcome,"decision":c.event.decision,
                "decision_project":c.event.decision_project,"decision_digest":c.event.decision_digest,
                "standing":consumed.is_some_and(|event|std::ptr::eq(event,c.event))
            })).collect::<Vec<_>>(),
            "raw_title":raw_title,"effective_title":title,"corrected":corrected,"body_digest":current_digest,
            "storage":storage,"pinned":pinned.contains(&file),"resolution":resolution,"resolution_basis":basis,
            "fate":fate,"activity":{"at":last_at,"event":activity.map(|e|&e.event)},
            "verified":verification_stamp(related,&file,None,None),"claims":claim_rows,"questions":questions,
            "lineage":lineage,"sources":sources,"pickup":pickup,"links":evidence,
            "recorded_promotions":own().filter_map(|e| e.promotion.as_ref()).collect::<Vec<_>>(),
            "possible_fulfillment":consumed.is_none() && landed && !pickup.mixed_outcomes,
            "pickup_history_known":ledger_known && pickup.unknown.is_empty(),
            "scope_coverage":"unknown","acceptance":"unknown","deployment":"unknown"
        }));
    }
    let (inferred, hints, suppressed) = groups.finish(focus, global);
    if omitted > 0 {
        coverage.gaps.push(format!(
            "{omitted} additional possible lost follow-ups omitted"
        ));
    }
    if options.json {
        println!(
            "{}",
            json!({"schema":SCHEMA,"observed_at":now,"global":global,"selection":options,
            "history":expanded,"distinct_pairs":suppressed,"coverage":coverage,"partial":!coverage.gaps.is_empty(),"counts":counts,"items":items,
            "inferred":inferred,"hints":hints,"pending_transitions":pending,"possible_lost_follow_ups":follow_ups})
        );
    } else {
        println!(
            "{} filings ({} actionable, {} references) at {now} · ledger {}",
            counts.total, counts.actionable, counts.reference, coverage.ledger
        );
        println!(
            "{} with integration, {} with open pickup, {} abandoned only",
            counts.integrated, counts.open_pickup, counts.abandoned_only
        );
        println!("Full coverage, acceptance and deployment remain unknown.");
        for (fate, count) in counts.by_fate {
            println!("  {fate} {count}");
        }
        for gap in coverage.gaps {
            println!("  partial: {gap}");
        }
        if let Some(history) = expanded {
            history::render(&history);
        }
        for item in items {
            render(&item);
        }
        for pair in suppressed {
            println!(
                "distinct {} · {} per {}",
                text(&pair["source"]),
                text(&pair["target"]),
                text(&pair["evidence_id"])
            );
        }
        for (label, rows) in [
            ("inferred", inferred),
            ("weak hint", hints),
            ("pending transition", pending),
            ("possible lost follow-up", follow_ups),
        ] {
            for row in rows {
                if let Some(files) = row["files"].as_array() {
                    if row["excluded_pairs"]
                        .as_array()
                        .is_some_and(|a| !a.is_empty())
                    {
                        println!("  excluding distinct pairs {}", row["excluded_pairs"]);
                    }
                    println!(
                        "{label} {} · {}",
                        row["basis"],
                        files
                            .iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(", ")
                    );
                } else {
                    println!(
                        "{label} {} · {}",
                        text(&row["file"]),
                        row["inspect"]
                            .as_str()
                            .or_else(|| row["source"].as_str())
                            .unwrap_or("source unknown")
                    );
                }
            }
        }
    }
    Ok(0)
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or("unknown")
}

fn render(row: &Value) {
    println!(
        "{} [{} / {}] {}",
        text(&row["file"]),
        text(&row["storage"]),
        text(&row["fate"]),
        row["effective_title"].as_str().unwrap_or("(untitled)")
    );
    println!(
        "  filed {} · raw title {} · disposition {}",
        text(&row["filed_at"]),
        row["raw_title"],
        row["resolution"].as_str().unwrap_or("unrecorded")
    );
    println!(
        "  last activity {} at {}",
        text(&row["activity"]["event"]),
        text(&row["activity"]["at"])
    );
    if !row["verified"].is_null() {
        println!(
            "  verified {} at {}",
            text(&row["verified"]["revision"]),
            text(&row["verified"]["timestamp"])
        );
    }
    if row["pickup"]["abandoned_only"] == true {
        println!("  abandoned only");
    } else if row["pickup"]["closed_without_landing"] == true {
        println!("  closed without landing");
    }
    if row["pickup"]["mixed_outcomes"] == true {
        println!("  mixed outcomes · some linked changes did not land");
    } else if row["possible_fulfillment"] == true {
        println!("  possibly fulfilled · check remaining scope");
    }
    for link in row["links"]["promotions"].as_array().unwrap() {
        let p = &link["promotion"];
        print!(
            "  {} · {} · {} · stage {}",
            text(&p["change_id"]),
            text(&p["basis"]),
            p["closure"]["outcome"]
                .as_str()
                .unwrap_or_else(|| text(&p["status"])),
            text(&p["stage"])
        );
        if let Some(slice) = p["slice"].as_str() {
            print!(" · slice {slice}");
        }
        if let Some(commit) = p["closure"]["integrated_commit"].as_str() {
            print!(" · {commit}");
        }
        println!(" · digest {}", text(&link["comparison"]));
        if link["latest_brief"] == false {
            println!("    historical brief");
        }
        if link["landed_brief"] == false {
            println!("    another brief framed the landing");
        }
        for probe in link["probe_results"].as_array().unwrap() {
            println!(
                "    probe {} ({}) {} at {}",
                text(&probe["probe"]["name"]),
                text(&probe["probe"]["phase"]),
                text(&probe["result"]),
                text(&probe["revision"])
            );
        }
        println!("    {}", text(&link["inspect"]));
    }
    for c in row["claims"].as_array().unwrap() {
        println!(
            "  claim {} {} · expires {}",
            text(&c["claim"]["claim_id"]),
            text(&c["condition"]),
            text(&c["expires_at"])
        );
        for tip in c["checkpoint_tips"].as_array().unwrap() {
            println!("    checkpoint {}", text(&tip["checkpoint_id"]));
        }
    }
    for q in row["questions"].as_array().unwrap() {
        println!("  question {} {}", text(&q["id"]), text(&q["state"]));
    }
    for edge in row["lineage"].as_array().unwrap() {
        println!("  {} → {}", text(&edge["from"]), text(&edge["to"]));
    }
    for source in row["sources"].as_array().unwrap() {
        print!("  {} at {}", text(&source["event"]), text(&source["at"]));
        if let Some(id) = source["evidence_id"].as_str() {
            print!(" · {id}");
        }
        if source["retracted"] == true {
            print!(" (retracted)");
        }
        if !source["source"].is_null() {
            print!(" · {}", source["source"]);
        }
        if let Some(key) = source["item_key"].as_str() {
            print!(" · item {key}");
        }
        println!();
    }
    for p in row["recorded_promotions"].as_array().unwrap() {
        println!(
            "  recorded pickup {} in {}",
            text(&p["change_id"]),
            text(&p["repository_id"])
        );
    }
    for c in row["links"]["citations"].as_array().unwrap() {
        println!(
            "  cited by {} {} · digest {}",
            text(&c["citation"]["change_id"]),
            text(&c["citation"]["patchset_id"]),
            text(&c["comparison"])
        );
    }
    for link in row["links"]["progress"].as_array().unwrap() {
        if let Some(series) = link["series"].as_str() {
            print!(
                "  series {series} {} {}",
                text(&link["item"]),
                text(&link["state"])
            );
        } else {
            print!(
                "  milestone {} wave {}",
                text(&link["milestone"]),
                text(&link["wave"])
            );
        }
        let wait = &link["wait"];
        if !wait.is_null() {
            print!(
                " · question {} on {} {}",
                text(&wait["question"]),
                text(&wait["file"]),
                text(&wait["state"])
            );
        }
        println!();
    }
    println!("  {}", text(&row["inspect"]));
}
