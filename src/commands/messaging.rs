use super::*;
use chrono::{DateTime, Utc};

#[derive(Debug)]
struct DebtEntry {
    change_id: String,
    title: String,
    reason: String,
    /// What the obligation says is missing. `None` on one recorded before
    /// kinds were kept, whose meaning is legacy independent-review debt.
    missing: Option<DebtMissing>,
    importance: DebtImportance,
    production: Option<DebtProduction>,
    coverage: Option<Vec<DebtCoverage>>,
    ineligible: Option<crate::state::DebtRead>,
    review_subject: Option<crate::status::ReviewSubject>,
    declared_at: DateTime<Utc>,
    surfaces: Option<Vec<String>>,
}

impl DebtEntry {
    fn surface_detail(&self) -> String {
        match &self.surfaces {
            Some(surfaces) if surfaces.is_empty() => "none".to_string(),
            Some(surfaces) => surfaces.join(", "),
            None => "unknown".to_string(),
        }
    }

    fn catchup_detail(&self) -> Option<String> {
        // Avoid joining large path lists and flattening long reasons for a
        // preview that cannot accommodate them.
        let path_bytes: usize = self.surfaces.iter().flatten().map(String::len).sum();
        if self.reason.len() + path_bytes > CATCHUP_TOUCH_DETAIL_BYTES {
            return None;
        }
        let detail = self.detail();
        (detail.len() <= CATCHUP_TOUCH_DETAIL_BYTES).then_some(detail)
    }

    fn detail(&self) -> String {
        format!(
            "{} ({}): [{}] owed: {}; {}; surfaces: {}{}",
            self.change_id,
            crate::render::one_line(&self.title),
            self.importance.as_str(),
            crate::render::one_line(&self.reason),
            crate::render::debt_line(
                self.missing,
                self.production.as_ref(),
                self.coverage.as_deref(),
                self.ineligible.as_ref()
            ),
            self.surface_detail(),
            self.review_subject
                .as_ref()
                .map(|subject| format!("; {}", crate::render::review_subject_detail(subject)))
                .unwrap_or_default()
        )
    }
}

const DEBT_SURFACES_TEXT_LIMIT: usize = 8;
const CATCHUP_SURFACE_BYTES: usize = 512;
const CATCHUP_TOUCH_LIMIT: usize = 3;
const CATCHUP_TOUCH_DETAIL_BYTES: usize = 1024;

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
struct DebtAgeBuckets {
    #[serde(rename = "<=7d")]
    within_7d: usize,
    #[serde(rename = "8-30d")]
    days_8_to_30: usize,
    #[serde(rename = ">30d")]
    over_30d: usize,
}

impl DebtAgeBuckets {
    fn from_ages(ages_seconds: impl IntoIterator<Item = u64>) -> Self {
        const SECS_PER_DAY: u64 = 86_400;
        let mut buckets = Self::default();
        for seconds in ages_seconds {
            let days = seconds / SECS_PER_DAY;
            if days <= 7 {
                buckets.within_7d += 1;
            } else if days <= 30 {
                buckets.days_8_to_30 += 1;
            } else {
                buckets.over_30d += 1;
            }
        }
        buckets
    }

    fn render(&self) -> String {
        let mut parts = Vec::new();
        if self.within_7d > 0 {
            parts.push(format!("<=7d {}", self.within_7d));
        }
        if self.days_8_to_30 > 0 {
            parts.push(format!("8-30d {}", self.days_8_to_30));
        }
        if self.over_30d > 0 {
            parts.push(format!(">30d {}", self.over_30d));
        }
        if parts.is_empty() {
            "none".to_string()
        } else {
            parts.join(", ")
        }
    }
}

#[derive(Debug, Serialize)]
struct DebtSummaryJson<'a> {
    total: usize,
    by_kind: &'a [crate::inbox::DebtKindCount],
    by_importance: &'a [crate::inbox::DebtImportanceCount],
    age_buckets: &'a DebtAgeBuckets,
    oldest_age_seconds: u64,
    surfaces: &'a [String],
    #[serde(skip_serializing_if = "<[String]>::is_empty")]
    missing_surfaces: &'a [String],
    unknown_surface_entries: usize,
    priority_advisory: bool,
}

#[derive(Debug)]
pub(crate) struct DebtSummary {
    entries: Vec<DebtEntry>,
    by_kind: Vec<crate::inbox::DebtKindCount>,
    by_importance: Vec<crate::inbox::DebtImportanceCount>,
    age_buckets: DebtAgeBuckets,
    oldest_age_seconds: u64,
    surfaces: Vec<String>,
    missing_surfaces: Vec<String>,
    missing_surface_set: BTreeSet<String>,
    unknown_surface_entries: usize,
    priority_advisory: bool,
}

impl DebtSummary {
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn json_view(&self) -> Option<DebtSummaryJson<'_>> {
        if self.is_empty() {
            return None;
        }
        Some(DebtSummaryJson {
            total: self.entries.len(),
            by_kind: &self.by_kind,
            by_importance: &self.by_importance,
            age_buckets: &self.age_buckets,
            oldest_age_seconds: self.oldest_age_seconds,
            surfaces: &self.surfaces,
            missing_surfaces: &self.missing_surfaces,
            unknown_surface_entries: self.unknown_surface_entries,
            priority_advisory: self.priority_advisory,
        })
    }

    fn format_surfaces_for_text(&self, byte_limit: usize) -> String {
        let mut listed = String::new();
        let mut remaining = self.surfaces.len();
        for path in self.surfaces.iter().take(DEBT_SURFACES_TEXT_LIMIT) {
            let separator = if listed.is_empty() { "" } else { ", " };
            let display = if self.missing_surface_set.contains(path.as_str()) {
                format!("{path} (missing at HEAD)")
            } else {
                path.clone()
            };
            if listed.len() + separator.len() + display.len() > byte_limit {
                break;
            }
            listed.push_str(separator);
            listed.push_str(&display);
            remaining -= 1;
        }
        if remaining > 0 {
            if !listed.is_empty() {
                listed.push(' ');
            }
            listed.push_str(&format!("(+{remaining} more)"));
        }
        match (self.surfaces.is_empty(), self.unknown_surface_entries) {
            (true, 0) => "none".to_string(),
            (true, unknown) => format!("unknown for {unknown}"),
            (false, 0) => listed,
            (false, unknown) => format!("{listed}; unknown for {unknown}"),
        }
    }

    pub(crate) fn detail(&self) -> String {
        self.detail_with_surface_budget(usize::MAX)
    }

    fn detail_with_surface_budget(&self, byte_limit: usize) -> String {
        format!(
            "{} outstanding ({}); by importance: {}; by age: {}; oldest {}; surfaces ({}): {}{}",
            self.entries.len(),
            crate::inbox::DebtKindCount::render(&self.by_kind),
            crate::inbox::DebtImportanceCount::render(&self.by_importance),
            self.age_buckets.render(),
            crate::journal::format_age(self.oldest_age_seconds),
            self.surfaces.len(),
            self.format_surfaces_for_text(byte_limit),
            if self.priority_advisory {
                "; priority: advisory"
            } else {
                ""
            }
        )
    }

    pub(crate) fn render_summary(&self, limit: usize, all: bool) {
        if !self.is_empty() {
            let compact = !all && self.entries.len() > 3;
            let expand = if compact {
                " (details: arc catchup --all)"
            } else {
                ""
            };
            println!(
                "debt-owed ({}): {}; discharge with: arc audit <change> --verdict <v> --actor <reviewer>{expand}",
                self.entries.len(),
                self.detail_with_surface_budget(if all { usize::MAX } else { CATCHUP_SURFACE_BYTES })
            );
            for entry in self.entries.iter().take(limit) {
                if compact {
                    println!(
                        "  {}: [{}] debt: {}",
                        entry.change_id,
                        entry.importance.as_str(),
                        entry
                            .missing
                            .map(DebtMissing::as_str)
                            .unwrap_or("unversioned")
                    );
                    continue;
                }
                let production = crate::render::debt_line(
                    entry.missing,
                    entry.production.as_ref(),
                    entry.coverage.as_deref(),
                    entry.ineligible.as_ref(),
                );
                match &entry.review_subject {
                    Some(subject) => println!(
                        "  {}: [{}] {}; {}",
                        entry.change_id,
                        entry.importance.as_str(),
                        crate::render::review_subject_detail(subject),
                        production
                    ),
                    None => println!(
                        "  {}: [{}] {}",
                        entry.change_id,
                        entry.importance.as_str(),
                        production
                    ),
                }
            }
            let omitted = self.entries.len().saturating_sub(limit);
            if omitted > 0 {
                println!("  +{omitted} more — arc debt-list");
            }
        }
    }

    fn touching<'a>(&'a self, ctx: &Ctx, state: &ChangeState) -> Vec<&'a DebtEntry> {
        if self.entries.is_empty() {
            return Vec::new();
        }
        let changed = change_surfaces(ctx, state);
        if changed.is_empty() {
            return Vec::new();
        }
        self.entries
            .iter()
            .filter(|entry| {
                entry
                    .surfaces
                    .as_ref()
                    .into_iter()
                    .flatten()
                    .any(|surface| changed.contains(surface))
            })
            .collect()
    }

    /// Read, in one batch, the paths each of `states` touches, for the
    /// `render_touched` calls a listing makes for each of them.
    fn prefetch_touched<'a>(&self, ctx: &Ctx, states: impl Iterator<Item = &'a ChangeState>) {
        if self.entries.is_empty() {
            return;
        }
        let ranges: Vec<_> = states
            .filter_map(|state| change_range(ctx, state))
            .collect();
        crate::gitio::listing::prefetch_changed_paths(&ctx.cwd, &ranges);
    }

    /// Keep a small set of full details across the listing. If any match
    /// would be omitted or repeated, summarize the whole group under its
    /// change so a partial list cannot be mistaken for all of its risk.
    fn render_touched<'a>(
        &'a self,
        ctx: &Ctx,
        state: &ChangeState,
        limit: usize,
        all: bool,
        expanded: &mut BTreeSet<&'a str>,
    ) {
        let touched = self.touching(ctx, state);
        let Some(first) = touched.first() else {
            return;
        };
        if all {
            for entry in touched {
                println!("    debt {}", entry.detail());
            }
            return;
        }
        let count = touched.len();
        let shown = count.min(limit).min(CATCHUP_TOUCH_LIMIT);
        if shown == count
            && expanded.len() + count <= CATCHUP_TOUCH_LIMIT
            && !touched
                .iter()
                .any(|entry| expanded.contains(entry.change_id.as_str()))
        {
            let details: Option<Vec<_>> =
                touched.iter().map(|entry| entry.catchup_detail()).collect();
            if let Some(details) = details {
                expanded.extend(touched.iter().map(|entry| entry.change_id.as_str()));
                for detail in details {
                    println!("    debt {detail}");
                }
                return;
            }
        }

        // The canonical debt order puts the highest importance first.
        let ids = touched[..shown]
            .iter()
            .map(|entry| entry.change_id.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let more = if shown < count {
            format!(" (+{} more)", count - shown)
        } else {
            String::new()
        };
        println!(
            "    touched debt ({count}, highest {}): {ids}{more} — arc check {}",
            first.importance.as_str(),
            state.change_id
        );
    }

    pub(crate) fn advisories_for(
        &self,
        ctx: &Ctx,
        state: &ChangeState,
    ) -> Vec<crate::status::Advisory> {
        if self.is_empty() {
            return Vec::new();
        }
        let mut advisories = vec![crate::status::Advisory {
            code: "debt-summary",
            detail: self.detail(),
        }];
        for entry in self.touching(ctx, state) {
            advisories.push(crate::status::Advisory {
                code: "debt-touched",
                detail: entry.detail(),
            });
        }
        advisories
    }
}

pub(crate) fn collect_debts(
    ctx: &Ctx,
    states: &BTreeMap<String, ChangeState>,
) -> Result<DebtSummary> {
    let owed: Vec<(&ChangeState, &crate::state::Debt)> = states
        .values()
        .filter_map(|state| {
            state
                .debt
                .as_ref()
                .filter(|_| state.debt_outstanding())
                .map(|debt| (state, debt))
        })
        .collect();
    if owed.is_empty() {
        return Ok(DebtSummary {
            entries: Vec::new(),
            by_kind: Vec::new(),
            by_importance: Vec::new(),
            age_buckets: DebtAgeBuckets::default(),
            oldest_age_seconds: 0,
            surfaces: Vec::new(),
            missing_surfaces: Vec::new(),
            missing_surface_set: BTreeSet::new(),
            unknown_surface_entries: 0,
            priority_advisory: false,
        });
    }
    let surfaces = DebtSurfaces::read(&ctx.cwd, owed.iter().copied());
    let mut entries = Vec::new();
    for (state, debt) in owed {
        entries.push(DebtEntry {
            change_id: state.change_id.clone(),
            title: state.title.clone(),
            reason: debt.reason.clone(),
            missing: debt.missing,
            importance: debt.importance.rank,
            production: debt.production.clone(),
            coverage: debt.coverage.clone(),
            ineligible: debt.ineligible.clone(),
            review_subject: state
                .debt_subject_patchset()
                .map(crate::status::review_subject_for_patchset),
            declared_at: debt.declared_at,
            surfaces: surfaces.of(state, debt),
        });
    }
    entries.sort_by(|a, b| {
        crate::inbox::debt_sort_key(
            a.importance,
            a.missing,
            a.ineligible.as_ref(),
            Some(a.declared_at),
            &a.change_id,
        )
        .cmp(&crate::inbox::debt_sort_key(
            b.importance,
            b.missing,
            b.ineligible.as_ref(),
            Some(b.declared_at),
            &b.change_id,
        ))
    });
    let now = Utc::now();
    let ages: Vec<u64> = entries
        .iter()
        .map(|entry| {
            now.signed_duration_since(entry.declared_at)
                .num_seconds()
                .max(0) as u64
        })
        .collect();
    let age_buckets = DebtAgeBuckets::from_ages(ages.iter().copied());
    let oldest_age_seconds = ages.iter().copied().max().unwrap_or(0);
    let mut surface_counts: BTreeMap<String, usize> = BTreeMap::new();
    for entry in &entries {
        if let Some(entry_surfaces) = &entry.surfaces {
            let unique: BTreeSet<&str> = entry_surfaces.iter().map(String::as_str).collect();
            for surface in unique {
                *surface_counts.entry(surface.to_string()).or_default() += 1;
            }
        }
    }
    let mut ranked_surfaces: Vec<(String, usize)> = surface_counts.into_iter().collect();
    ranked_surfaces.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let surfaces: Vec<String> = ranked_surfaces.into_iter().map(|(path, _)| path).collect();
    let repo_root = project_root_no_spawn(&ctx.cwd);
    let missing_surfaces: Vec<String> = if repo_root.join(".git").exists() {
        surfaces
            .iter()
            .filter(|path| !repo_root.join(path).exists())
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    let missing_surface_set: BTreeSet<String> = missing_surfaces.iter().cloned().collect();
    let unknown_surface_entries = entries
        .iter()
        .filter(|entry| entry.surfaces.is_none())
        .count();
    let priority_advisory = if entries.is_empty() {
        false
    } else {
        // Debt belongs to the repository, not to one change's target. This
        // project-wide advisory uses the invoking checkout's local policy.
        // An unreadable policy declares no threshold: an advisory never fails
        // the report it is attached to, and every write refuses that policy.
        let policy = crate::gitio::toplevel(&ctx.cwd)
            .ok()
            .and_then(|top| crate::policy::load(&top).ok());
        policy.is_some_and(|policy| {
            policy
                .policy
                .debt_count_threshold
                .is_some_and(|threshold| entries.len() > threshold)
                || policy
                    .policy
                    .debt_age_threshold_seconds
                    .is_some_and(|threshold| oldest_age_seconds > threshold)
        })
    };
    Ok(DebtSummary {
        by_kind: crate::inbox::debt_kind_counts(entries.iter().map(|entry| entry.missing)),
        by_importance: crate::inbox::debt_importance_counts(
            entries.iter().map(|entry| entry.importance),
        ),
        age_buckets,
        entries,
        oldest_age_seconds,
        surfaces,
        missing_surfaces,
        missing_surface_set,
        unknown_surface_entries,
        priority_advisory,
    })
}

/// The paths each owed debt's range touches, read for all of them in a few
/// batched Git commands rather than one diff per debt.
pub(crate) struct DebtSurfaces(std::collections::HashMap<(String, String), Vec<String>>);

impl DebtSurfaces {
    pub(crate) fn read<'a>(
        cwd: &Path,
        owed: impl IntoIterator<Item = (&'a ChangeState, &'a crate::state::Debt)>,
    ) -> Self {
        let ranges: Vec<(String, String)> = owed
            .into_iter()
            .filter_map(|(state, debt)| debt_range(state, debt))
            .map(|(base, head)| (base.to_string(), head.to_string()))
            .collect();
        Self(crate::gitio::changed_paths_of(cwd, &ranges))
    }

    /// The paths `debt` on `state` touches, when its range was read.
    pub(crate) fn of(&self, state: &ChangeState, debt: &crate::state::Debt) -> Option<Vec<String>> {
        let (base, head) = debt_range(state, debt)?;
        self.0.get(&(base.to_string(), head.to_string())).cloned()
    }
}

/// The range whose diff a debt's surfaces are: the integration, else the
/// patchset the debt names, else the latest patchset.
fn debt_range<'a>(
    state: &'a ChangeState,
    debt: &'a crate::state::Debt,
) -> Option<(&'a str, &'a str)> {
    state
        .closure
        .as_ref()
        .and_then(|closure| {
            closure
                .range_base()
                .zip(closure.integrated_commit.as_deref())
        })
        .or_else(|| {
            debt.patchset_id.as_deref().and_then(|patchset_id| {
                state
                    .patchsets
                    .iter()
                    .find(|patchset| patchset.id == patchset_id)
                    .map(|patchset| (patchset.base.as_str(), patchset.head.as_str()))
            })
        })
        .or_else(|| {
            state
                .latest_patchset()
                .map(|patchset| (patchset.base.as_str(), patchset.head.as_str()))
        })
}

/// The range whose diff is the paths a change touches: its base to its branch
/// head, else to its latest patchset's head.
fn change_range(ctx: &Ctx, state: &ChangeState) -> Option<(String, String)> {
    let head = crate::gitio::branch_head(&ctx.cwd, &state.branch)
        .ok()
        .or_else(|| {
            state
                .latest_patchset()
                .map(|patchset| patchset.head.clone())
        })?;
    Some((state.base.clone(), head))
}

fn change_surfaces(ctx: &Ctx, state: &ChangeState) -> BTreeSet<String> {
    let Some((base, head)) = change_range(ctx, state) else {
        return BTreeSet::new();
    };
    crate::gitio::changed_paths(&ctx.cwd, &base, &head)
        .unwrap_or_default()
        .into_iter()
        .collect()
}

#[derive(Debug)]
struct PassMembers {
    members: BTreeSet<String>,
    ended: bool,
}

#[derive(Debug)]
pub(crate) struct ReviewQueue {
    covered: BTreeMap<String, Vec<String>>,
    uncovered: Vec<String>,
}

impl ReviewQueue {
    pub(crate) fn is_empty(&self) -> bool {
        self.covered.is_empty() && self.uncovered.is_empty()
    }

    fn pass_count(&self) -> usize {
        self.covered.len() + usize::from(!self.uncovered.is_empty())
    }

    pub(crate) fn detail(&self) -> String {
        let changes = self.covered.values().map(Vec::len).sum::<usize>() + self.uncovered.len();
        let passes = self.pass_count();
        let pass_word = if passes == 1 { "pass" } else { "passes" };
        let mut groups = self
            .covered
            .iter()
            .map(|(pass, members)| format!("pass {pass} covers {} changes", members.len()))
            .collect::<Vec<_>>();
        if !self.uncovered.is_empty() {
            groups.push(format!(
                "{} changes coverable by one pass",
                self.uncovered.len()
            ));
        }
        format!(
            "review queue: {changes} changes, {passes} {pass_word}; {}",
            groups.join("; ")
        )
    }

    pub(crate) fn render(&self) {
        if self.is_empty() {
            return;
        }
        println!("{}", self.detail());
        for (pass, members) in &self.covered {
            println!("  pass {pass} ({} changes):", members.len());
            for change_id in members {
                println!("    {change_id}");
            }
        }
        if !self.uncovered.is_empty() {
            println!(
                "  coverable by one pass ({} changes):",
                self.uncovered.len()
            );
            for change_id in &self.uncovered {
                println!("    {change_id}");
            }
        }
    }
}

pub(crate) fn collect_review_queue(
    store: &crate::store::Store,
    states: &BTreeMap<String, ChangeState>,
) -> Result<ReviewQueue> {
    let passes = open_review_passes(store)?;
    let mut covered = BTreeMap::<String, Vec<String>>::new();
    let mut uncovered = Vec::new();
    for state in states.values().filter(|state| {
        state.closure.is_none()
            && crate::inbox::needs_review(state)
            && state.latest_patchset().is_some()
    }) {
        let patchset = state.latest_patchset().expect("filtered above");
        let member = format!("{}:{}", state.change_id, patchset.id);
        if let Some(pass_id) = passes
            .iter()
            .find(|(_, members)| members.contains(&member))
            .map(|(pass_id, _)| pass_id)
        {
            covered
                .entry(pass_id.clone())
                .or_default()
                .push(state.change_id.clone());
        } else {
            uncovered.push(state.change_id.clone());
        }
    }
    Ok(ReviewQueue { covered, uncovered })
}

fn open_review_passes(store: &crate::store::Store) -> Result<BTreeMap<String, BTreeSet<String>>> {
    let mut passes = BTreeMap::<String, PassMembers>::new();
    for event in store.orientation_repository_events()?.iter() {
        match &event.payload {
            Payload::ReviewPassOpened {
                pass_id, members, ..
            } => {
                crate::ids::validate_id_component(pass_id).with_context(|| {
                    format!(
                        "review pass event {} has an invalid pass id",
                        event.event_id
                    )
                })?;
                if members.is_empty() {
                    bail!("review pass {pass_id} has no members");
                }
                let mut unique = BTreeSet::new();
                for member in members {
                    validate_pass_member(member).with_context(|| {
                        format!("review pass {pass_id} has invalid member {member:?}")
                    })?;
                    if !unique.insert(member.clone()) {
                        bail!("review pass {pass_id} repeats member {member}");
                    }
                }
                if passes
                    .insert(
                        pass_id.clone(),
                        PassMembers {
                            members: unique,
                            ended: false,
                        },
                    )
                    .is_some()
                {
                    bail!("review pass {pass_id} was opened more than once");
                }
            }
            Payload::ReviewPassCompleted { pass_id, .. }
            | Payload::ReviewPassAbandoned { pass_id, .. } => {
                let pass = passes.get_mut(pass_id).with_context(|| {
                    format!("review pass ending event references unknown pass {pass_id:?}")
                })?;
                if pass.ended {
                    bail!("review pass {pass_id} has more than one ending");
                }
                pass.ended = true;
            }
            _ => {}
        }
    }
    Ok(passes
        .into_iter()
        .filter_map(|(pass_id, pass)| (!pass.ended).then_some((pass_id, pass.members)))
        .collect())
}

fn validate_pass_member(member: &str) -> Result<()> {
    if member.trim() != member {
        bail!("member has surrounding whitespace");
    }
    let (change_id, patchset_id) = member
        .split_once(':')
        .context("expected one ':' between change and patchset")?;
    if patchset_id.contains(':') {
        bail!("member contains more than one ':'");
    }
    crate::ids::validate_id_component(change_id)?;
    crate::ids::validate_id_component(patchset_id)?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn message(
    ctx: &Ctx,
    reference: &str,
    message_type: MessageType,
    summary: String,
    detail: Option<String>,
    json: Option<String>,
    severity: MessageSeverity,
    delivery_file: Option<PathBuf>,
) -> Result<()> {
    let summary = summary.trim();
    if summary.is_empty() {
        bail!("message summary must be a non-empty single line");
    }
    if summary.contains(['\n', '\r']) {
        bail!("message summary must be a single line");
    }
    let metadata = match json {
        None => None,
        Some(raw) => {
            let value: serde_json::Value =
                serde_json::from_str(&raw).context("--json must be valid JSON")?;
            if !value.is_object() {
                bail!("--json must be a JSON object");
            }
            Some(value)
        }
    };
    let detail = detail.and_then(|detail| {
        let trimmed = detail.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    });

    let store = ctx.store()?;
    let (change_id, _st) = ctx.load_state(&store, reference)?;
    let _lock = store.lock_transition(&change_id)?;
    let delivery: Option<crate::forge_round_trip::ForgeDelivery> = delivery_file
        .map(|file| serde_json::from_slice(&std::fs::read(file)?).context("invalid delivery file"))
        .transpose()?;
    let events = store.load_events(&change_id)?;
    if let Some(delivery) = &delivery {
        delivery.validate()?;
        for event in &events {
            if let Payload::Message {
                delivery: Some(old),
                summary: old_summary,
                detail: old_detail,
                metadata: old_metadata,
                message_type: old_type,
                severity: old_severity,
            } = &event.payload
            {
                if old.attempt_id == delivery.attempt_id && old.evidence_id == delivery.evidence_id
                {
                    if old != delivery
                        || old_summary != summary
                        || old_detail != &detail
                        || old_metadata != &metadata
                        || *old_type != message_type
                        || *old_severity != severity
                    {
                        bail!("conflicting delivery attempt/evidence reuse");
                    }
                    println!("already-recorded: {}", event.event_id);
                    return Ok(());
                }
            }
        }
    }
    let mut event = ctx.event(
        &store,
        &change_id,
        Payload::Message {
            message_type,
            severity,
            summary: summary.to_string(),
            detail,
            metadata,
            delivery,
        },
    )?;
    if matches!(
        &event.payload,
        Payload::Message {
            delivery: Some(_),
            ..
        }
    ) {
        let mut history = crate::forge_round_trip::held_events(&store)?;
        history.push((*event).clone());
        crate::forge_round_trip::validate_history(
            &history,
            &BTreeSet::from([&event.event_id]),
            crate::forge_round_trip::Standing::Current(&store.rewrites()?),
        )?;
    }
    store.append_local_event(&mut event)?;
    println!("message: {} [{}]", message_type.as_str(), severity.as_str());
    println!("event: {}", event.event_id);
    Ok(())
}

pub fn messages(
    ctx: &Ctx,
    change: Option<&str>,
    message_type: Option<MessageType>,
    severity: Option<MessageSeverity>,
    since: Option<String>,
    json: bool,
) -> Result<()> {
    let store = ctx.store()?;
    let change_filter = change
        .map(|reference| store.resolve_change(reference))
        .transpose()?;
    let since = since
        .as_deref()
        .map(|raw| {
            chrono::DateTime::parse_from_rfc3339(raw)
                .map(|dt| dt.with_timezone(&chrono::Utc))
                .with_context(|| format!("invalid --since instant {raw:?}; expected ISO 8601"))
        })
        .transpose()?;

    let states = match change_filter.as_deref() {
        Some(change_id) => std::sync::Arc::new(BTreeMap::from([(
            change_id.to_owned(),
            store.state(change_id)?,
        )])),
        None => store.readable_states_shared()?,
    };
    let mut views: Vec<MessageView> = Vec::new();
    for state in states.values() {
        if change_filter
            .as_deref()
            .is_some_and(|id| id != state.change_id)
        {
            continue;
        }
        for message in &state.messages {
            if message_type.is_some_and(|wanted| wanted != message.message_type) {
                continue;
            }
            if severity.is_some_and(|wanted| wanted != message.severity) {
                continue;
            }
            if since.is_some_and(|floor| message.created_at < floor) {
                continue;
            }
            views.push(MessageView {
                change_id: &state.change_id,
                event_id: &message.event_id,
                event_type: "message",
                message_type: message.message_type,
                severity: message.severity,
                summary: &message.summary,
                detail: message.detail.as_deref(),
                metadata: message.metadata.as_ref(),
                delivery: message.delivery.as_ref(),
                actor: &message.actor,
                harness: message.harness.as_deref(),
                session: message.session.as_deref(),
                created_at: message.created_at,
            });
        }
    }
    // Newest first; IDs deterministically break timestamp ties. Imported
    // events retain their origin IDs rather than their local arrival order.
    views.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| b.event_id.cmp(a.event_id))
    });

    if json {
        println!("{}", serde_json::to_string_pretty(&views)?);
    } else {
        for view in &views {
            println!(
                "{} [{}/{}] {} — {} ({})",
                view.change_id,
                view.message_type.as_str(),
                view.severity.as_str(),
                view.summary,
                view.actor,
                view.created_at.to_rfc3339()
            );
        }
    }
    Ok(())
}

/// Classify every open change into its queue buckets. Shared by `inbox` and
/// `catchup` so the queue has one derivation.
pub(crate) fn collect_inbox(
    ctx: &Ctx,
    store: &crate::store::Store,
    assigned_to: Option<&str>,
) -> Result<crate::inbox::Inbox> {
    Ok(collect_inbox_with_reports(ctx, store, None, assigned_to)?.0)
}

/// The inbox, with the status report each open change was classified by,
/// keyed by change id.
fn collect_inbox_with_reports(
    ctx: &Ctx,
    store: &crate::store::Store,
    provided_states: Option<&BTreeMap<String, ChangeState>>,
    assigned_to: Option<&str>,
) -> Result<(
    crate::inbox::Inbox,
    BTreeMap<String, crate::status::StatusReport>,
)> {
    let loaded_states;
    let states = match provided_states {
        Some(states) => states,
        None => {
            loaded_states = store.readable_orientation_states_shared()?;
            loaded_states.as_ref()
        }
    };
    let mut reports = BTreeMap::new();
    let filter = assigned_to.map(str::trim).filter(|f| !f.is_empty());
    let mut inbox = crate::inbox::Inbox::new(filter.map(str::to_string));
    let wanted = |state: &&ChangeState| {
        filter.is_none_or(|wanted| state.assigned_to.as_deref() == Some(wanted))
    };
    crate::status::prefetch_listing(&ctx.cwd, states.values().filter(wanted));
    for state in states.values() {
        if let Some(wanted) = filter {
            if state.assigned_to.as_deref() != Some(wanted) {
                continue;
            }
        }
        for finding in state.findings.values().chain(state.audit_findings.values()) {
            if let Some((entry, deferral)) = finding.current_deferral() {
                inbox
                    .finding_deferrals
                    .push(crate::inbox::FindingDeferralRow {
                        change: state.change_id.clone(),
                        finding: finding.id.clone(),
                        summary: finding.summary.clone(),
                        disposition: entry.event_id.clone(),
                        deferral: deferral.clone(),
                    });
            }
        }
        // An audit obligation is the one queue item that survives closure.
        inbox.absorb_debt(state);
        if state.is_closed() {
            continue;
        }
        let report = ctx.report_with_states_for_listing(state, states)?;
        inbox.absorb(state, &report);
        reports.insert(state.change_id.clone(), report);
    }
    inbox.sort_by_priority();
    inbox.deferred = open_deferrals(store);
    Ok((inbox, reports))
}

/// Deferrals delegated rounds left open, as inbox rows. A deferral binds to
/// the run's subject rather than to a change, so it is collected once here and
/// carried by every view that answers what is waiting.
fn open_deferrals(store: &crate::store::Store) -> Vec<crate::inbox::DeferredRow> {
    let now = chrono::Utc::now();
    crate::commands::run::open_deferrals_for(store)
        .into_iter()
        .map(|deferral| crate::inbox::DeferredRow {
            subject: deferral.subject_label(),
            round: deferral.round,
            dispatch_event_id: deferral.dispatch_event_id.clone(),
            age_seconds: deferral.age_seconds(now),
            id: deferral.finding.id,
            summary: deferral.finding.summary,
            severity: deferral.finding.severity,
            why: deferral.finding.why,
        })
        .collect()
}

fn render_finding_deferrals(rows: &[crate::inbox::FindingDeferralRow]) {
    if rows.is_empty() {
        return;
    }
    println!("## deferred findings ({})", rows.len());
    for row in rows {
        println!(
            "  {} {} → {}  {}",
            row.change,
            row.finding,
            row.deferral.home.reference(),
            crate::render::one_line(&row.summary)
        );
    }
}

/// Open deferrals as one section, in the shape `inbox` and `catchup` share.
pub(crate) fn render_deferred(deferred: &[crate::inbox::DeferredRow]) {
    println!("## deferred ({})", deferred.len());
    if deferred.is_empty() {
        println!("  (none)");
        return;
    }
    for row in deferred {
        let round = row
            .round
            .map_or_else(String::new, |round| format!(" round {round}"));
        println!(
            "  {}  {}{}  [age: {}s]",
            row.id, row.subject, round, row.age_seconds
        );
        println!(
            "    {} — {}",
            crate::render::one_line(&row.summary),
            crate::render::one_line(&row.why)
        );
    }
}

pub fn inbox(ctx: &Ctx, assigned_to: Option<String>, json: bool) -> Result<()> {
    let store = ctx.store()?;
    let shared_states = store.readable_orientation_states_shared()?;
    let all_readable = store.has_clean_shared_orientation_states();
    let hint = Some(crate::journal::SharedStatesHint {
        store_root: &store.root,
        states: &shared_states,
        all_readable,
    });
    let (inbox_res, unowned_res, journal) = std::thread::scope(|scope| {
        let journal_handle = scope.spawn(|| journal_backlog(ctx, hint));
        let unowned_handle = scope.spawn(|| {
            let forks = crate::commands::fork::list_entries(ctx).unwrap_or_default();
            crate::context::unowned_surface_with(ctx, &shared_states, &forks)
        });
        let inbox_res = collect_inbox(ctx, &store, assigned_to.as_deref());
        let unowned_res = unowned_handle
            .join()
            .unwrap_or_else(|_| Err(anyhow::anyhow!("unowned surface panicked")));
        let journal = journal_handle.join().unwrap_or(None);
        (inbox_res, unowned_res, journal)
    });
    let mut inbox = inbox_res?;
    if let Ok(unowned) = unowned_res {
        inbox.absorb_unowned(unowned);
    }
    inbox.journal = journal;

    if json {
        println!("{}", serde_json::to_string_pretty(&inbox)?);
    } else {
        for (name, rows) in inbox.sections() {
            println!("## {name}");
            if rows.is_empty() {
                println!("  (none)");
            }
            if name == "debt-owed" && !inbox.debt_owed_by_kind.is_empty() {
                println!(
                    "  by kind: {}",
                    crate::inbox::DebtKindCount::render(&inbox.debt_owed_by_kind)
                );
                if !inbox.debt_owed_by_importance.is_empty() {
                    println!(
                        "  by importance: {}",
                        crate::inbox::DebtImportanceCount::render(&inbox.debt_owed_by_importance)
                    );
                }
            }
            for row in rows {
                let claim_details = row
                    .owner
                    .as_ref()
                    .zip(row.stage.as_deref())
                    .zip(row.age_seconds)
                    .map(|((owner, stage), age_seconds)| {
                        format!(
                            " [owner: {}/{}/{}; stage: {stage}; age: {age_seconds}s]",
                            owner.actor, owner.harness, owner.session
                        )
                    })
                    .unwrap_or_default();
                let expanded = if row.scope_expanded {
                    " [scope-expanded]"
                } else {
                    ""
                };
                println!(
                    "  {}  {} → {}{}{}{expanded}",
                    row.change_id,
                    row.title,
                    row.next_actor,
                    claim_details,
                    row.assigned_to
                        .as_deref()
                        .map(|a| format!(" [assigned: {a}]"))
                        .unwrap_or_default()
                );
                if let Some(guards) = &row.review_guards {
                    let summary = guards.summary();
                    if !summary.is_empty() {
                        println!("    {summary}");
                    }
                }
                // A held row that cannot name its holds cannot be acted on:
                // releasing one takes the event that set it.
                for hold in &row.holds {
                    println!(
                        "    hold {} by {}: {}",
                        hold.hold_event_id, hold.held_by, hold.reason
                    );
                }
                if name == "debt-owed" {
                    let importance = row
                        .debt_importance
                        .unwrap_or(DebtImportance::Normal)
                        .as_str();
                    println!(
                        "    [{importance}] {}",
                        crate::render::debt_line(
                            row.debt_missing,
                            row.debt_production.as_ref(),
                            row.debt_coverage.as_deref(),
                            row.debt_ineligible.as_ref(),
                        )
                    );
                }
            }
        }
        render_deferred(&inbox.deferred);
        render_finding_deferrals(&inbox.finding_deferrals);
        render_unowned(&inbox, None);
        render_journal_backlog(inbox.journal.as_ref());
    }
    Ok(())
}

/// Branches and worktrees no owner names, so a session sees the work no queue
/// could have reported. When `limit` is set, each section renders at most that
/// many entries followed by a `(+N more)` count note.
fn render_unowned(inbox: &crate::inbox::Inbox, limit: Option<usize>) {
    if !inbox.unowned_branches.is_empty() {
        println!("unowned branches ({}):", inbox.unowned_branches.len());
        let shown = limit.unwrap_or(inbox.unowned_branches.len());
        for branch in inbox.unowned_branches.iter().take(shown) {
            let distance = match (branch.ahead, branch.behind) {
                (Some(ahead), Some(behind)) => format!("+{ahead}/-{behind}"),
                _ => "distance unknown".to_string(),
            };
            let age = branch
                .age_days
                .map(|days| format!("{days}d"))
                .unwrap_or_else(|| "age unknown".to_string());
            let place = branch
                .worktree
                .as_deref()
                .map(|path| format!("  {path}"))
                .unwrap_or_default();
            println!(
                "  {}  {}  {}{}  {}",
                branch.name, distance, age, place, branch.action
            );
        }
        let omitted = inbox.unowned_branches.len().saturating_sub(shown);
        if omitted > 0 {
            println!("  (+{omitted} more)");
        }
    }
    if !inbox.merged_branches.is_empty() {
        println!(
            "merged branches with no owner ({} cleanup candidate(s)):",
            inbox.merged_branches.len()
        );
        let shown = limit.unwrap_or(inbox.merged_branches.len());
        for branch in inbox.merged_branches.iter().take(shown) {
            let age = branch
                .age_days
                .map(|days| format!("{days}d"))
                .unwrap_or_else(|| "age unknown".to_string());
            println!("  {}  {}  {}", branch.name, age, branch.action);
        }
        let omitted = inbox.merged_branches.len().saturating_sub(shown);
        if omitted > 0 {
            println!("  (+{omitted} more)");
        }
    }
    if !inbox.unowned_worktrees.is_empty() {
        println!("unowned worktrees ({}):", inbox.unowned_worktrees.len());
        let shown = limit.unwrap_or(inbox.unowned_worktrees.len());
        for worktree in inbox.unowned_worktrees.iter().take(shown) {
            let dirt = match (worktree.dirty_files, worktree.untracked_files) {
                (Some(dirty), Some(untracked)) => {
                    format!("{dirty} uncommitted, {untracked} untracked")
                }
                _ => "dirt unknown".to_string(),
            };
            let branch = worktree.branch.as_deref().unwrap_or("(detached)");
            println!(
                "  {}  {}  {}  {}",
                worktree.path, branch, dirt, worktree.action
            );
        }
        let omitted = inbox.unowned_worktrees.len().saturating_sub(shown);
        if omitted > 0 {
            println!("  (+{omitted} more)");
        }
    }
}

/// Outstanding review obligations as one actionable summary row, capped to
/// `limit` entries with a drill-down pointer when truncated.
fn render_debts(summary: &DebtSummary, limit: usize, all: bool) {
    summary.render_summary(limit, all);
}

/// The journal's actionable queue, summarized for the inbox. A journal that
/// cannot be resolved is not an error here: the inbox reports ledger state
/// either way.
pub(crate) fn journal_backlog(
    ctx: &Ctx,
    shared_states: Option<crate::journal::SharedStatesHint<'_>>,
) -> Option<crate::inbox::JournalBacklog> {
    let items = crate::journal::collect_open_with_states(ctx, None, false, shared_states).ok()?;
    let (open, later, feature_requests) = items.tier_counts();
    Some(crate::inbox::JournalBacklog {
        dir: items.dir().to_string(),
        open,
        later,
        feature_requests,
        preview: items
            .primary_preview(3)
            .into_iter()
            .map(|(file, kind, heading)| crate::inbox::JournalBacklogRow {
                file,
                kind,
                heading,
            })
            .collect(),
    })
}

pub(crate) fn render_journal_backlog(backlog: Option<&crate::inbox::JournalBacklog>) {
    let Some(backlog) = backlog else {
        return;
    };
    println!("## journal backlog");
    if backlog.open == 0 && backlog.later == 0 && backlog.feature_requests == 0 {
        println!("  (none)  {}", backlog.dir);
        return;
    }
    println!(
        "  {} open, {} later, {} feature-request  {}",
        backlog.open, backlog.later, backlog.feature_requests, backlog.dir
    );
    for row in &backlog.preview {
        println!("  {}  {}  {}", row.file, row.kind, row.heading);
    }
    println!("  full queue: arc journal open");
}

/// Forks this repository holds, from the journal's `fork-<slug>` markers
/// plus any `fork/*` branch. They are listed because `catchup` answers what
/// is waiting: a fork is work in progress by intent, and the operator's
/// next session should know it exists without finding the worktree by hand.
/// Arc does not gate forks, so this is orientation, not obligation.
///
/// What a fork holds is reported beside what it is: a fork open for weeks
/// with uncommitted work and a fresh empty one otherwise read identically,
/// and the difference is what tells a session whether to look.
fn render_forks(forks: &[crate::commands::fork::ForkEntry]) {
    let open: Vec<_> = forks.iter().filter(|fork| fork.retired.is_none()).collect();
    if !open.is_empty() {
        println!("forks ({}):", open.len());
        for fork in &open {
            let place = fork
                .worktree
                .as_deref()
                .map(|path| format!(" ({path})"))
                .unwrap_or_default();
            let ahead = fork
                .ahead
                .map(|count| format!("+{count}"))
                .unwrap_or_else(|| "+?".to_string());
            let mut facts: Vec<String> = Vec::new();
            if let Some(head) = &fork.head {
                facts.push(format!("head {}", &head[..head.len().min(12)]));
            }
            if let Some(age) = fork.age_seconds {
                facts.push(format!(
                    "opened {}",
                    crate::journal::format_age(age.max(0) as u64)
                ));
            }
            if let (Some(dirty), Some(untracked)) = (fork.dirty_files, fork.untracked_files) {
                facts.push(format!("{dirty} uncommitted, {untracked} untracked"));
            }
            if !fork.promoted.is_empty() {
                facts.push(format!("promoted: {}", fork.promoted.join(", ")));
            }
            let facts = if facts.is_empty() {
                String::new()
            } else {
                format!("  {}", facts.join("  "))
            };
            println!(
                "  {}  {}  {} over {}{}{}",
                fork.slug,
                fork.branch,
                ahead,
                fork.base_branch.as_deref().unwrap_or("unknown"),
                facts,
                place
            );
        }
    }
}

/// What the open changes' and the forks' worktrees occupy, measured
/// read-only. Build output is reproducible, so this is cost, not content —
/// the fact a session of parallel changes fills a filesystem without any
/// command reporting it. Each total names the method that produced it, and
/// forks are totalled apart from changes because no integration ever closes
/// one.
fn render_worktree_accounting(accounting: &crate::worktree_usage::WorktreeAccounting) {
    if accounting.is_empty() {
        return;
    }
    let caveat = accounting.measurement.caveat();
    let total_entries = accounting.changes.len() + accounting.unknown.len();
    if total_entries > 0 {
        match accounting.total_bytes {
            Some(total) => println!(
                "worktrees: {} across {} open worktree(s) [{caveat}]",
                crate::worktree_usage::human(total),
                total_entries
            ),
            None if !accounting.unknown.is_empty() => println!(
                "worktrees: {} open, accounting unavailable for {} (size unknown)",
                total_entries,
                accounting.unknown.len()
            ),
            None => println!("worktrees: {} open, size unavailable", total_entries),
        }
    }
    for usage in &accounting.changes {
        let size = usage
            .bytes
            .map(crate::worktree_usage::human)
            .unwrap_or_else(|| "size unknown".to_string());
        println!(
            "  {}  {}  {}",
            usage
                .owners
                .iter()
                .map(|owner| owner.change_id.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            size,
            usage.path
        );
        for owner in &usage.owners {
            if let Some(checkout) = &owner.checkout {
                println!(
                    "    {} expects {}: {checkout}",
                    owner.change_id, owner.branch
                );
            }
        }
    }
    for usage in &accounting.unknown {
        println!(
            "  {}  size unknown  {}  ({})",
            usage.change_id, usage.path, usage.reason
        );
    }
    if !accounting.forks.is_empty() {
        match accounting.fork_total_bytes {
            Some(total) => println!(
                "fork worktrees: {} across {} fork(s) [{caveat}]",
                crate::worktree_usage::human(total),
                accounting.forks.len()
            ),
            None => println!(
                "fork worktrees: {} on disk, size unavailable",
                accounting.forks.len()
            ),
        }
        for usage in &accounting.forks {
            let size = usage
                .bytes
                .map(crate::worktree_usage::human)
                .unwrap_or_else(|| "size unknown".to_string());
            println!("  {}  {}  {}", usage.slug, size, usage.path);
        }
    }
    if let Some(root) = accounting.measurement.root_line() {
        println!("{root}");
    }
}

/// Journal writes an executor parked in an open change's worktree and nobody
/// has filed. The outbox lives inside the worktree, so it is deleted with it:
/// what is listed here is a countdown, and the promote command travels with
/// the count so filing it never needs the layout looked up.
///
/// A worktree the sandbox does not admit is left out: promotion refuses it, so
/// listing it would name a countdown nothing running here can stop.
fn render_waiting_spools(ctx: &Ctx, states: &BTreeMap<String, crate::state::ChangeState>) {
    let waiting: Vec<_> = states
        .values()
        .filter(|state| state.closure.is_none())
        .filter_map(|state| {
            let worktree = state.worktree.as_deref()?;
            if !ctx.admits_path(Path::new(worktree)) {
                return None;
            }
            let (dir, paths) = crate::journal::waiting_spool(Path::new(worktree))?;
            Some((state.change_id.clone(), dir, paths.len()))
        })
        .collect();
    if waiting.is_empty() {
        return;
    }
    println!("waiting spools ({}):", waiting.len());
    for (change_id, dir, count) in &waiting {
        println!("  {change_id}  {count} write(s)  {}", dir.display());
    }
    println!("  file them with: arc journal spool --promote (from the worktree)");
}

/// Maximum number of primary open journal items shown inline in default
/// `arc catchup` text output before pointing to `arc journal open`.
const CATCHUP_JOURNAL_PREVIEW_LIMIT: usize = 3;
/// Maximum number of active progress series shown inline in default
/// `arc catchup` text output before pointing to `arc progress`.
const CATCHUP_SERIES_LIMIT: usize = 5;
/// Maximum number of sibling registered projects inspected or rendered for
/// cross-repo activity hints when the current project has no open changes.
const CATCHUP_SIBLING_SCAN_LIMIT: usize = 32;
const CATCHUP_SIBLING_RENDER_LIMIT: usize = 5;

#[derive(Debug, Clone, Serialize)]
struct SiblingActivityRow {
    project: String,
    anchor: String,
    open_changes: usize,
}

/// Resolve a checkout's Git common dir purely from `.git` metadata without
/// spawning a `git` subprocess.
fn git_common_dir_no_spawn(start: &Path) -> Option<PathBuf> {
    let mut cursor = start.to_path_buf();
    loop {
        let dot_git = cursor.join(".git");
        if let Ok(meta) = std::fs::symlink_metadata(&dot_git) {
            if meta.is_dir() {
                return Some(dot_git);
            }
            if meta.is_file() {
                let raw = std::fs::read_to_string(&dot_git).ok()?;
                let gitdir_raw = raw.lines().next()?.strip_prefix("gitdir:")?.trim();
                let gitdir = if Path::new(gitdir_raw).is_absolute() {
                    PathBuf::from(gitdir_raw)
                } else {
                    cursor.join(gitdir_raw)
                };
                let commondir_file = gitdir.join("commondir");
                if let Ok(common_raw) = std::fs::read_to_string(&commondir_file) {
                    let trimmed = common_raw.trim();
                    return Some(if Path::new(trimmed).is_absolute() {
                        PathBuf::from(trimmed)
                    } else {
                        gitdir.join(trimmed)
                    });
                }
                return Some(gitdir);
            }
            return None;
        }
        if !cursor.pop() {
            return None;
        }
    }
}

/// Resolve the checkout root containing `start` purely by walking up for `.git`,
/// falling back to `start` for journal-only projects.
fn project_root_no_spawn(start: &Path) -> PathBuf {
    let mut cursor = start.to_path_buf();
    loop {
        if cursor.join(".git").exists() {
            return cursor;
        }
        if !cursor.pop() {
            return start.to_path_buf();
        }
    }
}

fn sibling_ledger_root_no_spawn(cfg: &crate::config::Config, anchor: &Path) -> Option<PathBuf> {
    if let Some(common) = git_common_dir_no_spawn(anchor) {
        return Some(crate::store::Store::root_for_common_dir(cfg, &common));
    }
    cfg.data_root
        .as_ref()
        .map(|root| root.join(crate::config::path_slug(anchor)))
}

/// Best-effort scan for open changes in sibling registered projects sharing the
/// same parent directory. Runs only when the current project has zero open
/// changes, spawns zero `git` subprocesses, and respects sandbox confinement.
/// Also collects any per-change unreadable warnings from scanned siblings so
/// `catchup` can fold or prefix them instead of emitting raw stderr lines.
fn collect_sibling_activity(
    ctx: &Ctx,
    states: &BTreeMap<String, ChangeState>,
) -> (Vec<SiblingActivityRow>, Vec<(String, Vec<String>)>) {
    if states.values().any(|state| state.closure.is_none()) {
        return (Vec::new(), Vec::new());
    }
    let current_root = crate::config::resolved(&project_root_no_spawn(&ctx.cwd));
    let Some(parent) = current_root.parent() else {
        return (Vec::new(), Vec::new());
    };
    let Ok(cfg) = crate::config::load() else {
        return (Vec::new(), Vec::new());
    };
    let mut gaps = Vec::new();
    let Ok(discovery) = crate::registry::scoped_journal_projects(&cfg, Some(parent), &mut gaps)
    else {
        return (Vec::new(), Vec::new());
    };
    let mut rows = Vec::new();
    let mut sibling_warnings = Vec::new();
    let mut scanned = 0usize;
    for project in discovery.projects {
        if scanned >= CATCHUP_SIBLING_SCAN_LIMIT {
            break;
        }
        if !project.reachable || project.retired.is_some() {
            continue;
        }
        let Some(anchor) = project.anchor.as_deref() else {
            continue;
        };
        if !crate::config::admits_path(&current_root, anchor) {
            continue;
        }
        let resolved_anchor = crate::config::resolved(anchor);
        if resolved_anchor == current_root || resolved_anchor.parent() != Some(parent) {
            continue;
        }
        scanned += 1;
        let Some(ledger_root) = sibling_ledger_root_no_spawn(&cfg, anchor) else {
            continue;
        };
        if !crate::config::admits_path(&current_root, &ledger_root) {
            continue;
        }
        let Ok(Some(sibling_store)) = crate::store::Store::open_at_for(&ledger_root, anchor) else {
            continue;
        };
        let Ok((sibling_states, warnings)) =
            sibling_store.readable_orientation_states_with_warnings_shared()
        else {
            continue;
        };
        if !warnings.is_empty() {
            sibling_warnings.push((project.label(), (*warnings).clone()));
        }
        let open_changes = sibling_states
            .values()
            .filter(|state| state.closure.is_none())
            .count();
        if open_changes > 0 {
            rows.push(SiblingActivityRow {
                project: project.label(),
                anchor: anchor.display().to_string(),
                open_changes,
            });
        }
    }
    rows.sort_by(|a, b| {
        b.open_changes
            .cmp(&a.open_changes)
            .then_with(|| a.project.cmp(&b.project))
    });
    (rows, sibling_warnings)
}

fn render_active_series(series: &[crate::journal::ActiveSeriesSummary], limit: usize, all: bool) {
    if series.is_empty() {
        return;
    }
    println!("active series ({}):", series.len());
    let shown = if all {
        series.len()
    } else {
        limit.min(CATCHUP_SERIES_LIMIT)
    };
    for row in series.iter().take(shown) {
        let mut details = Vec::new();
        if row.in_flight > 0 {
            details.push(format!("{} in flight", row.in_flight));
        }
        if row.open > 0 {
            details.push(format!("{} open", row.open));
        }
        let counts = if row.total == 0 {
            "0 items".to_string()
        } else if details.is_empty() {
            format!("{}/{} complete", row.complete, row.total)
        } else {
            format!(
                "{}/{} complete ({})",
                row.complete,
                row.total,
                details.join(", ")
            )
        };
        println!("  {}  {}  {}", row.topic, counts, row.file);
    }
    let omitted = series.len().saturating_sub(shown);
    if omitted > 0 {
        println!("  (+{omitted} more — arc progress)");
    }
}

fn render_sibling_activity(rows: &[SiblingActivityRow], all: bool) {
    if rows.is_empty() {
        return;
    }
    let total_open: usize = rows.iter().map(|row| row.open_changes).sum();
    let proj_word = if rows.len() == 1 {
        "sibling project"
    } else {
        "sibling projects"
    };
    println!(
        "sibling activity ({total_open} open across {} {proj_word} — arc workspace backlog --here):",
        rows.len()
    );
    let shown = if all {
        rows.len()
    } else {
        rows.len().min(CATCHUP_SIBLING_RENDER_LIMIT)
    };
    for row in rows.iter().take(shown) {
        let word = if row.open_changes == 1 {
            "change"
        } else {
            "changes"
        };
        println!("  {}: {} open {word}", row.project, row.open_changes);
    }
    let omitted = rows.len().saturating_sub(shown);
    if omitted > 0 {
        println!("  (+{omitted} more — arc workspace backlog --here)");
    }
}

fn render_disposition(disposition: &crate::commands::disposition::DispositionEvidence, all: bool) {
    if disposition.is_empty() {
        return;
    }
    println!(
        "disposition evidence (non-authoritative, {} change(s), {} artifact(s)):",
        disposition.changes.len(),
        disposition.artifacts.len()
    );
    let total = disposition.changes.len() + disposition.artifacts.len();
    let cap = if all { total } else { 5 };
    let mut shown = 0usize;
    for row in &disposition.changes {
        if shown >= cap {
            break;
        }
        shown += 1;
        let mut details = vec![
            format!("age {}d", row.age_days),
            format!("claim {}", row.claim_liveness),
        ];
        if let Some(drift) = row.base_drift_commits.filter(|count| *count > 0) {
            details.push(format!("drift +{drift}"));
        }
        if !row.target_path_overlap.is_empty() {
            details.push(format!("overlap: {}", row.target_path_overlap.join(", ")));
        }
        println!(
            "  change {} ({}): {}",
            row.change_id,
            row.slug,
            details.join(", ")
        );
        for candidate in &row.supersession_candidates {
            println!(
                "    superseded candidate: {} ({})",
                candidate.change_id,
                candidate.reasons.join(", ")
            );
        }
        if let Some(hint) = &row.range_diff_hint {
            println!("    range-diff: {hint}");
        }
        if !row.suggested_commands.is_empty() {
            println!("    next: {}", row.suggested_commands.join(" | "));
        }
    }
    for row in &disposition.artifacts {
        if shown >= cap {
            break;
        }
        shown += 1;
        let claimed = if row.claimed { "yes" } else { "no" };
        println!(
            "  {} {}: age {}d, claimed {claimed}",
            row.kind, row.file, row.age_days
        );
        if !row.supersession_candidates.is_empty() {
            println!(
                "    cited by integrated: {}",
                row.supersession_candidates.join(", ")
            );
        }
        if !row.suggested_commands.is_empty() {
            println!("    next: {}", row.suggested_commands.join(" | "));
        }
    }
    let omitted = total.saturating_sub(shown);
    if omitted > 0 {
        println!("  (+{omitted} more: arc catchup --all)");
    }
}

fn parse_scan_bound_error(line: &str) -> Option<(&str, &str)> {
    let (harness, rest) = line.split_once(": incomplete session coverage after ")?;
    let count =
        rest.strip_suffix(" candidates; ranking may omit sessions outside the backend scan bound")?;
    Some((harness, count))
}

fn render_session_discovery_errors(errors: &[String], all: bool) {
    if all {
        for error in errors {
            println!("  sessions: {error}");
        }
        return;
    }
    let mut bounds: Vec<String> = Vec::new();
    let mut other: Vec<&str> = Vec::new();
    for error in errors {
        if let Some((harness, count)) = parse_scan_bound_error(error) {
            bounds.push(format!("{harness}: {count}"));
        } else {
            other.push(error.as_str());
        }
    }
    if !bounds.is_empty() {
        println!(
            "  sessions: scan bound reached ({}); ranking may omit older sessions",
            bounds.join(", ")
        );
    }
    for error in other {
        println!("  sessions: {error}");
    }
}

#[derive(Serialize)]
struct CatchupSession<'a> {
    #[serde(flatten)]
    session: &'a crate::session_store::RecentSession,
    #[serde(skip_serializing_if = "Option::is_none")]
    t3_delegates: Option<&'a crate::host::t3::T3DelegateAdvisory>,
}

fn render_catchup_unreadable_warnings(
    local_warnings: &[String],
    sibling_warnings: &[(String, Vec<String>)],
    all: bool,
) {
    let mut breakdown: Vec<String> = Vec::new();
    let mut formatted: Vec<String> = Vec::new();
    if !local_warnings.is_empty() {
        breakdown.push(format!("this repo: {}", local_warnings.len()));
        for warning in local_warnings {
            let detail = warning.strip_prefix("warning: ").unwrap_or(warning);
            formatted.push(detail.to_string());
        }
    }
    let mut sibling_counts: BTreeMap<&str, usize> = BTreeMap::new();
    for (slug, warnings) in sibling_warnings {
        if warnings.is_empty() {
            continue;
        }
        *sibling_counts.entry(slug.as_str()).or_default() += warnings.len();
        for warning in warnings {
            let detail = warning.strip_prefix("warning: ").unwrap_or(warning);
            formatted.push(format!("{slug}: {detail}"));
        }
    }
    for (slug, count) in sibling_counts {
        breakdown.push(format!("sibling {slug}: {count}"));
    }
    if formatted.is_empty() {
        return;
    }
    if all {
        println!("warnings ({} unreadable change(s)):", formatted.len());
        for line in &formatted {
            println!("  {line}");
        }
    } else {
        println!(
            "warnings: {} unreadable change(s) ({}); pass --all or run arc doctor",
            formatted.len(),
            breakdown.join("; ")
        );
    }
}

/// Orient a session in one call: the ledger's actionable buckets, then the
/// journal's lanes, memories, and backlog. `inbox` answers what is already
/// open; this answers what is waiting, which is the larger question and the
/// one a session starting cold actually has.
pub fn catchup(
    ctx: &Ctx,
    limit: Option<usize>,
    sessions: usize,
    all: bool,
    json: bool,
) -> Result<i32> {
    let unowned_limit = limit.unwrap_or(if all { 10 } else { 1 });
    let limit = limit.unwrap_or(10);
    // In default text output, a brand-new recording-only invoking session is
    // omitted so the predecessor session takes slot #1; fetch one extra slot so
    // the requested number of predecessor sessions remains available.
    let fetch_sessions = if !json && !all && sessions > 0 {
        sessions.saturating_add(1)
    } else {
        sessions
    };
    // Recordings are discovered while the ledger and journal are read: the
    // scan needs only the checkout. A sandbox points discovery's environment
    // at its own roots, which is process-wide, so there it runs in turn.
    let discovery =
        (fetch_sessions > 0 && matches!(crate::config::sandbox(), Ok(None))).then(|| {
            let cwd = ctx.cwd.clone();
            std::thread::spawn(move || crate::session_store::project_sessions(&cwd, fetch_sessions))
        });
    let intake = crate::intake::start(&ctx.cwd);
    let has_git = super::workspace::has_git_repository(&ctx.cwd)?;
    let store = if has_git {
        let mut store = crate::store::Store::discover_existing_for_reading(&ctx.cwd)?;
        if let Some(store) = store.as_mut() {
            if let Ok(top) = gitio::toplevel(&ctx.cwd) {
                store.review_clearance = crate::policy::load(&top)
                    .map(|policy| policy.policy.review_clearance)
                    .unwrap_or(crate::policy::ReviewClearance::Assessed);
            }
        }
        store
    } else {
        crate::journal::resolve_dir(&ctx.cwd)?;
        None
    };
    let git_health = if has_git {
        crate::git_health::problems(&ctx.cwd)
    } else {
        Vec::new()
    };
    let replica = store.as_ref().map(crate::replica::status).transpose()?;
    let (states, local_warnings) = match &store {
        Some(store) => store.readable_orientation_states_with_warnings_shared()?,
        None => (
            std::sync::Arc::new(BTreeMap::new()),
            std::sync::Arc::new(Vec::new()),
        ),
    };
    let shared_hint = store
        .as_ref()
        .map(|store| crate::journal::SharedStatesHint {
            store_root: &store.root,
            states: &states,
            all_readable: store.has_clean_shared_orientation_states(),
        });
    let (
        inbox_and_reports,
        forks,
        worktrees,
        journal,
        filed,
        active_series,
        sibling_activity,
        sibling_warnings,
        debts,
    ) = std::thread::scope(|scope| {
        let debts_handle = scope.spawn(|| collect_debts(ctx, &states));
        let journal_handle = scope.spawn(|| {
            let journal = crate::journal::orientation_with_states(ctx, shared_hint);
            let filed = crate::journal::filed_report_with_states(
                ctx,
                None,
                14,
                store.as_ref().map(|store| (store.root.as_path(), &states)),
            );
            let active_series = crate::journal::active_series_summary(ctx, &states);
            (journal, filed, active_series)
        });
        let surface_handle = scope.spawn(|| {
            let forks = crate::commands::fork::list_entries(ctx).unwrap_or_default();
            let unowned = has_git
                .then(|| crate::context::unowned_surface_with(ctx, &states, &forks).ok())
                .flatten();
            let worktrees = has_git.then(|| {
                crate::worktree_usage::measure(
                    &ctx.cwd,
                    &states,
                    &crate::commands::fork::checkouts(&forks),
                )
            });
            let (sibling_activity, sibling_warnings) = collect_sibling_activity(ctx, &states);
            (
                forks,
                unowned,
                worktrees,
                sibling_activity,
                sibling_warnings,
            )
        });
        let inbox_and_reports = match &store {
            Some(store) => collect_inbox_with_reports(ctx, store, Some(&states), None),
            None => Ok((crate::inbox::Inbox::new(None), BTreeMap::new())),
        };
        let (forks, unowned, worktrees, sibling_activity, sibling_warnings) = surface_handle
            .join()
            .unwrap_or_else(|_| (Vec::new(), None, None, Vec::new(), Vec::new()));
        let inbox_and_reports = inbox_and_reports.map(|(mut inbox, reports)| {
            if let Some(unowned) = unowned {
                inbox.absorb_unowned(unowned);
            }
            (inbox, reports)
        });
        let (journal, filed, active_series) = journal_handle.join().unwrap_or_else(|_| {
            (
                Err(anyhow::anyhow!("journal orientation panicked")),
                Err(anyhow::anyhow!("filed report panicked")),
                Vec::new(),
            )
        });
        let debts = debts_handle
            .join()
            .unwrap_or_else(|_| Err(anyhow::anyhow!("debt collection panicked")));
        (
            inbox_and_reports,
            forks,
            worktrees,
            journal,
            filed,
            active_series,
            sibling_activity,
            sibling_warnings,
            debts,
        )
    });
    let (inbox, reports) = inbox_and_reports?;
    let debts = debts?;
    let (recent_sessions, session_discovery_errors) = match discovery {
        Some(discovery) => crate::journal::recent_sessions_from(ctx, fetch_sessions, || {
            discovery
                .join()
                .unwrap_or_else(|_| Err(anyhow::anyhow!("recording discovery panicked")))
        })?,
        None => crate::journal::recent_sessions(ctx, fetch_sessions)?,
    };
    let t3_delegates = if sessions > 0 && !recent_sessions.is_empty() {
        crate::host::t3::catchup_delegates(&recent_sessions, &states)
    } else {
        BTreeMap::new()
    };
    let provisional_integrations: Vec<_> = states
        .values()
        .flat_map(|state| crate::provisional::unresolved_at(state, chrono::Utc::now()))
        .collect();
    let budget_suspensions = store
        .as_ref()
        .map(crate::gate_suspension::in_force_on)
        .transpose()?
        .unwrap_or_default();
    let disposition = crate::commands::disposition::collect(
        &ctx.cwd,
        has_git,
        &states,
        journal
            .as_ref()
            .map(crate::journal::Orientation::open_entries)
            .unwrap_or(&[]),
        chrono::Utc::now(),
    );
    let intake = intake.finish();

    if json {
        for warning in local_warnings.iter() {
            eprintln!("{warning}");
        }
        for (slug, warnings) in &sibling_warnings {
            for warning in warnings {
                let detail = warning.strip_prefix("warning: ").unwrap_or(warning);
                eprintln!("warning: {slug}: {detail}");
            }
        }
        let json_sessions: Vec<CatchupSession<'_>> = recent_sessions
            .iter()
            .map(|row| CatchupSession {
                t3_delegates: t3_delegates.get(&(row.harness.clone(), row.session.clone())),
                session: row,
            })
            .collect();
        let mut payload = serde_json::json!({
            "schema": "arc-catchup/12",
            "git_health": git_health,
            "ledger": has_git.then_some(&inbox),
            "journal": journal.as_ref().ok(),
            "replica": replica,
            "provisional_integrations": provisional_integrations,
            "budget_suspensions": budget_suspensions,
            "recent_sessions": json_sessions,
            "session_discovery_errors": session_discovery_errors,
            "stale_filed_count": filed.as_ref().ok().map(|report| report.stale_count),
            "filed_error": filed.as_ref().err().map(|error| format!("{error:#}")),
            // Open forks only: retired ones are history, and the JSON
            // view answers the same question the text section does.
            "forks": forks
                .iter()
                .filter(|fork| fork.retired.is_none())
                .collect::<Vec<_>>(),
            "worktrees": worktrees,
            "intake": intake,
        });
        if let Some(debt_summary) = debts.json_view() {
            payload["debt_summary"] = serde_json::to_value(debt_summary)?;
        }
        if !active_series.is_empty() {
            payload["active_series"] = serde_json::to_value(&active_series)?;
        }
        if !sibling_activity.is_empty() {
            payload["sibling_activity"] = serde_json::to_value(&sibling_activity)?;
        }
        if !disposition.is_empty() {
            payload["disposition"] = serde_json::to_value(&disposition)?;
        }
        println!("{}", serde_json::to_string_pretty(&payload)?);
        return Ok(0);
    }

    if !git_health.is_empty() {
        println!(
            "Git config problems: {} (arc doctor)",
            git_health
                .iter()
                .map(|finding| finding.detail.as_str())
                .collect::<Vec<_>>()
                .join("; ")
        );
    }
    crate::context::render_build_warning(&ctx.cwd);
    if let Some(store) = &store {
        if let Ok(Some(change_id)) = crate::context::infer_change(store, &ctx.cwd) {
            println!(
                "hint: this worktree holds {change_id}; run `arc catchup {change_id}` for change summary"
            );
        }
    }
    let review_queue = store
        .as_ref()
        .map(|store| collect_review_queue(store, &states))
        .transpose()?;
    // Keep the bounded handoff and journal previews ahead of the ledger:
    // even concise overlap summaries accumulate across many open changes.
    let displayed_sessions: Vec<&crate::session_store::RecentSession> = recent_sessions
        .iter()
        .filter(|row| all || !row.is_brand_new_invoking())
        .take(sessions)
        .collect();
    println!("recent sessions ({}):", displayed_sessions.len());
    for row in &displayed_sessions {
        let id: String = row.session.chars().take(8).collect();
        let activity = row
            .last_activity
            .map(|activity| activity.to_rfc3339())
            .unwrap_or_else(|| "unknown".to_string());
        let mark = if row.is_brand_new_invoking() {
            " [current]".to_string()
        } else if row.unfiled {
            " [unfiled]".to_string()
        } else if let Some(since) = row.tail_unfiled_since {
            format!(" [tail unfiled since {}]", since.to_rfc3339())
        } else {
            String::new()
        };
        let wb_summary = if row.workbenches.is_empty() {
            String::new()
        } else {
            let shown_wb = if all {
                row.workbenches.len()
            } else {
                row.workbenches.len().min(3)
            };
            let names = row.workbenches[..shown_wb].join(", ");
            let more = if row.workbenches.len() > shown_wb {
                format!(" (+{} more)", row.workbenches.len() - shown_wb)
            } else {
                String::new()
            };
            let label = if row.workbenches.len() == 1 {
                "workbench"
            } else {
                "workbenches"
            };
            format!("; {label} {names}{more}")
        };
        let base_model_display = crate::coordinate::display_model(
            Some(&row.harness),
            row.model.as_deref(),
            Some(&row.session),
            crate::coordinate::ModelStyle::Coordinate,
        );
        let model_display = if row.models.len() > 1 {
            let earlier: Vec<&str> = row
                .models
                .iter()
                .map(String::as_str)
                .filter(|m| Some(*m) != row.model.as_deref())
                .collect();
            if earlier.is_empty() {
                base_model_display
            } else {
                format!("{base_model_display} (earlier: {})", earlier.join(", "))
            }
        } else {
            base_model_display
        };
        let format_artifact = |file: &str| -> String {
            if row.models.len() > 1 {
                if let Some(model) = row.artifact_models.get(file) {
                    if Some(model.as_str()) != row.model.as_deref() {
                        return format!("{file} ({model})");
                    }
                }
            }
            file.to_string()
        };
        println!(
            "  {id} {model_display} {activity} — {} journal items; {} handoffs, {} conclusions{wb_summary}{mark}",
            row.journal_items,
            row.handoffs.len(),
            row.conclusions.len()
        );
        println!("    session: {}", row.session);
        if let Some(advisory) = t3_delegates.get(&(row.harness.clone(), row.session.clone())) {
            println!("    {}", advisory.catchup_line());
        }
        let open_supersedes = !row.recent_artifacts.is_empty()
            && ((row.handoffs.is_empty() && row.conclusions.is_empty())
                || row.latest_open_artifact_at > row.latest_handoff_or_conclusion_at
                || (!row.handoffs.is_empty()
                    && !row.latest_handoff_is_open
                    && row.conclusions.is_empty()));
        if open_supersedes {
            let shown = if all {
                row.recent_artifacts.len()
            } else {
                row.recent_artifacts.len().min(2)
            };
            for file in row.recent_artifacts.iter().rev().take(shown) {
                println!("    {}", format_artifact(file));
            }
            if row.recent_artifacts.len() > shown {
                println!(
                    "    (+{} more — arc catchup --all)",
                    row.recent_artifacts.len() - shown
                );
            }
        }
        if all || !open_supersedes {
            for files in [&row.handoffs, &row.conclusions] {
                let shown = if all { files.len() } else { files.len().min(1) };
                for file in files.iter().rev().take(shown) {
                    println!("    {}", format_artifact(file));
                }
                if files.len() > shown {
                    println!("    (+{} more — arc catchup --all)", files.len() - shown);
                }
            }
            if all && !open_supersedes && !row.recent_artifacts.is_empty() {
                for file in row.recent_artifacts.iter().rev() {
                    println!("    {}", format_artifact(file));
                }
            }
        }
    }
    render_session_discovery_errors(&session_discovery_errors, all);
    let render_journal = |preview| match &journal {
        Ok(journal) => journal.render(preview),
        Err(error) => println!("journal: unavailable ({error:#})"),
    };
    if !all {
        render_journal(Some(limit.min(CATCHUP_JOURNAL_PREVIEW_LIMIT)));
    }
    render_active_series(&active_series, limit, all);
    match &store {
        Some(store) => println!("ledger: {}", store.root.display()),
        None if has_git => println!("ledger: none (no arc ledger initialized)"),
        None => println!("ledger: none (journal project without Git)"),
    }
    for suspension in &budget_suspensions {
        println!("{}", suspension.describe());
    }
    if !provisional_integrations.is_empty() {
        println!("Provisional integrations:");
        for row in &provisional_integrations {
            println!(
                "  {} / {}: {}; recipient {:?}; source {}; merge {}; age {}s; {}; integration {:?}",
                row.change_id,
                row.event_id,
                row.disposition,
                row.recipient,
                row.source_replica,
                row.provisional_commit,
                row.age_seconds,
                row.reason.as_deref().unwrap_or("acceptance owed"),
                row.integration_event_id
            );
        }
    }
    if let Some(replica) = &replica {
        crate::replica::render_status(replica);
    }
    let mut any = false;
    let mut instruction_blockers = Vec::new();
    let mut rendered_changes = BTreeSet::new();
    let mut expanded_debts = BTreeSet::new();
    debts.prefetch_touched(
        ctx,
        inbox
            .sections()
            .into_iter()
            .filter(|(name, _)| *name != "debt-owed")
            .flat_map(|(_, rows)| rows.iter().take(limit))
            .filter_map(|row| states.get(&row.change_id)),
    );
    for (name, rows) in inbox.sections() {
        // Owed audits are rendered below as one summary, while touched debts
        // are attached to the change whose diff can carry them forward.
        if rows.is_empty() || name == "debt-owed" {
            continue;
        }
        any = true;
        if name == "needs-review" {
            if let Some(review_queue) = &review_queue {
                review_queue.render();
            }
        }
        println!("{name} ({}):", rows.len());
        for row in rows.iter().take(limit) {
            let expanded = if row.scope_expanded {
                " [scope-expanded]"
            } else {
                ""
            };
            println!(
                "  {}  {} → {}{expanded}",
                row.change_id, row.title, row.next_actor
            );
            if let Some(report) = reports.get(&row.change_id) {
                instruction_blockers.extend_from_slice(report.blockers());
            }
            if let Some(line) = reports
                .get(&row.change_id)
                .and_then(crate::render::review_subject_line)
            {
                println!("    {line}");
            }
            if rendered_changes.insert(&row.change_id) {
                if let Some(state) = states.get(&row.change_id) {
                    debts.render_touched(ctx, state, limit, all, &mut expanded_debts);
                }
            }
        }
    }
    if !any && has_git {
        println!("  no open changes");
    }
    render_sibling_activity(&sibling_activity, all);
    render_disposition(&disposition, all);
    print!("{}", crate::guide::blocker_pointers(&instruction_blockers));
    match &filed {
        Ok(report) if report.stale_count > 0 => println!(
            "{} filed items untouched for >14 days — arc journal filed --stale 14",
            report.stale_count
        ),
        Err(error) => println!("filed items: unavailable ({error:#})"),
        _ => {}
    }
    for count in &intake {
        println!("{}", count.line());
    }
    render_forks(&forks);
    render_waiting_spools(ctx, &states);
    if let Some(worktrees) = &worktrees {
        render_worktree_accounting(worktrees);
    }
    render_debts(&debts, limit, all);
    render_deferred(&inbox.deferred);
    render_finding_deferrals(&inbox.finding_deferrals);
    render_unowned(&inbox, Some(unowned_limit));
    if [
        inbox.unowned_branches.len(),
        inbox.merged_branches.len(),
        inbox.unowned_worktrees.len(),
    ]
    .into_iter()
    .any(|n| n > unowned_limit)
    {
        println!("Full branch and worktree lists: arc inbox");
    }
    if all {
        render_journal(None);
    }
    render_catchup_unreadable_warnings(&local_warnings, &sibling_warnings, all);
    Ok(0)
}
